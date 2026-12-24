mod azure;
mod backend;
mod github;
mod s3;
mod secrets;
mod webdav;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::engine::SwitchEngine;
use crate::model::{
    SyncBackendKind, SyncDocument, SyncRuntimeState, SyncSecretsPresence, SyncSettings,
};
use crate::site_icons::SiteIconStore;
use crate::storage::ConfigStorage;

pub use backend::{PutCondition, RemoteFetch, SyncBackend, SyncError};
pub use secrets::{MemorySecretStore, OsSecretStore, SecretStore, backend_secret_key};

use azure::AzureBlobBackend;
use github::GitHubBackend;
use s3::S3Backend;
use webdav::WebDavBackend;

const PUSH_DEBOUNCE: Duration = Duration::from_secs(2);
const SILENT_PULL_INTERVAL: Duration = Duration::from_secs(3 * 60);
const MAX_SYNC_ATTEMPTS: usize = 3;
const SYNC_APPS_SCHEMA_VERSION: u32 = 1;
const SYNC_SITES_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncChannel {
    Apps,
    Sites,
}

impl SyncChannel {
    fn supported_schema_version(self) -> u32 {
        match self {
            Self::Apps => SYNC_APPS_SCHEMA_VERSION,
            Self::Sites => SYNC_SITES_SCHEMA_VERSION,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Apps => "app",
            Self::Sites => "sites",
        }
    }
}

struct BackendPair {
    apps: Arc<dyn SyncBackend>,
    sites: Arc<dyn SyncBackend>,
}

enum SyncCommand {
    PullNow,
    SchedulePush,
    Reconfigure,
    Stop,
}

#[derive(Debug)]
struct SyncRuntime {
    state: SyncRuntimeState,
    last_synced_ms: Option<u64>,
    last_error: Option<String>,
    secrets_present: SyncSecretsPresence,
}

struct SharedSync {
    runtime: Mutex<SyncRuntime>,
    apps_etag: Mutex<Option<String>>,
    sites_etag: Mutex<Option<String>>,
    generation: AtomicU64,
    apps_dirty_seq: AtomicU64,
    apps_synced_seq: AtomicU64,
    sites_dirty_seq: AtomicU64,
    sites_synced_seq: AtomicU64,
}

impl SharedSync {
    fn new(secrets_present: SyncSecretsPresence) -> Self {
        Self {
            runtime: Mutex::new(SyncRuntime {
                state: SyncRuntimeState::Idle,
                last_synced_ms: None,
                last_error: None,
                secrets_present,
            }),
            apps_etag: Mutex::new(None),
            sites_etag: Mutex::new(None),
            generation: AtomicU64::new(0),
            apps_dirty_seq: AtomicU64::new(0),
            apps_synced_seq: AtomicU64::new(0),
            sites_dirty_seq: AtomicU64::new(0),
            sites_synced_seq: AtomicU64::new(0),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn clear_etags(&self) {
        if let Ok(mut guard) = self.apps_etag.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.sites_etag.lock() {
            *guard = None;
        }
    }

    fn advance_generation(&self) -> u64 {
        let next = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        self.clear_etags();
        next
    }

    fn channel_seqs(&self, channel: SyncChannel) -> (&AtomicU64, &AtomicU64) {
        match channel {
            SyncChannel::Apps => (&self.apps_dirty_seq, &self.apps_synced_seq),
            SyncChannel::Sites => (&self.sites_dirty_seq, &self.sites_synced_seq),
        }
    }

    fn channel_etag(&self, channel: SyncChannel) -> &Mutex<Option<String>> {
        match channel {
            SyncChannel::Apps => &self.apps_etag,
            SyncChannel::Sites => &self.sites_etag,
        }
    }

    fn mark_local_dirty(&self) -> u64 {
        let apps = self
            .apps_dirty_seq
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        self.sites_dirty_seq.fetch_add(1, Ordering::SeqCst);
        apps
    }

    fn ensure_dirty_for_push_channel(&self, channel: SyncChannel) -> u64 {
        let (dirty_seq, synced_seq) = self.channel_seqs(channel);
        loop {
            let dirty = dirty_seq.load(Ordering::SeqCst);
            let synced = synced_seq.load(Ordering::SeqCst);
            if dirty > synced {
                return dirty;
            }
            let target = synced.saturating_add(1);
            if dirty_seq
                .compare_exchange(dirty, target, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return target;
            }
        }
    }

    fn has_pending_push_for(&self, channel: SyncChannel) -> bool {
        let (dirty_seq, synced_seq) = self.channel_seqs(channel);
        dirty_seq.load(Ordering::SeqCst) > synced_seq.load(Ordering::SeqCst)
    }

    fn has_pending_push(&self) -> bool {
        self.has_pending_push_for(SyncChannel::Apps)
            || self.has_pending_push_for(SyncChannel::Sites)
    }

    fn mark_synced_through_for(&self, channel: SyncChannel, seq: u64) {
        let (_, synced_seq) = self.channel_seqs(channel);
        synced_seq.fetch_max(seq, Ordering::SeqCst);
    }

    fn clear_pending_push(&self) {
        let apps_dirty = self.apps_dirty_seq.load(Ordering::SeqCst);
        self.apps_synced_seq.fetch_max(apps_dirty, Ordering::SeqCst);
        let sites_dirty = self.sites_dirty_seq.load(Ordering::SeqCst);
        self.sites_synced_seq
            .fetch_max(sites_dirty, Ordering::SeqCst);
    }
}

struct CycleGuard<'a> {
    shared: &'a SharedSync,
    expected_generation: u64,
    expected_settings: &'a SyncSettings,
}

impl<'a> CycleGuard<'a> {
    fn is_generation_current(&self) -> bool {
        self.shared.generation() == self.expected_generation
    }

    fn is_current_with_engine(&self, engine: &SwitchEngine) -> bool {
        self.is_generation_current() && engine.sync_settings() == *self.expected_settings
    }

