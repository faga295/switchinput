mod azure;
mod backend;
mod github;
mod s3;
mod secrets;
mod webdav;

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::engine::SwitchEngine;
use crate::model::{
    SyncBackendKind, SyncDocument, SyncRuntimeState, SyncSecretsPresence, SyncSettings,
};
use crate::storage::ConfigStorage;

pub use backend::{RemoteFetch, SyncBackend, SyncError};
pub use secrets::{MemorySecretStore, OsSecretStore, SecretStore, backend_secret_key};

use azure::AzureBlobBackend;
use github::GitHubBackend;
use s3::S3Backend;
use webdav::WebDavBackend;

const PUSH_DEBOUNCE: Duration = Duration::from_secs(2);
const SILENT_PULL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const MAX_SYNC_ATTEMPTS: usize = 3;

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
    etag: Mutex<Option<String>>,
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
    let backend: Arc<dyn SyncBackend> = match kind {
        SyncBackendKind::Github => Arc::new(GitHubBackend::new(
            &settings.github,
            platform,
            &secret,
        )?),
        SyncBackendKind::Webdav => Arc::new(WebDavBackend::new(
            &settings.webdav,
            platform,
            &secret,
        )?),
        SyncBackendKind::S3 => {
            Arc::new(S3Backend::new(&settings.s3, platform, &secret)?)
        }
        SyncBackendKind::Azure => Arc::new(AzureBlobBackend::new(
            &settings.azure,
            platform,
            &secret,
        )?),
    };
    Ok(backend)
}

fn persist_engine_config(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
) -> Result<(), SyncError> {
    let Some(storage) = storage else {
        return Ok(());
    };
    let config = engine
        .lock()
        .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?
        .config()
        .clone();
    storage.save(&config).map_err(SyncError::Network)
}