    fn is_current(&self, engine: &Arc<Mutex<SwitchEngine>>) -> bool {
        if !self.is_generation_current() {
            return false;
        }
        engine
            .lock()
            .map(|guard| guard.sync_settings() == *self.expected_settings)
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncOutcome {
    Completed { local_changed: bool, wrote: bool },
    Aborted,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn build_backend(
    settings: &SyncSettings,
    platform: &str,
    secrets: &dyn SecretStore,
) -> Result<Arc<dyn SyncBackend>, SyncError> {
    let kind = settings.active_backend.ok_or_else(|| {
        SyncError::InvalidConfig("No sync backend is enabled".to_owned())
    })?;
    let secret = secrets
        .get(backend_secret_key(kind))
        .map_err(SyncError::Network)?
        .unwrap_or_default();
    build_backend_with_secret(settings, platform, &secret)
}

fn build_backend_with_secret(
    settings: &SyncSettings,
    platform: &str,
    secret: &str,
) -> Result<Arc<dyn SyncBackend>, SyncError> {
    let kind = settings.active_backend.ok_or_else(|| {
        SyncError::InvalidConfig("No sync backend is enabled".to_owned())
    })?;
    let backend: Arc<dyn SyncBackend> = match kind {
        SyncBackendKind::Github => Arc::new(GitHubBackend::new(
            &settings.github,
            platform,
            secret,
        )?),
        SyncBackendKind::Webdav => Arc::new(WebDavBackend::new(
            &settings.webdav,
            platform,
            secret,
        )?),
        SyncBackendKind::S3 => {
            Arc::new(S3Backend::new(&settings.s3, platform, secret)?)
        }
        SyncBackendKind::Azure => Arc::new(AzureBlobBackend::new(
            &settings.azure,
            platform,
            secret,
        )?),
    };
    Ok(backend)
}

fn cycle_still_current(guard: Option<&CycleGuard<'_>>, engine: &Arc<Mutex<SwitchEngine>>) -> bool {
    guard.map(|guard| guard.is_current(engine)).unwrap_or(true)
}

fn cycle_still_current_locked(guard: Option<&CycleGuard<'_>>, engine: &SwitchEngine) -> bool {
    guard
        .map(|guard| guard.is_current_with_engine(engine))
        .unwrap_or(true)
}

fn build_backend_pair(
    settings: &SyncSettings,
    platform: &str,
    secrets: &dyn SecretStore,
) -> Result<BackendPair, SyncError> {
    let kind = settings.active_backend.ok_or_else(|| {
        SyncError::InvalidConfig("No sync backend is enabled".to_owned())
    })?;
    let secret = secrets
        .get(backend_secret_key(kind))
        .map_err(SyncError::Network)?
        .unwrap_or_default();
    let apps_file = format!("{platform}.json");
    let sites_file = backend::sites_remote_file_name(platform);
    let (apps, sites): (Arc<dyn SyncBackend>, Arc<dyn SyncBackend>) = match kind {
        SyncBackendKind::Github => (
            Arc::new(GitHubBackend::new_for_file(
                &settings.github,
                &apps_file,
                &secret,
            )?),
            Arc::new(GitHubBackend::new_for_file(
                &settings.github,
                &sites_file,
                &secret,
            )?),
        ),
        SyncBackendKind::Webdav => (
            Arc::new(WebDavBackend::new_for_file(
                &settings.webdav,
                &apps_file,
                &secret,
            )?),
            Arc::new(WebDavBackend::new_for_file(
                &settings.webdav,
                &sites_file,
                &secret,
            )?),
        ),
        SyncBackendKind::S3 => (
            Arc::new(S3Backend::new_for_file(&settings.s3, &apps_file, &secret)?),
            Arc::new(S3Backend::new_for_file(&settings.s3, &sites_file, &secret)?),
        ),
        SyncBackendKind::Azure => (
            Arc::new(AzureBlobBackend::new_for_file(
                &settings.azure,
                &apps_file,
                &secret,
            )?),
            Arc::new(AzureBlobBackend::new_for_file(
                &settings.azure,
                &sites_file,
                &secret,
            )?),
        ),
    };
    Ok(BackendPair { apps, sites })
}

fn sync_once_with_backend(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    platform: &str,
    backend: &Arc<dyn SyncBackend>,
    etag: &Mutex<Option<String>>,
    push_local: bool,
    guard: Option<&CycleGuard<'_>>,
) -> Result<SyncOutcome, SyncError> {
    sync_once_for_channel(
        engine,
        storage,
        &None,
        platform,
        SyncChannel::Apps,
        backend,
        etag,
        push_local,
        guard,
    )
}

fn export_channel_document(
    engine: &SwitchEngine,
    platform: &str,
    channel: SyncChannel,
) -> SyncDocument {
    match channel {
        SyncChannel::Apps => engine.export_sync_document(platform),
        SyncChannel::Sites => engine.export_sites_sync_document(platform),
    }
}

fn sync_once_for_channel(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    site_icons: &Option<Arc<SiteIconStore>>,
    platform: &str,
    channel: SyncChannel,
    backend: &Arc<dyn SyncBackend>,
    etag: &Mutex<Option<String>>,
    push_local: bool,
    guard: Option<&CycleGuard<'_>>,
) -> Result<SyncOutcome, SyncError> {
    let mut last_conflict: Option<String> = None;
    for _attempt in 0..MAX_SYNC_ATTEMPTS {
        if !cycle_still_current(guard, engine) {
            return Ok(SyncOutcome::Aborted);
        }
        let current_etag = etag
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        let fetched = match backend.fetch(current_etag.as_deref()) {
            Ok(result) => result,
            Err(SyncError::Conflict(message)) => {
                if !cycle_still_current(guard, engine) {
                    return Ok(SyncOutcome::Aborted);
                }
                if let Ok(mut guard) = etag.lock() {
                    *guard = None;
                }
                last_conflict = Some(message);
                continue;
            }
            Err(err) => return Err(err),
        };
        if !cycle_still_current(guard, engine) {
            return Ok(SyncOutcome::Aborted);
        }

        match fetched {
            RemoteFetch::NotModified => {
                if !push_local {
                    return Ok(SyncOutcome::Completed {
                        local_changed: false,
                        wrote: false,
                    });
                }
                let document = {
                    let locked = engine
                        .lock()
                        .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?;
                    if !cycle_still_current_locked(guard, &locked) {
                        return Ok(SyncOutcome::Aborted);
                    }
                    export_channel_document(&locked, platform, channel)
                };
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                if !cycle_still_current(guard, engine) {
                    return Ok(SyncOutcome::Aborted);
                }
                let condition = match current_etag.as_deref() {
                    Some(version) => PutCondition::IfVersion(version),
                    None => PutCondition::OverwriteExisting,
                };
                match backend.put(&bytes, condition) {
                    Ok(()) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        return Ok(SyncOutcome::Completed {
                            local_changed: false,
                            wrote: true,
                        });
                    }
                    Err(SyncError::Conflict(message)) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        last_conflict = Some(message);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            RemoteFetch::Found { body, version } => {
                let remote: SyncDocument = serde_json::from_slice(&body).map_err(|err| {
                    SyncError::Network(format!("Invalid remote sync document: {err}"))
                })?;
                let supported_version = channel.supported_schema_version();
                if remote.schema_version == 0 || remote.schema_version > supported_version {
                    return Err(SyncError::InvalidConfig(format!(
                        "Unsupported {} sync schema version {} (max supported: {}); please upgrade SwitchInput",
                        channel.label(),
                        remote.schema_version,
                        supported_version
                    )));
                }
                let mut merge_result: Option<
                    Result<Option<(bool, bool, Option<SyncDocument>)>, SyncError>,
                > = None;
                let mut run_merge = || -> Option<crate::model::PersistedConfig> {
                    let mut locked = match engine.lock() {
                        Ok(guard) => guard,
                        Err(_) => {
                            merge_result = Some(Err(SyncError::Network(
                                "Engine lock poisoned".to_owned(),
                            )));
                            return None;
                        }
                    };
                    if !cycle_still_current_locked(guard, &locked) {
                        merge_result = Some(Ok(None));
                        return None;
                    }
                    let merge_outcome = match channel {
                        SyncChannel::Apps => {
                            locked.merge_sync_document(&remote, platform, now_ms())
                        }
                        SyncChannel::Sites => {
                            locked.merge_sites_sync_document(&remote, platform, now_ms())
                        }
                    };
                    let (local_changed, remote_needs_push) = match merge_outcome
                        .map_err(SyncError::Network)
                    {
                        Ok(outcome) => outcome,
                        Err(err) => {
                            merge_result = Some(Err(err));
                            return None;
                        }
                    };
                    let document_to_push = remote_needs_push
                        .then(|| export_channel_document(&locked, platform, channel));
                    merge_result = Some(Ok(Some((
                        local_changed,
                        remote_needs_push,
                        document_to_push,
                    ))));
                    local_changed.then(|| locked.config().clone())
                };
                if let Some(storage) = storage {
                    storage.save_with(run_merge).map_err(SyncError::Network)?;
                } else {
                    let _ = run_merge();
                }
                let Some((local_changed, remote_needs_push, document_to_push)) =
                    merge_result.expect("merge closure should execute")?
                else {
                    return Ok(SyncOutcome::Aborted);
                };
                if local_changed
                    && let Some(site_icons) = site_icons
                {
                    site_icons.reconcile(engine, false);
                }
                if !remote_needs_push {
                    if !cycle_still_current(guard, engine) {
                        return Ok(SyncOutcome::Aborted);
                    }
                    if let Ok(mut etag_guard) = etag.lock() {
                        *etag_guard = version;
                    }
                    return Ok(SyncOutcome::Completed {
                        local_changed,
                        wrote: false,
                    });
                }
                let document = document_to_push.expect("document exported when remote needs push");
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                if !cycle_still_current(guard, engine) {
                    return Ok(SyncOutcome::Aborted);
                }
                let condition = match version.as_deref() {
                    Some(version) => PutCondition::IfVersion(version),
                    None => PutCondition::OverwriteExisting,
                };
                match backend.put(&bytes, condition) {
                    Ok(()) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        return Ok(SyncOutcome::Completed {
                            local_changed,
                            wrote: true,
                        });
                    }
                    Err(SyncError::Conflict(message)) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        last_conflict = Some(message);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            RemoteFetch::NotFound => {
                let document = {
                    let locked = engine
                        .lock()
                        .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?;
                    if !cycle_still_current_locked(guard, &locked) {
                        return Ok(SyncOutcome::Aborted);
                    }
                    export_channel_document(&locked, platform, channel)
                };
                if channel == SyncChannel::Sites && document.rules.is_empty() {
                    if !cycle_still_current(guard, engine) {
                        return Ok(SyncOutcome::Aborted);
                    }
                    if let Ok(mut etag_guard) = etag.lock() {
                        *etag_guard = None;
                    }
                    return Ok(SyncOutcome::Completed {
                        local_changed: false,
                        wrote: false,
                    });
                }
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                if !cycle_still_current(guard, engine) {
                    return Ok(SyncOutcome::Aborted);
                }
                match backend.put(&bytes, PutCondition::CreateOnly) {
                    Ok(()) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        return Ok(SyncOutcome::Completed {
                            local_changed: false,
                            wrote: true,
                        });
                    }
                    Err(SyncError::Conflict(message)) => {
                        if !cycle_still_current(guard, engine) {
                            return Ok(SyncOutcome::Aborted);
                        }
                        if let Ok(mut etag_guard) = etag.lock() {
                            *etag_guard = None;
                        }
                        last_conflict = Some(message);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Err(SyncError::Conflict(last_conflict.unwrap_or_else(|| {
        format!("Sync conflict persisted after {MAX_SYNC_ATTEMPTS} attempts")
    })))
}

fn active_backend_enabled(engine: &Arc<Mutex<SwitchEngine>>) -> bool {
    engine
        .lock()
        .map(|engine| engine.sync_settings().active_backend.is_some())
        .unwrap_or(false)
}

fn set_runtime_syncing(shared: &SharedSync, engine: &Arc<Mutex<SwitchEngine>>) {
    let mut changed = false;
    if let Ok(mut runtime) = shared.runtime.lock() {
        if runtime.state != SyncRuntimeState::Syncing || runtime.last_error.is_some() {
            runtime.state = SyncRuntimeState::Syncing;
            runtime.last_error = None;
            changed = true;
        }
    }
    if changed
        && let Ok(mut engine) = engine.lock()
    {
        engine.bump_revision();
    }
}

fn set_runtime_success(
    shared: &SharedSync,
    engine: &Arc<Mutex<SwitchEngine>>,
    touch_timestamp: bool,
) {
    let mut changed = false;
    if let Ok(mut runtime) = shared.runtime.lock() {
        let previous = (
            runtime.state,
            runtime.last_synced_ms,
            runtime.last_error.clone(),
        );
        runtime.state = SyncRuntimeState::Synced;
        runtime.last_error = None;
        if touch_timestamp || runtime.last_synced_ms.is_none() {
            runtime.last_synced_ms = Some(now_ms().max(1));
        }
        changed = previous
            != (
                runtime.state,
                runtime.last_synced_ms,
                runtime.last_error.clone(),
            );
    }
    if changed
        && let Ok(mut engine) = engine.lock()
    {
        engine.bump_revision();
    }
}

fn set_runtime_error(
    shared: &SharedSync,
    engine: &Arc<Mutex<SwitchEngine>>,
    message: &str,
) {
    let mut changed = false;
    if let Ok(mut runtime) = shared.runtime.lock() {
        if runtime.state != SyncRuntimeState::Error
            || runtime.last_error.as_deref() != Some(message)
        {
            runtime.state = SyncRuntimeState::Error;
            runtime.last_error = Some(message.to_owned());
            changed = true;
        }
    }
    if changed
        && let Ok(mut engine) = engine.lock()
    {
        engine.bump_revision();
    }
}

fn clear_runtime_idle(shared: &SharedSync, engine: &Arc<Mutex<SwitchEngine>>) {
    let mut changed = false;
    if let Ok(mut runtime) = shared.runtime.lock() {
        if runtime.state != SyncRuntimeState::Idle
            || runtime.last_synced_ms.is_some()
            || runtime.last_error.is_some()
        {
            runtime.state = SyncRuntimeState::Idle;
            runtime.last_synced_ms = None;
            runtime.last_error = None;
            changed = true;
        }
    }
    if changed
        && let Ok(mut engine) = engine.lock()
    {
        engine.bump_revision();
    }
}

fn run_live_cycle(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    site_icons: &Option<Arc<SiteIconStore>>,
    secrets: &Arc<dyn SecretStore>,
    platform: &str,
    shared: &SharedSync,
    backend_cache: &mut Option<(SyncSettings, BackendPair)>,
    push_local: bool,
    silent: bool,
) {
    let cycle_generation = shared.generation();
    let settings = engine
        .lock()
        .map(|engine| engine.sync_settings())
        .unwrap_or_default();
    if settings.active_backend.is_none() {
        if !silent && shared.generation() == cycle_generation {
            clear_runtime_idle(shared, engine);
        }
        return;
    }
    let guard = CycleGuard {
        shared,
        expected_generation: cycle_generation,
        expected_settings: &settings,
    };
    if push_local {
        shared.ensure_dirty_for_push_channel(SyncChannel::Apps);
        shared.ensure_dirty_for_push_channel(SyncChannel::Sites);
    }
    let apps_dirty_seq = shared.apps_dirty_seq.load(Ordering::SeqCst);
    let sites_dirty_seq = shared.sites_dirty_seq.load(Ordering::SeqCst);
    let apps_push_local = push_local || shared.has_pending_push_for(SyncChannel::Apps);
    let sites_push_local = push_local || shared.has_pending_push_for(SyncChannel::Sites);

    let (apps_backend, sites_backend) = match backend_cache {
        Some((cached_settings, pair)) if cached_settings == &settings => {
            (Arc::clone(&pair.apps), Arc::clone(&pair.sites))
        }
        _ => match build_backend_pair(&settings, platform, secrets.as_ref()) {
            Ok(pair) => {
                let apps = Arc::clone(&pair.apps);
                let sites = Arc::clone(&pair.sites);
                *backend_cache = Some((settings.clone(), pair));
                (apps, sites)
            }
            Err(err) => {
                *backend_cache = None;
                if guard.is_current(engine) {
                    set_runtime_error(shared, engine, err.message());
                }
                return;
            }
        },
    };
    if !silent && guard.is_current(engine) {
        set_runtime_syncing(shared, engine);
    }
    let mut any_completed = false;
    let mut any_changed_or_wrote = false;
    let mut errors: Vec<String> = Vec::new();

    for (channel, backend, dirty_seq, effective_push) in [
        (
            SyncChannel::Apps,
            &apps_backend,
            apps_dirty_seq,
            apps_push_local,
        ),
        (
            SyncChannel::Sites,
            &sites_backend,
            sites_dirty_seq,
            sites_push_local,
        ),
    ] {
        let result = sync_once_for_channel(
            engine,
            storage,
            site_icons,
            platform,
            channel,
            backend,
            shared.channel_etag(channel),
            effective_push,
            Some(&guard),
        );
        if !guard.is_current(engine) {
            return;
        }
        match result {
            Ok(SyncOutcome::Aborted) => return,
            Ok(SyncOutcome::Completed {
                local_changed,
                wrote,
            }) => {
                shared.mark_synced_through_for(channel, dirty_seq);
                any_completed = true;
                any_changed_or_wrote |= local_changed || wrote;
            }
            Err(err) => errors.push(err.message().to_owned()),
        }
    }
    if !guard.is_current(engine) {
        return;
    }
    if !errors.is_empty() {
        set_runtime_error(shared, engine, &errors.join("; "));
    } else if any_completed {
        set_runtime_success(shared, engine, any_changed_or_wrote);
    }
}

fn worker_loop(
    rx: mpsc::Receiver<SyncCommand>,
    engine: Arc<Mutex<SwitchEngine>>,
    storage: Option<ConfigStorage>,
    site_icons: Option<Arc<SiteIconStore>>,
    secrets: Arc<dyn SecretStore>,
    platform: String,
    shared: Arc<SharedSync>,
) {
    let mut push_deadline: Option<Instant> = None;
    let mut poll_deadline = Instant::now() + SILENT_PULL_INTERVAL;
    let mut backend_cache: Option<(SyncSettings, BackendPair)> = None;

    loop {
        let now = Instant::now();
        let next_deadline = match push_deadline {
            Some(push) if push < poll_deadline => push,
            _ => poll_deadline,
        };
        let timeout = next_deadline.saturating_duration_since(now);
        match rx.recv_timeout(timeout) {
            Ok(SyncCommand::Stop) => break,
            Ok(SyncCommand::PullNow) => {
                if active_backend_enabled(&engine) {
                    run_live_cycle(
                        &engine,
                        &storage,
                        &site_icons,
                        &secrets,
                        &platform,
                        &shared,
                        &mut backend_cache,
                        false,
                        true,
                    );
                }
            }
            Ok(SyncCommand::SchedulePush) => {
                push_deadline = Some(Instant::now() + PUSH_DEBOUNCE);
            }
            Ok(SyncCommand::Reconfigure) => {
                push_deadline = None;
                backend_cache = None;
                shared.clear_etags();
                if active_backend_enabled(&engine) {
                    run_live_cycle(
                        &engine,
                        &storage,
                        &site_icons,
                        &secrets,
                        &platform,
                        &shared,
                        &mut backend_cache,
                        false,
                        false,
                    );
                } else {
                    clear_runtime_idle(&shared, &engine);
                }
                poll_deadline = Instant::now() + SILENT_PULL_INTERVAL;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        if let Some(deadline) = push_deadline
            && now >= deadline
        {
            push_deadline = None;
            if active_backend_enabled(&engine) && shared.has_pending_push() {
                run_live_cycle(
                    &engine,
                    &storage,
                    &site_icons,
                    &secrets,
                    &platform,
                    &shared,
                    &mut backend_cache,
                    true,
                    false,
                );
            }
        }
        if now >= poll_deadline {
            poll_deadline = now + SILENT_PULL_INTERVAL;
            if active_backend_enabled(&engine) {
                run_live_cycle(
                    &engine,
                    &storage,
                    &site_icons,
                    &secrets,
                    &platform,
                    &shared,
                    &mut backend_cache,
                    false,
                    true,
                );
            }
        }
    }
}

pub struct SyncCoordinator {
    engine: Arc<Mutex<SwitchEngine>>,
    storage: Option<ConfigStorage>,
    site_icons: Option<Arc<SiteIconStore>>,
    secrets: Arc<dyn SecretStore>,
    platform: String,
    demo: bool,
    shared: Arc<SharedSync>,
    tx: Mutex<Option<Sender<SyncCommand>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl SyncCoordinator {
    pub fn new(
        engine: Arc<Mutex<SwitchEngine>>,
        storage: Option<ConfigStorage>,
        site_icons: Option<Arc<SiteIconStore>>,
        platform: String,
        secrets: Arc<dyn SecretStore>,
        demo: bool,
    ) -> Self {
        let secrets_present = secrets.presence();
        Self {
            engine,
            storage,
            site_icons,
            secrets,
            platform,
            demo,
            shared: Arc::new(SharedSync::new(secrets_present)),
            tx: Mutex::new(None),
            handle: Mutex::new(None),
        }
    }

    pub fn start(&self) {
        if self.demo {
            if self.settings().active_backend.is_some() {
                self.simulate_reconfigure();
            }
            return;
        }
        self.reconfigure();
    }

    pub fn stop(&self) {
        if self.demo {
            return;
        }
        self.shared.advance_generation();
        let sender = self.tx.lock().ok().and_then(|mut guard| guard.take());
        if let Some(sender) = sender {
            let _ = sender.send(SyncCommand::Stop);
        }
        let handle = self.handle.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    fn ensure_worker(&self) {
        if self.demo {
            return;
        }
        if self
            .tx
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(true)
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let engine = Arc::clone(&self.engine);
        let storage = self.storage.clone();
        let site_icons = self.site_icons.clone();
        let secrets = Arc::clone(&self.secrets);
        let platform = self.platform.clone();
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("switchinput-sync".to_owned())
            .spawn(move || worker_loop(rx, engine, storage, site_icons, secrets, platform, shared));
        let Ok(handle) = spawned else {
            return;
        };
        if let Ok(mut guard) = self.tx.lock() {
            *guard = Some(tx);
        }
        if let Ok(mut guard) = self.handle.lock() {
            *guard = Some(handle);
        }
    }

    fn send(&self, command: SyncCommand) {
        self.ensure_worker();
        if let Ok(guard) = self.tx.lock()
            && let Some(sender) = guard.as_ref()
        {
            let _ = sender.send(command);
        }
    }

    fn settings(&self) -> SyncSettings {
        self.engine
            .lock()
            .map(|engine| engine.sync_settings())
            .unwrap_or_default()
    }

    fn simulate_reconfigure(&self) {
        let settings = self.settings();
        let validation = if settings.active_backend.is_some() {
            self.validate_settings(&settings)
        } else {
            Ok(())
        };
        let mut changed = false;
        if let Ok(mut runtime) = self.shared.runtime.lock() {
            let previous = (
                runtime.state,
                runtime.last_synced_ms,
                runtime.last_error.clone(),
            );
            if settings.active_backend.is_none() {
                runtime.state = SyncRuntimeState::Idle;
                runtime.last_synced_ms = None;
                runtime.last_error = None;
            } else {
                match validation {
                    Ok(()) => {
                        runtime.state = SyncRuntimeState::Synced;
                        runtime.last_synced_ms = Some(now_ms().max(1));
                        runtime.last_error = None;
                    }
                    Err(message) => {
                        runtime.state = SyncRuntimeState::Error;
                        runtime.last_error = Some(message);
                    }
                }
            }
            changed = previous
                != (
                    runtime.state,
                    runtime.last_synced_ms,
                    runtime.last_error.clone(),
                );
        }
        self.shared.clear_etags();
        if changed
            && let Ok(mut engine) = self.engine.lock()
        {
            engine.bump_revision();
        }
    }

    fn simulate_push(&self) {
        let settings = self.settings();
        if settings.active_backend.is_none() {
            return;
        }
        let validation = self.validate_settings(&settings);
        let mut changed = false;
        if let Ok(mut runtime) = self.shared.runtime.lock() {
            let previous = (
                runtime.state,
                runtime.last_synced_ms,
                runtime.last_error.clone(),
            );
            match validation {
                Ok(()) => {
                    runtime.state = SyncRuntimeState::Synced;
                    runtime.last_synced_ms = Some(now_ms().max(1));
                    runtime.last_error = None;
                }
                Err(message) => {
                    runtime.state = SyncRuntimeState::Error;
                    runtime.last_error = Some(message);
                }
            }
            changed = previous
                != (
                    runtime.state,
                    runtime.last_synced_ms,
                    runtime.last_error.clone(),
                );
        }
        if changed
            && let Ok(mut engine) = self.engine.lock()
        {
            engine.bump_revision();
        }
    }

    pub fn pull_now(&self) {
        if self.demo {
            return;
        }
        if self.settings().active_backend.is_some() {
            self.send(SyncCommand::PullNow);
        }
    }

    pub fn schedule_push(&self) {
        if self.demo {
            self.simulate_push();
            return;
        }
        if self.settings().active_backend.is_some() {
            self.shared.mark_local_dirty();
            self.send(SyncCommand::SchedulePush);
        }
    }

    pub fn invalidate_inflight(&self) {
        self.shared.advance_generation();
    }

    pub fn reconfigure(&self) {
        if self.demo {
            self.simulate_reconfigure();
            return;
        }
        self.shared.advance_generation();
        if self.settings().active_backend.is_none() {
            clear_runtime_idle(&self.shared, &self.engine);
            self.send(SyncCommand::Reconfigure);
            return;
        }
        set_runtime_syncing(&self.shared, &self.engine);
        self.send(SyncCommand::Reconfigure);
    }

    pub fn disable(&self) {
        self.shared.advance_generation();
        self.shared.clear_pending_push();
        clear_runtime_idle(&self.shared, &self.engine);
        if !self.demo {
            self.send(SyncCommand::Reconfigure);
        }
    }

    pub fn validate_settings(&self, settings: &SyncSettings) -> Result<(), String> {
        build_backend(settings, &self.platform, self.secrets.as_ref())
            .map(|_| ())
            .map_err(|err| err.message().to_owned())
    }

    pub fn validate_settings_with_secret(
        &self,
        settings: &SyncSettings,
        secret_override: Option<&str>,
    ) -> Result<(), String> {
        let kind = settings
            .active_backend
            .ok_or_else(|| "No sync backend is enabled".to_owned())?;
        let secret = match secret_override {
            Some(value) => value.to_owned(),
            None => self
                .secrets
                .get(backend_secret_key(kind))?
                .unwrap_or_default(),
        };
        build_backend_with_secret(settings, &self.platform, &secret)
            .map(|_| ())
            .map_err(|err| err.message().to_owned())
    }

    pub fn refresh_secrets_presence(&self) {
        let presence = self.secrets.presence();
        if let Ok(mut runtime) = self.shared.runtime.lock() {
            runtime.secrets_present = presence;
        }
    }

    pub fn set_secret(&self, backend: SyncBackendKind, secret: &str) -> Result<(), String> {
        self.secrets
            .set(backend_secret_key(backend), secret)
            .map_err(|err| format!("Failed to save sync secret: {err}"))?;
        self.refresh_secrets_presence();
        Ok(())
    }

    pub fn runtime_status(
        &self,
    ) -> (SyncRuntimeState, Option<u64>, Option<String>, SyncSecretsPresence) {
        self.shared
            .runtime
            .lock()
            .map(|runtime| {
                (
                    runtime.state,
                    runtime.last_synced_ms,
                    runtime.last_error.clone(),
                    runtime.secrets_present,
                )
            })
            .unwrap_or((
                SyncRuntimeState::Idle,
                None,
                None,
                SyncSecretsPresence::default(),
            ))
    }
}

impl Drop for SyncCoordinator {
    fn drop(&mut self) {
        if self.demo {
            return;
        }
        self.shared.advance_generation();
        if let Ok(mut guard) = self.tx.lock()
            && let Some(sender) = guard.take()
        {
            let _ = sender.send(SyncCommand::Stop);
        }
        if let Ok(mut guard) = self.handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::model::{PersistedConfig, RuleRevision};

    struct MockBackend {
        fetches: Mutex<VecDeque<Result<RemoteFetch, SyncError>>>,
        puts: Mutex<VecDeque<Result<(), SyncError>>>,
        fetched_versions: Mutex<Vec<Option<String>>>,
        put_conditions: Mutex<Vec<String>>,
    }

    impl SyncBackend for MockBackend {
        fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
            self.fetched_versions
                .lock()
                .unwrap()
                .push(if_none_match.map(str::to_owned));
            self.fetches
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(RemoteFetch::NotFound))
        }

        fn put(&self, _body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError> {
            let label = match condition {
                PutCondition::CreateOnly => "create".to_owned(),
                PutCondition::IfVersion(version) => format!("if:{version}"),
                PutCondition::OverwriteExisting => "overwrite".to_owned(),
            };
            self.put_conditions
                .lock()
                .unwrap()
                .push(label);
            self.puts
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(()))
        }
    }

    fn temp_config_path(suffix: &str) -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = now_ms();
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("switchinput-sync-{suffix}-{unique}-{seq}.json"))
    }

    #[test]
    fn conflict_clears_etag_refetches_merges_and_retries_put() {
        let mut config = PersistedConfig::default();
        config.device_id = "mac-test".into();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, None)));
        engine
            .lock()
            .unwrap()
            .set_rule("app.local", Some("ime.local".into()));
        let path = temp_config_path("conflict");
        let storage = ConfigStorage::new(path.clone());

        let remote = SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([(
                "app.remote".into(),
                RuleRevision {
                    input_id: Some("ime.remote".into()),
                    app_name: "Remote App".into(),
                    updated_at_ms: u64::MAX - 10,
                    updated_by: "win-remote".into(),
                },
            )]),
        };
        let remote_bytes = serde_json::to_vec(&remote).unwrap();
        let mock = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([
                Ok(RemoteFetch::Found {
                    body: remote_bytes.clone(),
                    version: Some("v1".into()),
                }),
                Ok(RemoteFetch::Found {
                    body: remote_bytes,
                    version: Some("v2".into()),
                }),
            ])),
            puts: Mutex::new(VecDeque::from([
                Err(SyncError::Conflict("precondition failed".into())),
                Ok(()),
            ])),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn SyncBackend> = mock.clone();
        let etag = Mutex::new(Some("stale-etag".to_owned()));
        let outcome = sync_once_with_backend(
            &engine,
            &Some(storage.clone()),
            "macos",
            &backend,
            &etag,
            false,
            None,
        )
        .expect("conflict should retry successfully");
        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: false,
                wrote: true,
            }
        );

        let fetched = mock.fetched_versions.lock().unwrap().clone();
        assert_eq!(fetched, vec![Some("stale-etag".into()), None]);
        let puts = mock.put_conditions.lock().unwrap().clone();
        assert_eq!(puts, vec!["if:v1".to_owned(), "if:v2".to_owned()]);
        let snapshot = engine.lock().unwrap().config().clone();
        assert_eq!(snapshot.rules["app.remote"], "ime.remote");
        assert_eq!(snapshot.rules["app.local"], "ime.local");
        let (persisted, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(persisted.rules["app.remote"], "ime.remote");
        assert_eq!(persisted.rules["app.local"], "ime.local");
        assert_eq!(*etag.lock().unwrap(), None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn conflict_stops_after_three_attempts() {
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let mock = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([
                Ok(RemoteFetch::NotFound),
                Ok(RemoteFetch::NotFound),
                Ok(RemoteFetch::NotFound),
            ])),
            puts: Mutex::new(VecDeque::from([
                Err(SyncError::Conflict("one".into())),
                Err(SyncError::Conflict("two".into())),
                Err(SyncError::Conflict("three".into())),
            ])),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn SyncBackend> = mock.clone();
        let etag = Mutex::new(None);
        let result = sync_once_with_backend(
            &engine,
            &None,
            "macos",
            &backend,
            &etag,
            false,
            None,
        );
        assert!(matches!(result, Err(SyncError::Conflict(_))));
        assert_eq!(mock.fetched_versions.lock().unwrap().len(), 3);
        assert_eq!(mock.put_conditions.lock().unwrap().len(), 3);
    }

    #[test]
    fn not_modified_silent_pull_does_not_write_disk_or_bump_revision() {
        let mut config = PersistedConfig::default();
        config.device_id = "mac-silent".into();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, None)));
        let revision_before = engine.lock().unwrap().revision();
        let path = temp_config_path("not-modified");
        let storage = ConfigStorage::new(path.clone());
        let mock = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::NotModified)])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn SyncBackend> = mock.clone();
        let etag = Mutex::new(Some("etag-stable".to_owned()));

        let outcome = sync_once_with_backend(
            &engine,
            &Some(storage),
            "macos",
            &backend,
            &etag,
            false,
            None,
        )
        .expect("not modified pull");

        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: false,
                wrote: false,
            }
        );
        assert!(!path.exists());
        assert_eq!(engine.lock().unwrap().revision(), revision_before);
        assert_eq!(*etag.lock().unwrap(), Some("etag-stable".to_owned()));
        assert_eq!(
            mock.fetched_versions.lock().unwrap().clone(),
            vec![Some("etag-stable".into())]
        );
        assert!(mock.put_conditions.lock().unwrap().is_empty());
    }

    #[test]
    fn found_without_etag_puts_without_if_none_match_star() {
        use crate::model::WebDavConfig;
        use crate::sync::backend::test_support::TestHttpServer;

        let remote_doc = SyncDocument {
            schema_version: 1,
            platform: "macos".to_owned(),
            rules: BTreeMap::new(),
        };
        let remote_body = serde_json::to_vec(&remote_doc).unwrap();
        let server = TestHttpServer::start(3, move |request, _index| match request.method.as_str() {
            "GET" => (200, vec![], remote_body.clone()),
            "MKCOL" => (405, vec![], vec![]),
            "PUT" => {
                if request.header("if-none-match") == Some("*") {
                    (412, vec![], b"file already exists".to_vec())
                } else {
                    (204, vec![], vec![])
                }
            }
            _ => (500, vec![], vec![]),
        });
        let config = WebDavConfig {
            url: server.base_url(),
            username: "alice".to_owned(),
            folder: String::new(),
        };
        let backend: Arc<dyn SyncBackend> =
            Arc::new(WebDavBackend::new(&config, "macos", "secret").unwrap());
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.test.self".to_owned()),
        )));
        engine
            .lock()
            .unwrap()
            .set_rule("app.local", Some("input.us".to_owned()));
        let etag = Mutex::new(None);

        let outcome = sync_once_with_backend(&engine, &None, "macos", &backend, &etag, true, None)
            .expect("PUT without ETag should overwrite existing file instead of sending If-None-Match: *");
        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: false,
                wrote: true,
            }
        );
        let puts: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|req| req.method == "PUT")
            .collect();
        assert_eq!(puts.len(), 1);
        assert_eq!(puts[0].header("if-none-match"), None);
        assert_eq!(puts[0].header("if-match"), None);
    }

    #[test]
    fn failed_push_retries_on_subsequent_silent_pull_instead_of_marking_synced() {
        use std::sync::atomic::AtomicUsize;
        use crate::model::WebDavConfig;
        use crate::sync::backend::test_support::TestHttpServer;

        let remote_doc = SyncDocument {
            schema_version: 1,
            platform: "macos".to_owned(),
            rules: BTreeMap::new(),
        };
        let remote_body = serde_json::to_vec(&remote_doc).unwrap();
        let put_successes = Arc::new(AtomicUsize::new(0));
        let put_successes_srv = Arc::clone(&put_successes);
        let apps_step = Arc::new(AtomicUsize::new(0));
        let apps_step_srv = Arc::clone(&apps_step);
        let server = TestHttpServer::start(10, move |request, _index| {
            if request.target.ends_with(".sites.json") {
                return (404, vec![], vec![]);
            }
            let step = apps_step_srv.fetch_add(1, Ordering::SeqCst);
            match step {
                0 => (
                    200,
                    vec![("ETag".into(), "\"etag-1\"".into())],
                    remote_body.clone(),
                ),
                1 => (304, vec![], vec![]),
                2 => (405, vec![], vec![]),
                3 => (500, vec![], b"transient outage".to_vec()),
                4 => (304, vec![], vec![]),
                5 => (405, vec![], vec![]),
                _ => {
                    assert_eq!(request.method, "PUT");
                    put_successes_srv.fetch_add(1, Ordering::SeqCst);
                    (204, vec![], vec![])
                }
            }
        });

        let mut cfg = PersistedConfig::default();
        cfg.sync.active_backend = Some(SyncBackendKind::Webdav);
        cfg.sync.webdav = WebDavConfig {
            url: server.base_url(),
            username: "alice".to_owned(),
            folder: String::new(),
        };
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            cfg,
            Some("com.test.self".to_owned()),
        )));
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        secrets
            .set(backend_secret_key(SyncBackendKind::Webdav), "secret")
            .unwrap();
        let shared = SharedSync::new(SyncSecretsPresence::default());
        let mut backend_cache = None;

        run_live_cycle(
            &engine,
            &None,
            &None,
            &secrets,
            "macos",
            &shared,
            &mut backend_cache,
            false,
            true,
        );
        assert_eq!(
            shared.apps_etag.lock().unwrap().as_deref(),
            Some("\"etag-1\"")
        );

        engine
            .lock()
            .unwrap()
            .set_rule("app.new", Some("input.us".to_owned()));
        run_live_cycle(
            &engine,
            &None,
            &None,
            &secrets,
            "macos",
            &shared,
            &mut backend_cache,
            true,
            false,
        );
        assert_eq!(shared.runtime.lock().unwrap().state, SyncRuntimeState::Error);
        assert!(shared.has_pending_push());

        run_live_cycle(
            &engine,
            &None,
            &None,
            &secrets,
            "macos",
            &shared,
            &mut backend_cache,
            false,
            true,
        );
        assert_eq!(put_successes.load(Ordering::SeqCst), 1);
        assert!(!shared.has_pending_push());
        assert_eq!(
            shared.runtime.lock().unwrap().state,
            SyncRuntimeState::Synced
        );
    }

    struct BarrierBackend {
        entered_fetch: Arc<std::sync::Barrier>,
        release_fetch: Arc<std::sync::Barrier>,
        fetch_result: RemoteFetch,
        put_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl SyncBackend for BarrierBackend {
        fn fetch(&self, _if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
            self.entered_fetch.wait();
            self.release_fetch.wait();
            Ok(self.fetch_result.clone())
        }

        fn put(&self, _body: &[u8], _condition: PutCondition<'_>) -> Result<(), SyncError> {
            self.put_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn inflight_cycle_aborts_cleanly_on_disable_and_backend_switch() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        let remote_a_doc = SyncDocument {
            schema_version: 1,
            platform: "macos".to_owned(),
            rules: BTreeMap::from([(
                "app.remote_a".to_owned(),
                RuleRevision {
                    input_id: Some("input.abc".to_owned()),
                    app_name: "Remote A".to_owned(),
                    updated_at_ms: 9_999_999_999_999,
                    updated_by: "other-mac".to_owned(),
                },
            )]),
        };
        let remote_a_bytes = serde_json::to_vec(&remote_a_doc).unwrap();
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());

        let path = temp_config_path("c6-disable");
        let _ = std::fs::remove_file(&path);
        let storage = Some(ConfigStorage::new(path.clone()));
        let mut cfg_a = PersistedConfig::default();
        cfg_a.sync.active_backend = Some(SyncBackendKind::Webdav);
        cfg_a.sync.webdav.url = "https://backend-a.example/dav".to_owned();
        let settings_a = cfg_a.sync.clone();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            cfg_a,
            Some("com.test.self".to_owned()),
        )));
        engine
            .lock()
            .unwrap()
            .set_rule("app.local", Some("input.us".to_owned()));
        let shared = Arc::new(SharedSync::new(SyncSecretsPresence::default()));
        let entered_a = Arc::new(Barrier::new(2));
        let release_a = Arc::new(Barrier::new(2));
        let put_calls_a = Arc::new(AtomicUsize::new(0));
        let mock_a: Arc<dyn SyncBackend> = Arc::new(BarrierBackend {
            entered_fetch: Arc::clone(&entered_a),
            release_fetch: Arc::clone(&release_a),
            fetch_result: RemoteFetch::Found {
                body: remote_a_bytes.clone(),
                version: Some("\"etag-a\"".to_owned()),
            },
            put_calls: Arc::clone(&put_calls_a),
        });
        let sites_noop_a: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::new()),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });

        let engine_t = Arc::clone(&engine);
        let storage_t = storage.clone();
        let secrets_t = Arc::clone(&secrets);
        let shared_t = Arc::clone(&shared);
        let worker_a = thread::spawn(move || {
            let mut cache = Some((
                settings_a,
                BackendPair {
                    apps: mock_a,
                    sites: sites_noop_a,
                },
            ));
            run_live_cycle(
                &engine_t,
                &storage_t,
                &None,
                &secrets_t,
                "macos",
                &shared_t,
                &mut cache,
                false,
                false,
            );
        });
        entered_a.wait();
        {
            let mut eng = engine.lock().unwrap();
            let mut disabled = eng.sync_settings();
            disabled.active_backend = None;
            eng.update_sync_settings(disabled);
            shared.advance_generation();
        }
        clear_runtime_idle(&shared, &engine);
        release_a.wait();
        worker_a.join().unwrap();

        assert_eq!(engine.lock().unwrap().config().rules.get("app.remote_a"), None);
        assert!(!std::fs::read_to_string(&path).unwrap_or_default().contains("app.remote_a"));
        assert_eq!(put_calls_a.load(Ordering::SeqCst), 0);
        assert_eq!(shared.runtime.lock().unwrap().state, SyncRuntimeState::Idle);
        let _ = std::fs::remove_file(&path);

        let mut cfg_b = PersistedConfig::default();
        cfg_b.sync.active_backend = Some(SyncBackendKind::Webdav);
        cfg_b.sync.webdav.url = "https://backend-a.example/dav".to_owned();
        let settings_a2 = cfg_b.sync.clone();
        let engine_b = Arc::new(Mutex::new(SwitchEngine::new(
            cfg_b,
            Some("com.test.self".to_owned()),
        )));
        let shared_b = Arc::new(SharedSync::new(SyncSecretsPresence::default()));
        let entered_b = Arc::new(Barrier::new(2));
        let release_b = Arc::new(Barrier::new(2));
        let put_calls_b = Arc::new(AtomicUsize::new(0));
        let mock_a2: Arc<dyn SyncBackend> = Arc::new(BarrierBackend {
            entered_fetch: Arc::clone(&entered_b),
            release_fetch: Arc::clone(&release_b),
            fetch_result: RemoteFetch::Found {
                body: remote_a_bytes,
                version: Some("\"etag-from-A\"".to_owned()),
            },
            put_calls: Arc::clone(&put_calls_b),
        });
        let sites_noop_b: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::new()),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });

        let engine_bt = Arc::clone(&engine_b);
        let secrets_bt = Arc::clone(&secrets);
        let shared_bt = Arc::clone(&shared_b);
        let worker_b = thread::spawn(move || {
            let mut cache = Some((
                settings_a2,
                BackendPair {
                    apps: mock_a2,
                    sites: sites_noop_b,
                },
            ));
            run_live_cycle(
                &engine_bt,
                &None,
                &None,
                &secrets_bt,
                "macos",
                &shared_bt,
                &mut cache,
                false,
                false,
            );
        });
        entered_b.wait();
        {
            let mut eng = engine_b.lock().unwrap();
            let mut switched = eng.sync_settings();
            switched.active_backend = Some(SyncBackendKind::Github);
            switched.github.repo = "octo/backend-b".to_owned();
            eng.update_sync_settings(switched);
            shared_b.advance_generation();
        }
        set_runtime_syncing(&shared_b, &engine_b);
        release_b.wait();
        worker_b.join().unwrap();

        assert_eq!(
            engine_b.lock().unwrap().config().rules.get("app.remote_a"),
            None
        );
        assert_eq!(*shared_b.apps_etag.lock().unwrap(), None);
        assert_eq!(*shared_b.sites_etag.lock().unwrap(), None);
        assert_eq!(
            shared_b.runtime.lock().unwrap().state,
            SyncRuntimeState::Syncing
        );
    }

    #[test]
    fn sites_channel_skips_empty_push_and_isolates_etags_and_schema_errors() {
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let apps_etag = Mutex::new(Some("\"apps-v1\"".to_owned()));
        let sites_etag = Mutex::new(Some("\"sites-v1\"".to_owned()));

        let empty_sites_backend = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::NotFound)])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let empty_sites_dyn: Arc<dyn SyncBackend> = empty_sites_backend.clone();
        let outcome = sync_once_for_channel(
            &engine,
            &None,
            &None,
            "macos",
            SyncChannel::Sites,
            &empty_sites_dyn,
            &sites_etag,
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: false,
                wrote: false,
            }
        );
        assert!(empty_sites_backend.put_conditions.lock().unwrap().is_empty());
        assert_eq!(*sites_etag.lock().unwrap(), None);
        assert_eq!(apps_etag.lock().unwrap().as_deref(), Some("\"apps-v1\""));

        let future_sites = serde_json::to_vec(&SyncDocument {
            schema_version: 2,
            platform: "macos".into(),
            rules: BTreeMap::new(),
        })
        .unwrap();
        let future_backend = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::Found {
                body: future_sites,
                version: Some("\"sites-v2\"".into()),
            })])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let future_dyn: Arc<dyn SyncBackend> = future_backend.clone();
        let err = sync_once_for_channel(
            &engine,
            &None,
            &None,
            "macos",
            SyncChannel::Sites,
            &future_dyn,
            &sites_etag,
            true,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, SyncError::InvalidConfig(_)));
        assert!(future_backend.put_conditions.lock().unwrap().is_empty());
        assert_eq!(apps_etag.lock().unwrap().as_deref(), Some("\"apps-v1\""));

        engine
            .lock()
            .unwrap()
            .set_rule("site:feishu.cn", Some("ime.zh".into()));
        let create_sites = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::NotFound)])),
            puts: Mutex::new(VecDeque::from([Ok(())])),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let create_dyn: Arc<dyn SyncBackend> = create_sites.clone();
        let wrote = sync_once_for_channel(
            &engine,
            &None,
            &None,
            "macos",
            SyncChannel::Sites,
            &create_dyn,
            &sites_etag,
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            wrote,
            SyncOutcome::Completed {
                local_changed: false,
                wrote: true,
            }
        );
        assert_eq!(
            create_sites.put_conditions.lock().unwrap().clone(),
            vec!["create".to_owned()]
        );
    }

    #[test]
    fn all_backends_build_sites_file_paths() {
        use crate::model::{AzureBlobConfig, GitHubConfig, S3Config, WebDavConfig};

        let webdav = WebDavBackend::new_for_file(
            &WebDavConfig {
                url: "https://dav.example.com/root".into(),
                username: "u".into(),
                folder: "team".into(),
            },
            "macos.sites.json",
            "secret",
        )
        .unwrap();
        assert!(webdav.file_url().ends_with("/team/switchinput/macos.sites.json"));

        let s3 = S3Backend::new_for_file(
            &S3Config {
                bucket: "bucket".into(),
                region: "us-east-1".into(),
                endpoint: "https://s3.example.com".into(),
                access_key_id: "ak".into(),
                folder: "team".into(),
            },
            "macos.sites.json",
            "sk",
        )
        .unwrap();
        assert!(s3.object_url().ends_with("/bucket/team/switchinput/macos.sites.json"));

        let github = GitHubBackend::new_for_file(
            &GitHubConfig {
                repo: "octo/repo".into(),
                branch: "main".into(),
                folder: "team".into(),
            },
            "macos.sites.json",
            "tok",
        )
        .unwrap();
        assert!(github
            .contents_url("main")
            .contains("/contents/team/switchinput/macos.sites.json?ref=main"));

        let azure = AzureBlobBackend::new_for_file(
            &AzureBlobConfig {
                container_url: "https://acct.blob.core.windows.net/c".into(),
                folder: "team".into(),
            },
            "macos.sites.json",
            "sv=1",
        )
        .unwrap();
        assert!(azure
            .file_url()
            .contains("/c/team/switchinput/macos.sites.json?sv=1"));
    }

    #[test]
    fn run_live_cycle_isolates_apps_and_sites_etags_and_cursors() {
        let mut config = PersistedConfig::default();
        config.sync.active_backend = Some(SyncBackendKind::Webdav);
        config.sync.webdav.url = "https://dav.example.com".into();
        let settings = config.sync.clone();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, None)));
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
        let shared = Arc::new(SharedSync::new(SyncSecretsPresence::default()));
        *shared.sites_etag.lock().unwrap() = Some("\"sites-prev\"".into());

        let apps_remote = serde_json::to_vec(&SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([(
                "com.microsoft.VSCode".into(),
                RuleRevision {
                    input_id: Some("com.apple.keylayout.ABC".into()),
                    app_name: "VS Code".into(),
                    updated_at_ms: 100,
                    updated_by: "other".into(),
                },
            )]),
        })
        .unwrap();
        let sites_future = serde_json::to_vec(&SyncDocument {
            schema_version: 2,
            platform: "macos".into(),
            rules: BTreeMap::new(),
        })
        .unwrap();

        let apps_backend: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::Found {
                body: apps_remote,
                version: Some("\"apps-v2\"".into()),
            })])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let sites_backend: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::Found {
                body: sites_future,
                version: Some("\"sites-v2\"".into()),
            })])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let mut cache = Some((
            settings,
            BackendPair {
                apps: apps_backend,
                sites: sites_backend,
            },
        ));

        run_live_cycle(&engine, &None, &None, &secrets, "macos", &shared, &mut cache, true, false);

        assert_eq!(
            engine.lock().unwrap().config().rules.get("com.microsoft.VSCode").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            shared.apps_etag.lock().unwrap().as_deref(),
            Some("\"apps-v2\"")
        );
        assert!(!shared.has_pending_push_for(SyncChannel::Apps));
        assert_eq!(
            shared.sites_etag.lock().unwrap().as_deref(),
            Some("\"sites-prev\"")
        );
        assert!(shared.has_pending_push_for(SyncChannel::Sites));
        assert_eq!(
            shared.runtime.lock().unwrap().state,
            SyncRuntimeState::Error
        );
    }

    fn test_png_bytes(label: &[u8]) -> Vec<u8> {
        [&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], label].concat()
    }

    fn temp_icon_dir(suffix: &str) -> std::path::PathBuf {
        static ICON_SEQ: AtomicU64 = AtomicU64::new(0);
        let unique = now_ms();
        let seq = ICON_SEQ.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("switchinput-sync-icon-{suffix}-{unique}-{seq}"))
    }

    #[test]
    fn remote_sites_tombstone_prunes_disk_and_memory_icon() {
        let dir = temp_icon_dir("tombstone");
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SiteIconStore::new(dir.clone()));
        let mut config = PersistedConfig::default();
        config.device_id = "local-mac".into();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, None)));
        engine
            .lock()
            .unwrap()
            .set_rule("site:bank.example.com", Some("com.apple.keylayout.ABC".into()));
        let png_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            test_png_bytes(b"bank-icon"),
        );
        store
            .cache_site_icon(&engine, "bank.example.com", &png_b64)
            .expect("cache icon");
        let icon_path = crate::site_icons::site_icon_path(&dir, "bank.example.com");
        assert!(icon_path.exists());

        let remote = serde_json::to_vec(&SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([(
                "site:bank.example.com".into(),
                RuleRevision {
                    input_id: None,
                    app_name: String::new(),
                    updated_at_ms: now_ms() + 10_000,
                    updated_by: "other-mac".into(),
                },
            )]),
        })
        .unwrap();
        let backend: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::Found {
                body: remote,
                version: Some("\"sites-tombstone\"".into()),
            })])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let etag = Mutex::new(None);
        let outcome = sync_once_for_channel(
            &engine,
            &None,
            &Some(Arc::clone(&store)),
            "macos",
            SyncChannel::Sites,
            &backend,
            &etag,
            false,
            None,
        )
        .expect("sync tombstone");
        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: true,
                wrote: false,
            }
        );
        let locked = engine.lock().unwrap();
        assert!(!locked.is_persisted_site("bank.example.com"));
        assert_eq!(locked.site_icon_uri("bank.example.com"), None);
        drop(locked);
        assert!(!icon_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_sites_rule_addition_promotes_ephemeral_icon_to_disk() {
        let dir = temp_icon_dir("promote");
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SiteIconStore::new(dir.clone()));
        let mut config = PersistedConfig::default();
        config.device_id = "local-mac".into();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, None)));
        let data_uri = crate::site_icons::encode_site_icon_data_uri(&test_png_bytes(b"new-icon"));
        engine
            .lock()
            .unwrap()
            .set_ephemeral_site_icon_uri("new.example.com", data_uri);
        let icon_path = crate::site_icons::site_icon_path(&dir, "new.example.com");
        assert!(!icon_path.exists());

        let remote = serde_json::to_vec(&SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([(
                "site:new.example.com".into(),
                RuleRevision {
                    input_id: Some("com.apple.keylayout.ABC".into()),
                    app_name: String::new(),
                    updated_at_ms: now_ms() + 10_000,
                    updated_by: "other-mac".into(),
                },
            )]),
        })
        .unwrap();
        let backend: Arc<dyn SyncBackend> = Arc::new(MockBackend {
            fetches: Mutex::new(VecDeque::from([Ok(RemoteFetch::Found {
                body: remote,
                version: Some("\"sites-add\"".into()),
            })])),
            puts: Mutex::new(VecDeque::new()),
            fetched_versions: Mutex::new(Vec::new()),
            put_conditions: Mutex::new(Vec::new()),
        });
        let etag = Mutex::new(None);
        let outcome = sync_once_for_channel(
            &engine,
            &None,
            &Some(Arc::clone(&store)),
            "macos",
            SyncChannel::Sites,
            &backend,
            &etag,
            false,
            None,
        )
        .expect("sync remote site rule");
        assert_eq!(
            outcome,
            SyncOutcome::Completed {
                local_changed: true,
                wrote: false,
            }
        );
        assert!(icon_path.exists());
        assert!(
            engine
                .lock()
                .unwrap()
                .site_icon_uri("new.example.com")
                .is_some_and(|uri| uri.starts_with("file://"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