fn sync_once_with_backend(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    platform: &str,
    backend: &Arc<dyn SyncBackend>,
    etag: &Mutex<Option<String>>,
    push_local: bool,
) -> Result<(bool, bool), SyncError> {
    let mut last_conflict: Option<String> = None;
    for _attempt in 0..MAX_SYNC_ATTEMPTS {
        let current_etag = etag
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        let fetched = match backend.fetch(current_etag.as_deref()) {
            Ok(result) => result,
            Err(SyncError::Conflict(message)) => {
                if let Ok(mut guard) = etag.lock() {
                    *guard = None;
                }
                last_conflict = Some(message);
                continue;
            }
            Err(err) => return Err(err),
        };

        match fetched {
            RemoteFetch::NotModified => {
                if !push_local {
                    return Ok((false, false));
                }
                let document = engine
                    .lock()
                    .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?
                    .export_sync_document(platform);
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                match backend.put(&bytes, current_etag.as_deref()) {
                    Ok(()) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
                        }
                        return Ok((false, true));
                    }
                    Err(SyncError::Conflict(message)) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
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
                let (local_changed, remote_needs_push) = engine
                    .lock()
                    .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?
                    .merge_sync_document(&remote, platform, now_ms())
                    .map_err(SyncError::Network)?;
                if local_changed {
                    persist_engine_config(engine, storage)?;
                }
                if !remote_needs_push {
                    if let Ok(mut guard) = etag.lock() {
                        *guard = version;
                    }
                    return Ok((local_changed, false));
                }
                let document = engine
                    .lock()
                    .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?
                    .export_sync_document(platform);
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                match backend.put(&bytes, version.as_deref()) {
                    Ok(()) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
                        }
                        return Ok((local_changed, true));
                    }
                    Err(SyncError::Conflict(message)) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
                        }
                        last_conflict = Some(message);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            RemoteFetch::NotFound => {
                let document = engine
                    .lock()
                    .map_err(|_| SyncError::Network("Engine lock poisoned".to_owned()))?
                    .export_sync_document(platform);
                let bytes = serde_json::to_vec_pretty(&document).map_err(|err| {
                    SyncError::Network(format!("Failed to serialize sync document: {err}"))
                })?;
                match backend.put(&bytes, None) {
                    Ok(()) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
                        }
                        return Ok((false, true));
                    }
                    Err(SyncError::Conflict(message)) => {
                        if let Ok(mut guard) = etag.lock() {
                            *guard = None;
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
    secrets: &Arc<dyn SecretStore>,
    platform: &str,
    shared: &SharedSync,
    backend_cache: &mut Option<(SyncSettings, Arc<dyn SyncBackend>)>,
    push_local: bool,
    silent: bool,
) {
    let settings = engine
        .lock()
        .map(|engine| engine.sync_settings())
        .unwrap_or_default();
    if settings.active_backend.is_none() {
        if !silent {
            clear_runtime_idle(shared, engine);
        }
        return;
    }
    let backend = match backend_cache {
        Some((cached_settings, backend)) if cached_settings == &settings => Arc::clone(backend),
        _ => match build_backend(&settings, platform, secrets.as_ref()) {
            Ok(backend) => {
                *backend_cache = Some((settings.clone(), Arc::clone(&backend)));
                backend
            }
            Err(err) => {
                *backend_cache = None;
                set_runtime_error(shared, engine, err.message());
                return;
            }
        },
    };
    if !silent {
        set_runtime_syncing(shared, engine);
    }
    let result = sync_once_with_backend(
        engine,
        storage,
        platform,
        &backend,
        &shared.etag,
        push_local,
    );
    if !active_backend_enabled(engine) {
        clear_runtime_idle(shared, engine);
        return;
    }
    match result {
        Ok((local_changed, wrote)) => {
            set_runtime_success(shared, engine, local_changed || wrote);
        }
        Err(err) => set_runtime_error(shared, engine, err.message()),
    }
}

fn worker_loop(
    rx: mpsc::Receiver<SyncCommand>,
    engine: Arc<Mutex<SwitchEngine>>,
    storage: Option<ConfigStorage>,
    secrets: Arc<dyn SecretStore>,
    platform: String,
    shared: Arc<SharedSync>,
) {
    let mut push_deadline: Option<Instant> = None;
    let mut poll_deadline = Instant::now() + SILENT_PULL_INTERVAL;
    let mut backend_cache: Option<(SyncSettings, Arc<dyn SyncBackend>)> = None;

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
                if let Ok(mut guard) = shared.etag.lock() {
                    *guard = None;
                }
                if active_backend_enabled(&engine) {
                    run_live_cycle(
                        &engine,
                        &storage,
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
            if active_backend_enabled(&engine) {
                run_live_cycle(
                    &engine,
                    &storage,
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
        platform: String,
        secrets: Arc<dyn SecretStore>,
        demo: bool,
    ) -> Self {
        let secrets_present = secrets.presence();
        Self {
            engine,
            storage,
            secrets,
            platform,
            demo,
            shared: Arc::new(SharedSync {
                runtime: Mutex::new(SyncRuntime {
                    state: SyncRuntimeState::Idle,
                    last_synced_ms: None,
                    last_error: None,
                    secrets_present,
                }),
                etag: Mutex::new(None),
            }),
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
        let secrets = Arc::clone(&self.secrets);
        let platform = self.platform.clone();
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new()
            .name("switchinput-sync".to_owned())
            .spawn(move || worker_loop(rx, engine, storage, secrets, platform, shared));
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
        if let Ok(mut guard) = self.shared.etag.lock() {
            *guard = None;
        }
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
            self.send(SyncCommand::SchedulePush);
        }
    }

    pub fn reconfigure(&self) {
        if self.demo {
            self.simulate_reconfigure();
            return;
        }
        if self.settings().active_backend.is_none() {
            clear_runtime_idle(&self.shared, &self.engine);
            self.send(SyncCommand::Reconfigure);
            return;
        }
        set_runtime_syncing(&self.shared, &self.engine);
        self.send(SyncCommand::Reconfigure);
    }

    pub fn disable(&self) {
        if let Ok(mut guard) = self.shared.etag.lock() {
            *guard = None;
        }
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

    pub fn set_error(&self, message: Option<String>) {
        let mut changed = false;
        if let Ok(mut runtime) = self.shared.runtime.lock() {
            let previous = (
                runtime.state,
                runtime.last_synced_ms,
                runtime.last_error.clone(),
            );
            match message {
                Some(message) => {
                    runtime.state = SyncRuntimeState::Error;
                    runtime.last_error = Some(message);
                }
                None => {
                    runtime.state = SyncRuntimeState::Idle;
                    runtime.last_error = None;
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
        put_versions: Mutex<Vec<Option<String>>>,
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

        fn put(&self, _body: &[u8], expected_version: Option<&str>) -> Result<(), SyncError> {
            self.put_versions
                .lock()
                .unwrap()
                .push(expected_version.map(str::to_owned));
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
            put_versions: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn SyncBackend> = mock.clone();
        let etag = Mutex::new(Some("stale-etag".to_owned()));
        let (local_changed, wrote) = sync_once_with_backend(
            &engine,
            &Some(storage.clone()),
            "macos",
            &backend,
            &etag,
            false,
        )
        .expect("conflict should retry successfully");
        assert!(!local_changed);
        assert!(wrote);

        let fetched = mock.fetched_versions.lock().unwrap().clone();
        assert_eq!(fetched, vec![Some("stale-etag".into()), None]);
        let puts = mock.put_versions.lock().unwrap().clone();
        assert_eq!(puts, vec![Some("v1".into()), Some("v2".into())]);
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
            put_versions: Mutex::new(Vec::new()),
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
        );
        assert!(matches!(result, Err(SyncError::Conflict(_))));
        assert_eq!(mock.fetched_versions.lock().unwrap().len(), 3);
        assert_eq!(mock.put_versions.lock().unwrap().len(), 3);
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
            put_versions: Mutex::new(Vec::new()),
        });
        let backend: Arc<dyn SyncBackend> = mock.clone();
        let etag = Mutex::new(Some("etag-stable".to_owned()));

        let (local_changed, wrote) = sync_once_with_backend(
            &engine,
            &Some(storage),
            "macos",
            &backend,
            &etag,
            false,
        )
        .expect("not modified pull");

        assert!(!local_changed);
        assert!(!wrote);
        assert!(!path.exists());
        assert_eq!(engine.lock().unwrap().revision(), revision_before);
        assert_eq!(*etag.lock().unwrap(), Some("etag-stable".to_owned()));
        assert_eq!(
            mock.fetched_versions.lock().unwrap().clone(),
            vec![Some("etag-stable".into())]
        );
        assert!(mock.put_versions.lock().unwrap().is_empty());
    }
}
