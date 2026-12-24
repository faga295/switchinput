use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::{
    AUTO_SWITCH_SUPPRESS_MS, ActionResult, AppEntry, AppRowSnapshot, AppSnapshot,
    BrowserExtensionStatus, BrowserHostDisconnect, BrowserSiteEvent, EARLY_SWITCH_WINDOW_MS,
    HABIT_CHANGE_MIN_SAMPLES,
    HABIT_CHANGE_RATIO_DEN, HABIT_CHANGE_RATIO_NUM, HABIT_OVERRIDE_STREAK_MIN, IMPLICIT_MIN_CHARS,
    InputPreferenceStats, InputSource, KeyEventInfo, PRE_LEAVE_SWITCH_GUARD_MS, PermissionStatus,
    PersistedConfig, RuleRevision, SITE_KEY_PREFIX, SyncBackendKind, SyncDocument,
    SyncRuntimeState, SyncSecretsPresence, SyncSettings, SyncStatusSnapshot, TargetKind,
    UNCONFIGURED_MIN_SAMPLES, UNCONFIGURED_RATIO_DEN, UNCONFIGURED_RATIO_NUM,
    VISIT_IDLE_SETTLE_MS, VISIT_SETTLE_CHARS, canonicalize_site_host, is_site_key,
    merge_app_entry, normalized_icon_uri, site_host_from_key, site_parent_hosts,
};

const TOMBSTONE_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const SYNC_SCHEMA_VERSION: u32 = 1;
const SYNC_SITES_SCHEMA_VERSION: u32 = 1;
const RESUME_STABLE_MS: u64 = 150;
const BROWSER_RESOLVING_TIMEOUT_MS: u64 = 50;
const PRE_ACTIVATION_REORDER_MS: u64 = BROWSER_RESOLVING_TIMEOUT_MS;
const BROWSER_BLUR_DEGRADE_MS: u64 = 120;
const UNKNOWN_PAGE_FOCUS_TIMEOUT_MS: u64 = 300;
const LINK_OPEN_GRACE_MS: u64 = 300;
const HOST_DISCONNECT_GRACE_MS: u64 = 2_000;
const MAX_EPHEMERAL_SITE_ICONS: usize = 32;
static DEVICE_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppActivationOutcome {
    pub target_input: Option<String>,
    pub stats_recorded: bool,
}

#[derive(Debug, Clone)]
struct ProgrammaticSwitchEntry {
    seq: u64,
    target_input_id: String,
    expires_wall_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BrowserFocusSnapshot {
    window_id: i64,
    tab_id: Option<i64>,
    window_count: u32,
    window_focused: bool,
    page_focused: Option<bool>,
    host: Option<String>,
}

#[derive(Debug, Clone)]
struct BrowserInstanceState {
    conn_id: u64,
    live: BrowserFocusSnapshot,
    live_changed_at_ms: u64,
    live_changed_ts: u64,
    resume: BrowserFocusSnapshot,
    unknown_focus_since_ms: Option<u64>,
    last_ts: u64,
    last_seq: u64,
    stale_until_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParkedSiteContext {
    browser_app_id: String,
    instance_id: String,
    tab_id: i64,
    host: String,
    last_input_id: String,
    parked_at_ms: u64,
}

#[derive(Debug, Clone)]
struct BrowserResolvingState {
    browser_app_id: String,
    activated_at_ms: u64,
    deadline_ms: u64,
}

#[derive(Debug, Clone)]
struct PendingPreference {
    input_id: String,
    explicit: bool,
    char_count: u32,
    typed_any_char: bool,
    early_switch: bool,
    last_activity_ms: u64,
    last_manual_switch_ms: Option<u64>,
}

impl PendingPreference {
    fn is_idle_settleable(&self) -> bool {
        !(self.explicit && !self.typed_any_char && !self.early_switch)
    }
}

#[derive(Debug, Clone)]
struct AppVisit {
    physical_app: AppEntry,
    target_key: String,
    tab_id: Option<i64>,
    browser_instance_id: Option<String>,
    provisional: bool,
    entered_at_ms: u64,
    paused_ms: u64,
    entry_input_id: Option<String>,
    settled: bool,
    pending: Option<PendingPreference>,
}

impl AppVisit {
    fn active_now_ms(&self, wall_now_ms: u64) -> u64 {
        wall_now_ms.saturating_sub(self.paused_ms)
    }
}

#[derive(Debug, Clone)]
struct UndoAppSnapshot {
    previous_rule: Option<String>,
    previous_app: Option<AppEntry>,
    previous_stats: Option<InputPreferenceStats>,
}

#[derive(Debug, Clone)]
struct UndoState {
    description: String,
    entries: BTreeMap<String, UndoAppSnapshot>,
}

fn app_word(count: usize) -> &'static str {
    if count == 1 { "app" } else { "apps" }
}

fn site_word(count: usize) -> &'static str {
    if count == 1 { "site" } else { "sites" }
}

#[derive(Debug)]
pub struct SwitchEngine {
    config: PersistedConfig,
    discovered_apps: BTreeMap<String, AppEntry>,
    input_sources: Vec<InputSource>,
    current_input_id: Option<String>,
    current_visit: Option<AppVisit>,
    recent_auto_switches: Vec<ProgrammaticSwitchEntry>,
    next_auto_switch_seq: u64,
    last_emitted_auto_switch_seq: Option<u64>,
    browser_states: BTreeMap<String, BTreeMap<String, BrowserInstanceState>>,
    site_icons: BTreeMap<String, String>,
    ephemeral_site_icons: VecDeque<(String, String)>,
    parked_site_context: Option<ParkedSiteContext>,
    browser_resolving: Option<BrowserResolvingState>,
    browser_blur_degrade_deadline: Option<u64>,
    self_app_modified_rule_keys: BTreeSet<String>,
    self_app_id: Option<String>,
    self_app_entered_at_ms: Option<u64>,
    undo_state: Option<UndoState>,
    revision: u64,
    last_error: Option<String>,
}

impl SwitchEngine {
    pub fn new(mut config: PersistedConfig, self_app_id: Option<String>) -> Self {
        for app in config.apps.values_mut() {
            app.is_running = false;
        }
        let boot_ms = now_ms();
        if config.device_id.trim().is_empty() {
            let seq = DEVICE_SEQ.fetch_add(1, Ordering::Relaxed);
            let salt = (boot_ms as u32)
                ^ (std::process::id().wrapping_mul(2654435761))
                ^ (seq as u32).wrapping_mul(2246822519);
            let prefix = if cfg!(target_os = "windows") {
                "win"
            } else if cfg!(target_os = "macos") {
                "mac"
            } else {
                "linux"
            };
            config.device_id = format!("{prefix}-{salt:08x}");
        }
        let baseline_ts = boot_ms.max(1);
        let device_id = config.device_id.clone();
        for app_id in config.rules.keys() {
            if !config.rule_revisions.contains_key(app_id) {
                let app_name = config
                    .apps
                    .get(app_id)
                    .map(|entry| entry.name.clone())
                    .unwrap_or_else(|| app_id.clone());
                config.rule_revisions.insert(
                    app_id.clone(),
                    RuleRevision {
                        input_id: config.rules.get(app_id).cloned(),
                        app_name,
                        updated_at_ms: baseline_ts,
                        updated_by: device_id.clone(),
                    },
                );
            }
        }
        Self {
            config,
            discovered_apps: BTreeMap::new(),
            input_sources: Vec::new(),
            current_input_id: None,
            current_visit: None,
            recent_auto_switches: Vec::new(),
            next_auto_switch_seq: 1,
            last_emitted_auto_switch_seq: None,
            browser_states: BTreeMap::new(),
            site_icons: BTreeMap::new(),
            ephemeral_site_icons: VecDeque::new(),
            parked_site_context: None,
            browser_resolving: None,
            browser_blur_degrade_deadline: None,
            self_app_modified_rule_keys: BTreeSet::new(),
            self_app_id,
            self_app_entered_at_ms: None,
            undo_state: None,
            revision: 1,
            last_error: None,
        }
    }

    pub fn config(&self) -> &PersistedConfig {
        &self.config
    }

    pub fn sync_discovered_apps(&mut self, apps: Vec<AppEntry>) {
        let mut discovered = BTreeMap::new();
        for app in apps {
            if app.id.trim().is_empty() {
                continue;
            }
            match discovered.entry(app.id.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(app);
                }
                Entry::Occupied(mut entry) => merge_app_entry(entry.get_mut(), &app),
            }
        }

        if self.discovered_apps != discovered {
            self.discovered_apps = discovered;
            self.bump_revision();
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn persisted_site_hosts(&self) -> BTreeSet<String> {
        self.config
            .rules
            .keys()
            .chain(self.config.stats.keys())
            .chain(self.config.apps.keys())
            .filter_map(|id| site_host_from_key(id))
            .collect()
    }

    pub fn is_persisted_site(&self, host: &str) -> bool {
        let Some(canonical_host) = canonicalize_site_host(host) else {
            return false;
        };
        let key = format!("{SITE_KEY_PREFIX}{canonical_host}");
        self.config.rules.contains_key(&key)
            || self.config.stats.contains_key(&key)
            || self.config.apps.contains_key(&key)
    }

    pub fn set_site_icon_uri(&mut self, host: &str, icon_uri: String) -> bool {
        let Some(canonical_host) = canonicalize_site_host(host) else {
            return false;
        };
        let trimmed = icon_uri.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.ephemeral_site_icons
            .retain(|(existing_host, _)| existing_host != &canonical_host);
        if self.site_icons.get(&canonical_host).map(String::as_str) == Some(trimmed) {
            return false;
        }
        self.site_icons.insert(canonical_host, trimmed.to_owned());
        self.bump_revision();
        true
    }

    pub fn set_ephemeral_site_icon_uri(&mut self, host: &str, icon_uri: String) -> bool {
        let Some(canonical_host) = canonicalize_site_host(host) else {
            return false;
        };
        let trimmed = icon_uri.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.site_icons.get(&canonical_host).map(String::as_str) == Some(trimmed) {
            return false;
        }
        if let Some(pos) = self
            .ephemeral_site_icons
            .iter()
            .position(|(existing_host, _)| existing_host == &canonical_host)
        {
            let existing = self.ephemeral_site_icons.remove(pos);
            let changed = existing
                .as_ref()
                .is_none_or(|(_, existing_uri)| existing_uri != trimmed);
            self.ephemeral_site_icons
                .push_back((canonical_host, trimmed.to_owned()));
            if changed {
                self.bump_revision();
                return true;
            }
            return false;
        }
        self.ephemeral_site_icons
            .push_back((canonical_host, trimmed.to_owned()));
        while self.ephemeral_site_icons.len() > MAX_EPHEMERAL_SITE_ICONS {
            self.ephemeral_site_icons.pop_front();
        }
        self.bump_revision();
        true
    }

    pub fn promotable_ephemeral_site_icons(&self) -> Vec<(String, String)> {
        self.ephemeral_site_icons
            .iter()
            .filter(|(host, _)| self.is_persisted_site(host))
            .cloned()
            .collect()
    }

    pub fn prune_unreferenced_site_icon_uris(&mut self, keep_hosts: &BTreeSet<String>) -> bool {
        let before = self.site_icons.len();
        self.site_icons.retain(|host, _| keep_hosts.contains(host));
        if self.site_icons.len() != before {
            self.bump_revision();
            return true;
        }
        false
    }

    pub fn unreferenced_site_icon_uris(
        &self,
        keep_hosts: &BTreeSet<String>,
    ) -> Vec<(String, String)> {
        self.site_icons
            .iter()
            .filter(|(host, _)| !keep_hosts.contains(*host))
            .map(|(host, uri)| (host.clone(), uri.clone()))
            .collect()
    }

    pub fn site_icon_uri(&self, host: &str) -> Option<String> {
        let canonical_host = canonicalize_site_host(host)?;
        self.site_icons.get(&canonical_host).cloned().or_else(|| {
            self.ephemeral_site_icons
                .iter()
                .rev()
                .find(|(h, _)| h == &canonical_host)
                .map(|(_, uri)| uri.clone())
        })
    }

    pub fn preload_site_icons_from_dir(&mut self, cache_dir: &Path) {
        for host in self.persisted_site_hosts() {
            if let Some(uri) = crate::site_icons::load_cached_site_icon_uri(cache_dir, &host) {
                self.site_icons.insert(host, uri);
            }
        }
    }

    pub fn active_browser_site_context(&self) -> (Option<String>, Option<String>, Option<String>) {
        let Some(visit) = self.current_visit.as_ref() else {
            return (None, None, None);
        };
        let browser_app_id = visit.physical_app.id.as_str();
        let Some(instances) = self.browser_states.get(browser_app_id) else {
            return (None, None, None);
        };
        let live_host = match self.active_instance_for_browser(browser_app_id, false) {
            Some((_, snap)) => snap.host.as_deref().and_then(canonicalize_site_host),
            None => {
                if instances.is_empty() {
                    site_host_from_key(&visit.target_key)
                } else {
                    instances
                        .iter()
                        .max_by(|(left_id, left), (right_id, right)| {
                            left.last_ts
                                .cmp(&right.last_ts)
                                .then_with(|| left.last_seq.cmp(&right.last_seq))
                                .then_with(|| left_id.cmp(right_id))
                        })
                        .and_then(|(_, state)| {
                            state.live.host.as_deref().and_then(canonicalize_site_host)
                        })
                }
            }
        };
        match live_host {
            Some(host) => (
                Some(host),
                Some(visit.physical_app.id.clone()),
                Some(visit.physical_app.name.clone()),
            ),
            None => (None, None, None),
        }
    }

    pub fn site_rule_effective_for_browser(&self, browser_app_id: &str) -> Option<String> {
        self.config.rules.get(browser_app_id).cloned()
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.config.enabled == enabled {
            return false;
        }
        self.config.enabled = enabled;
        self.bump_revision();
        true
    }

    pub fn set_last_error(&mut self, error: Option<String>) {
        if self.last_error != error {
            self.last_error = error;
            self.bump_revision();
        }
    }

    pub fn update_sync_settings(&mut self, settings: SyncSettings) {
        if self.config.sync != settings {
            self.config.sync = settings;
            self.bump_revision();
        }
    }

    pub fn sync_settings(&self) -> SyncSettings {
        self.config.sync.clone()
    }

    fn canonical_target_name(&self, target_id: &str) -> String {
        if let Some(host) = site_host_from_key(target_id) {
            return host;
        }
        self.config
            .apps
            .get(target_id)
            .map(|entry| entry.name.clone())
            .or_else(|| {
                self.discovered_apps
                    .get(target_id)
                    .map(|entry| entry.name.clone())
            })
            .unwrap_or_else(|| target_id.to_owned())
    }

    fn prune_orphan_site_apps(&mut self) {
        self.config.apps.retain(|id, _| {
            !is_site_key(id) || self.config.rules.contains_key(id) || self.config.stats.contains_key(id)
        });
    }

    fn invalidate_parked_site_context_for_key(&mut self, key: &str) {
        let should_clear = self.parked_site_context.as_ref().is_some_and(|parked| {
            let parked_target_key = format!("{SITE_KEY_PREFIX}{}", parked.host);
            Self::rule_key_affects_target(key, &parked_target_key, &parked.browser_app_id)
        });
        if should_clear {
            self.parked_site_context = None;
        }
    }

    fn note_rule_mutated(&mut self, key: &str) {
        self.invalidate_parked_site_context_for_key(key);
        if self.is_self_app_active() {
            self.self_app_modified_rule_keys.insert(key.to_owned());
        }
    }

    fn rule_key_affects_target(rule_key: &str, target_key: &str, physical_app_id: &str) -> bool {
        if rule_key == target_key || rule_key == physical_app_id {
            return true;
        }
        if let (Some(changed_host), Some(target_host)) =
            (site_host_from_key(rule_key), site_host_from_key(target_key))
        {
            return target_host == changed_host
                || site_parent_hosts(&target_host)
                    .iter()
                    .any(|parent| parent == &changed_host);
        }
        false
    }

    fn normalize_rule_key(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if is_site_key(trimmed) {
            site_host_from_key(trimmed).map(|host| format!("{SITE_KEY_PREFIX}{host}"))
        } else {
            Some(trimmed.to_owned())
        }
    }

    pub fn export_sync_document(&self, platform: &str) -> SyncDocument {
        let rules = self
            .config
            .rule_revisions
            .iter()
            .filter(|(id, _)| !is_site_key(id))
            .map(|(id, rev)| (id.clone(), rev.clone()))
            .collect();
        SyncDocument {
            schema_version: SYNC_SCHEMA_VERSION,
            platform: platform.to_owned(),
            rules,
        }
    }

    pub fn export_sites_sync_document(&self, platform: &str) -> SyncDocument {
        let rules = self
            .config
            .rule_revisions
            .iter()
            .filter_map(|(id, rev)| {
                let host = site_host_from_key(id)?;
                let key = format!("{SITE_KEY_PREFIX}{host}");
                let mut normalized = rev.clone();
                normalized.app_name = host;
                Some((key, normalized))
            })
            .collect();
        SyncDocument {
            schema_version: SYNC_SITES_SCHEMA_VERSION,
            platform: platform.to_owned(),
            rules,
        }
    }

    pub fn merge_sync_document(
        &mut self,
        remote: &SyncDocument,
        expected_platform: &str,
        now_ms: u64,
    ) -> Result<(bool, bool), String> {
        self.merge_sync_document_inner(remote, expected_platform, now_ms, false)
    }

    pub fn merge_sites_sync_document(
        &mut self,
        remote: &SyncDocument,
        expected_platform: &str,
        now_ms: u64,
    ) -> Result<(bool, bool), String> {
        self.merge_sync_document_inner(remote, expected_platform, now_ms, true)
    }

    fn merge_sync_document_inner(
        &mut self,
        remote: &SyncDocument,
        expected_platform: &str,
        now_ms: u64,
        sites_only: bool,
    ) -> Result<(bool, bool), String> {
        let supported_version = if sites_only {
            SYNC_SITES_SCHEMA_VERSION
        } else {
            SYNC_SCHEMA_VERSION
        };
        if remote.schema_version == 0 || remote.schema_version > supported_version {
            return Err(format!(
                "Unsupported {} sync schema version {} (max supported: {}); please upgrade SwitchInput",
                if sites_only { "sites" } else { "app" },
                remote.schema_version,
                supported_version
            ));
        }
        if remote.platform != expected_platform {
            return Err(format!(
                "Sync platform mismatch: expected {expected_platform}, got {}",
                remote.platform
            ));
        }

        let mut remote_rules = BTreeMap::new();
        let mut remote_had_stale = false;
        for (id, revision) in &remote.rules {
            if sites_only {
                let Some(host) = site_host_from_key(id) else {
                    continue;
                };
                if revision.input_id.is_none()
                    && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS
                {
                    remote_had_stale = true;
                    continue;
                }
                let key = format!("{SITE_KEY_PREFIX}{host}");
                let mut normalized = revision.clone();
                normalized.app_name = host;
                remote_rules.insert(key, normalized);
            } else {
                if is_site_key(id) {
                    continue;
                }
                if revision.input_id.is_none()
                    && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS
                {
                    remote_had_stale = true;
                    continue;
                }
                remote_rules.insert(id.clone(), revision.clone());
            }
        }

        remote_rules.retain(|_, revision| {
            !(revision.input_id.is_none()
                && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS)
        });

        let cleanup_local = self.config.rule_revisions.iter().any(|(id, revision)| {
            is_site_key(id) == sites_only
                && revision.input_id.is_none()
                && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS
        });
        if cleanup_local {
            self.config.rule_revisions.retain(|id, revision| {
                !(is_site_key(id) == sites_only
                    && revision.input_id.is_none()
                    && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS)
            });
        }

        let mut app_ids: Vec<String> = self
            .config
            .rule_revisions
            .keys()
            .filter(|id| is_site_key(id) == sites_only)
            .chain(remote_rules.keys())
            .cloned()
            .collect();
        app_ids.sort();
        app_ids.dedup();

        let mut local_changed = cleanup_local;

        for app_id in app_ids {
            let local = self.config.rule_revisions.get(&app_id);
            let remote_rev = remote_rules.get(&app_id);
            match (local, remote_rev) {
                (Some(local_rev), Some(remote_rev)) if local_rev != remote_rev => {
                    let local_wins = (local_rev.updated_at_ms, &local_rev.updated_by)
                        >= (remote_rev.updated_at_ms, &remote_rev.updated_by);
                    if !local_wins {
                        self.prune_undo_for_app(&app_id);
                        if self.apply_remote_revision(&app_id, remote_rev) {
                            local_changed = true;
                        }
                    }
                }
                (Some(_), Some(_)) => {}
                (None, Some(remote_rev)) => {
                    self.prune_undo_for_app(&app_id);
                    if self.apply_remote_revision(&app_id, remote_rev) {
                        local_changed = true;
                    }
                }
                (Some(_), None) | (None, None) => {}
            }
        }

        if sites_only {
            let apps_before = self.config.apps.len();
            self.prune_orphan_site_apps();
            if self.config.apps.len() != apps_before {
                local_changed = true;
            }
        }

        if local_changed {
            self.bump_revision();
        }
        let local_channel: BTreeMap<String, RuleRevision> = self
            .config
            .rule_revisions
            .iter()
            .filter(|(id, _)| is_site_key(id) == sites_only)
            .map(|(id, rev)| {
                let mut rev = rev.clone();
                if sites_only
                    && let Some(host) = site_host_from_key(id)
                {
                    rev.app_name = host;
                }
                (id.clone(), rev)
            })
            .collect();
        let remote_needs_push = local_channel != remote_rules || remote_had_stale;
        Ok((local_changed, remote_needs_push))
    }

    fn next_revision_timestamp(&self, app_id: &str) -> u64 {
        let now = now_ms().max(1);
        let prev = self
            .config
            .rule_revisions
            .get(app_id)
            .map(|revision| revision.updated_at_ms)
            .unwrap_or(0);
        now.max(prev.saturating_add(1))
    }

    fn record_rule_revision(&mut self, app_id: &str, input_id: Option<String>) {
        let app_name = self.canonical_target_name(app_id);
        let updated_at_ms = self.next_revision_timestamp(app_id);
        let updated_by = self.config.device_id.clone();
        self.config.rule_revisions.insert(
            app_id.to_owned(),
            RuleRevision {
                input_id,
                app_name,
                updated_at_ms,
                updated_by,
            },
        );
    }

    fn apply_remote_revision(&mut self, app_id: &str, revision: &RuleRevision) -> bool {
        let mut revision = revision.clone();
        if let Some(host) = site_host_from_key(app_id) {
            revision.app_name = host;
        }
        let local_rule = self.config.rules.get(app_id).cloned();
        let local_revision = self.config.rule_revisions.get(app_id).cloned();
        let mut changed =
            local_rule != revision.input_id || local_revision.as_ref() != Some(&revision);

        self.config
            .rule_revisions
            .insert(app_id.to_owned(), revision.clone());
        match &revision.input_id {
            Some(input_id) => {
                self.config
                    .rules
                    .insert(app_id.to_owned(), input_id.clone());
                if !self.config.apps.contains_key(app_id)
                    && !self.discovered_apps.contains_key(app_id)
                    && !revision.app_name.trim().is_empty()
                {
                    self.config.apps.insert(
                        app_id.to_owned(),
                        AppEntry {
                            id: app_id.to_owned(),
                            name: revision.app_name.clone(),
                            use_count: 0,
                            last_used_ms: 0,
                            icon_uri: None,
                            is_running: false,
                        },
                    );
                    changed = true;
                }
            }
            None => {
                if self.config.rules.remove(app_id).is_some() {
                    changed = true;
                }
                if is_site_key(app_id)
                    && !self.config.stats.contains_key(app_id)
                    && self.config.apps.remove(app_id).is_some()
                {
                    changed = true;
                }
            }
        }
        if local_rule != revision.input_id {
            self.note_rule_mutated(app_id);
        }
        changed
    }

    pub fn sync_input_sources(
        &mut self,
        mut sources: Vec<InputSource>,
        current_input_id: Option<String>,
    ) {
        let resolved_current = current_input_id.or_else(|| {
            sources
                .iter()
                .find(|source| source.is_current)
                .map(|source| source.id.clone())
        });
        for source in &mut sources {
            source.is_current = resolved_current.as_deref() == Some(source.id.as_str());
        }
        if self.input_sources != sources || self.current_input_id != resolved_current {
            self.input_sources = sources;
            self.current_input_id = resolved_current;
            self.bump_revision();
        }
    }

    fn update_current_input_id(&mut self, input_id: Option<String>) {
        if self.current_input_id != input_id {
            self.current_input_id = input_id.clone();
            for source in &mut self.input_sources {
                source.is_current = input_id.as_deref() == Some(source.id.as_str());
            }
            self.bump_revision();
        }
    }

    fn prune_expired_auto_switches(&mut self, now_ms: u64) {
        self.recent_auto_switches
            .retain(|entry| now_ms <= entry.expires_wall_ms);
        if let Some(last_seq) = self.last_emitted_auto_switch_seq
            && !self
                .recent_auto_switches
                .iter()
                .any(|entry| entry.seq == last_seq)
        {
            self.last_emitted_auto_switch_seq = None;
        }
    }

    fn record_emitted_auto_switch(&mut self, target_input_id: &str, now_ms: u64) {
        self.prune_expired_auto_switches(now_ms);
        let effective_current = self
            .active_auto_switch_target(now_ms)
            .or(self.current_input_id.as_deref());
        if effective_current == Some(target_input_id) {
            self.last_emitted_auto_switch_seq = None;
            return;
        }
        let seq = self.next_auto_switch_seq;
        self.next_auto_switch_seq = self.next_auto_switch_seq.saturating_add(1);
        self.recent_auto_switches.push(ProgrammaticSwitchEntry {
            seq,
            target_input_id: target_input_id.to_owned(),
            expires_wall_ms: now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS),
        });
        self.last_emitted_auto_switch_seq = Some(seq);
    }

    fn active_auto_switch_target(&self, now_ms: u64) -> Option<&str> {
        self.recent_auto_switches
            .iter()
            .rev()
            .find(|entry| now_ms <= entry.expires_wall_ms)
            .map(|entry| entry.target_input_id.as_str())
    }

    pub fn on_programmatic_input_source_sync(
        &mut self,
        input_id: Option<String>,
        now_ms: u64,
        switch_succeeded: bool,
    ) -> bool {
        self.on_programmatic_input_source_sync_with_options(
            input_id,
            now_ms,
            switch_succeeded,
            false,
        )
    }

    pub fn on_programmatic_input_source_sync_with_options(
        &mut self,
        input_id: Option<String>,
        now_ms: u64,
        switch_succeeded: bool,
        clear_older: bool,
    ) -> bool {
        self.prune_expired_auto_switches(now_ms);
        let normalized = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let previous_current = self.current_input_id.clone();
        if switch_succeeded || normalized.is_some() {
            self.update_current_input_id(normalized.clone());
        }
        if self.is_self_app_active() {
            return false;
        }
        if switch_succeeded {
            let mut suppressed_target = None;
            let mut matched_seq = None;
            if let Some(last_seq) = self.last_emitted_auto_switch_seq
                && let Some(entry) = self
                    .recent_auto_switches
                    .iter_mut()
                    .find(|entry| entry.seq == last_seq)
            {
                entry.expires_wall_ms = now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS);
                suppressed_target = Some(entry.target_input_id.clone());
                matched_seq = Some(last_seq);
            }
            if clear_older
                && let Some(current_seq) = matched_seq
            {
                self.recent_auto_switches
                    .retain(|entry| entry.seq >= current_seq);
            }
            if suppressed_target.is_none()
                && let Some(target_id) = normalized.as_deref()
                && previous_current.as_deref() != Some(target_id)
            {
                let seq = self.next_auto_switch_seq;
                self.next_auto_switch_seq = self.next_auto_switch_seq.saturating_add(1);
                self.recent_auto_switches.push(ProgrammaticSwitchEntry {
                    seq,
                    target_input_id: target_id.to_owned(),
                    expires_wall_ms: now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS),
                });
                self.last_emitted_auto_switch_seq = Some(seq);
                suppressed_target = Some(target_id.to_owned());
            }
            let Some(visit) = self.current_visit.as_mut() else {
                return false;
            };
            let entry_target = suppressed_target.or(normalized);
            if visit.pending.is_none() && !visit.settled && entry_target.is_some() {
                visit.entry_input_id = entry_target;
            }
            return false;
        }
        if let Some(failed_seq) = self.last_emitted_auto_switch_seq.take() {
            self.recent_auto_switches
                .retain(|entry| entry.seq != failed_seq);
        }
        self.reconcile_visit_external_input(normalized.as_deref(), now_ms)
    }

    fn reconcile_visit_external_input(
        &mut self,
        actual_input_id: Option<&str>,
        wall_now_ms: u64,
    ) -> bool {
        let Some(actual_id) = actual_input_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return false;
        };
        let pending_conflicts = self.current_visit.as_ref().is_some_and(|visit| {
            !visit.settled
                && visit
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.input_id != actual_id)
        });
        let stats_recorded = if pending_conflicts {
            self.settle_current_visit(wall_now_ms, true)
        } else {
            false
        };
        if let Some(visit) = self.current_visit.as_mut()
            && !visit.settled
            && visit.pending.is_none()
        {
            visit.entry_input_id = Some(actual_id.to_owned());
        }
        stats_recorded
    }

    fn is_self_app_active(&self) -> bool {
        self.self_app_entered_at_ms.is_some()
    }

    pub fn needs_input_source_poll(&self) -> bool {
        !self.is_self_app_active()
            && self
                .current_visit
                .as_ref()
                .is_some_and(|visit| !visit.settled)
    }

    fn current_physical_app_id(&self) -> Option<&str> {
        self.current_visit
            .as_ref()
            .map(|visit| visit.physical_app.id.as_str())
    }

    pub(crate) fn is_app_actively_current(&self, app_id: &str) -> bool {
        !self.is_self_app_active() && self.current_physical_app_id() == Some(app_id)
    }

    fn resolve_fallback_rule_for_site(
        &self,
        canonical_host: &str,
        browser_app_id: Option<&str>,
    ) -> Option<String> {
        for parent in site_parent_hosts(canonical_host) {
            let key = format!("{SITE_KEY_PREFIX}{parent}");
            if let Some(input_id) = self.config.rules.get(&key) {
                return Some(input_id.clone());
            }
        }
        browser_app_id.and_then(|id| self.config.rules.get(id).cloned())
    }

    fn resolve_effective_rule(&self, target_key: &str, browser_app_id: &str) -> Option<String> {
        if !self.config.enabled {
            return None;
        }
        if let Some(host) = site_host_from_key(target_key) {
            let exact_key = format!("{SITE_KEY_PREFIX}{host}");
            if let Some(input_id) = self.config.rules.get(&exact_key) {
                return Some(input_id.clone());
            }
            return self.resolve_fallback_rule_for_site(&host, Some(browser_app_id));
        }
        self.config.rules.get(target_key).cloned()
    }

    fn active_instance_for_browser(
        &self,
        browser_app_id: &str,
        use_resume: bool,
    ) -> Option<(&str, &BrowserFocusSnapshot)> {
        let instances = self.browser_states.get(browser_app_id)?;
        instances
            .iter()
            .filter_map(|(instance_id, state)| {
                let snap = if use_resume {
                    &state.resume
                } else {
                    &state.live
                };
                snap.window_focused
                    .then_some((state.last_ts, state.last_seq, instance_id.as_str(), snap))
            })
            .max_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| left.1.cmp(&right.1))
                    .then_with(|| left.2.cmp(&right.2))
            })
            .map(|(_, _, instance_id, snap)| (instance_id, snap))
    }

    fn total_browser_windows(&self, browser_app_id: &str) -> (usize, u32) {
        let Some(instances) = self.browser_states.get(browser_app_id) else {
            return (0, 0);
        };
        let count = instances.len();
        let windows = instances
            .values()
            .map(|state| state.live.window_count)
            .sum();
        (count, windows)
    }

    fn fresh_pre_activation_instance(
        &self,
        browser_app_id: &str,
        prev_visit_entered_at_ms: u64,
        now_ms: u64,
    ) -> Option<(&str, &BrowserFocusSnapshot)> {
        let instances = self.browser_states.get(browser_app_id)?;
        instances
            .iter()
            .filter(|(_, state)| {
                state.stale_until_ms.is_none()
                    && state.live.window_focused
                    && state.live_changed_at_ms >= prev_visit_entered_at_ms
                    && state.live_changed_ts >= prev_visit_entered_at_ms
                    && now_ms.saturating_sub(state.live_changed_at_ms) <= PRE_ACTIVATION_REORDER_MS
            })
            .max_by(|(left_id, left), (right_id, right)| {
                left.live_changed_at_ms
                    .cmp(&right.live_changed_at_ms)
                    .then_with(|| left.live_changed_ts.cmp(&right.live_changed_ts))
                    .then_with(|| left.last_seq.cmp(&right.last_seq))
                    .then_with(|| left_id.cmp(right_id))
            })
            .map(|(instance_id, state)| (instance_id.as_str(), &state.live))
    }

    fn target_from_snapshot(
        browser_app_id: &str,
        snapshot: &BrowserFocusSnapshot,
    ) -> (String, Option<String>, Option<i64>) {
        if snapshot.window_focused
            && snapshot.page_focused == Some(true)
            && let Some(host) = snapshot.host.as_deref().and_then(canonicalize_site_host)
        {
            return (
                format!("{SITE_KEY_PREFIX}{host}"),
                Some(host),
                snapshot.tab_id,
            );
        }
        (browser_app_id.to_owned(), None, snapshot.tab_id)
    }

    fn is_resume_promotion_eligible(
        state: &BrowserInstanceState,
        visit_entered_at_ms: u64,
        single_window: bool,
    ) -> bool {
        if state.live == state.resume {
            return false;
        }
        if state.live_changed_at_ms >= visit_entered_at_ms {
            return true;
        }
        single_window && state.live.window_focused
    }

    fn can_promote_browser_resume(
        &self,
        browser_app_id: &str,
        visit_entered_at_ms: u64,
        state: &BrowserInstanceState,
    ) -> bool {
        let (instance_count, window_count) = self.total_browser_windows(browser_app_id);
        Self::is_resume_promotion_eligible(
            state,
            visit_entered_at_ms,
            instance_count == 1 && window_count <= 1,
        )
    }

    fn promote_browser_resumes(&mut self, now_ms: u64) -> bool {
        if self.is_self_app_active() {
            return false;
        }
        let Some((active_browser, visit_entered_at_ms)) = self
            .current_visit
            .as_ref()
            .map(|visit| (visit.physical_app.id.clone(), visit.entered_at_ms))
        else {
            return false;
        };
        let (instance_count, window_count) = self.total_browser_windows(&active_browser);
        let single_window = instance_count == 1 && window_count <= 1;
        let Some(instances) = self.browser_states.get_mut(&active_browser) else {
            return false;
        };
        let mut promoted = false;
        for state in instances.values_mut() {
            if Self::is_resume_promotion_eligible(state, visit_entered_at_ms, single_window) {
                let stable_since = state.live_changed_at_ms.max(visit_entered_at_ms);
                if now_ms.saturating_sub(stable_since) >= RESUME_STABLE_MS {
                    state.resume = state.live.clone();
                    promoted = true;
                }
            }
        }
        promoted
    }

    fn apply_browser_target_transition(
        &mut self,
        browser_app_id: &str,
        instance_id: &str,
        next_target_key: String,
        snapshot_host: Option<String>,
        next_tab_id: Option<i64>,
        page_focused: Option<bool>,
        now_ms: u64,
        force_resolve_from_provisional: bool,
    ) -> AppActivationOutcome {
        let Some((physical_app, prev_target_key, prev_tab_id, prev_provisional, prev_entered_at_ms, prev_settled, prev_has_pending, prev_entry_input_id, prev_active_now)) =
            self.current_visit.as_ref().map(|visit| {
                (
                    visit.physical_app.clone(),
                    visit.target_key.clone(),
                    visit.tab_id,
                    visit.provisional,
                    visit.entered_at_ms,
                    visit.settled,
                    visit.pending.is_some(),
                    visit.entry_input_id.clone(),
                    visit.active_now_ms(now_ms),
                )
            })
        else {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        };
        if physical_app.id != browser_app_id {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        if self.parked_site_context.as_ref().is_some_and(|parked| {
            parked.browser_app_id != browser_app_id
                || parked.instance_id != instance_id
                || Some(parked.tab_id) != next_tab_id
                || snapshot_host.as_deref() != Some(parked.host.as_str())
        }) {
            self.parked_site_context = None;
        }

        if prev_target_key == next_target_key
            && prev_tab_id == next_tab_id
            && !force_resolve_from_provisional
            && !prev_provisional
        {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        if page_focused == Some(false)
            && let Some(prev_host) = site_host_from_key(&prev_target_key)
            && let Some(tab_id) = prev_tab_id
            && next_target_key == browser_app_id
            && next_tab_id == Some(tab_id)
            && snapshot_host.as_deref() == Some(prev_host.as_str())
            && !force_resolve_from_provisional
        {
            if let Some(last_input_id) = self.current_input_id.clone().or(prev_entry_input_id) {
                self.parked_site_context = Some(ParkedSiteContext {
                    browser_app_id: browser_app_id.to_owned(),
                    instance_id: instance_id.to_owned(),
                    tab_id,
                    host: prev_host,
                    last_input_id,
                    parked_at_ms: now_ms,
                });
            }
            let stats_recorded = self.settle_current_visit(now_ms, true);
            let target_input = self.resolve_effective_rule(&next_target_key, browser_app_id);
            if let Some(target_id) = target_input.as_deref() {
                self.record_emitted_auto_switch(target_id, now_ms);
            }
            let entry_input_id = target_input
                .clone()
                .or_else(|| self.current_input_id.clone());
            let browser_instance_id = is_site_key(&next_target_key)
                .then(|| instance_id.to_owned())
                .filter(|id| !id.is_empty());
            self.current_visit = Some(AppVisit {
                physical_app,
                target_key: next_target_key,
                tab_id: next_tab_id,
                browser_instance_id,
                provisional: false,
                entered_at_ms: now_ms,
                paused_ms: 0,
                entry_input_id,
                settled: false,
                pending: None,
            });
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded,
            };
        }

        if !force_resolve_from_provisional
            && page_focused == Some(true)
            && let Some(ref host) = snapshot_host
            && let Some(tab_id) = next_tab_id
            && self.parked_site_context.as_ref().is_some_and(|parked| {
                parked.browser_app_id == browser_app_id
                    && parked.instance_id == instance_id
                    && parked.tab_id == tab_id
                    && &parked.host == host
            })
        {
            let parked = self.parked_site_context.take().expect("checked Some");
            let stats_recorded = self.settle_current_visit(now_ms, true);
            let target_input = if self.config.enabled
                && self.current_input_id.as_deref() != Some(parked.last_input_id.as_str())
            {
                Some(parked.last_input_id.clone())
            } else {
                None
            };
            if let Some(target_id) = target_input.as_deref() {
                self.record_emitted_auto_switch(target_id, now_ms);
            }
            let entry_input_id = Some(parked.last_input_id);
            let browser_instance_id = is_site_key(&next_target_key)
                .then(|| instance_id.to_owned())
                .filter(|id| !id.is_empty());
            self.current_visit = Some(AppVisit {
                physical_app,
                target_key: next_target_key,
                tab_id: next_tab_id,
                browser_instance_id,
                provisional: false,
                entered_at_ms: now_ms,
                paused_ms: 0,
                entry_input_id,
                settled: false,
                pending: None,
            });
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded,
            };
        }

        self.parked_site_context = None;

        if !force_resolve_from_provisional
            && !prev_provisional
            && !prev_settled
            && !prev_has_pending
            && prev_active_now.saturating_sub(prev_entered_at_ms) <= LINK_OPEN_GRACE_MS
            && is_site_key(&next_target_key)
        {
            let target_input = self.resolve_effective_rule(&next_target_key, browser_app_id);
            if let Some(target_id) = target_input.as_deref() {
                self.record_emitted_auto_switch(target_id, now_ms);
            }
            let entry_input_id = target_input
                .clone()
                .or_else(|| self.current_input_id.clone());
            let browser_instance_id = is_site_key(&next_target_key)
                .then(|| instance_id.to_owned())
                .filter(|id| !id.is_empty());
            if let Some(visit) = self.current_visit.as_mut() {
                visit.target_key = next_target_key;
                visit.tab_id = next_tab_id;
                visit.browser_instance_id = browser_instance_id;
                visit.provisional = false;
                visit.entered_at_ms = now_ms;
                visit.paused_ms = 0;
                visit.entry_input_id = entry_input_id;
                visit.pending = None;
            }
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded: false,
            };
        }

        let stats_recorded = if prev_provisional || force_resolve_from_provisional {
            false
        } else {
            self.settle_current_visit(now_ms, true)
        };
        let target_input = self.resolve_effective_rule(&next_target_key, browser_app_id);
        if let Some(target_id) = target_input.as_deref() {
            self.record_emitted_auto_switch(target_id, now_ms);
        }
        let entry_input_id = target_input
            .clone()
            .or_else(|| self.current_input_id.clone());
        let browser_instance_id = is_site_key(&next_target_key)
            .then(|| instance_id.to_owned())
            .filter(|id| !id.is_empty());
        self.current_visit = Some(AppVisit {
            physical_app,
            target_key: next_target_key,
            tab_id: next_tab_id,
            browser_instance_id,
            provisional: false,
            entered_at_ms: now_ms,
            paused_ms: 0,
            entry_input_id,
            settled: false,
            pending: None,
        });
        self.bump_revision();
        AppActivationOutcome {
            target_input,
            stats_recorded,
        }
    }

    fn record_browser_site_snapshot(
        &mut self,
        event: &BrowserSiteEvent,
        now_ms: u64,
    ) -> Option<(String, String, BrowserFocusSnapshot)> {
        let browser_app_id = event.browser_app_id.trim();
        let instance_id = event.instance_id.trim();
        if browser_app_id.is_empty() || instance_id.is_empty() {
            return None;
        }
        let canonical_host = event.host.as_deref().and_then(canonicalize_site_host);
        let next_snapshot = BrowserFocusSnapshot {
            window_id: event.window_id,
            tab_id: event.tab_id,
            window_count: event.window_count,
            window_focused: event.window_focused,
            page_focused: event.page_focused,
            host: canonical_host,
        };

        let browser_map = self
            .browser_states
            .entry(browser_app_id.to_owned())
            .or_default();
        if let Some(existing) = browser_map.get_mut(instance_id) {
            if event.conn_id != 0 && existing.conn_id != 0 && event.conn_id < existing.conn_id {
                return None;
            }
            let is_new_connection = event.conn_id != 0 && event.conn_id > existing.conn_id;
            let was_stale = existing.stale_until_ms.is_some();
            if !is_new_connection {
                if event.ts < existing.last_ts {
                    return None;
                }
                if !was_stale && event.seq <= existing.last_seq {
                    return None;
                }
            } else {
                existing.conn_id = event.conn_id;
            }
            let live_changed = existing.live != next_snapshot;
            existing.last_ts = event.ts;
            existing.last_seq = event.seq;
            existing.stale_until_ms = None;
            existing.live = next_snapshot.clone();
            if live_changed || was_stale {
                existing.live_changed_at_ms = now_ms;
                existing.live_changed_ts = event.ts;
            }
            if next_snapshot.window_focused && next_snapshot.page_focused.is_none() {
                if existing.unknown_focus_since_ms.is_none() {
                    existing.unknown_focus_since_ms = Some(now_ms);
                }
            } else {
                existing.unknown_focus_since_ms = None;
            }
        } else {
            let unknown_focus_since_ms =
                (next_snapshot.window_focused && next_snapshot.page_focused.is_none())
                    .then_some(now_ms);
            browser_map.insert(
                instance_id.to_owned(),
                BrowserInstanceState {
                    conn_id: event.conn_id,
                    live: next_snapshot.clone(),
                    live_changed_at_ms: now_ms,
                    live_changed_ts: event.ts,
                    resume: next_snapshot.clone(),
                    unknown_focus_since_ms,
                    last_ts: event.ts,
                    last_seq: event.seq,
                    stale_until_ms: None,
                },
            );
        }
        Some((
            browser_app_id.to_owned(),
            instance_id.to_owned(),
            next_snapshot,
        ))
    }

    /// Updates cached browser focus state without mutating the active visit or switching inputs.
    pub fn update_browser_site_cache(&mut self, event: BrowserSiteEvent, now_ms: u64) {
        self.promote_browser_resumes(now_ms);
        let _ = self.record_browser_site_snapshot(&event, now_ms);
    }

    pub fn on_browser_site_changed(
        &mut self,
        event: BrowserSiteEvent,
        observed_input_id: Option<String>,
        now_ms: u64,
    ) -> AppActivationOutcome {
        self.promote_browser_resumes(now_ms);
        let Some((browser_app_id, instance_id, next_snapshot)) =
            self.record_browser_site_snapshot(&event, now_ms)
        else {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        };
        let browser_app_id = browser_app_id.as_str();
        let instance_id = instance_id.as_str();
        let observed_input = observed_input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        if self.is_self_app_active()
            || self.current_physical_app_id() != Some(browser_app_id)
        {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        if let Some(observed) = observed_input {
            self.update_current_input_id(Some(observed));
        }

        let resolving_match = self.browser_resolving.as_ref().is_some_and(|resolving| {
            resolving.browser_app_id == browser_app_id
                && event.ts >= resolving.activated_at_ms
                && next_snapshot.window_focused
        });
        if resolving_match {
            self.browser_resolving = None;
            self.browser_blur_degrade_deadline = None;
            if next_snapshot.page_focused.is_none() {
                if let Some(visit) = self.current_visit.as_mut() {
                    visit.provisional = false;
                }
                return AppActivationOutcome {
                    target_input: None,
                    stats_recorded: false,
                };
            }
            let (target_key, _, tab_id) =
                Self::target_from_snapshot(browser_app_id, &next_snapshot);
            return self.apply_browser_target_transition(
                browser_app_id,
                instance_id,
                target_key,
                next_snapshot.host.clone(),
                tab_id,
                next_snapshot.page_focused,
                now_ms,
                true,
            );
        }

        if self.browser_resolving.is_some() {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        if let Some((active_instance_id, active_snap)) =
            self.active_instance_for_browser(browser_app_id, false)
        {
            let active_instance_id = active_instance_id.to_owned();
            let active_snap = active_snap.clone();
            self.browser_blur_degrade_deadline = None;
            if active_snap.page_focused.is_none() {
                return AppActivationOutcome {
                    target_input: None,
                    stats_recorded: false,
                };
            }
            if active_instance_id != instance_id && next_snapshot.window_focused {
                return AppActivationOutcome {
                    target_input: None,
                    stats_recorded: false,
                };
            }
            let (target_key, _, tab_id) =
                Self::target_from_snapshot(browser_app_id, &active_snap);
            return self.apply_browser_target_transition(
                browser_app_id,
                &active_instance_id,
                target_key,
                active_snap.host.clone(),
                tab_id,
                active_snap.page_focused,
                now_ms,
                false,
            );
        }

        let on_site = self
            .current_visit
            .as_ref()
            .is_some_and(|visit| is_site_key(&visit.target_key));
        if on_site && self.browser_blur_degrade_deadline.is_none() {
            self.browser_blur_degrade_deadline =
                Some(now_ms.saturating_add(BROWSER_BLUR_DEGRADE_MS));
        }
        AppActivationOutcome {
            target_input: None,
            stats_recorded: false,
        }
    }

    pub fn on_browser_host_disconnected(
        &mut self,
        disconnect: BrowserHostDisconnect,
        now_ms: u64,
    ) -> AppActivationOutcome {
        let browser_app_id = disconnect.browser_app_id.trim();
        let instance_id = disconnect.instance_id.trim();
        if browser_app_id.is_empty() || instance_id.is_empty() {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }
        if self
            .browser_states
            .get(browser_app_id)
            .and_then(|instances| instances.get(instance_id))
            .is_some_and(|state| {
                disconnect.conn_id != 0
                    && state.conn_id != 0
                    && disconnect.conn_id < state.conn_id
            })
        {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }
        if disconnect.browser_exited {
            if let Some(instances) = self.browser_states.get_mut(browser_app_id) {
                instances.remove(instance_id);
                if instances.is_empty() {
                    self.browser_states.remove(browser_app_id);
                }
            }
            if self.parked_site_context.as_ref().is_some_and(|parked| {
                parked.browser_app_id == browser_app_id && parked.instance_id == instance_id
            }) {
                self.parked_site_context = None;
            }
            if !self.is_self_app_active()
                && self.current_physical_app_id() == Some(browser_app_id)
            {
                if let Some((active_instance_id, active_snap)) =
                    self.active_instance_for_browser(browser_app_id, false)
                {
                    let active_instance_id = active_instance_id.to_owned();
                    let active_snap = active_snap.clone();
                    if active_snap.page_focused.is_none() {
                        return AppActivationOutcome {
                            target_input: None,
                            stats_recorded: false,
                        };
                    }
                    let (target_key, _, tab_id) =
                        Self::target_from_snapshot(browser_app_id, &active_snap);
                    return self.apply_browser_target_transition(
                        browser_app_id,
                        &active_instance_id,
                        target_key,
                        active_snap.host.clone(),
                        tab_id,
                        active_snap.page_focused,
                        now_ms,
                        false,
                    );
                }
                self.browser_blur_degrade_deadline = None;
                return self.apply_browser_target_transition(
                    browser_app_id,
                    instance_id,
                    browser_app_id.to_owned(),
                    None,
                    None,
                    None,
                    now_ms,
                    false,
                );
            }
        } else if let Some(state) = self
            .browser_states
            .get_mut(browser_app_id)
            .and_then(|instances| instances.get_mut(instance_id))
        {
            state.stale_until_ms = Some(now_ms.saturating_add(HOST_DISCONNECT_GRACE_MS));
        }
        AppActivationOutcome {
            target_input: None,
            stats_recorded: false,
        }
    }

    pub fn next_deadline_ms(&self) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        let mut consider = |deadline: u64| {
            earliest = Some(match earliest {
                Some(current) => current.min(deadline),
                None => deadline,
            });
        };

        if let Some(resolving) = self.browser_resolving.as_ref() {
            consider(resolving.deadline_ms);
        }
        if let Some(blur_deadline) = self.browser_blur_degrade_deadline {
            consider(blur_deadline);
        }

        let active_browser = (!self.is_self_app_active())
            .then(|| {
                self.current_visit
                    .as_ref()
                    .map(|visit| (visit.physical_app.id.as_str(), visit.entered_at_ms))
            })
            .flatten();
        for (browser_id, instances) in &self.browser_states {
            for state in instances.values() {
                if let Some(stale_deadline) = state.stale_until_ms {
                    consider(stale_deadline);
                }
                if let Some(since) = state.unknown_focus_since_ms {
                    consider(since.saturating_add(UNKNOWN_PAGE_FOCUS_TIMEOUT_MS));
                }
                if let Some((active_id, entered_at)) = active_browser
                    && active_id == browser_id.as_str()
                    && self.can_promote_browser_resume(browser_id, entered_at, state)
                {
                    consider(
                        state
                            .live_changed_at_ms
                            .max(entered_at)
                            .saturating_add(RESUME_STABLE_MS),
                    );
                }
            }
        }

        if !self.is_self_app_active()
            && let Some(visit) = self.current_visit.as_ref()
            && let Some(pending) = visit.pending.as_ref()
            && pending.is_idle_settleable()
        {
            consider(
                pending
                    .last_activity_ms
                    .saturating_add(VISIT_IDLE_SETTLE_MS)
                    .saturating_add(visit.paused_ms),
            );
        }

        earliest
    }

    pub fn poll_deadlines(&mut self, now_ms: u64) -> Option<AppActivationOutcome> {
        let mut outcome: Option<AppActivationOutcome> = None;
        let mut stats_recorded = false;

        let mut removed_for_active_browser = false;
        let active_browser = (!self.is_self_app_active())
            .then(|| self.current_physical_app_id().map(str::to_owned))
            .flatten();

        let browser_ids: Vec<String> = self.browser_states.keys().cloned().collect();
        for browser_id in browser_ids {
            let mut removed_instances = Vec::new();
            if let Some(instances) = self.browser_states.get_mut(&browser_id) {
                instances.retain(|instance_id, state| {
                    let expired = state
                        .stale_until_ms
                        .is_some_and(|deadline| now_ms >= deadline);
                    if expired {
                        removed_instances.push(instance_id.clone());
                    }
                    !expired
                });
                if instances.is_empty() {
                    self.browser_states.remove(&browser_id);
                }
            }
            for instance_id in removed_instances {
                if self.parked_site_context.as_ref().is_some_and(|parked| {
                    parked.browser_app_id == browser_id && parked.instance_id == instance_id
                }) {
                    self.parked_site_context = None;
                }
                if active_browser.as_deref() == Some(browser_id.as_str()) {
                    removed_for_active_browser = true;
                }
            }
        }

        let mut degraded_unknown_for_active = false;
        for (browser_id, instances) in &mut self.browser_states {
            for state in instances.values_mut() {
                if let Some(since) = state.unknown_focus_since_ms
                    && now_ms.saturating_sub(since) >= UNKNOWN_PAGE_FOCUS_TIMEOUT_MS
                {
                    state.unknown_focus_since_ms = None;
                    state.live.page_focused = Some(false);
                    state.live_changed_at_ms = now_ms;
                    if active_browser.as_deref() == Some(browser_id.as_str()) {
                        degraded_unknown_for_active = true;
                    }
                }
            }
        }

        let promoted_for_active_browser = self.promote_browser_resumes(now_ms);

        if let Some(resolving) = self.browser_resolving.as_ref()
            && now_ms >= resolving.deadline_ms
        {
            let resolving = self.browser_resolving.take().expect("checked Some");
            if !self.is_self_app_active()
                && self.current_physical_app_id() == Some(resolving.browser_app_id.as_str())
            {
                if let Some(visit) = self.current_visit.as_mut() {
                    visit.provisional = false;
                }
                let target_input = self
                    .resolve_effective_rule(&resolving.browser_app_id, &resolving.browser_app_id);
                if let Some(target_id) = target_input.as_deref() {
                    self.record_emitted_auto_switch(target_id, now_ms);
                }
                if let Some(visit) = self.current_visit.as_mut()
                    && visit.pending.is_none()
                    && !visit.settled
                {
                    visit.entry_input_id = target_input
                        .clone()
                        .or_else(|| self.current_input_id.clone());
                }
                outcome = Some(AppActivationOutcome {
                    target_input,
                    stats_recorded: false,
                });
            }
        }

        if outcome.is_none()
            && let Some(blur_deadline) = self.browser_blur_degrade_deadline
            && now_ms >= blur_deadline
        {
            self.browser_blur_degrade_deadline = None;
            if let Some(ref browser_id) = active_browser
                && self.active_instance_for_browser(browser_id, false).is_none()
                && self
                    .current_visit
                    .as_ref()
                    .is_some_and(|visit| is_site_key(&visit.target_key))
            {
                let parked_candidate = self.current_visit.as_ref().and_then(|visit| {
                    Some((
                        site_host_from_key(&visit.target_key)?,
                        visit.tab_id?,
                        visit.browser_instance_id.clone()?,
                    ))
                });
                let next = if let Some((prev_host, prev_tab_id, prev_instance_id)) = parked_candidate
                {
                    self.apply_browser_target_transition(
                        browser_id,
                        &prev_instance_id,
                        browser_id.clone(),
                        Some(prev_host),
                        Some(prev_tab_id),
                        Some(false),
                        now_ms,
                        false,
                    )
                } else {
                    self.parked_site_context = None;
                    self.apply_browser_target_transition(
                        browser_id,
                        "",
                        browser_id.clone(),
                        None,
                        None,
                        None,
                        now_ms,
                        false,
                    )
                };
                stats_recorded |= next.stats_recorded;
                outcome = Some(next);
            }
        }

        if outcome.is_none()
            && (removed_for_active_browser
                || degraded_unknown_for_active
                || promoted_for_active_browser)
            && let Some(ref browser_id) = active_browser
            && self.browser_resolving.is_none()
        {
            if let Some((active_instance_id, active_snap)) =
                self.active_instance_for_browser(browser_id, false)
            {
                let active_instance_id = active_instance_id.to_owned();
                let active_snap = active_snap.clone();
                if active_snap.page_focused.is_some() {
                    let (target_key, _, tab_id) =
                        Self::target_from_snapshot(browser_id, &active_snap);
                    let current_target_key = self
                        .current_visit
                        .as_ref()
                        .map(|visit| visit.target_key.as_str());
                    if removed_for_active_browser
                        || degraded_unknown_for_active
                        || current_target_key != Some(target_key.as_str())
                    {
                        let next = self.apply_browser_target_transition(
                            browser_id,
                            &active_instance_id,
                            target_key,
                            active_snap.host.clone(),
                            tab_id,
                            active_snap.page_focused,
                            now_ms,
                            false,
                        );
                        if next.target_input.is_some() || next.stats_recorded {
                            stats_recorded |= next.stats_recorded;
                            outcome = Some(next);
                        }
                    }
                }
            } else if (removed_for_active_browser || degraded_unknown_for_active)
                && self
                    .current_visit
                    .as_ref()
                    .is_some_and(|visit| is_site_key(&visit.target_key))
            {
                self.parked_site_context = None;
                let next = self.apply_browser_target_transition(
                    browser_id,
                    "",
                    browser_id.clone(),
                    None,
                    None,
                    None,
                    now_ms,
                    false,
                );
                stats_recorded |= next.stats_recorded;
                outcome = Some(next);
            }
        }

        if self.on_idle_tick(now_ms) {
            stats_recorded = true;
        }

        match outcome {
            Some(mut out) => {
                out.stats_recorded |= stats_recorded;
                Some(out)
            }
            None if stats_recorded => Some(AppActivationOutcome {
                target_input: None,
                stats_recorded: true,
            }),
            None => None,
        }
    }

    pub fn on_idle_tick(&mut self, now_ms: u64) -> bool {
        if self.is_self_app_active() {
            return false;
        }
        let should_settle = self
            .current_visit
            .as_ref()
            .is_some_and(|visit| {
                let active_now_ms = visit.active_now_ms(now_ms);
                visit.pending.as_ref().is_some_and(|pending| {
                    pending.is_idle_settleable()
                        && active_now_ms.saturating_sub(pending.last_activity_ms)
                            >= VISIT_IDLE_SETTLE_MS
                })
            });
        if should_settle {
            self.settle_current_visit(now_ms, false)
        } else {
            false
        }
    }

    pub fn current_input_id(&self) -> Option<&str> {
        self.current_input_id.as_deref()
    }

    fn refresh_app_metadata(&mut self, app: &AppEntry) {
        if let Some(existing) = self.config.apps.get_mut(&app.id) {
            if !app.name.trim().is_empty() && existing.name != app.name {
                existing.name = app.name.clone();
            }
            if normalized_icon_uri(existing.icon_uri.as_deref()).is_none()
                && let Some(icon_uri) = normalized_icon_uri(app.icon_uri.as_deref())
            {
                existing.icon_uri = Some(icon_uri);
            }
        }
    }

    #[cfg(test)]
    pub fn on_app_activated(&mut self, app: AppEntry, now_ms: u64) -> AppActivationOutcome {
        self.on_app_activated_with_observed_input(app, None, now_ms)
    }

    pub fn on_app_activated_with_observed_input(
        &mut self,
        app: AppEntry,
        observed_input_id: Option<String>,
        now_ms: u64,
    ) -> AppActivationOutcome {
        if app.id.trim().is_empty() {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }
        self.promote_browser_resumes(now_ms);
        if self.self_app_id.as_deref() == Some(app.id.as_str()) {
            if self.self_app_entered_at_ms.is_none() {
                self.self_app_entered_at_ms = Some(now_ms);
                self.self_app_modified_rule_keys.clear();
                self.browser_resolving = None;
                self.browser_blur_degrade_deadline = None;
                if self.current_visit.is_some() {
                    self.bump_revision();
                }
            }
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        let observed_input = observed_input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let same_as_current = self
            .current_visit
            .as_ref()
            .is_some_and(|visit| visit.physical_app.id == app.id);

        if same_as_current
            && let Some(self_entered_at) = self.self_app_entered_at_ms.take()
        {
            self.refresh_app_metadata(&app);
            let modified_keys = std::mem::take(&mut self.self_app_modified_rule_keys);
            let pause_ms = now_ms.saturating_sub(self_entered_at);

            if self.browser_states.contains_key(&app.id) {
                let (resolved_instance_id, resolved_target, resolved_tab_id) = self
                    .active_instance_for_browser(&app.id, true)
                    .map(|(inst_id, snap)| {
                        let (target_key, _, tab_id) = Self::target_from_snapshot(&app.id, snap);
                        (Some(inst_id.to_owned()), target_key, tab_id)
                    })
                    .unwrap_or_else(|| (None, app.id.clone(), None));
                let current_target_key = self
                    .current_visit
                    .as_ref()
                    .map(|visit| visit.target_key.clone())
                    .unwrap_or_else(|| app.id.clone());
                if resolved_target != current_target_key {
                    let stats_recorded = self.settle_current_visit(self_entered_at, true);
                    let target_input = self.resolve_effective_rule(&resolved_target, &app.id);
                    if let Some(target_id) = target_input.as_deref() {
                        self.record_emitted_auto_switch(target_id, now_ms);
                    }
                    if target_input.is_none() && observed_input.is_some() {
                        self.update_current_input_id(observed_input.clone());
                    }
                    let entry_input_id = target_input
                        .clone()
                        .or(observed_input)
                        .or_else(|| self.current_input_id.clone());
                    let browser_instance_id = is_site_key(&resolved_target)
                        .then_some(resolved_instance_id)
                        .flatten();
                    self.current_visit = Some(AppVisit {
                        physical_app: app,
                        target_key: resolved_target,
                        tab_id: resolved_tab_id,
                        browser_instance_id,
                        provisional: false,
                        entered_at_ms: now_ms,
                        paused_ms: 0,
                        entry_input_id,
                        settled: false,
                        pending: None,
                    });
                    self.bump_revision();
                    return AppActivationOutcome {
                        target_input,
                        stats_recorded,
                    };
                }
                let target_rule_modified = modified_keys.iter().any(|key| {
                    Self::rule_key_affects_target(key, &current_target_key, &app.id)
                });
                let target_input = if target_rule_modified {
                    self.resolve_effective_rule(&current_target_key, &app.id)
                } else {
                    None
                };
                if target_input.is_none() && observed_input.is_some() {
                    self.update_current_input_id(observed_input.clone());
                }
                let effective_return_input = target_input
                    .clone()
                    .or(observed_input)
                    .or_else(|| self.current_input_id.clone());
                let stats_recorded = self.reconcile_visit_external_input(
                    effective_return_input.as_deref(),
                    self_entered_at,
                );
                if let Some(visit) = self.current_visit.as_mut() {
                    if !app.name.trim().is_empty() && visit.physical_app.name != app.name {
                        visit.physical_app.name = app.name;
                    }
                    if normalized_icon_uri(visit.physical_app.icon_uri.as_deref()).is_none()
                        && let Some(icon_uri) = normalized_icon_uri(app.icon_uri.as_deref())
                    {
                        visit.physical_app.icon_uri = Some(icon_uri);
                    }
                    visit.paused_ms = visit.paused_ms.saturating_add(pause_ms);
                }
                if let Some(target_id) = target_input.as_deref() {
                    self.record_emitted_auto_switch(target_id, now_ms);
                }
                self.bump_revision();
                return AppActivationOutcome {
                    target_input,
                    stats_recorded,
                };
            }

            let target_input = self.resolve_effective_rule(&app.id, &app.id);
            if target_input.is_none() && observed_input.is_some() {
                self.update_current_input_id(observed_input.clone());
            }
            let effective_return_input = target_input
                .clone()
                .or(observed_input)
                .or_else(|| self.current_input_id.clone());
            let stats_recorded = self.reconcile_visit_external_input(
                effective_return_input.as_deref(),
                self_entered_at,
            );
            if let Some(visit) = self.current_visit.as_mut() {
                if !app.name.trim().is_empty() && visit.physical_app.name != app.name {
                    visit.physical_app.name = app.name;
                }
                if normalized_icon_uri(visit.physical_app.icon_uri.as_deref()).is_none()
                    && let Some(icon_uri) = normalized_icon_uri(app.icon_uri.as_deref())
                {
                    visit.physical_app.icon_uri = Some(icon_uri);
                }
                visit.paused_ms = visit.paused_ms.saturating_add(pause_ms);
            }
            if let Some(target_id) = target_input.as_deref() {
                self.record_emitted_auto_switch(target_id, now_ms);
            }
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded,
            };
        }

        let leave_ms = self.self_app_entered_at_ms.take().unwrap_or(now_ms);
        self.self_app_modified_rule_keys.clear();
        if same_as_current {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        self.browser_resolving = None;
        self.browser_blur_degrade_deadline = None;
        self.parked_site_context = None;
        let prev_visit_entered_at_ms = self
            .current_visit
            .as_ref()
            .map(|visit| visit.entered_at_ms)
            .unwrap_or(0);

        let stats_recorded = self.settle_current_visit(leave_ms, true);
        self.refresh_app_metadata(&app);

        if self.browser_states.contains_key(&app.id) {
            if let Some((fresh_inst_id, fresh_snap)) =
                self.fresh_pre_activation_instance(&app.id, prev_visit_entered_at_ms, now_ms)
            {
                let fresh_inst_id = fresh_inst_id.to_owned();
                let fresh_snap = fresh_snap.clone();
                if fresh_snap.page_focused.is_none() {
                    if observed_input.is_some() {
                        self.update_current_input_id(observed_input.clone());
                    }
                    let entry_input_id =
                        observed_input.or_else(|| self.current_input_id.clone());
                    self.current_visit = Some(AppVisit {
                        physical_app: app.clone(),
                        target_key: app.id,
                        tab_id: None,
                        browser_instance_id: None,
                        provisional: false,
                        entered_at_ms: now_ms,
                        paused_ms: 0,
                        entry_input_id,
                        settled: false,
                        pending: None,
                    });
                    self.bump_revision();
                    return AppActivationOutcome {
                        target_input: None,
                        stats_recorded,
                    };
                }
                let (target_key, _, tab_id) = Self::target_from_snapshot(&app.id, &fresh_snap);
                let target_input = self.resolve_effective_rule(&target_key, &app.id);
                if let Some(target_id) = target_input.as_deref() {
                    self.record_emitted_auto_switch(target_id, now_ms);
                }
                if target_input.is_none() && observed_input.is_some() {
                    self.update_current_input_id(observed_input.clone());
                }
                let entry_input_id = target_input
                    .clone()
                    .or(observed_input)
                    .or_else(|| self.current_input_id.clone());
                let browser_instance_id = is_site_key(&target_key).then_some(fresh_inst_id);
                self.current_visit = Some(AppVisit {
                    physical_app: app,
                    target_key,
                    tab_id,
                    browser_instance_id,
                    provisional: false,
                    entered_at_ms: now_ms,
                    paused_ms: 0,
                    entry_input_id,
                    settled: false,
                    pending: None,
                });
                self.bump_revision();
                return AppActivationOutcome {
                    target_input,
                    stats_recorded,
                };
            }
            let (instance_count, window_count) = self.total_browser_windows(&app.id);
            if instance_count > 1 || window_count > 1 {
                if observed_input.is_some() {
                    self.update_current_input_id(observed_input.clone());
                }
                self.browser_resolving = Some(BrowserResolvingState {
                    browser_app_id: app.id.clone(),
                    activated_at_ms: now_ms,
                    deadline_ms: now_ms.saturating_add(BROWSER_RESOLVING_TIMEOUT_MS),
                });
                let target_key = app.id.clone();
                self.current_visit = Some(AppVisit {
                    physical_app: app,
                    target_key,
                    tab_id: None,
                    browser_instance_id: None,
                    provisional: true,
                    entered_at_ms: now_ms,
                    paused_ms: 0,
                    entry_input_id: observed_input.or_else(|| self.current_input_id.clone()),
                    settled: false,
                    pending: None,
                });
                self.bump_revision();
                return AppActivationOutcome {
                    target_input: None,
                    stats_recorded,
                };
            }
            let (active_instance_id, target_key, tab_id) = self
                .active_instance_for_browser(&app.id, true)
                .map(|(inst_id, snap)| {
                    let (key, _, tab_id) = Self::target_from_snapshot(&app.id, snap);
                    (Some(inst_id.to_owned()), key, tab_id)
                })
                .unwrap_or_else(|| (None, app.id.clone(), None));
            let target_input = self.resolve_effective_rule(&target_key, &app.id);
            if let Some(target_id) = target_input.as_deref() {
                self.record_emitted_auto_switch(target_id, now_ms);
            }
            if target_input.is_none() && observed_input.is_some() {
                self.update_current_input_id(observed_input.clone());
            }
            let entry_input_id = target_input
                .clone()
                .or(observed_input)
                .or_else(|| self.current_input_id.clone());
            let browser_instance_id = is_site_key(&target_key)
                .then_some(active_instance_id)
                .flatten();
            self.current_visit = Some(AppVisit {
                physical_app: app,
                target_key,
                tab_id,
                browser_instance_id,
                provisional: false,
                entered_at_ms: now_ms,
                paused_ms: 0,
                entry_input_id,
                settled: false,
                pending: None,
            });
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded,
            };
        }

        let target_input = self.resolve_effective_rule(&app.id, &app.id);
        if let Some(target_id) = target_input.as_deref() {
            self.record_emitted_auto_switch(target_id, now_ms);
        }
        if target_input.is_none() && observed_input.is_some() {
            self.update_current_input_id(observed_input.clone());
        }
        let entry_input_id = target_input
            .clone()
            .or(observed_input)
            .or_else(|| self.current_input_id.clone());

        let target_key = app.id.clone();
        self.current_visit = Some(AppVisit {
            physical_app: app,
            target_key,
            tab_id: None,
            browser_instance_id: None,
            provisional: false,
            entered_at_ms: now_ms,
            paused_ms: 0,
            entry_input_id,
            settled: false,
            pending: None,
        });
        self.bump_revision();
        AppActivationOutcome {
            target_input,
            stats_recorded,
        }
    }

    pub fn on_input_source_changed(&mut self, input_id: Option<String>, now_ms: u64) -> bool {
        self.prune_expired_auto_switches(now_ms);
        let new_id = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        if self.is_self_app_active() {
            self.update_current_input_id(new_id);
            return false;
        }
        let Some(new_id) = new_id else {
            self.update_current_input_id(None);
            return false;
        };

        if let Some(match_index) = self
            .recent_auto_switches
            .iter()
            .position(|entry| entry.target_input_id == new_id)
        {
            let matched_seq = self.recent_auto_switches[match_index].seq;
            let is_latest = self
                .recent_auto_switches
                .iter()
                .all(|entry| entry.seq <= matched_seq);
            self.recent_auto_switches
                .retain(|entry| entry.seq > matched_seq);
            if self
                .last_emitted_auto_switch_seq
                .is_some_and(|seq| seq <= matched_seq)
            {
                self.last_emitted_auto_switch_seq = None;
            }
            if is_latest {
                self.update_current_input_id(Some(new_id.clone()));
                if let Some(visit) = self.current_visit.as_mut()
                    && !visit.settled
                {
                    if visit.pending.is_none() {
                        visit.entry_input_id = Some(new_id);
                    } else if let Some(pending) = visit.pending.as_mut()
                        && !pending.explicit
                        && pending.input_id != new_id
                    {
                        pending.input_id = new_id;
                    }
                }
            }
            return false;
        }

        let previous_input_id = self.current_input_id.clone();
        self.update_current_input_id(Some(new_id.clone()));

        if self.browser_resolving.is_some() {
            self.browser_resolving = None;
            if let Some(visit) = self.current_visit.as_mut() {
                visit.provisional = false;
            }
        }
        if self
            .current_visit
            .as_ref()
            .is_none_or(|visit| visit.settled)
        {
            return false;
        }

        if previous_input_id.is_none()
            && let Some(visit) = self.current_visit.as_mut()
            && visit.entry_input_id.is_none()
            && visit.pending.is_none()
        {
            visit.entry_input_id = Some(new_id);
            return false;
        }

        let unchanged = previous_input_id.as_deref() == Some(new_id.as_str())
            && self
                .current_visit
                .as_ref()
                .and_then(|visit| visit.pending.as_ref())
                .is_none_or(|pending| pending.input_id == new_id);
        if unchanged {
            return false;
        }

        let pending_is_stale = self
            .current_visit
            .as_ref()
            .is_some_and(|visit| {
                let active_now_ms = visit.active_now_ms(now_ms);
                visit.pending.as_ref().is_some_and(|pending| {
                    pending.is_idle_settleable()
                        && active_now_ms.saturating_sub(pending.last_activity_ms)
                            >= VISIT_IDLE_SETTLE_MS
                })
            });
        if pending_is_stale {
            let stats_recorded = self.settle_current_visit(now_ms, false);
            if self
                .current_visit
                .as_ref()
                .is_none_or(|visit| visit.settled)
            {
                return stats_recorded;
            }
        }

        let Some(visit) = self.current_visit.as_mut() else {
            return false;
        };
        let active_now_ms = visit.active_now_ms(now_ms);
        let typed_any_char = visit
            .pending
            .as_ref()
            .is_some_and(|pending| pending.typed_any_char);
        if typed_any_char {
            let same_pending_input = visit
                .pending
                .as_ref()
                .is_some_and(|pending| pending.input_id == new_id);
            if !same_pending_input {
                visit.pending = Some(PendingPreference {
                    input_id: new_id,
                    explicit: true,
                    char_count: 0,
                    typed_any_char: true,
                    early_switch: false,
                    last_activity_ms: active_now_ms,
                    last_manual_switch_ms: Some(active_now_ms),
                });
            }
            return false;
        }

        if visit.entry_input_id.as_deref() == Some(new_id.as_str()) {
            visit.pending = None;
            return false;
        }
        let is_early = visit
            .pending
            .as_ref()
            .is_some_and(|pending| pending.early_switch)
            || active_now_ms.saturating_sub(visit.entered_at_ms) <= EARLY_SWITCH_WINDOW_MS;
        visit.pending = Some(PendingPreference {
            input_id: new_id,
            explicit: true,
            char_count: 0,
            typed_any_char: false,
            early_switch: is_early,
            last_activity_ms: active_now_ms,
            last_manual_switch_ms: Some(active_now_ms),
        });
        false
    }

    pub fn on_key_event(
        &mut self,
        key: KeyEventInfo,
        observed_input_id: Option<&str>,
        now_ms: u64,
    ) -> bool {
        if !key.is_real_char_input() || self.is_self_app_active() {
            return false;
        }
        self.prune_expired_auto_switches(now_ms);
        if self.browser_resolving.is_some() {
            self.browser_resolving = None;
            if let Some(visit) = self.current_visit.as_mut() {
                visit.provisional = false;
            }
        }
        let trimmed_observed = observed_input_id
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if self
            .current_visit
            .as_ref()
            .is_none_or(|visit| visit.settled)
        {
            if let Some(observed) = trimmed_observed {
                self.update_current_input_id(Some(observed.to_owned()));
            }
            return false;
        };

        if let Some(observed) = trimmed_observed
            && self.current_input_id.as_deref() != Some(observed)
        {
            let recorded = self.on_input_source_changed(Some(observed.to_owned()), now_ms);
            if self
                .current_visit
                .as_ref()
                .is_none_or(|visit| visit.settled)
            {
                return recorded;
            }
        }

        let input_id = trimmed_observed
            .or_else(|| self.active_auto_switch_target(now_ms))
            .or(self.current_input_id.as_deref())
            .map(str::to_owned);
        let Some(input_id) = input_id else {
            return false;
        };

        let pending_is_stale = self
            .current_visit
            .as_ref()
            .is_some_and(|visit| {
                let active_now_ms = visit.active_now_ms(now_ms);
                visit.pending.as_ref().is_some_and(|pending| {
                    pending.is_idle_settleable()
                        && active_now_ms.saturating_sub(pending.last_activity_ms)
                            >= VISIT_IDLE_SETTLE_MS
                })
            });
        if pending_is_stale {
            let recorded = self.settle_current_visit(now_ms, false);
            if self
                .current_visit
                .as_ref()
                .is_none_or(|visit| visit.settled)
            {
                return recorded;
            }
        }

        let should_lock_in = {
            let Some(visit) = self.current_visit.as_mut() else {
                return false;
            };
            let active_now_ms = visit.active_now_ms(now_ms);
            let is_site = is_site_key(&visit.target_key);
            match visit.pending.as_mut() {
                Some(pending) if pending.input_id == input_id => {
                    pending.char_count = pending.char_count.saturating_add(1);
                    pending.typed_any_char = true;
                    pending.last_activity_ms = active_now_ms;
                }
                Some(_) | None => {
                    if is_site {
                        return false;
                    }
                    visit.pending = Some(PendingPreference {
                        input_id,
                        explicit: false,
                        char_count: 1,
                        typed_any_char: true,
                        early_switch: false,
                        last_activity_ms: active_now_ms,
                        last_manual_switch_ms: None,
                    });
                }
            }
            visit
                .pending
                .as_ref()
                .is_some_and(|pending| pending.char_count >= VISIT_SETTLE_CHARS)
        };

        if should_lock_in {
            return self.settle_current_visit(now_ms, false);
        }
        false
    }

    fn settle_current_visit(&mut self, now_ms: u64, is_leaving: bool) -> bool {
        let Some((target_key, physical_app, pending, active_now_ms)) =
            self.current_visit.as_mut().and_then(|visit| {
                if visit.settled || visit.provisional {
                    return None;
                }
                let active_now_ms = visit.active_now_ms(now_ms);
                let pending = visit.pending.take()?;
                Some((
                    visit.target_key.clone(),
                    visit.physical_app.clone(),
                    pending,
                    active_now_ms,
                ))
            })
        else {
            return false;
        };

        let is_site = is_site_key(&target_key);
        if is_site && !pending.explicit {
            return false;
        }

        let qualifies = if pending.explicit {
            if pending.typed_any_char {
                true
            } else if pending.early_switch {
                if is_leaving {
                    pending.last_manual_switch_ms.is_some_and(|switched_at| {
                        active_now_ms.saturating_sub(switched_at) >= PRE_LEAVE_SWITCH_GUARD_MS
                    })
                } else {
                    true
                }
            } else {
                false
            }
        } else {
            pending.char_count >= IMPLICIT_MIN_CHARS
        };

        if !qualifies {
            return false;
        }

        if let Some(visit) = self.current_visit.as_mut() {
            visit.settled = true;
        }

        let previous_recommended = self
            .recommended_input_for(&target_key)
            .map(|(input_id, _)| input_id);
        let was_unseen = !self.config.apps.contains_key(&target_key);
        let had_no_samples = self
            .config
            .stats
            .get(&target_key)
            .is_none_or(|stats| stats.total == 0);

        let config_app = if is_site {
            let host = site_host_from_key(&target_key).unwrap_or_else(|| {
                target_key
                    .strip_prefix(SITE_KEY_PREFIX)
                    .unwrap_or(&target_key)
                    .to_owned()
            });
            AppEntry {
                id: target_key.clone(),
                name: host,
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            }
        } else {
            let mut app = physical_app.clone();
            app.is_running = false;
            app
        };
        self.config
            .apps
            .entry(target_key.clone())
            .or_insert(config_app);
        let stats = self.config.stats.entry(target_key.clone()).or_default();
        stats.record_preference(&pending.input_id, pending.explicit, now_ms);
        if is_site {
            stats.last_browser_app_id = Some(physical_app.id);
            self.config.normalize_at(now_ms);
        }

        let next_recommended = self
            .recommended_input_for(&target_key)
            .map(|(input_id, _)| input_id);
        if previous_recommended != next_recommended || was_unseen || had_no_samples {
            self.bump_revision();
        }
        true
    }

    fn leading_input_for(&self, app_id: &str) -> Option<(String, u32, u32)> {
        let stats = self.config.stats.get(app_id)?;
        let counts = stats.counts();
        if counts.is_empty() {
            return None;
        }

        let known_counts: BTreeMap<String, u32> = if self.input_sources.is_empty() {
            BTreeMap::new()
        } else {
            counts
                .iter()
                .filter(|(input_id, count)| {
                    **count > 0
                        && self
                            .input_sources
                            .iter()
                            .any(|source| source.id == **input_id)
                })
                .map(|(input_id, count)| (input_id.clone(), *count))
                .collect()
        };
        let candidates = if known_counts.is_empty() {
            counts
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .collect::<BTreeMap<_, _>>()
        } else {
            known_counts
        };
        if candidates.is_empty() {
            return None;
        }

        let considered_total: u32 = candidates.values().copied().sum();
        let (best_id, best_count) = candidates
            .into_iter()
            .max_by(|(id_a, count_a), (id_b, count_b)| {
                count_a.cmp(count_b).then_with(|| id_b.cmp(id_a))
            })?;

        Some((best_id, best_count, considered_total))
    }

    fn apply_rule_and_reset_if_conflicting(&mut self, app_id: &str, new_input_id: String) {
        let leading_conflicts = self
            .leading_input_for(app_id)
            .is_some_and(|(best_id, _, _)| best_id != new_input_id);
        let streak_conflicts = self
            .config
            .stats
            .get(app_id)
            .and_then(InputPreferenceStats::trailing_explicit_streak)
            .is_some_and(|(streak_id, _)| streak_id != new_input_id);
        self.config.rules.insert(app_id.to_owned(), new_input_id);
        if leading_conflicts || streak_conflicts {
            self.reset_stats_window(app_id);
        }
    }

    fn clear_pending_for_app(&mut self, app_id: &str) {
        if let Some(visit) = self.current_visit.as_mut()
            && visit.target_key == app_id
        {
            visit.pending = None;
        }
    }

    pub fn recommended_input_for(&self, app_id: &str) -> Option<(String, u32)> {
        let site_fallback = site_host_from_key(app_id).and_then(|host| {
            let browser_id = self
                .config
                .stats
                .get(app_id)
                .and_then(|stats| stats.last_browser_app_id.as_deref());
            self.resolve_fallback_rule_for_site(&host, browser_id)
        });

        if let Some(configured_id) = self.config.rules.get(app_id) {
            if let Some(stats) = self.config.stats.get(app_id)
                && let Some((streak_id, streak_len)) = stats.trailing_explicit_streak()
                && streak_id != *configured_id
                && streak_len >= HABIT_OVERRIDE_STREAK_MIN
                && (self.input_sources.is_empty()
                    || self
                        .input_sources
                        .iter()
                        .any(|source| source.id == streak_id))
            {
                let count = stats
                    .counts()
                    .get(&streak_id)
                    .copied()
                    .unwrap_or(streak_len);
                return Some((streak_id, count));
            }

            let (best_id, best_count, considered_total) = self.leading_input_for(app_id)?;
            if &best_id == configured_id
                || considered_total < HABIT_CHANGE_MIN_SAMPLES
                || best_count.saturating_mul(HABIT_CHANGE_RATIO_DEN)
                    < considered_total.saturating_mul(HABIT_CHANGE_RATIO_NUM)
            {
                return None;
            }
            return Some((best_id, best_count));
        }

        if let Some(fallback_id) = site_fallback.as_deref() {
            if let Some(stats) = self.config.stats.get(app_id)
                && let Some((streak_id, streak_len)) = stats.trailing_explicit_streak()
                && streak_id != fallback_id
                && streak_len >= HABIT_OVERRIDE_STREAK_MIN
                && (self.input_sources.is_empty()
                    || self
                        .input_sources
                        .iter()
                        .any(|source| source.id == streak_id))
            {
                let count = stats
                    .counts()
                    .get(&streak_id)
                    .copied()
                    .unwrap_or(streak_len);
                return Some((streak_id, count));
            }
            let (best_id, best_count, considered_total) = self.leading_input_for(app_id)?;
            if best_id == fallback_id {
                return None;
            }
            return if considered_total >= UNCONFIGURED_MIN_SAMPLES
                && best_count > 0
                && best_count.saturating_mul(UNCONFIGURED_RATIO_DEN)
                    >= considered_total.saturating_mul(UNCONFIGURED_RATIO_NUM)
            {
                Some((best_id, best_count))
            } else {
                None
            };
        }

        let (best_id, best_count, considered_total) = self.leading_input_for(app_id)?;
        if considered_total >= UNCONFIGURED_MIN_SAMPLES
            && best_count > 0
            && best_count.saturating_mul(UNCONFIGURED_RATIO_DEN)
                >= considered_total.saturating_mul(UNCONFIGURED_RATIO_NUM)
        {
            Some((best_id, best_count))
        } else {
            None
        }
    }

    pub fn apply_recommended_all(&mut self) -> ActionResult {
        let mut to_apply: Vec<(String, String)> = Vec::new();
        let mut skipped_existing = 0usize;

        let app_ids: Vec<String> = self.config.stats.keys().cloned().collect();
        for app_id in app_ids {
            if is_site_key(&app_id) {
                continue;
            }
            if self.config.rules.contains_key(&app_id) {
                skipped_existing += 1;
                continue;
            }
            if let Some((input_id, _)) = self.recommended_input_for(&app_id) {
                to_apply.push((app_id, input_id));
            }
        }

        if to_apply.is_empty() {
            return ActionResult {
                updated: 0,
                skipped_existing,
                message: "No unconfigured apps to apply".to_owned(),
                can_undo: self.undo_state.is_some(),
            };
        }

        let applied = to_apply.len();
        let description = if skipped_existing > 0 {
            format!(
                "Applied to {} {}, kept {} existing",
                applied,
                app_word(applied),
                skipped_existing
            )
        } else {
            format!("Applied to {} {}", applied, app_word(applied))
        };
        let affected_ids: Vec<String> = to_apply.iter().map(|(app_id, _)| app_id.clone()).collect();
        self.save_undo(&description, &affected_ids);

        for (app_id, input_id) in &to_apply {
            self.config.rules.insert(app_id.clone(), input_id.clone());
            self.note_rule_mutated(app_id);
            self.clear_pending_for_app(app_id);
            self.record_rule_revision(app_id, Some(input_id.clone()));
        }
        self.bump_revision();

        ActionResult {
            updated: to_apply.len(),
            skipped_existing,
            message: description,
            can_undo: true,
        }
    }

    pub fn apply_recommended_sites(&mut self) -> ActionResult {
        let mut to_apply: Vec<(String, String)> = Vec::new();
        let mut skipped_existing = 0usize;

        let site_ids: Vec<String> = self
            .config
            .stats
            .keys()
            .filter(|id| is_site_key(id))
            .cloned()
            .collect();
        for site_id in site_ids {
            if self.config.rules.contains_key(&site_id) {
                skipped_existing += 1;
                continue;
            }
            if let Some((input_id, _)) = self.recommended_input_for(&site_id) {
                to_apply.push((site_id, input_id));
            }
        }

        if to_apply.is_empty() {
            return ActionResult {
                updated: 0,
                skipped_existing,
                message: "No unconfigured sites to apply".to_owned(),
                can_undo: self.undo_state.is_some(),
            };
        }

        let applied = to_apply.len();
        let description = if skipped_existing > 0 {
            format!(
                "Applied to {} {}, kept {} existing",
                applied,
                site_word(applied),
                skipped_existing
            )
        } else {
            format!("Applied to {} {}", applied, site_word(applied))
        };
        let affected_ids: Vec<String> = to_apply.iter().map(|(id, _)| id.clone()).collect();
        self.save_undo(&description, &affected_ids);

        for (site_id, input_id) in &to_apply {
            self.config.rules.insert(site_id.clone(), input_id.clone());
            self.note_rule_mutated(site_id);
            self.clear_pending_for_app(site_id);
            self.record_rule_revision(site_id, Some(input_id.clone()));
        }
        self.bump_revision();

        ActionResult {
            updated: to_apply.len(),
            skipped_existing,
            message: description,
            can_undo: true,
        }
    }

    pub fn set_rule(&mut self, app_id: &str, input_id: Option<String>) -> ActionResult {
        let Some(canonical_id) = Self::normalize_rule_key(app_id) else {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: String::new(),
                can_undo: self.undo_state.is_some(),
            };
        };
        let app_id = canonical_id.as_str();
        let normalized = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        let existing = self.config.rules.get(app_id).cloned();
        if existing == normalized {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: String::new(),
                can_undo: self.undo_state.is_some(),
            };
        }

        let app_name = self
            .canonical_target_name(app_id);

        let description = match &normalized {
            Some(_) => format!("Updated default input for {app_name}"),
            None => format!("Cleared default input for {app_name}"),
        };
        self.save_undo(&description, &[app_id.to_owned()]);

        match normalized {
            Some(value) => {
                let entry = self.resolve_config_entry(app_id, &app_name);
                self.config
                    .apps
                    .entry(app_id.to_owned())
                    .or_insert(entry);
                self.apply_rule_and_reset_if_conflicting(app_id, value.clone());
                self.record_rule_revision(app_id, Some(value));
            }
            None => {
                self.config.rules.remove(app_id);
                if is_site_key(app_id) && !self.config.stats.contains_key(app_id) {
                    self.config.apps.remove(app_id);
                }
                self.record_rule_revision(app_id, None);
            }
        }
        self.note_rule_mutated(app_id);
        self.clear_pending_for_app(app_id);
        self.bump_revision();

        ActionResult {
            updated: 1,
            skipped_existing: 0,
            message: description,
            can_undo: true,
        }
    }

    pub fn batch_set_rule(&mut self, app_ids: &[String], input_id: Option<String>) -> ActionResult {
        let normalized = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        let mut seen = BTreeSet::new();
        let changed_ids: Vec<String> = app_ids
            .iter()
            .filter_map(|raw| Self::normalize_rule_key(raw))
            .filter(|app_id| seen.insert(app_id.clone()))
            .filter(|app_id| self.config.rules.get(app_id) != normalized.as_ref())
            .collect();

        if changed_ids.is_empty() {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "No app rules changed".to_owned(),
                can_undo: self.undo_state.is_some(),
            };
        }

        let changed_count = changed_ids.len();
        let description = match &normalized {
            Some(_) => format!("Updated {} {}", changed_count, app_word(changed_count)),
            None => format!("Cleared {} {}", changed_count, app_word(changed_count)),
        };
        self.save_undo(&description, &changed_ids);

        for app_id in &changed_ids {
            match &normalized {
                Some(value) => {
                    let app_name = self.canonical_target_name(app_id);
                    let entry = self.resolve_config_entry(app_id, &app_name);
                    self.config
                        .apps
                        .entry(app_id.clone())
                        .or_insert(entry);
                    self.apply_rule_and_reset_if_conflicting(app_id, value.clone());
                    self.record_rule_revision(app_id, Some(value.clone()));
                }
                None => {
                    self.config.rules.remove(app_id);
                    if is_site_key(app_id) && !self.config.stats.contains_key(app_id) {
                        self.config.apps.remove(app_id);
                    }
                    self.record_rule_revision(app_id, None);
                }
            }
            self.note_rule_mutated(app_id);
            self.clear_pending_for_app(app_id);
        }
        self.bump_revision();

        ActionResult {
            updated: changed_ids.len(),
            skipped_existing: 0,
            message: description,
            can_undo: true,
        }
    }

    pub fn add_app(&mut self, app: AppEntry, initial_input_id: Option<String>) -> ActionResult {
        let raw_id = app.id.trim();
        let app_id = if is_site_key(raw_id) {
            match site_host_from_key(raw_id) {
                Some(host) => format!("{SITE_KEY_PREFIX}{host}"),
                None => {
                    return ActionResult {
                        updated: 0,
                        skipped_existing: 0,
                        message: "Invalid site domain".to_owned(),
                        can_undo: self.undo_state.is_some(),
                    };
                }
            }
        } else {
            raw_id.to_owned()
        };
        if app_id.is_empty() {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "App ID cannot be empty".to_owned(),
                can_undo: self.undo_state.is_some(),
            };
        }
        let app_name = if let Some(host) = site_host_from_key(&app_id) {
            host
        } else if app.name.trim().is_empty() {
            app_id.clone()
        } else {
            app.name.trim().to_owned()
        };
        let normalized_input = initial_input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        let already_present = self.config.apps.contains_key(&app_id)
            || self.discovered_apps.contains_key(&app_id);
        let will_set_rule = normalized_input.is_some()
            && self.config.rules.get(&app_id) != normalized_input.as_ref();

        if already_present && !will_set_rule {
            return ActionResult {
                updated: 0,
                skipped_existing: 1,
                message: format!("{app_name} is already listed"),
                can_undo: self.undo_state.is_some(),
            };
        }

        let description = format!("Added {app_name}");
        self.save_undo(&description, std::slice::from_ref(&app_id));

        let mut entry = app;
        entry.id = app_id.clone();
        entry.name = app_name;
        entry.is_running = false;
        if let Some(discovered) = self.discovered_apps.get(&app_id) {
            merge_app_entry(&mut entry, discovered);
            entry.is_running = false;
        }
        self.config.apps.insert(app_id.clone(), entry);
        if let Some(input_id) = normalized_input {
            self.apply_rule_and_reset_if_conflicting(&app_id, input_id.clone());
            self.note_rule_mutated(&app_id);
            self.clear_pending_for_app(&app_id);
            self.record_rule_revision(&app_id, Some(input_id));
        }
        self.bump_revision();

        ActionResult {
            updated: 1,
            skipped_existing: 0,
            message: description,
            can_undo: true,
        }
    }

    pub fn undo(&mut self) -> ActionResult {
        let Some(undo) = self.undo_state.take() else {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Nothing to undo".to_owned(),
                can_undo: false,
            };
        };
        for (app_id, snapshot) in undo.entries {
            let rule_changed = self.config.rules.get(&app_id) != snapshot.previous_rule.as_ref();
            match snapshot.previous_rule.clone() {
                Some(input_id) => {
                    self.config.rules.insert(app_id.clone(), input_id);
                }
                None => {
                    self.config.rules.remove(&app_id);
                }
            }
            match snapshot.previous_app {
                Some(app_entry) => {
                    self.config.apps.insert(app_id.clone(), app_entry);
                }
                None => {
                    self.config.apps.remove(&app_id);
                }
            }
            match snapshot.previous_stats {
                Some(stats) => {
                    self.config.stats.insert(app_id.clone(), stats);
                }
                None => {
                    self.config.stats.remove(&app_id);
                }
            }
            if rule_changed {
                self.note_rule_mutated(&app_id);
                self.record_rule_revision(&app_id, snapshot.previous_rule);
            }
        }
        self.prune_orphan_site_apps();
        self.bump_revision();
        ActionResult {
            updated: 1,
            skipped_existing: 0,
            message: format!("Undid: {}", undo.description),
            can_undo: false,
        }
    }

    pub fn snapshot(
        &self,
        permission: PermissionStatus,
        listener_running: bool,
        sync_runtime: SyncRuntimeState,
        last_synced_ms: Option<u64>,
        last_sync_error: Option<String>,
        secrets_present: SyncSecretsPresence,
    ) -> AppSnapshot {
        let permission_platform = permission.platform.clone();
        let active_app_id = if self.is_self_app_active() {
            None
        } else {
            self.current_visit
                .as_ref()
                .map(|visit| visit.target_key.as_str())
        };

        let mut merged_apps = self.discovered_apps.clone();
        for app in self.config.apps.values() {
            match merged_apps.entry(app.id.clone()) {
                Entry::Vacant(entry) => {
                    let mut configured = app.clone();
                    configured.is_running = false;
                    configured.icon_uri = normalized_icon_uri(configured.icon_uri.as_deref());
                    entry.insert(configured);
                }
                Entry::Occupied(mut entry) => {
                    let discovered_running = entry.get().is_running;
                    let discovered_icon = normalized_icon_uri(entry.get().icon_uri.as_deref());
                    let configured_icon = normalized_icon_uri(app.icon_uri.as_deref());
                    merge_app_entry(entry.get_mut(), app);
                    entry.get_mut().is_running = discovered_running;
                    entry.get_mut().icon_uri = discovered_icon.or(configured_icon);
                }
            }
        }
        for app_id in self.config.rules.keys().chain(self.config.stats.keys()) {
            if !merged_apps.contains_key(app_id) {
                merged_apps.insert(
                    app_id.clone(),
                    AppEntry {
                        id: app_id.clone(),
                        name: site_host_from_key(app_id).unwrap_or_else(|| app_id.clone()),
                        use_count: 0,
                        last_used_ms: 0,
                        icon_uri: None,
                        is_running: false,
                    },
                );
            }
        }

        let mut rows_with_sort_keys: Vec<(AppRowSnapshot, u64, u64)> = merged_apps
            .into_values()
            .map(|entry| {
                let configured_input_id = self.config.rules.get(&entry.id).cloned();
                let recommended = self.recommended_input_for(&entry.id);
                let stats = self.config.stats.get(&entry.id);
                let total_samples = stats.map(|value| value.total).unwrap_or(0);
                let last_seen_ms = stats.map(|value| value.last_seen_ms).unwrap_or(0);
                let effective_last_used_ms = entry.last_used_ms.max(last_seen_ms);
                let is_site = is_site_key(&entry.id);
                let site_host = is_site.then(|| site_host_from_key(&entry.id)).flatten();
                let inherited_from = if is_site && configured_input_id.is_none() {
                    site_host.as_deref().and_then(|host| {
                        site_parent_hosts(host).into_iter().find(|parent| {
                            self.config
                                .rules
                                .contains_key(&format!("{SITE_KEY_PREFIX}{parent}"))
                        })
                    })
                } else {
                    None
                };
                let icon_uri = if is_site {
                    site_host
                        .as_deref()
                        .and_then(|host| self.site_icon_uri(host))
                        .or_else(|| normalized_icon_uri(entry.icon_uri.as_deref()))
                } else {
                    normalized_icon_uri(entry.icon_uri.as_deref())
                };
                let row = AppRowSnapshot {
                    id: entry.id.clone(),
                    name: if is_site {
                        site_host.unwrap_or_else(|| entry.name.clone())
                    } else {
                        entry.name.clone()
                    },
                    kind: if is_site {
                        TargetKind::Site
                    } else {
                        TargetKind::App
                    },
                    icon_uri,
                    configured_input_id,
                    recommended_input_id: recommended.as_ref().map(|(id, _)| id.clone()),
                    recommended_count: recommended.as_ref().map(|(_, count)| *count).unwrap_or(0),
                    use_count: entry.use_count,
                    total_samples,
                    last_seen_ms,
                    is_active: active_app_id == Some(entry.id.as_str()),
                    is_running: if is_site { false } else { entry.is_running },
                    inherited_from,
                };
                (row, effective_last_used_ms, entry.last_used_ms)
            })
            .collect();

        rows_with_sort_keys.sort_by(
            |(left, left_effective_last_used, left_entry_last_used),
             (right, right_effective_last_used, right_entry_last_used)| {
                let left_tier = row_tier(left);
                let right_tier = row_tier(right);
                let name_order = || {
                    left.name
                        .to_lowercase()
                        .cmp(&right.name.to_lowercase())
                        .then_with(|| left.id.cmp(&right.id))
                };
                left_tier.cmp(&right_tier).then_with(|| match left_tier {
                    0 => right
                        .recommended_input_id
                        .is_some()
                        .cmp(&left.recommended_input_id.is_some())
                        .then_with(|| {
                            (right.total_samples > 0).cmp(&(left.total_samples > 0))
                        })
                        .then_with(|| right.total_samples.cmp(&left.total_samples))
                        .then_with(|| right.last_seen_ms.cmp(&left.last_seen_ms))
                        .then_with(|| right.use_count.cmp(&left.use_count))
                        .then_with(|| {
                            right_effective_last_used.cmp(left_effective_last_used)
                        })
                        .then_with(name_order),
                    1 => right
                        .recommended_input_id
                        .is_some()
                        .cmp(&left.recommended_input_id.is_some())
                        .then_with(|| right.total_samples.cmp(&left.total_samples))
                        .then_with(|| right.last_seen_ms.cmp(&left.last_seen_ms))
                        .then_with(|| right.use_count.cmp(&left.use_count))
                        .then_with(|| {
                            right_effective_last_used.cmp(left_effective_last_used)
                        })
                        .then_with(name_order),
                    _ => right
                        .is_running
                        .cmp(&left.is_running)
                        .then_with(|| right.use_count.cmp(&left.use_count))
                        .then_with(|| right_entry_last_used.cmp(left_entry_last_used))
                        .then_with(name_order),
                })
            },
        );
        let rows: Vec<AppRowSnapshot> = rows_with_sort_keys
            .into_iter()
            .map(|(row, _, _)| row)
            .collect();

        let pending_recommend_count = rows
            .iter()
            .filter(|row| {
                row.kind == TargetKind::App
                    && row.configured_input_id.is_none()
                    && row.recommended_input_id.is_some()
            })
            .count();
        let pending_site_recommend_count = rows
            .iter()
            .filter(|row| {
                row.kind == TargetKind::Site
                    && row.configured_input_id.is_none()
                    && row.recommended_input_id.is_some()
            })
            .count();

        AppSnapshot {
            revision: self.revision,
            enabled: self.config.enabled,
            current_input_id: self.current_input_id.clone(),
            active_app: if self.is_self_app_active() {
                None
            } else {
                self.current_visit
                    .as_ref()
                    .map(|visit| visit.physical_app.clone())
            },
            active_target_id: if self.is_self_app_active() {
                None
            } else {
                self.current_visit
                    .as_ref()
                    .map(|visit| visit.target_key.clone())
            },
            input_sources: self.input_sources.clone(),
            rows,
            pending_recommend_count,
            pending_site_recommend_count,
            browser_extension: BrowserExtensionStatus::default(),
            can_undo: self.undo_state.is_some(),
            undo_label: self
                .undo_state
                .as_ref()
                .map(|state| state.description.clone()),
            permission,
            listener_running,
            last_error: self.last_error.clone(),
            sync: SyncStatusSnapshot {
                platform: permission_platform.clone(),
                remote_file_name: format!("{permission_platform}.json"),
                active_backend: self.config.sync.active_backend,
                state: sync_runtime,
                target_summary: target_summary(&self.config.sync),
                last_synced_ms,
                last_error: last_sync_error,
                settings: self.config.sync.clone(),
                secrets_present,
            },
        }
    }

    fn save_undo(&mut self, description: &str, app_ids: &[String]) {
        let mut entries = BTreeMap::new();
        for app_id in app_ids {
            entries.entry(app_id.clone()).or_insert_with(|| UndoAppSnapshot {
                previous_rule: self.config.rules.get(app_id).cloned(),
                previous_app: self.config.apps.get(app_id).cloned(),
                previous_stats: self.config.stats.get(app_id).cloned(),
            });
        }
        self.undo_state = Some(UndoState {
            description: description.to_owned(),
            entries,
        });
    }

    fn prune_undo_for_app(&mut self, app_id: &str) {
        if let Some(undo) = self.undo_state.as_mut() {
            undo.entries.remove(app_id);
            if undo.entries.is_empty() {
                self.undo_state = None;
            }
        }
    }

    fn reset_stats_window(&mut self, app_id: &str) {
        if let Some(stats) = self.config.stats.get_mut(app_id) {
            stats.clear_window();
        }
        self.config.stats.remove(app_id);
    }

    fn resolve_config_entry(&self, app_id: &str, fallback_name: &str) -> AppEntry {
        if let Some(host) = site_host_from_key(app_id) {
            return AppEntry {
                id: app_id.to_owned(),
                name: host,
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            };
        }
        if let Some(existing) = self.config.apps.get(app_id) {
            let mut entry = existing.clone();
            entry.is_running = false;
            return entry;
        }
        if let Some(discovered) = self.discovered_apps.get(app_id) {
            let mut entry = discovered.clone();
            entry.is_running = false;
            let fallback_name = fallback_name.trim();
            if !fallback_name.is_empty()
                && fallback_name != app_id
                && entry.name.trim() == entry.id.trim()
            {
                entry.name = fallback_name.to_owned();
            }
            return entry;
        }
        let name = fallback_name.trim();
        AppEntry {
            id: app_id.to_owned(),
            name: if name.is_empty() {
                app_id.to_owned()
            } else {
                name.to_owned()
            },
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        }
    }

    pub(crate) fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
}

fn row_tier(row: &AppRowSnapshot) -> u8 {
    if row.configured_input_id.is_some() {
        0
    } else if row.total_samples > 0 {
        1
    } else {
        2
    }
}

pub fn target_summary(settings: &SyncSettings) -> Option<String> {
    match settings.active_backend? {
        SyncBackendKind::Github => {
            let repo = settings.github.repo.trim();
            if repo.is_empty() {
                return None;
            }
            let branch = settings.github.branch.trim();
            Some(if branch.is_empty() {
                format!("github://{repo} · 默认分支")
            } else {
                format!("github://{repo} · {branch}")
            })
        }
        SyncBackendKind::Webdav => {
            let url = settings
                .webdav
                .url
                .trim()
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .trim_end_matches('/');
            if url.is_empty() {
                return None;
            }
            let stripped = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            Some(format!("webdav://{stripped}"))
        }
        SyncBackendKind::S3 => {
            let bucket = settings.s3.bucket.trim();
            if bucket.is_empty() {
                return None;
            }
            let region = settings.s3.region.trim();
            Some(if region.is_empty() {
                format!("s3://{bucket}")
            } else {
                format!("s3://{bucket} · {region}")
            })
        }
        SyncBackendKind::Azure => {
            let url = settings
                .azure
                .container_url
                .trim()
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .trim_end_matches('/');
            if url.is_empty() {
                return None;
            }
            let stripped = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(url);
            Some(format!("azure://{stripped}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::model::{
        HABIT_CHANGE_MIN_SAMPLES, InputPreferenceStats, PREFERENCE_WINDOW_CAPACITY,
        PreferenceSample, UNCONFIGURED_MIN_SAMPLES,
    };

    fn sample_sources() -> Vec<InputSource> {
        vec![
            InputSource {
                id: "com.apple.keylayout.ABC".into(),
                name: "ABC".into(),
                short_label: "ABC".into(),
                is_current: true,
                icon_uri: None,
            },
            InputSource {
                id: "com.apple.inputmethod.SCIM.ITABC".into(),
                name: "Pinyin - Simplified".into(),
                short_label: "Pinyin".into(),
                is_current: false,
                icon_uri: None,
            },
        ]
    }

    fn app(id: &str, name: &str) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: name.into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        }
    }

    fn app_with_usage(id: &str, name: &str, use_count: u64, last_used_ms: u64) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: name.into(),
            use_count,
            last_used_ms,
            icon_uri: None,
            is_running: false,
        }
    }

    fn running_app_with_usage(
        id: &str,
        name: &str,
        use_count: u64,
        last_used_ms: u64,
    ) -> AppEntry {
        AppEntry {
            is_running: true,
            ..app_with_usage(id, name, use_count, last_used_ms)
        }
    }

    fn char_key() -> KeyEventInfo {
        KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        }
    }

    fn stats_from_samples(runs: &[(&str, u32)], last_seen_ms: u64) -> InputPreferenceStats {
        let mut stats = InputPreferenceStats::default();
        for (input_id, count) in runs {
            stats.record_preferences(input_id, *count, false, last_seen_ms);
        }
        stats
    }

    fn stats_from_explicit_samples(
        runs: &[(&str, u32, bool)],
        last_seen_ms: u64,
    ) -> InputPreferenceStats {
        let mut stats = InputPreferenceStats::default();
        for (input_id, count, explicit) in runs {
            stats.record_preferences(input_id, *count, *explicit, last_seen_ms);
        }
        stats
    }

    fn permission() -> PermissionStatus {
        PermissionStatus {
            platform: "macos".into(),
            supported: true,
            input_monitoring_granted: true,
            accessibility_granted: true,
            message: None,
        }
    }

    #[test]
    fn records_one_preference_per_visit_and_filters_autorepeat_and_shortcuts() {
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        assert_eq!(
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000),
            AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            }
        );

        let pinyin = Some("com.apple.inputmethod.SCIM.ITABC");
        assert!(!engine.on_key_event(
            KeyEventInfo {
                is_char_key: false,
                has_cmd: false,
                has_ctrl: false,
                has_alt: false,
                is_autorepeat: false,
            },
            pinyin,
            1000,
        ));
        assert!(!engine.on_key_event(
            KeyEventInfo {
                is_char_key: true,
                has_cmd: true,
                has_ctrl: false,
                has_alt: false,
                is_autorepeat: false,
            },
            pinyin,
            1001,
        ));
        assert!(!engine.on_key_event(
            KeyEventInfo {
                is_char_key: true,
                has_cmd: false,
                has_ctrl: true,
                has_alt: false,
                is_autorepeat: false,
            },
            pinyin,
            1002,
        ));
        assert!(!engine.on_key_event(
            KeyEventInfo {
                is_char_key: true,
                has_cmd: false,
                has_ctrl: false,
                has_alt: true,
                is_autorepeat: false,
            },
            pinyin,
            1003,
        ));
        assert!(!engine.on_key_event(
            KeyEventInfo {
                is_char_key: true,
                has_cmd: false,
                has_ctrl: false,
                has_alt: false,
                is_autorepeat: true,
            },
            pinyin,
            1004,
        ));
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));
        assert_eq!(engine.current_input_id(), Some("com.apple.keylayout.ABC"));

        assert!(!engine.on_key_event(char_key(), pinyin, 1010));
        assert!(!engine.on_key_event(char_key(), pinyin, 1020));
        assert!(engine.on_idle_tick(4_020));

        let stats = engine
            .config()
            .stats
            .get("com.tencent.xinWeChat")
            .expect("stats should be recorded");
        assert_eq!(stats.total, 1);
        assert_eq!(
            stats.samples.back(),
            Some(&PreferenceSample {
                input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                explicit: true,
            })
        );
        assert_eq!(
            stats.counts(),
            BTreeMap::from([("com.apple.inputmethod.SCIM.ITABC".into(), 1)])
        );
    }

    #[test]
    fn preference_window_evicts_oldest_samples_fifo_at_20() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        for visit_index in 0..12 {
            let base = visit_index * 10_000;
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), base);
            assert!(!engine.on_key_event(char_key(), Some(abc), base + 10));
            assert!(!engine.on_key_event(char_key(), Some(abc), base + 20));
            assert!(engine.on_idle_tick(base + 3_020));
            engine.on_app_activated(app("com.apple.Safari", "Safari"), base + 5_000);
        }
        for visit_index in 0..12 {
            let base = 200_000 + visit_index * 10_000;
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), base);
            assert!(!engine.on_key_event(char_key(), Some(pinyin), base + 10));
            assert!(!engine.on_key_event(char_key(), Some(pinyin), base + 20));
            assert!(engine.on_idle_tick(base + 3_020));
            engine.on_app_activated(app("com.apple.Safari", "Safari"), base + 5_000);
        }

        let stats = engine
            .config()
            .stats
            .get("com.tencent.xinWeChat")
            .expect("stats should be recorded");
        assert_eq!(stats.total, PREFERENCE_WINDOW_CAPACITY);
        assert_eq!(
            stats.counts(),
            BTreeMap::from([(abc.into(), 8), (pinyin.into(), 12)])
        );
    }

    #[test]
    fn revision_only_bumps_for_new_app_or_recommendation_changes() {
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(pinyin.into()));
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 0);
        let after_activation = engine.revision();

        assert!(!engine.on_key_event(char_key(), None, 10));
        assert!(!engine.on_key_event(char_key(), None, 20));
        assert_eq!(engine.revision(), after_activation);
        assert!(engine.on_idle_tick(3_020));
        assert_eq!(engine.revision(), after_activation + 1);

        let after_first_sample = engine.revision();
        engine.on_app_activated(app("com.apple.Safari", "Safari"), 5_000);
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 10_000);
        let after_reenter = engine.revision();
        assert!(!engine.on_key_event(char_key(), None, 10_010));
        assert!(!engine.on_key_event(char_key(), None, 10_020));
        assert!(engine.on_idle_tick(13_020));
        assert_eq!(engine.revision(), after_reenter);
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].total,
            UNCONFIGURED_MIN_SAMPLES - 1
        );
        assert!(after_reenter > after_first_sample);

        engine.on_app_activated(app("com.apple.Safari", "Safari"), 15_000);
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 20_000);
        let before_threshold = engine.revision();
        assert!(!engine.on_key_event(char_key(), None, 20_010));
        assert!(!engine.on_key_event(char_key(), None, 20_020));
        assert!(engine.on_idle_tick(23_020));
        assert_eq!(engine.revision(), before_threshold + 1);

        engine.on_app_activated(app("com.apple.Safari", "Safari"), 25_000);
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 30_000);
        let after_threshold_enter = engine.revision();
        assert!(!engine.on_key_event(char_key(), None, 30_010));
        assert!(!engine.on_key_event(char_key(), None, 30_020));
        assert!(engine.on_idle_tick(33_020));
        assert_eq!(engine.revision(), after_threshold_enter);
    }

    #[test]
    fn unconfigured_app_needs_three_samples_70_percent_and_prefers_known_sources() {
        let mut config = PersistedConfig::default();
        config.stats.insert(
            "app.below".into(),
            stats_from_samples(&[("com.apple.keylayout.ABC", 2)], 100),
        );
        config.stats.insert(
            "app.split-50".into(),
            stats_from_samples(
                &[
                    ("com.apple.keylayout.ABC", 2),
                    ("com.apple.inputmethod.SCIM.ITABC", 2),
                ],
                120,
            ),
        );
        config.stats.insert(
            "app.ratio-67".into(),
            stats_from_samples(
                &[
                    ("com.apple.keylayout.ABC", 2),
                    ("com.apple.inputmethod.SCIM.ITABC", 1),
                ],
                130,
            ),
        );
        config.stats.insert(
            "app.ratio-60".into(),
            stats_from_samples(
                &[
                    ("com.apple.keylayout.ABC", 6),
                    ("com.apple.inputmethod.SCIM.ITABC", 4),
                ],
                140,
            ),
        );
        config.stats.insert(
            "app.reached-3-of-3".into(),
            stats_from_samples(&[("com.apple.inputmethod.SCIM.ITABC", 3)], 200),
        );
        config.stats.insert(
            "app.reached-3-of-4".into(),
            stats_from_samples(
                &[
                    ("com.apple.inputmethod.SCIM.ITABC", 3),
                    ("com.apple.keylayout.ABC", 1),
                ],
                210,
            ),
        );
        config.stats.insert(
            "app.reached-7-of-10".into(),
            stats_from_samples(
                &[
                    ("com.apple.inputmethod.SCIM.ITABC", 7),
                    ("com.apple.keylayout.ABC", 3),
                ],
                220,
            ),
        );
        config.stats.insert(
            "app.unknown-only".into(),
            stats_from_samples(&[("com.apple.inputmethod.SCIM.WBX", 4)], 300),
        );
        config.stats.insert(
            "app.mixed".into(),
            stats_from_samples(
                &[
                    ("com.apple.inputmethod.SCIM.WBX", 10),
                    ("com.apple.keylayout.ABC", 3),
                ],
                400,
            ),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        assert_eq!(engine.recommended_input_for("app.below"), None);
        assert_eq!(engine.recommended_input_for("app.split-50"), None);
        assert_eq!(engine.recommended_input_for("app.ratio-67"), None);
        assert_eq!(engine.recommended_input_for("app.ratio-60"), None);
        assert_eq!(
            engine.recommended_input_for("app.reached-3-of-3"),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 3))
        );
        assert_eq!(
            engine.recommended_input_for("app.reached-3-of-4"),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 3))
        );
        assert_eq!(
            engine.recommended_input_for("app.reached-7-of-10"),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 7))
        );
        assert_eq!(
            engine.recommended_input_for("app.unknown-only"),
            Some(("com.apple.inputmethod.SCIM.WBX".into(), 4))
        );
        assert_eq!(
            engine.recommended_input_for("app.mixed"),
            Some(("com.apple.keylayout.ABC".into(), 3))
        );
    }

    #[test]
    fn configured_habit_change_requires_6_samples_and_60_percent_or_override_streak() {
        let app_id = "com.microsoft.VSCode";
        let configured = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let mut below_count = PersistedConfig::default();
        below_count.rules.insert(app_id.into(), configured.into());
        below_count
            .stats
            .insert(app_id.into(), stats_from_samples(&[(pinyin, 5)], 100));
        let below_count = SwitchEngine::new(below_count, None);
        assert_eq!(below_count.recommended_input_for(app_id), None);

        let mut below_ratio = PersistedConfig::default();
        below_ratio.rules.insert(app_id.into(), configured.into());
        below_ratio.stats.insert(
            app_id.into(),
            stats_from_samples(&[(pinyin, 5), (configured, 4)], 200),
        );
        let below_ratio = SwitchEngine::new(below_ratio, None);
        assert_eq!(below_ratio.recommended_input_for(app_id), None);

        let mut exact_ratio = PersistedConfig::default();
        exact_ratio.rules.insert(app_id.into(), configured.into());
        exact_ratio.stats.insert(
            app_id.into(),
            stats_from_samples(&[(pinyin, 6), (configured, 4)], 300),
        );
        let exact_ratio = SwitchEngine::new(exact_ratio, None);
        assert_eq!(
            exact_ratio.recommended_input_for(app_id),
            Some((pinyin.into(), HABIT_CHANGE_MIN_SAMPLES))
        );

        let mut streak_cfg = PersistedConfig::default();
        streak_cfg.rules.insert(app_id.into(), configured.into());
        streak_cfg.stats.insert(
            app_id.into(),
            stats_from_explicit_samples(
                &[(configured, 17, false), (pinyin, 3, true)],
                400,
            ),
        );
        let streak_engine = SwitchEngine::new(streak_cfg, None);
        assert_eq!(
            streak_engine.recommended_input_for(app_id),
            Some((pinyin.into(), 3))
        );

        let mut broken_cfg = PersistedConfig::default();
        broken_cfg.rules.insert(app_id.into(), configured.into());
        broken_cfg.stats.insert(
            app_id.into(),
            stats_from_explicit_samples(
                &[
                    (configured, 16, false),
                    (pinyin, 2, true),
                    (configured, 1, false),
                    (pinyin, 1, true),
                ],
                500,
            ),
        );
        let broken_engine = SwitchEngine::new(broken_cfg, None);
        assert_eq!(broken_engine.recommended_input_for(app_id), None);

        let mut implicit_break_cfg = PersistedConfig::default();
        implicit_break_cfg
            .rules
            .insert(app_id.into(), configured.into());
        implicit_break_cfg.stats.insert(
            app_id.into(),
            stats_from_explicit_samples(
                &[
                    (configured, 16, false),
                    (pinyin, 3, true),
                    (pinyin, 1, false),
                ],
                600,
            ),
        );
        let implicit_break_engine = SwitchEngine::new(implicit_break_cfg, None);
        assert_eq!(implicit_break_engine.recommended_input_for(app_id), None);
    }

    #[test]
    fn ignores_self_app_activation() {
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        assert_eq!(
            engine.on_app_activated(app("com.switchinput.app", "SwitchInput"), 50),
            AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            }
        );
        assert!(!engine.on_key_event(char_key(), Some("com.apple.keylayout.ABC"), 100));
        assert!(engine.config().apps.is_empty());
    }

    #[test]
    fn auto_switches_only_when_enabled_and_rule_exists() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));
        engine.set_rule("com.tencent.xinWeChat", Some("com.apple.inputmethod.SCIM.ITABC".into()));

        assert_eq!(
            engine
                .on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 100)
                .target_input,
            Some("com.apple.inputmethod.SCIM.ITABC".into())
        );

        engine.set_enabled(false);
        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 200);
        assert_eq!(
            engine
                .on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 300)
                .target_input,
            None
        );
    }

    #[test]
    fn apply_recommended_never_overwrites_existing_rules_and_supports_undo() {
        let mut config = PersistedConfig::default();
        config
            .rules
            .insert("com.tencent.xinWeChat".into(), "com.apple.keylayout.ABC".into());
        config.stats.insert(
            "com.tencent.xinWeChat".into(),
            stats_from_samples(
                &[
                    ("com.apple.inputmethod.SCIM.ITABC", 10),
                    ("com.apple.keylayout.ABC", 2),
                ],
                100,
            ),
        );
        config.stats.insert(
            "com.microsoft.VSCode".into(),
            stats_from_samples(
                &[
                    ("com.apple.keylayout.ABC", 8),
                    ("com.apple.inputmethod.SCIM.ITABC", 1),
                ],
                200,
            ),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        let before_snap = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        assert_eq!(before_snap.pending_recommend_count, 1);
        let before_vscode = before_snap
            .rows
            .iter()
            .find(|row| row.id == "com.microsoft.VSCode")
            .expect("vscode row");
        assert_eq!(
            before_vscode.recommended_input_id.as_deref(),
            Some("com.apple.keylayout.ABC")
        );

        let result = engine.apply_recommended_all();
        assert_eq!(result.updated, 1);
        assert_eq!(result.skipped_existing, 1);
        assert_eq!(result.message, "Applied to 1 app, kept 1 existing");
        assert_eq!(
            engine.config().rules.get("com.tencent.xinWeChat").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            engine.config().rules.get("com.microsoft.VSCode").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            engine.recommended_input_for("com.tencent.xinWeChat"),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 10))
        );
        assert_eq!(engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default()).pending_recommend_count, 0);

        let undo_res = engine.undo();
        assert_eq!(undo_res.updated, 1);
        assert_eq!(
            undo_res.message,
            "Undid: Applied to 1 app, kept 1 existing"
        );
        assert!(!engine.config().rules.contains_key("com.microsoft.VSCode"));
        assert_eq!(
            engine.config().rules.get("com.tencent.xinWeChat").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            engine.recommended_input_for("com.microsoft.VSCode"),
            Some(("com.apple.keylayout.ABC".into(), 8))
        );
    }

    #[test]
    fn batch_set_and_clear_rules_with_undo() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.add_app(app("app.a", "App A"), None);
        engine.add_app(app("app.b", "App B"), None);

        let set_res = engine.batch_set_rule(
            &["app.a".into(), "app.b".into()],
            Some("com.apple.keylayout.ABC".into()),
        );
        assert_eq!(set_res.updated, 2);
        assert_eq!(set_res.message, "Updated 2 apps");
        assert_eq!(engine.config().rules.len(), 2);

        let clear_res = engine.batch_set_rule(&["app.a".into(), "app.b".into()], None);
        assert_eq!(clear_res.updated, 2);
        assert_eq!(clear_res.message, "Cleared 2 apps");
        assert!(engine.config().rules.is_empty());

        let no_op = engine.batch_set_rule(&["app.a".into(), "app.b".into()], None);
        assert_eq!(no_op.updated, 0);
        assert_eq!(no_op.message, "No app rules changed");

        let undo_res = engine.undo();
        assert_eq!(undo_res.message, "Undid: Cleared 2 apps");
        assert_eq!(engine.config().rules.len(), 2);
    }

    #[test]
    fn manual_rule_change_resets_conflicting_stats_without_breaking_existing_choices() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut config = PersistedConfig::default();
        config.stats.insert(
            "app.conflict".into(),
            stats_from_samples(&[(pinyin, 10), (abc, 2)], 100),
        );
        config.stats.insert(
            "app.choose-current".into(),
            stats_from_samples(&[(pinyin, 10), (abc, 2)], 200),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        let result = engine.set_rule("app.conflict", Some(abc.into()));
        assert_eq!(result.updated, 1);
        assert!(!engine.config().stats.contains_key("app.conflict"));
        assert_eq!(engine.recommended_input_for("app.conflict"), None);

        let undo = engine.undo();
        assert_eq!(undo.updated, 1);
        assert!(!engine.config().rules.contains_key("app.conflict"));
        assert_eq!(
            engine.recommended_input_for("app.conflict"),
            Some((pinyin.into(), 10))
        );

        engine.set_rule("app.choose-current", Some(pinyin.into()));
        assert_eq!(
            engine.config().stats["app.choose-current"].total,
            12
        );
        assert_eq!(engine.recommended_input_for("app.choose-current"), None);
        engine.set_rule("app.choose-current", None);
        assert_eq!(
            engine.config().stats["app.choose-current"].total,
            12
        );
        assert_eq!(
            engine.recommended_input_for("app.choose-current"),
            Some((pinyin.into(), 10))
        );
    }

    #[test]
    fn batch_rule_change_resets_conflicting_stats_and_undo_restores_them() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut config = PersistedConfig::default();
        for app_id in ["app.one", "app.two"] {
            config.stats.insert(
                app_id.into(),
                stats_from_samples(&[(pinyin, 10), (abc, 2)], 100),
            );
        }
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        let result = engine.batch_set_rule(
            &["app.one".into(), "app.two".into()],
            Some(abc.into()),
        );
        assert_eq!(result.updated, 2);
        assert!(engine.config().stats.is_empty());
        assert!(engine
            .snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default())
            .rows
            .iter()
            .all(|row| row.recommended_input_id.is_none()));

        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.one"),
            Some((pinyin.into(), 10))
        );
        assert_eq!(
            engine.recommended_input_for("app.two"),
            Some((pinyin.into(), 10))
        );
    }

    #[test]
    fn action_messages_are_plain_english() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);

        let nothing = engine.undo();
        assert_eq!(nothing.message, "Nothing to undo");

        let added = engine.add_app(app("app.a", "App A"), None);
        assert_eq!(added.message, "Added App A");

        let duplicate = engine.add_app(app("app.a", "App A"), None);
        assert_eq!(duplicate.message, "App A is already listed");

        let empty_id = engine.add_app(app("   ", "Nameless"), None);
        assert_eq!(empty_id.message, "App ID cannot be empty");

        let updated = engine.set_rule("app.a", Some("com.apple.keylayout.ABC".into()));
        assert_eq!(updated.message, "Updated default input for App A");

        let cleared = engine.set_rule("app.a", None);
        assert_eq!(cleared.message, "Cleared default input for App A");

        let batch_set = engine.batch_set_rule(
            &["app.a".into(), "app.b".into()],
            Some("com.apple.keylayout.ABC".into()),
        );
        assert_eq!(batch_set.message, "Updated 2 apps");

        let batch_clear = engine.batch_set_rule(&["app.a".into(), "app.b".into()], None);
        assert_eq!(batch_clear.message, "Cleared 2 apps");

        let undone = engine.undo();
        assert_eq!(undone.message, "Undid: Cleared 2 apps");
    }

    #[test]
    fn snapshot_lists_discovered_apps_without_polluting_config() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_discovered_apps(vec![
            app_with_usage("com.apple.Safari", "Safari", 120, 1_000),
            app_with_usage("md.obsidian", "Obsidian", 80, 2_000),
        ]);

        let snapshot = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        assert_eq!(snapshot.rows.len(), 2);
        assert!(engine.config().apps.is_empty());
        assert!(engine.config().rules.is_empty());
        assert!(engine.config().stats.is_empty());
    }

    #[test]
    fn snapshot_merges_discovered_and_config_app_metadata() {
        let mut config = PersistedConfig::default();
        config.apps.insert(
            "com.example.app".into(),
            AppEntry {
                id: "com.example.app".into(),
                name: "App".into(),
                use_count: 20,
                last_used_ms: 800,
                icon_uri: None,
                is_running: false,
            },
        );
        config.stats.insert(
            "com.example.app".into(),
            stats_from_samples(&[("com.apple.keylayout.ABC", 5)], 900),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_discovered_apps(vec![app_with_usage(
            "com.example.app",
            "Example Application",
            30,
            500,
        )]);

        let snapshot = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        let row = snapshot.rows.first().expect("merged row");
        assert_eq!(row.name, "Example Application");
        assert_eq!(row.use_count, 30);
        assert_eq!(row.total_samples, 5);
        assert_eq!(row.last_seen_ms, 900);
        assert!(!row.is_running);
    }

    #[test]
    fn snapshot_prefers_discovered_icon_and_falls_back_to_config_icon() {
        let mut config = PersistedConfig::default();
        config.apps.insert(
            "app.discovered".into(),
            AppEntry {
                id: "app.discovered".into(),
                name: "Discovered".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///config-discovered@2x.png".into()),
                is_running: false,
            },
        );
        config.apps.insert(
            "app.fallback".into(),
            AppEntry {
                id: "app.fallback".into(),
                name: "Fallback".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///config-fallback@2x.png".into()),
                is_running: false,
            },
        );
        config.apps.insert(
            "app.blank-discovered".into(),
            AppEntry {
                id: "app.blank-discovered".into(),
                name: "Blank Discovered".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///config-blank@2x.png".into()),
                is_running: false,
            },
        );

        let mut engine = SwitchEngine::new(config, None);
        engine.sync_discovered_apps(vec![
            AppEntry {
                id: "app.discovered".into(),
                name: "Discovered".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///discovered@2x.png".into()),
                is_running: false,
            },
            AppEntry {
                id: "app.fallback".into(),
                name: "Fallback".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            },
            AppEntry {
                id: "app.blank-discovered".into(),
                name: "Blank Discovered".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("   ".into()),
                is_running: false,
            },
        ]);

        let snapshot = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        let icon_for = |id: &str| {
            snapshot
                .rows
                .iter()
                .find(|row| row.id == id)
                .and_then(|row| row.icon_uri.as_deref())
        };
        assert_eq!(
            icon_for("app.discovered"),
            Some("file:///discovered@2x.png")
        );
        assert_eq!(
            icon_for("app.fallback"),
            Some("file:///config-fallback@2x.png")
        );
        assert_eq!(
            icon_for("app.blank-discovered"),
            Some("file:///config-blank@2x.png")
        );
    }

    #[test]
    fn sync_discovered_apps_keeps_latest_non_empty_icon() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_discovered_apps(vec![
            AppEntry {
                id: "app.latest".into(),
                name: "First".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///old@2x.png".into()),
                is_running: false,
            },
            AppEntry {
                id: "app.latest".into(),
                name: "Second".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///new@2x.png".into()),
                is_running: false,
            },
        ]);

        let snapshot = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        assert_eq!(
            snapshot.rows[0].icon_uri.as_deref(),
            Some("file:///new@2x.png")
        );
    }

    #[test]
    fn on_app_activated_backfills_missing_config_icon_without_overwriting() {
        let mut config = PersistedConfig::default();
        config.apps.insert(
            "app.backfill".into(),
            AppEntry {
                id: "app.backfill".into(),
                name: "Backfill".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            },
        );
        config.apps.insert(
            "app.existing".into(),
            AppEntry {
                id: "app.existing".into(),
                name: "Existing".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///existing@2x.png".into()),
                is_running: false,
            },
        );

        let mut engine = SwitchEngine::new(config, None);
        engine.on_app_activated(
            AppEntry {
                id: "app.backfill".into(),
                name: "Backfill".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///backfilled@2x.png".into()),
                is_running: false,
            },
            100,
        );
        engine.on_app_activated(
            AppEntry {
                id: "app.existing".into(),
                name: "Existing".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: Some("file:///replacement@2x.png".into()),
                is_running: false,
            },
            200,
        );

        assert_eq!(
            engine
                .config()
                .apps
                .get("app.backfill")
                .and_then(|entry| entry.icon_uri.as_deref()),
            Some("file:///backfilled@2x.png")
        );
        assert_eq!(
            engine
                .config()
                .apps
                .get("app.existing")
                .and_then(|entry| entry.icon_uri.as_deref()),
            Some("file:///existing@2x.png")
        );
    }

    #[test]
    fn snapshot_sorts_three_tiers_with_running_and_input_priority() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut config = PersistedConfig::default();

        let configured_ids = [
            "t0.habit",
            "t0.input-recent",
            "t0.input-old",
            "t0.input-five",
            "t0.no-input-use60",
            "t0.no-input-recent",
            "t0.no-input-name-a",
            "t0.no-input-name-b",
            "t0.no-input-id-a",
            "t0.no-input-id-b",
        ];
        for app_id in configured_ids {
            config.rules.insert(app_id.into(), abc.into());
        }
        config.stats.insert(
            "t0.habit".into(),
            stats_from_samples(&[(pinyin, 10), (abc, 2)], 100),
        );
        config.stats.insert(
            "t0.input-recent".into(),
            stats_from_samples(&[(abc, 10)], 200),
        );
        config.stats.insert(
            "t0.input-old".into(),
            stats_from_samples(&[(abc, 10)], 100),
        );
        config.stats.insert(
            "t0.input-five".into(),
            stats_from_samples(&[(abc, 5)], 999),
        );
        config.stats.insert(
            "t1.rec-high".into(),
            stats_from_samples(&[(pinyin, 10)], 500),
        );
        config.stats.insert(
            "t1.rec-low".into(),
            stats_from_samples(&[(pinyin, 10)], 400),
        );
        config.stats.insert(
            "t1.input-8".into(),
            stats_from_samples(&[(abc, 8)], 300),
        );
        config.stats.insert(
            "t1.input-3-high-use".into(),
            stats_from_samples(&[(abc, 2)], 600),
        );

        let mut engine = SwitchEngine::new(config, None);
        engine.sync_discovered_apps(vec![
            app_with_usage("t0.habit", "Habit Change", 1, 0),
            app_with_usage("t0.input-recent", "Input Recent", 1, 0),
            app_with_usage("t0.input-old", "Input Old", 1, 0),
            app_with_usage("t0.input-five", "Input Five", 1, 0),
            app_with_usage("t0.no-input-use60", "Old But Used", 60, 1),
            app_with_usage("t0.no-input-recent", "No Input Recent", 50, 300),
            app_with_usage("t0.no-input-name-a", "Alpha Same", 50, 200),
            app_with_usage("t0.no-input-name-b", "beta same", 50, 200),
            app_with_usage("t0.no-input-id-a", "Same Name", 50, 100),
            app_with_usage("t0.no-input-id-b", "same name", 50, 100),
            app_with_usage("t1.rec-high", "Frequent High", 1, 0),
            app_with_usage("t1.rec-low", "Frequent Low", 999, 0),
            app_with_usage("t1.input-8", "Input Eight", 10, 0),
            app_with_usage("t1.input-3-high-use", "Input Three", 5_000, 0),
            running_app_with_usage("t2.running-high", "Running High", 100, 100),
            running_app_with_usage("t2.running-low", "Running Low", 5, 1_000),
            app_with_usage("t2.stopped-recent", "Stopped Recent", 100, 500),
            app_with_usage("t2.stopped-old", "Stopped Old", 100, 100),
            app_with_usage("t2.stopped-name-a", "alpha", 50, 200),
            app_with_usage("t2.stopped-name-b", "Beta", 50, 200),
            app_with_usage("t2.stopped-id-a", "Same", 50, 50),
            app_with_usage("t2.stopped-id-b", "same", 50, 50),
        ]);

        let snapshot = engine.snapshot(permission(), true, SyncRuntimeState::Idle, None, None, SyncSecretsPresence::default());
        let ids: Vec<&str> = snapshot.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "t0.habit",
                "t0.input-recent",
                "t0.input-old",
                "t0.input-five",
                "t0.no-input-use60",
                "t0.no-input-recent",
                "t0.no-input-name-a",
                "t0.no-input-name-b",
                "t0.no-input-id-a",
                "t0.no-input-id-b",
                "t1.rec-high",
                "t1.rec-low",
                "t1.input-8",
                "t1.input-3-high-use",
                "t2.running-high",
                "t2.running-low",
                "t2.stopped-recent",
                "t2.stopped-old",
                "t2.stopped-name-a",
                "t2.stopped-name-b",
                "t2.stopped-id-a",
                "t2.stopped-id-b",
            ]
        );
        let row = |id: &str| {
            snapshot
                .rows
                .iter()
                .find(|row| row.id == id)
                .expect("row should exist")
        };
        assert_eq!(row("t0.habit").use_count, 1);
        assert_eq!(row("t0.habit").total_samples, 12);
        assert_eq!(
            row("t0.habit").recommended_input_id.as_deref(),
            Some(pinyin)
        );
        assert_eq!(row("t1.input-3-high-use").use_count, 5_000);
        assert!(row("t2.running-high").is_running);
        assert!(!row("t2.stopped-recent").is_running);
    }

    #[test]
    fn self_activation_hides_active_app_preserves_settled_visit_and_retriggers_rule() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some(abc.into()));
        engine.set_rule("com.tencent.xinWeChat", Some(pinyin.into()));

        assert_eq!(
            engine
                .on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000)
                .target_input,
            Some(pinyin.into())
        );
        engine.on_programmatic_input_source_sync(Some(pinyin.into()), 1_005, true);
        for offset in 0..6 {
            engine.on_key_event(char_key(), None, 1_100 + offset * 10);
        }
        assert_eq!(engine.config().stats["com.tencent.xinWeChat"].total, 1);

        let rev_before_self = engine.revision();
        assert_eq!(
            engine.on_app_activated(app("com.switchinput.app", "SwitchInput"), 2_000),
            AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            }
        );
        assert_eq!(engine.revision(), rev_before_self + 1);
        let snap_in_self = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        assert_eq!(snap_in_self.active_app, None);
        assert!(snap_in_self.rows.iter().all(|row| !row.is_active));

        assert!(!engine.on_key_event(char_key(), Some(abc), 2_100));
        assert_eq!(engine.config().stats["com.tencent.xinWeChat"].total, 1);

        assert_eq!(
            engine
                .on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 3_000)
                .target_input,
            Some(pinyin.into())
        );
        engine.on_programmatic_input_source_sync(Some(pinyin.into()), 3_005, true);
        assert!(!engine.on_input_source_changed(Some(abc.into()), 3_100));
        for offset in 0..6 {
            assert!(!engine.on_key_event(char_key(), Some(abc), 3_200 + offset * 10));
        }
        assert!(!engine.on_idle_tick(10_000));
        assert_eq!(engine.config().stats["com.tencent.xinWeChat"].total, 1);

        engine.on_app_activated(app("com.switchinput.app", "SwitchInput"), 11_000);
        let switch_to_other = engine.on_app_activated(app("com.apple.Safari", "Safari"), 12_000);
        assert!(!switch_to_other.stats_recorded);
        assert!(!engine.on_key_event(char_key(), Some(abc), 12_100));
        assert!(!engine.on_key_event(char_key(), Some(abc), 12_110));
        assert!(engine.on_idle_tick(15_110));
        assert_eq!(engine.config().stats["com.apple.Safari"].total, 1);
    }

    #[test]
    fn conflicting_rule_clears_sub_threshold_stats_across_set_batch_and_add_app() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let mut config = PersistedConfig::default();
        config
            .stats
            .insert("app.single".into(), stats_from_samples(&[(pinyin, 5)], 100));
        config
            .stats
            .insert("app.batch".into(), stats_from_samples(&[(pinyin, 5)], 100));
        config
            .stats
            .insert("app.added".into(), stats_from_samples(&[(pinyin, 10)], 100));
        config.stats.insert(
            "app.streak".into(),
            stats_from_explicit_samples(&[(abc, 10, false), (pinyin, 2, true)], 100),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        assert_eq!(
            engine.recommended_input_for("app.single"),
            Some((pinyin.into(), 5))
        );
        engine.set_rule("app.single", Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.single"));
        engine.on_app_activated(app("app.single", "Single"), 200);
        engine.on_key_event(char_key(), Some(pinyin), 210);
        engine.on_key_event(char_key(), Some(pinyin), 220);
        assert!(engine.on_idle_tick(3_220));
        assert_eq!(engine.recommended_input_for("app.single"), None);
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.single"),
            Some((pinyin.into(), 5))
        );

        engine.batch_set_rule(&["app.batch".into()], Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.batch"));
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.batch"),
            Some((pinyin.into(), 5))
        );

        engine.add_app(app("app.added", "Added"), Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.added"));
        assert_eq!(engine.recommended_input_for("app.added"), None);
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.added"),
            Some((pinyin.into(), 10))
        );

        engine.on_app_activated(app("app.streak", "Streak"), 5_000);
        engine.on_input_source_changed(Some(pinyin.into()), 5_100);
        engine.set_rule("app.streak", Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.streak"));
        assert!(!engine.on_idle_tick(10_000));
        assert!(!engine.config().stats.contains_key("app.streak"));
    }

    #[test]
    fn configured_habit_change_uses_total_samples_for_6_sample_threshold() {
        let app_id = "com.microsoft.VSCode";
        let configured = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let case = |runs: &[(&str, u32)]| {
            let mut config = PersistedConfig::default();
            config.rules.insert(app_id.into(), configured.into());
            config
                .stats
                .insert(app_id.into(), stats_from_samples(runs, 100));
            let mut engine = SwitchEngine::new(config, None);
            engine.sync_input_sources(sample_sources(), None);
            engine.recommended_input_for(app_id)
        };

        assert_eq!(case(&[(pinyin, 5), (configured, 1)]), Some((pinyin.into(), 5)));
        assert_eq!(case(&[(pinyin, 4), (configured, 2)]), Some((pinyin.into(), 4)));
        assert_eq!(case(&[(pinyin, 3), (configured, 3)]), None);
        assert_eq!(case(&[(pinyin, 5)]), None);
    }

    #[test]
    fn snapshot_is_running_follows_discovered_apps_after_app_exits() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), None);
        engine.sync_discovered_apps(vec![
            running_app_with_usage("app.safari", "Safari", 10, 100),
            app_with_usage("app.obsidian", "Obsidian", 500, 900),
        ]);

        engine.set_rule("app.safari", Some("com.apple.keylayout.ABC".into()));
        engine.set_rule("app.safari", None);
        assert!(!engine.config().apps["app.safari"].is_running);

        engine.sync_discovered_apps(vec![
            app_with_usage("app.safari", "Safari", 10, 100),
            app_with_usage("app.obsidian", "Obsidian", 500, 900),
        ]);
        let snap = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        let ids: Vec<&str> = snap.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, vec!["app.obsidian", "app.safari"]);
        assert!(!snap.rows[1].is_running);

        engine.sync_discovered_apps(vec![app_with_usage("app.obsidian", "Obsidian", 500, 900)]);
        let snap_absent = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        let safari = snap_absent
            .rows
            .iter()
            .find(|row| row.id == "app.safari")
            .expect("safari row should remain from config.apps");
        assert!(!safari.is_running);
        assert_eq!(snap_absent.rows[0].id, "app.obsidian");
    }

    fn revision_entry(input_id: Option<&str>, updated_at_ms: u64, updated_by: &str) -> RuleRevision {
        RuleRevision {
            input_id: input_id.map(str::to_owned),
            app_name: "Remote App".into(),
            updated_at_ms,
            updated_by: updated_by.into(),
        }
    }

    #[test]
    fn sync_merge_uses_lww_tie_break_and_rejects_cross_platform() {
        let mut config = PersistedConfig::default();
        config.device_id = "mac-local".into();
        let mut engine = SwitchEngine::new(config, None);
        engine.set_rule("app.local-new", Some("ime.local".into()));
        engine.set_rule("app.tie", Some("ime.local".into()));
        if let Some(rev) = engine.config.rule_revisions.get_mut("app.tie") {
            rev.updated_at_ms = 1_000;
            rev.updated_by = "mac-aaa".into();
        }
        engine.config.device_id = "mac-aaa".into();

        let remote = SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([
                (
                    "app.tie".into(),
                    revision_entry(Some("ime.remote"), 1_000, "mac-zzz"),
                ),
                (
                    "app.remote-wins".into(),
                    revision_entry(Some("ime.remote"), 2_000, "win-b"),
                ),
                (
                    "app.remote-older".into(),
                    revision_entry(Some("ime.remote"), 10, "win-a"),
                ),
                (
                    "app.local-new".into(),
                    revision_entry(Some("ime.remote"), 50, "win-a"),
                ),
            ]),
        };
        let (local_changed, remote_needs_push) = engine
            .merge_sync_document(&remote, "macos", 5_000)
            .expect("same-platform merge");
        assert!(local_changed);
        assert!(remote_needs_push);
        assert_eq!(engine.config.rules["app.tie"], "ime.remote");
        assert_eq!(engine.config.rules["app.remote-wins"], "ime.remote");
        assert_eq!(engine.config.rules["app.local-new"], "ime.local");
        assert_eq!(
            engine.config.apps["app.remote-wins"].name,
            "Remote App"
        );
        assert_eq!(engine.config.apps["app.remote-wins"].use_count, 0);
        assert_eq!(engine.config.apps["app.remote-wins"].last_used_ms, 0);
        assert_eq!(engine.config.apps["app.remote-wins"].icon_uri, None);

        let wrong_platform = SyncDocument {
            schema_version: 1,
            platform: "windows".into(),
            rules: BTreeMap::new(),
        };
        assert!(
            engine
                .merge_sync_document(&wrong_platform, "macos", 5_000)
                .is_err()
        );
        assert_eq!(engine.config.rules["app.tie"], "ime.remote");
    }

    #[test]
    fn sync_merge_tombstones_cleanup_and_retains_uninstalled_rules() {
        let mut config = PersistedConfig::default();
        config.device_id = "mac-local".into();
        let mut engine = SwitchEngine::new(config, None);
        engine.set_rule("app.keep-uninstalled", Some("ime.uninstalled".into()));
        engine.set_rule("app.delete-me", Some("ime.old".into()));

        let now = now_ms() + 1_000_000;
        let remote = SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([
                (
                    "app.delete-me".into(),
                    revision_entry(None, now + 10, "win-b"),
                ),
                (
                    "app.stale-remote".into(),
                    revision_entry(None, now - TOMBSTONE_TTL_MS - 1, "win-b"),
                ),
            ]),
        };
        let (local_changed, remote_needs_push) = engine
            .merge_sync_document(&remote, "macos", now + 20)
            .expect("merge tombstones");
        assert!(local_changed);
        assert!(remote_needs_push);
        assert!(!engine.config.rules.contains_key("app.delete-me"));
        assert_eq!(
            engine.config.rule_revisions["app.delete-me"].input_id,
            None
        );
        assert_eq!(
            engine.config.rules["app.keep-uninstalled"],
            "ime.uninstalled"
        );
        assert!(!engine.config.rule_revisions.contains_key("app.stale-remote"));

        let export = engine.export_sync_document("macos");
        let serialized = serde_json::to_string(&export).expect("serialize export");
        for forbidden in [
            "icon_uri",
            "use_count",
            "last_used_ms",
            "stats",
            "enabled",
        ] {
            assert!(!serialized.contains(forbidden), "export leaked {forbidden}");
        }
    }

    #[test]
    fn rule_mutations_and_undo_advance_remote_revisions() {
        let mut config = PersistedConfig::default();
        config.device_id = "mac-test-device".into();
        let mut engine = SwitchEngine::new(config, None);
        engine.add_app(app("app.rev", "Revision App"), None);
        engine.set_rule("app.rev", Some("ime.a".into()));
        let first = engine.config.rule_revisions["app.rev"].clone();
        assert_eq!(first.input_id.as_deref(), Some("ime.a"));
        assert_eq!(first.updated_by, "mac-test-device");
        assert!(first.updated_at_ms > 0);

        engine.undo();
        let undone = engine.config.rule_revisions["app.rev"].clone();
        assert_eq!(undone.input_id, None);
        assert!(undone.updated_at_ms > first.updated_at_ms);
        assert_eq!(undone.updated_by, "mac-test-device");

        engine.batch_set_rule(&["app.rev".into()], Some("ime.b".into()));
        let batch = engine.config.rule_revisions["app.rev"].clone();
        assert_eq!(batch.input_id.as_deref(), Some("ime.b"));
        assert!(batch.updated_at_ms > undone.updated_at_ms);

        engine.add_app(app("app.added", "Added"), Some("ime.added".into()));
        let added = engine.config.rule_revisions["app.added"].clone();
        assert_eq!(added.input_id.as_deref(), Some("ime.added"));
        assert_eq!(added.updated_by, "mac-test-device");
        assert!(added.updated_at_ms > 0);

        engine.config.stats.insert(
            "app.recommended".into(),
            stats_from_samples(&[("ime.recommended", 5)], 20_000),
        );
        let applied = engine.apply_recommended_all();
        assert_eq!(applied.updated, 1);
        let recommended = engine.config.rule_revisions["app.recommended"].clone();
        assert_eq!(recommended.input_id.as_deref(), Some("ime.recommended"));
        assert_eq!(recommended.updated_by, "mac-test-device");
        assert!(recommended.updated_at_ms > 0);
    }

    #[test]
    fn new_engine_seeds_device_id_and_migrates_missing_rule_revisions() {
        let mut config = PersistedConfig::default();
        config.rules.insert("legacy.app".into(), "ime.legacy".into());
        let engine = SwitchEngine::new(config, None);
        let device_id = engine.config().device_id.clone();
        assert!(device_id.starts_with("mac-") || device_id.starts_with("win-"));
        let baseline = &engine.config().rule_revisions["legacy.app"];
        assert_eq!(baseline.input_id.as_deref(), Some("ime.legacy"));
        assert_eq!(baseline.updated_by, device_id);
        assert!(baseline.updated_at_ms > 0);
    }

    #[test]
    fn undo_after_remote_merge_preserves_unrelated_remote_rules_and_tombstones() {
        let mut engine =
            SwitchEngine::new(PersistedConfig::default(), Some("com.test.self".to_owned()));
        engine.set_rule("app.b", Some("input.us".to_owned()));
        let initial_b_ts = engine.config().rule_revisions["app.b"].updated_at_ms;
        engine.set_rule("app.a", Some("input.pinyin".to_owned()));

        let remote_ts = initial_b_ts + 10_000;
        let mut remote_rules = BTreeMap::new();
        remote_rules.insert(
            "app.b".to_owned(),
            RuleRevision {
                input_id: None,
                app_name: "app.b".to_owned(),
                updated_at_ms: remote_ts,
                updated_by: "remote-mac".to_owned(),
            },
        );
        remote_rules.insert(
            "app.c".to_owned(),
            RuleRevision {
                input_id: Some("input.jp".to_owned()),
                app_name: "app.c".to_owned(),
                updated_at_ms: remote_ts,
                updated_by: "remote-mac".to_owned(),
            },
        );
        let remote_doc = SyncDocument {
            schema_version: 1,
            platform: "macos".to_owned(),
            rules: remote_rules,
        };
        let (local_changed, _) = engine
            .merge_sync_document(&remote_doc, "macos", remote_ts + 1)
            .expect("merge remote doc");
        assert!(local_changed);

        let undone = engine.undo();
        assert_eq!(undone.updated, 1);
        assert_eq!(engine.config().rules.get("app.a"), None);
        assert_eq!(engine.config().rules.get("app.b"), None);
        assert_eq!(
            engine.config().rules.get("app.c").map(String::as_str),
            Some("input.jp")
        );
        let exported = engine.export_sync_document("macos");
        assert_eq!(exported.rules["app.b"].input_id, None);
        assert_eq!(exported.rules["app.b"].updated_at_ms, remote_ts);
        assert_eq!(exported.rules["app.c"].input_id.as_deref(), Some("input.jp"));
        assert_eq!(exported.rules["app.c"].updated_at_ms, remote_ts);
    }

    #[test]
    fn undo_prunes_apps_overwritten_by_remote_merge() {
        let mut engine =
            SwitchEngine::new(PersistedConfig::default(), Some("com.test.self".to_owned()));
        engine.batch_set_rule(
            &["app.a".to_owned(), "app.b".to_owned()],
            Some("input.us".to_owned()),
        );
        let local_b_ts = engine.config().rule_revisions["app.b"].updated_at_ms;
        let remote_ts = local_b_ts + 10_000;
        let remote_doc = SyncDocument {
            schema_version: 1,
            platform: "macos".to_owned(),
            rules: BTreeMap::from([(
                "app.b".to_owned(),
                RuleRevision {
                    input_id: Some("input.remote".to_owned()),
                    app_name: "app.b".to_owned(),
                    updated_at_ms: remote_ts,
                    updated_by: "remote-mac".to_owned(),
                },
            )]),
        };
        engine
            .merge_sync_document(&remote_doc, "macos", remote_ts + 1)
            .expect("merge remote doc");

        let undone = engine.undo();
        assert_eq!(undone.updated, 1);
        assert_eq!(engine.config().rules.get("app.a"), None);
        assert_eq!(
            engine.config().rules.get("app.b").map(String::as_str),
            Some("input.remote")
        );
        assert_eq!(engine.config().rule_revisions["app.b"].updated_at_ms, remote_ts);
    }

    #[test]
    fn target_summary_strips_query_and_fragment_from_urls() {
        let mut settings = SyncSettings::default();
        settings.active_backend = Some(SyncBackendKind::Azure);
        settings.azure.container_url =
            "https://acct.blob.core.windows.net/container?sv=2024&sig=TOPSECRET#frag".to_owned();
        assert_eq!(
            target_summary(&settings).as_deref(),
            Some("azure://acct.blob.core.windows.net/container")
        );

        settings.active_backend = Some(SyncBackendKind::Webdav);
        settings.webdav.url = "https://dav.example.com/dav/?token=secret#part".to_owned();
        assert_eq!(
            target_summary(&settings).as_deref(),
            Some("webdav://dav.example.com/dav")
        );
    }

    #[test]
    fn early_manual_switch_respects_pre_leave_guard_and_idle_settle() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 1_500));
        let too_soon = engine.on_app_activated(app("com.apple.Safari", "Safari"), 2_200);
        assert!(!too_soon.stats_recorded);
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 3_000);
        engine.on_input_source_changed(Some(abc.into()), 3_200);
        let dwell_ok = engine.on_app_activated(app("com.apple.Safari", "Safari"), 4_200);
        assert!(dwell_ok.stats_recorded);
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: true,
            })
        );

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 10_000);
        engine.on_input_source_changed(Some(pinyin.into()), 10_500);
        assert!(!engine.on_idle_tick(13_499));
        assert!(engine.on_idle_tick(13_500));
        assert_eq!(engine.config().stats["com.tencent.xinWeChat"].total, 2);
    }

    #[test]
    fn late_manual_switch_ignored_without_typing_but_recorded_when_typed() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 6_100));
        assert!(!engine.on_idle_tick(9_200));
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));

        engine.on_input_source_changed(Some(abc.into()), 10_000);
        let leave_late = engine.on_app_activated(app("com.apple.Safari", "Safari"), 15_000);
        assert!(!leave_late.stats_recorded);
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 20_000);
        engine.on_input_source_changed(Some(pinyin.into()), 26_000);
        assert!(!engine.on_key_event(char_key(), None, 26_100));
        let leave_after_type = engine.on_app_activated(app("com.apple.Safari", "Safari"), 26_300);
        assert!(leave_after_type.stats_recorded);
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].samples.back(),
            Some(&PreferenceSample {
                input_id: pinyin.into(),
                explicit: true,
            })
        );
    }

    #[test]
    fn cycling_multiple_imes_records_final_and_toggle_back_records_nothing() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let japanese = "com.apple.inputmethod.Kotoeri.Japanese";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000);
        engine.on_input_source_changed(Some(pinyin.into()), 1_200);
        engine.on_input_source_changed(Some(japanese.into()), 1_500);
        assert!(engine.on_idle_tick(4_500));
        assert_eq!(engine.config().stats["com.tencent.xinWeChat"].total, 1);
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].samples.back(),
            Some(&PreferenceSample {
                input_id: japanese.into(),
                explicit: true,
            })
        );

        engine.on_app_activated(app("com.apple.Safari", "Safari"), 10_000);
        engine.on_input_source_changed(Some(abc.into()), 10_200);
        engine.on_input_source_changed(Some(pinyin.into()), 10_400);
        engine.on_input_source_changed(Some(japanese.into()), 10_600);
        assert!(!engine.on_idle_tick(15_000));
        assert!(!engine.config().stats.contains_key("com.apple.Safari"));
    }

    #[test]
    fn opening_correction_after_fast_typing_records_corrected_explicit_preference() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(pinyin.into()));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_000);
        for offset in 0..3 {
            assert!(!engine.on_key_event(char_key(), None, 1_100 + offset * 50));
        }
        assert!(!engine.on_input_source_changed(Some(abc.into()), 1_300));
        let quick_leave = engine.on_app_activated(app("com.apple.Safari", "Safari"), 1_600);
        assert!(quick_leave.stats_recorded);
        assert_eq!(
            engine.config().stats["com.microsoft.VSCode"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: true,
            })
        );

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 5_000);
        engine.on_input_source_changed(Some(pinyin.into()), 5_050);
        for offset in 0..3 {
            assert!(!engine.on_key_event(char_key(), None, 5_100 + offset * 50));
        }
        assert!(!engine.on_input_source_changed(Some(abc.into()), 5_300));
        for offset in 0..4 {
            assert!(!engine.on_key_event(char_key(), None, 5_400 + offset * 50));
        }
        assert!(engine.on_idle_tick(8_600));
        assert_eq!(engine.config().stats["com.microsoft.VSCode"].total, 2);
        assert_eq!(
            engine.config().stats["com.microsoft.VSCode"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: true,
            })
        );

        engine.on_app_activated(app("app.chat", "Chat"), 10_000);
        engine.on_input_source_changed(Some(abc.into()), 10_050);
        for offset in 0..5 {
            assert!(!engine.on_key_event(char_key(), None, 10_100 + offset * 40));
        }
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 10_350));
        assert!(!engine.on_key_event(char_key(), None, 10_400));
        assert!(!engine.on_key_event(char_key(), None, 10_440));
        assert!(engine.on_idle_tick(13_440));
        assert_eq!(
            engine.config().stats["app.chat"].samples.back(),
            Some(&PreferenceSample {
                input_id: pinyin.into(),
                explicit: true,
            })
        );
    }

    #[test]
    fn single_key_noise_is_discarded_without_locking_visit() {
        let abc = "com.apple.keylayout.ABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.apple.Terminal", "Terminal"), 1_000);
        assert!(!engine.on_key_event(char_key(), None, 1_100));
        assert!(!engine.on_idle_tick(4_200));
        assert!(!engine.config().stats.contains_key("com.apple.Terminal"));

        assert!(!engine.on_key_event(char_key(), None, 5_000));
        assert!(!engine.on_key_event(char_key(), None, 5_050));
        assert!(engine.on_idle_tick(8_050));
        assert_eq!(engine.config().stats["com.apple.Terminal"].total, 1);
        assert_eq!(
            engine.config().stats["com.apple.Terminal"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: false,
            })
        );

        engine.on_app_activated(app("com.apple.Safari", "Safari"), 10_000);
        assert!(!engine.on_key_event(char_key(), None, 10_100));
        let leave_noise = engine.on_app_activated(app("com.apple.Terminal", "Terminal"), 10_500);
        assert!(!leave_noise.stats_recorded);
        assert!(!engine.config().stats.contains_key("com.apple.Safari"));
    }

    #[test]
    fn visit_locks_in_at_six_chars_and_ignores_mid_session_switch() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_000);
        for offset in 0..5 {
            assert!(!engine.on_key_event(char_key(), None, 1_100 + offset * 20));
        }
        assert!(!engine.config().stats.contains_key("com.microsoft.VSCode"));
        assert!(engine.on_key_event(char_key(), None, 1_200));
        assert_eq!(engine.config().stats["com.microsoft.VSCode"].total, 1);

        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 1_300));
        for offset in 0..200 {
            assert!(!engine.on_key_event(char_key(), Some(pinyin), 1_350 + offset));
        }
        assert!(!engine.on_idle_tick(10_000));
        let leave = engine.on_app_activated(app("com.apple.Safari", "Safari"), 12_000);
        assert!(!leave.stats_recorded);

        let stats = &engine.config().stats["com.microsoft.VSCode"];
        assert_eq!(stats.total, 1);
        assert_eq!(
            stats.samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: false,
            })
        );
    }

    #[test]
    fn programmatic_auto_switch_echo_is_suppressed_but_manual_override_records() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));
        engine.set_rule("com.tencent.xinWeChat", Some(pinyin.into()));

        let enter = engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000);
        assert_eq!(enter.target_input.as_deref(), Some(pinyin));
        engine.on_programmatic_input_source_sync(Some(pinyin.into()), 1_005, true);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 1_100));
        assert!(!engine.on_idle_tick(5_000));
        let leave_browse = engine.on_app_activated(app("com.apple.Safari", "Safari"), 6_000);
        assert!(!leave_browse.stats_recorded);
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));

        let reenter = engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 10_000);
        assert_eq!(reenter.target_input.as_deref(), Some(pinyin));
        engine.on_programmatic_input_source_sync(Some(pinyin.into()), 10_005, true);
        assert!(!engine.on_input_source_changed(Some(abc.into()), 10_100));
        assert!(engine.on_idle_tick(13_100));
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: true,
            })
        );
    }

    #[test]
    fn initial_unknown_input_source_does_not_classify_first_key_as_explicit_switch() {
        let abc = "com.apple.keylayout.ABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.on_app_activated(app("com.apple.Safari", "Safari"), 1_000);

        assert!(!engine.on_key_event(char_key(), Some(abc), 1_100));
        assert!(!engine.on_idle_tick(4_200));
        assert!(!engine.config().stats.contains_key("com.apple.Safari"));

        assert!(!engine.on_key_event(char_key(), Some(abc), 5_000));
        assert!(!engine.on_key_event(char_key(), Some(abc), 5_100));
        assert!(engine.on_idle_tick(8_200));
        assert_eq!(
            engine.config().stats["com.apple.Safari"].samples.back(),
            Some(&PreferenceSample {
                input_id: abc.into(),
                explicit: false,
            })
        );
    }

    #[test]
    fn async_programmatic_sync_preserves_target_suppression_when_query_returns_previous_ime() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));
        engine.set_rule("com.tencent.xinWeChat", Some(pinyin.into()));

        let enter = engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 1_000);
        assert_eq!(enter.target_input.as_deref(), Some(pinyin));
        engine.on_programmatic_input_source_sync(Some(abc.into()), 1_005, true);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 1_060));
        assert!(!engine.on_idle_tick(5_000));
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));
    }

    #[test]
    fn settled_mid_session_observed_input_updates_current_and_does_not_leak_to_next_app() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_000);
        for offset in 0..6 {
            engine.on_key_event(char_key(), Some(abc), 1_100 + offset * 100);
        }
        assert!(!engine.on_key_event(char_key(), Some(pinyin), 1_700));
        assert_eq!(engine.current_input_id(), Some(pinyin));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 2_000);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 2_050));
        assert!(!engine.on_idle_tick(5_150));
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));
    }

    #[test]
    fn late_manual_switch_survives_idle_pause_and_preserves_explicit_streak_and_single_char() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let wechat = "com.tencent.xinWeChat";

        for use_idle_tick in [true, false] {
            let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
            engine.sync_input_sources(sample_sources(), Some(abc.into()));
            engine.set_rule(wechat, Some(abc.into()));

            for visit in 0..3 {
                let base = 1_000 + visit * 20_000;
                engine.on_app_activated(app(wechat, "WeChat"), base);
                engine.on_programmatic_input_source_sync(Some(abc.into()), base + 5, true);
                engine.on_input_source_changed(Some(pinyin.into()), base + 6_000);
                if use_idle_tick {
                    assert!(!engine.on_idle_tick(base + 9_100));
                }
                for offset in 0..6 {
                    engine.on_key_event(char_key(), None, base + 9_200 + offset * 50);
                }
                engine.on_app_activated(app("com.apple.Safari", "Safari"), base + 10_000);
            }

            let samples: Vec<_> = engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect();
            assert_eq!(
                samples,
                vec![
                    PreferenceSample {
                        input_id: pinyin.into(),
                        explicit: true,
                    };
                    3
                ]
            );
            assert_eq!(
                engine.recommended_input_for(wechat),
                Some((pinyin.into(), 3))
            );
        }

        let mut single_engine = SwitchEngine::new(PersistedConfig::default(), None);
        single_engine.sync_input_sources(sample_sources(), Some(abc.into()));
        single_engine.set_rule(wechat, Some(abc.into()));
        single_engine.on_app_activated(app(wechat, "WeChat"), 1_000);
        single_engine.on_programmatic_input_source_sync(Some(abc.into()), 1_005, true);
        single_engine.on_input_source_changed(Some(pinyin.into()), 7_000);
        assert!(!single_engine.on_idle_tick(10_100));
        assert!(!single_engine.on_key_event(char_key(), None, 10_200));
        let leave = single_engine.on_app_activated(app("com.apple.Safari", "Safari"), 11_000);
        assert!(leave.stats_recorded);
        assert_eq!(
            single_engine.config().stats[wechat].samples.back(),
            Some(&PreferenceSample {
                input_id: pinyin.into(),
                explicit: true,
            })
        );
    }

    #[test]
    fn pre_leave_guard_uses_self_app_entry_time_when_leaving_via_self_app() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let self_id = "com.switchinput.app";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(abc.into()));

        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"), 0);
        engine.on_input_source_changed(Some(pinyin.into()), 2_000);
        engine.on_app_activated(app(self_id, "SwitchInput"), 2_200);
        let leave = engine.on_app_activated(app("com.apple.Safari", "Safari"), 8_000);
        assert!(!leave.stats_recorded);
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));
    }

    #[test]
    fn typing_before_or_across_delayed_async_auto_switch_echo_records_implicit_target() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let wechat = "com.tencent.xinWeChat";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(abc.into()));
        engine.set_rule(wechat, Some(pinyin.into()));

        engine.on_app_activated(app(wechat, "WeChat"), 1_000);
        engine.on_programmatic_input_source_sync(Some(abc.into()), 1_005, true);
        engine.on_key_event(char_key(), None, 1_020);
        engine.on_key_event(char_key(), None, 1_040);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 1_060));
        assert!(engine.on_idle_tick(4_100));
        assert_eq!(
            engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![PreferenceSample {
                input_id: pinyin.into(),
                explicit: false,
            }]
        );

        engine.on_app_activated(app("com.apple.Safari", "Safari"), 5_000);
        engine.on_input_source_changed(Some(abc.into()), 5_100);
        engine.on_app_activated(app(wechat, "WeChat"), 10_000);
        engine.on_programmatic_input_source_sync(Some(abc.into()), 10_005, true);
        engine.on_key_event(char_key(), None, 10_020);
        assert!(!engine.on_input_source_changed(Some(pinyin.into()), 10_060));
        engine.on_key_event(char_key(), None, 10_080);
        assert!(engine.on_idle_tick(13_100));
        assert_eq!(
            engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![
                PreferenceSample {
                    input_id: pinyin.into(),
                    explicit: false,
                },
                PreferenceSample {
                    input_id: pinyin.into(),
                    explicit: false,
                },
            ]
        );
    }

    #[test]
    fn returning_from_self_app_settles_conflicting_pending_without_fabricating_explicit() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let wechat = "com.tencent.xinWeChat";
        let self_id = "com.switchinput.app";

        let mut rule_engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        rule_engine.sync_input_sources(sample_sources(), Some(abc.into()));
        rule_engine.set_rule(wechat, Some(abc.into()));
        rule_engine.on_app_activated(app(wechat, "WeChat"), 1_000);
        rule_engine.on_programmatic_input_source_sync(Some(abc.into()), 1_005, true);
        rule_engine.on_input_source_changed(Some(pinyin.into()), 1_200);
        rule_engine.on_key_event(char_key(), None, 1_300);
        rule_engine.on_key_event(char_key(), None, 1_350);

        rule_engine.on_app_activated(app(self_id, "SwitchInput"), 1_500);
        let returned = rule_engine.on_app_activated(app(wechat, "WeChat"), 2_000);
        assert_eq!(returned.target_input.as_deref(), Some(abc));
        assert!(returned.stats_recorded);
        rule_engine.on_programmatic_input_source_sync(Some(abc.into()), 2_005, true);
        assert!(!rule_engine.on_key_event(char_key(), None, 2_100));
        rule_engine.on_app_activated(app("com.apple.Safari", "Safari"), 2_300);
        assert_eq!(
            rule_engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![PreferenceSample {
                input_id: pinyin.into(),
                explicit: true,
            }]
        );

        let mut search_engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        search_engine.sync_input_sources(sample_sources(), Some(abc.into()));
        search_engine.on_app_activated(app(wechat, "WeChat"), 1_000);
        search_engine.on_key_event(char_key(), None, 1_100);
        search_engine.on_key_event(char_key(), None, 1_150);
        search_engine.on_app_activated(app(self_id, "SwitchInput"), 1_500);
        search_engine.on_input_source_changed(Some(pinyin.into()), 1_700);
        let returned_unconfigured = search_engine.on_app_activated(app(wechat, "WeChat"), 2_000);
        assert!(returned_unconfigured.stats_recorded);
        assert!(!search_engine.on_key_event(char_key(), None, 2_100));
        search_engine.on_app_activated(app("com.apple.Safari", "Safari"), 2_300);
        assert_eq!(
            search_engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![PreferenceSample {
                input_id: abc.into(),
                explicit: false,
            }]
        );
    }

    #[test]
    fn polling_self_return_with_observed_input_settles_conflicting_pending_atomically() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let self_id = "com.switchinput.app";
        let wechat = "com.tencent.xinWeChat";

        let mut engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(en.into()));

        let enter = engine.on_app_activated_with_observed_input(
            app(wechat, "WeChat"),
            Some(en.into()),
            1_000,
        );
        assert!(!enter.stats_recorded);
        assert!(!engine.on_key_event(char_key(), None, 1_100));
        assert!(!engine.on_key_event(char_key(), None, 1_150));

        engine.on_app_activated(app(self_id, "SwitchInput"), 1_500);
        let returned = engine.on_app_activated_with_observed_input(
            app(wechat, "WeChat"),
            Some(zh.into()),
            2_000,
        );
        assert!(returned.stats_recorded);
        assert_eq!(engine.current_input_id(), Some(zh));
        assert!(!engine.on_input_source_changed(Some(zh.into()), 2_300));
        assert!(!engine.on_idle_tick(5_400));
        assert_eq!(
            engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![PreferenceSample {
                input_id: en.into(),
                explicit: false,
            }]
        );
    }

    #[test]
    fn failed_programmatic_sync_reconciles_conflicting_pending_without_poll_fabrication() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let self_id = "com.switchinput.app";
        let wechat = "com.tencent.xinWeChat";

        for explicit_prior in [false, true] {
            let mut config = PersistedConfig::default();
            config.rules.insert(wechat.into(), zh.into());
            let mut engine = SwitchEngine::new(config, Some(self_id.into()));
            engine.sync_input_sources(sample_sources(), Some(en.into()));

            let enter = engine.on_app_activated(app(wechat, "WeChat"), 1_000);
            assert_eq!(enter.target_input.as_deref(), Some(zh));
            assert!(!engine.on_programmatic_input_source_sync(Some(zh.into()), 1_001, true));
            if explicit_prior {
                assert!(!engine.on_input_source_changed(Some(en.into()), 2_040));
                assert!(!engine.on_key_event(char_key(), None, 2_055));
                assert!(!engine.on_input_source_changed(Some(zh.into()), 2_070));
            }
            assert!(!engine.on_key_event(char_key(), None, 2_100));
            assert!(!engine.on_key_event(char_key(), None, 2_150));

            engine.on_app_activated(app(self_id, "SwitchInput"), 2_500);
            let returned = engine.on_app_activated(app(wechat, "WeChat"), 3_000);
            assert!(!returned.stats_recorded);
            assert_eq!(returned.target_input.as_deref(), Some(zh));

            assert!(engine.on_programmatic_input_source_sync(Some(en.into()), 3_001, false));
            assert_eq!(engine.current_input_id(), Some(en));
            assert!(!engine.on_input_source_changed(Some(en.into()), 3_300));
            assert!(!engine.on_idle_tick(6_400));
            assert_eq!(
                engine.config().stats[wechat]
                    .samples
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>(),
                vec![PreferenceSample {
                    input_id: zh.into(),
                    explicit: explicit_prior,
                }]
            );
        }
    }

    #[test]
    fn active_visit_clock_excludes_multiple_self_app_pauses() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let self_id = "com.switchinput.app";
        let wechat = "com.tencent.xinWeChat";

        let mut engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(en.into()));

        engine.on_app_activated(app(wechat, "WeChat"), 1_000);
        engine.on_app_activated(app(self_id, "SwitchInput"), 1_500);
        engine.on_app_activated(app(wechat, "WeChat"), 10_500);
        engine.on_app_activated(app(self_id, "SwitchInput"), 11_000);
        engine.on_app_activated(app(wechat, "WeChat"), 20_000);

        assert!(!engine.on_input_source_changed(Some(zh.into()), 20_500));
        let too_soon = engine.on_app_activated(app("com.apple.Safari", "Safari"), 21_200);
        assert!(!too_soon.stats_recorded);
        assert!(!engine.config().stats.contains_key(wechat));

        engine.on_app_activated(app(wechat, "WeChat"), 30_000);
        engine.on_input_source_changed(Some(en.into()), 30_200);
        engine.on_app_activated(app(self_id, "SwitchInput"), 30_600);
        engine.on_app_activated(app(wechat, "WeChat"), 40_600);
        assert!(!engine.on_idle_tick(43_000));
        assert!(engine.on_idle_tick(43_200));
        assert_eq!(
            engine.config().stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![PreferenceSample {
                input_id: en.into(),
                explicit: true,
            }]
        );
    }

    fn site_event(
        browser_app_id: &str,
        instance_id: &str,
        seq: u64,
        ts: u64,
        window_id: i64,
        tab_id: Option<i64>,
        window_count: u32,
        window_focused: bool,
        page_focused: Option<bool>,
        host: Option<&str>,
    ) -> BrowserSiteEvent {
        BrowserSiteEvent {
            conn_id: 0,
            browser_app_id: browser_app_id.into(),
            instance_id: instance_id.into(),
            seq,
            ts,
            window_id,
            tab_id,
            window_count,
            window_focused,
            page_focused,
            host: host.map(str::to_owned),
        }
    }

    #[test]
    fn site_rule_hierarchy_and_unknown_focus_degradation() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));
        engine.set_rule("site:docs.feishu.cn", Some(en.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);

        let parent_hit = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_010, 1, Some(10), 1, true, Some(true), Some("www.chat.feishu.cn")),
            None,
            1_010,
        );
        assert_eq!(parent_hit.target_input.as_deref(), Some(zh));
        assert!(!engine.on_input_source_changed(Some(zh.into()), 1_020));

        let exact_hit = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_100, 1, Some(10), 1, true, Some(true), Some("docs.feishu.cn")),
            None,
            1_100,
        );
        assert_eq!(exact_hit.target_input.as_deref(), Some(en));
        assert!(!engine.on_input_source_changed(Some(en.into()), 1_110));

        let ip_fallback = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 1_500, 1, Some(11), 1, true, Some(true), Some("127.0.0.1")),
            None,
            1_500,
        );
        assert_eq!(ip_fallback.target_input.as_deref(), Some(en));

        let back_to_parent = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 4, 2_000, 1, Some(12), 1, true, Some(true), Some("mail.feishu.cn")),
            None,
            2_000,
        );
        assert_eq!(back_to_parent.target_input.as_deref(), Some(zh));
        assert!(!engine.on_input_source_changed(Some(zh.into()), 2_010));

        let hold_unknown = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 5, 2_100, 1, Some(12), 1, true, None, Some("mail.feishu.cn")),
            None,
            2_100,
        );
        assert_eq!(hold_unknown.target_input, None);
        assert_eq!(engine.next_deadline_ms(), Some(2_250));

        assert!(engine.poll_deadlines(2_399).is_none());
        let degraded = engine.poll_deadlines(2_400).expect("unknown focus should degrade at 300ms");
        assert_eq!(degraded.target_input.as_deref(), Some(en));
    }

    #[test]
    fn stale_and_multi_instance_browser_events_respect_ts_and_seq() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "p1", 2, 1_100, 1, Some(1), 1, true, Some(true), Some("feishu.cn")),
                    None,
                    1_100,
                )
                .target_input
                .as_deref(),
            Some(zh)
        );
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "p1", 2, 1_200, 1, Some(2), 1, true, Some(true), Some("github.com")),
                    None,
                    1_200,
                )
                .target_input,
            None
        );
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "p1", 5, 1_050, 1, Some(2), 1, true, Some(true), Some("github.com")),
                    None,
                    1_250,
                )
                .target_input,
            None
        );
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "p2", 1, 1_300, 2, Some(20), 1, true, Some(true), Some("github.com")),
                    None,
                    1_300,
                )
                .target_input
                .as_deref(),
            Some(en)
        );
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "p1", 3, 1_350, 1, Some(1), 1, false, Some(true), Some("feishu.cn")),
                    None,
                    1_350,
                )
                .target_input,
            None
        );
    }

    #[test]
    fn same_tab_blur_parks_and_restores_manual_override_and_invalidates_on_rule_change() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 1, 1_010, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
                    None,
                    1_010,
                )
                .target_input
                .as_deref(),
            Some(zh)
        );
        assert!(!engine.on_input_source_changed(Some(zh.into()), 1_020));

        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 2, 1_500, 1, Some(10), 1, true, Some(false), Some("feishu.cn")),
                    None,
                    1_500,
                )
                .target_input
                .as_deref(),
            Some(en)
        );
        assert!(!engine.on_input_source_changed(Some(en.into()), 1_510));

        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 3, 1_700, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
                    None,
                    1_700,
                )
                .target_input
                .as_deref(),
            Some(zh)
        );
        assert!(!engine.on_input_source_changed(Some(zh.into()), 1_710));

        assert!(!engine.on_input_source_changed(Some(en.into()), 2_200));
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 4, 2_500, 1, Some(10), 1, true, Some(false), Some("feishu.cn")),
                    None,
                    2_500,
                )
                .target_input
                .as_deref(),
            Some(en)
        );
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 5, 2_700, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
                    None,
                    2_700,
                )
                .target_input,
            None
        );

        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 6, 3_200, 1, Some(10), 1, true, Some(false), Some("feishu.cn")),
                    None,
                    3_200,
                )
                .target_input
                .as_deref(),
            Some(en)
        );
        engine.set_rule("site:feishu.cn", Some(zh.into()));
        engine.set_rule("site:feishu.cn", Some(en.into()));
        engine.undo();
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 7, 3_500, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
                    None,
                    3_500,
                )
                .target_input
                .as_deref(),
            Some(zh)
        );
    }

    #[test]
    fn live_resume_promotion_and_self_app_pause_resume_for_browser() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let self_id = "com.switchinput.app";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_010, 1, Some(1), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_010,
        );
        engine.on_input_source_changed(Some(zh.into()), 1_020);
        engine.poll_deadlines(1_200);

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_300, 1, Some(1), 1, false, Some(false), Some("feishu.cn")),
            None,
            1_300,
        );
        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_340);
        let back = engine.on_app_activated(app(chrome, "Chrome"), 2_000);
        assert_eq!(back.target_input.as_deref(), Some(zh));
        engine.on_input_source_changed(Some(zh.into()), 2_010);

        engine.on_input_source_changed(Some(en.into()), 2_500);
        engine.on_app_activated(app(self_id, "SwitchInput"), 3_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 3_050, 1, Some(1), 1, false, Some(false), Some("feishu.cn")),
            None,
            3_050,
        );
        let resume_unchanged = engine.on_app_activated(app(chrome, "Chrome"), 3_500);
        assert_eq!(resume_unchanged.target_input, None);

        engine.on_app_activated(app(self_id, "SwitchInput"), 4_000);
        engine.set_rule("site:feishu.cn", Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));
        let resume_modified = engine.on_app_activated(app(chrome, "Chrome"), 4_500);
        assert_eq!(resume_modified.target_input.as_deref(), Some(zh));
    }

    #[test]
    fn browser_resolving_50ms_window_resolve_timeout_and_cancel() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 900, 1, Some(1), 2, true, Some(true), Some("feishu.cn")),
            None,
            900,
        );
        let enter = engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        assert_eq!(enter.target_input, None);
        assert_eq!(engine.next_deadline_ms(), Some(1_050));
        let resolved = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_020, 2, Some(2), 2, true, Some(true), Some("feishu.cn")),
            None,
            1_020,
        );
        assert_eq!(resolved.target_input.as_deref(), Some(zh));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_500);
        assert_eq!(engine.on_app_activated(app(chrome, "Chrome"), 2_000).target_input, None);
        assert!(engine.poll_deadlines(2_049).is_none());
        let timed_out = engine.poll_deadlines(2_050).expect("resolving timeout should fallback");
        assert_eq!(timed_out.target_input.as_deref(), Some(en));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 2_500);
        engine.on_app_activated(app(chrome, "Chrome"), 3_000);
        assert!(!engine.on_input_source_changed(Some(zh.into()), 3_010));
        assert!(engine.poll_deadlines(3_100).is_none());
        assert_eq!(engine.current_input_id(), Some(zh));

        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 3_500);
        engine.on_app_activated(app(chrome, "Chrome"), 4_000);
        assert!(!engine.on_key_event(char_key(), None, 4_010));
        assert!(engine.poll_deadlines(4_100).is_none());
    }

    #[test]
    fn link_open_grace_blur_degrade_and_host_disconnect() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:a.example.com", Some(zh.into()));
        engine.set_rule("site:b.example.com", Some(en.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_050, 1, Some(1), 1, true, Some(true), Some("a.example.com")),
            None,
            1_050,
        );
        let link_open = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_200, 1, Some(2), 1, true, Some(true), Some("b.example.com")),
            None,
            1_200,
        );
        assert!(!link_open.stats_recorded);
        assert_eq!(link_open.target_input.as_deref(), Some(en));
        assert!(!engine.config().stats.contains_key("site:a.example.com"));

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 2_000, 1, Some(3), 1, true, Some(true), Some("a.example.com")),
            None,
            2_000,
        );
        engine.on_input_source_changed(Some(zh.into()), 2_010);
        assert_eq!(
            engine
                .on_browser_site_changed(
                    site_event(chrome, "inst1", 4, 2_100, 1, Some(3), 1, false, Some(true), Some("a.example.com")),
                    None,
                    2_100,
                )
                .target_input,
            None
        );
        assert!(engine.poll_deadlines(2_219).is_none());
        let degraded = engine.poll_deadlines(2_220).expect("unextended blur should degrade at 120ms");
        assert_eq!(degraded.target_input.as_deref(), Some(en));

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 5, 3_000, 1, Some(3), 1, true, Some(true), Some("a.example.com")),
            None,
            3_000,
        );
        engine.on_browser_host_disconnected(
            BrowserHostDisconnect {
                conn_id: 0,
                browser_app_id: chrome.into(),
                instance_id: "inst1".into(),
                browser_exited: false,
            },
            3_100,
        );
        assert!(engine.poll_deadlines(5_099).is_none());
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 5_000, 1, Some(3), 1, true, Some(true), Some("a.example.com")),
            None,
            5_000,
        );
        assert!(engine.poll_deadlines(5_200).is_none());

        let exit_out = engine.on_browser_host_disconnected(
            BrowserHostDisconnect {
                conn_id: 0,
                browser_app_id: chrome.into(),
                instance_id: "inst1".into(),
                browser_exited: true,
            },
            5_500,
        );
        assert_eq!(exit_out.target_input.as_deref(), Some(en));
    }

    #[test]
    fn causal_global_auto_switches_prune_and_block_late_callbacks() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule("app.a", Some(zh.into()));
        engine.set_rule("app.b", Some(en.into()));

        assert_eq!(engine.on_app_activated(app("app.a", "A"), 1_000).target_input.as_deref(), Some(zh));
        assert_eq!(engine.recent_auto_switches.len(), 1);
        assert_eq!(engine.on_app_activated(app("app.b", "B"), 1_050).target_input.as_deref(), Some(en));
        assert_eq!(engine.recent_auto_switches.len(), 2);
        assert!(!engine.on_input_source_changed(Some(zh.into()), 1_060));
        assert_eq!(engine.current_input_id(), Some(en));
        assert_eq!(engine.recent_auto_switches.len(), 1);
        assert!(!engine.on_input_source_changed(Some(en.into()), 1_070));
        assert!(engine.recent_auto_switches.is_empty());

        engine.set_rule("app.c", Some(zh.into()));
        engine.on_app_activated(app("app.a", "A"), 2_000);
        engine.on_app_activated(app("app.b", "B"), 2_010);
        engine.on_app_activated(app("app.c", "C"), 2_020);
        assert_eq!(engine.recent_auto_switches.len(), 3);

        assert!(!engine.on_input_source_changed(Some(zh.into()), 2_030));
        assert_eq!(engine.current_input_id(), Some(en));
        assert_eq!(engine.recent_auto_switches.len(), 2);

        assert!(!engine.on_input_source_changed(Some(en.into()), 2_040));
        assert_eq!(engine.recent_auto_switches.len(), 1);

        assert!(!engine.on_input_source_changed(Some(zh.into()), 2_050));
        assert_eq!(engine.current_input_id(), Some(zh));
        assert!(engine.recent_auto_switches.is_empty());

        engine.on_app_activated(app("app.a", "A"), 3_000);
        assert!(engine.recent_auto_switches.is_empty());
        engine.sync_input_sources(sample_sources(), Some(zh.into()));
        engine.on_app_activated(app("app.b", "B"), 3_100);
        engine.on_programmatic_input_source_sync_with_options(Some(en.into()), 3_105, true, false);
        engine.on_app_activated(app("app.a", "A"), 3_110);
        engine.on_programmatic_input_source_sync_with_options(Some(zh.into()), 3_115, true, true);
        assert_eq!(engine.recent_auto_switches.len(), 1);
        assert_eq!(engine.recent_auto_switches[0].target_input_id, zh);
    }

    #[test]
    fn site_explicit_only_privacy_recommendation_and_snapshot_contract() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:parent.example.com", Some(en.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_010, 1, Some(1), 1, true, Some(true), Some("sub.parent.example.com")),
            None,
            1_010,
        );
        for offset in 0..8 {
            assert!(!engine.on_key_event(char_key(), None, 1_100 + offset * 20));
        }
        assert!(!engine.on_idle_tick(5_000));
        assert!(!engine.config().apps.contains_key("site:sub.parent.example.com"));
        assert!(!engine.config().stats.contains_key("site:sub.parent.example.com"));

        for i in 0..3 {
            let base = 10_000 + i * 10_000;
            let enter = engine.on_browser_site_changed(
                site_event(chrome, "inst1", 10 + i * 2, base, 1, Some(10 + i as i64), 1, true, Some(true), Some("sub.parent.example.com")),
                None,
                base,
            );
            if let Some(target) = enter.target_input {
                engine.on_programmatic_input_source_sync(Some(target.clone()), base + 5, true);
                assert!(!engine.on_input_source_changed(Some(target), base + 10));
            }
            assert!(!engine.on_input_source_changed(Some(zh.into()), base + 100));
            assert!(!engine.on_key_event(char_key(), None, base + 200));
            assert!(engine.on_idle_tick(base + 3_500));
        }
        assert_eq!(
            engine.config().stats["site:sub.parent.example.com"]
                .last_browser_app_id
                .as_deref(),
            Some(chrome)
        );
        assert_eq!(
            engine.recommended_input_for("site:sub.parent.example.com"),
            Some((zh.into(), 3))
        );

        let apply_result = engine.apply_recommended_all();
        assert_eq!(apply_result.updated, 0);
        assert!(!engine.config().rules.contains_key("site:sub.parent.example.com"));

        let mut fallback_same = InputPreferenceStats::default();
        for _ in 0..4 {
            fallback_same.record_preference(en, true, 1);
        }
        fallback_same.last_browser_app_id = Some(chrome.into());
        engine.config.stats.insert("site:same.parent.example.com".into(), fallback_same);
        assert_eq!(engine.recommended_input_for("site:same.parent.example.com"), None);

        engine.add_app(
            AppEntry {
                id: "site:WWW.Added.COM.".into(),
                name: "Page Title Should Be Ignored".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: true,
            },
            Some(zh.into()),
        );
        assert_eq!(engine.config().apps["site:added.com"].name, "added.com");
        assert!(!engine.config().apps["site:added.com"].is_running);

        let snap = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        assert_eq!(snap.active_app.as_ref().map(|a| a.id.as_str()), Some(chrome));
        assert_eq!(snap.active_target_id.as_deref(), Some("site:sub.parent.example.com"));
        let site_row = snap.rows.iter().find(|r| r.id == "site:sub.parent.example.com").unwrap();
        assert_eq!(site_row.kind, TargetKind::Site);
        assert!(site_row.is_active);
        assert!(!site_row.is_running);
        let chrome_row = snap.rows.iter().find(|r| r.id == chrome).unwrap();
        assert_eq!(chrome_row.kind, TargetKind::App);
        assert!(!chrome_row.is_active);

        engine.set_rule("site:added.com", None);
        assert!(!engine.config().apps.contains_key("site:added.com"));
    }

    #[test]
    fn dual_file_sync_filters_keys_gates_schema_and_prunes_tombstone_orphans() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.set_rule("com.google.Chrome", Some("ime.en".into()));
        engine.set_rule("site:feishu.cn", Some("ime.zh".into()));
        engine.set_rule("site:remove.example.com", Some("ime.zh".into()));

        let apps_export = engine.export_sync_document("macos");
        assert!(apps_export.rules.contains_key("com.google.Chrome"));
        assert!(!apps_export.rules.contains_key("site:feishu.cn"));

        let sites_export = engine.export_sites_sync_document("macos");
        assert_eq!(sites_export.schema_version, 1);
        assert!(!sites_export.rules.contains_key("com.google.Chrome"));
        assert_eq!(sites_export.rules["site:feishu.cn"].app_name, "feishu.cn");

        let future_doc = SyncDocument {
            schema_version: 2,
            platform: "macos".into(),
            rules: BTreeMap::new(),
        };
        assert!(engine.merge_sync_document(&future_doc, "macos", 10_000).is_err());
        assert!(engine.merge_sites_sync_document(&future_doc, "macos", 10_000).is_err());

        let zero_doc = SyncDocument {
            schema_version: 0,
            platform: "macos".into(),
            rules: BTreeMap::new(),
        };
        assert!(engine.merge_sync_document(&zero_doc, "macos", 10_000).is_err());
        assert!(engine.merge_sites_sync_document(&zero_doc, "macos", 10_000).is_err());

        let remote_sites = SyncDocument {
            schema_version: 1,
            platform: "macos".into(),
            rules: BTreeMap::from([
                (
                    "site:remove.example.com".into(),
                    RuleRevision {
                        input_id: None,
                        app_name: "Evil Page Title".into(),
                        updated_at_ms: u64::MAX - 5,
                        updated_by: "other".into(),
                    },
                ),
                (
                    "site:WWW.Notion.so".into(),
                    RuleRevision {
                        input_id: Some("ime.en".into()),
                        app_name: "Bad Title".into(),
                        updated_at_ms: u64::MAX - 5,
                        updated_by: "other".into(),
                    },
                ),
                (
                    "com.ignored.App".into(),
                    RuleRevision {
                        input_id: Some("ime.zh".into()),
                        app_name: "Ignored".into(),
                        updated_at_ms: u64::MAX - 5,
                        updated_by: "other".into(),
                    },
                ),
            ]),
        };
        let (changed, _) = engine
            .merge_sites_sync_document(&remote_sites, "macos", 10_000)
            .unwrap();
        assert!(changed);
        assert!(!engine.config().rules.contains_key("site:remove.example.com"));
        assert!(!engine.config().apps.contains_key("site:remove.example.com"));
        assert_eq!(engine.config().rules["site:notion.so"], "ime.en");
        assert_eq!(engine.config().apps["site:notion.so"].name, "notion.so");
        assert!(!engine.config().rules.contains_key("com.ignored.App"));
    }

    #[test]
    fn review_edge_cases_resume_promotion_self_app_scope_and_parked_invalidation() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let self_id = "com.switchinput.app";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:WWW.FeiShu.CN.", Some(zh.into()));
        assert_eq!(engine.config().rules.get("site:feishu.cn").map(String::as_str), Some(zh));
        assert!(!engine.config().rules.contains_key("site:WWW.FeiShu.CN."));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_010, 1, Some(1), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_010,
        );
        engine.on_input_source_changed(Some(zh.into()), 1_020);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_050, 1, Some(1), 1, true, Some(true), Some("github.com")),
            None,
            1_050,
        );
        engine.on_input_source_changed(Some(en.into()), 1_060);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 1_300, 1, Some(1), 1, false, Some(false), Some("github.com")),
            None,
            1_300,
        );
        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"), 1_310);
        let back = engine.on_app_activated(app(chrome, "Chrome"), 2_000);
        assert_eq!(back.target_input.as_deref(), Some(en));

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 4, 2_100, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            2_100,
        );
        engine.on_input_source_changed(Some(zh.into()), 2_110);
        engine.on_input_source_changed(Some(en.into()), 2_200);
        engine.on_app_activated(app(self_id, "SwitchInput"), 2_500);
        engine.set_rule("com.microsoft.VSCode", Some(en.into()));
        let resumed = engine.on_app_activated(app(chrome, "Chrome"), 2_800);
        assert_eq!(resumed.target_input, None);

        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 5, 3_000, 1, Some(10), 1, true, Some(false), Some("feishu.cn")),
            None,
            3_000,
        );
        assert!(engine.parked_site_context.is_some());
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 6, 3_100, 1, Some(10), 1, true, Some(false), Some("github.com")),
            None,
            3_100,
        );
        assert!(engine.parked_site_context.is_none());
    }

    #[test]
    fn active_browser_site_context_survives_self_app_activation_and_icons_stay_local() {
        let chrome = "com.google.Chrome";
        let self_id = "com.switchinput.app";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";

        let mut cfg = PersistedConfig::default();
        cfg.rules.insert(chrome.into(), en.into());
        cfg.rules.insert("site:feishu.cn".into(), zh.into());
        let mut engine = SwitchEngine::new(cfg, Some(self_id.into()));
        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(
                chrome,
                "inst1",
                1,
                1_050,
                1,
                Some(10),
                1,
                true,
                Some(true),
                Some("docs.feishu.cn"),
            ),
            None,
            1_050,
        );
        engine.on_app_activated(app(self_id, "SwitchInput"), 1_200);

        let (host, app_id, app_name) = engine.active_browser_site_context();
        assert_eq!(host.as_deref(), Some("docs.feishu.cn"));
        assert_eq!(app_id.as_deref(), Some(chrome));
        assert_eq!(app_name.as_deref(), Some("Chrome"));
        assert_eq!(
            engine.site_rule_effective_for_browser(chrome).as_deref(),
            Some(en)
        );

        assert!(engine.set_site_icon_uri("WWW.docs.feishu.cn", "file:///tmp/docs.png".into()));
        assert!(!engine.set_site_icon_uri("docs.feishu.cn", "file:///tmp/docs.png".into()));
        assert_eq!(
            engine.site_icon_uri("www.docs.feishu.cn").as_deref(),
            Some("file:///tmp/docs.png")
        );
        assert_eq!(engine.site_icon_uri("unknown.example.com"), None);
        assert!(!engine.config().apps.contains_key("site:docs.feishu.cn"));
        let snap = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        let row = snap
            .rows
            .iter()
            .find(|r| r.id == "site:feishu.cn")
            .expect("feishu row");
        assert_eq!(row.inherited_from, None);
        engine.set_site_icon_uri("feishu.cn", "file:///tmp/feishu.png".into());
        let snap2 = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        let row2 = snap2
            .rows
            .iter()
            .find(|r| r.id == "site:feishu.cn")
            .expect("feishu row");
        assert_eq!(row2.icon_uri.as_deref(), Some("file:///tmp/feishu.png"));
    }

    #[test]
    fn ephemeral_site_icons_cap_at_lru_limit_and_promote_when_persisted() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        for idx in 0..MAX_EPHEMERAL_SITE_ICONS {
            let host = format!("site{idx}.example.com");
            assert!(engine.set_ephemeral_site_icon_uri(
                &host,
                format!("data:image/png;base64,icon{idx}"),
            ));
        }
        assert!(!engine.set_ephemeral_site_icon_uri(
            "site0.example.com",
            "data:image/png;base64,icon0".into(),
        ));
        assert!(engine.set_ephemeral_site_icon_uri(
            "site32.example.com",
            "data:image/png;base64,icon32".into(),
        ));

        assert_eq!(
            engine.site_icon_uri("site0.example.com").as_deref(),
            Some("data:image/png;base64,icon0")
        );
        assert_eq!(engine.site_icon_uri("site1.example.com"), None);
        assert_eq!(engine.ephemeral_site_icons.len(), MAX_EPHEMERAL_SITE_ICONS);

        engine.set_rule("site:site0.example.com", Some("com.apple.keylayout.ABC".into()));
        let promoted = engine.promotable_ephemeral_site_icons();
        assert_eq!(
            promoted,
            vec![(
                "site0.example.com".to_owned(),
                "data:image/png;base64,icon0".to_owned()
            )]
        );
        assert_eq!(
            engine.site_icon_uri("site0.example.com").as_deref(),
            Some("data:image/png;base64,icon0")
        );
        assert!(engine.set_site_icon_uri("site0.example.com", "file:///tmp/site0.png".into()));
        assert!(engine.promotable_ephemeral_site_icons().is_empty());
        assert_eq!(
            engine.site_icon_uri("site0.example.com").as_deref(),
            Some("file:///tmp/site0.png")
        );
        assert!(engine.prune_unreferenced_site_icon_uris(&BTreeSet::new()));
        assert_eq!(engine.site_icon_uri("site0.example.com"), None);
    }

    #[test]
    fn c1_blur_degrade_parks_manual_override_and_restores_on_return() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let jp = "com.apple.inputmethod.Kotoeri.Japanese";
        let chrome = "com.google.Chrome";
        let mut sources = sample_sources();
        sources.push(InputSource {
            id: jp.into(),
            name: "Japanese".into(),
            short_label: "JA".into(),
            is_current: false,
            icon_uri: None,
        });
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sources, Some(jp.into()));
        engine.set_rule(chrome, Some(jp.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        let enter_site = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_050, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_050,
        );
        assert_eq!(enter_site.target_input.as_deref(), Some(zh));
        engine.on_input_source_changed(Some(zh.into()), 1_060);

        // Manual override to EN while on feishu.cn (ZH rule, browser JP rule).
        engine.on_input_source_changed(Some(en.into()), 1_100);

        // Popup/modal blurs browser window for >120ms.
        let blur = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_200, 1, Some(10), 1, false, Some(false), Some("feishu.cn")),
            None,
            1_200,
        );
        assert_eq!(blur.target_input, None);
        let degraded = engine
            .poll_deadlines(1_320)
            .expect("blur should degrade to browser rule at 120ms");
        assert_eq!(degraded.target_input.as_deref(), Some(jp));
        engine.on_input_source_changed(Some(jp.into()), 1_325);

        // Returning to same tab/host restores manual EN override instead of ZH rule.
        let restored = engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 1_500, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_500,
        );
        assert_eq!(restored.target_input.as_deref(), Some(en));
    }

    #[test]
    fn c3_out_of_order_pre_activation_and_resume_promotion_do_not_stall() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let vscode = "com.microsoft.VSCode";

        // Multi-window out-of-order: BrowserSiteChanged arrives 2ms before AppActivated.
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));
        engine.on_app_activated(app(vscode, "VS Code"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_198, 1, Some(10), 2, true, Some(true), Some("feishu.cn")),
            None,
            1_198,
        );
        let enter_multi = engine.on_app_activated(app(chrome, "Chrome"), 1_200);
        assert_eq!(enter_multi.target_input.as_deref(), Some(zh));
        assert!(engine.browser_resolving.is_none());

        // Single-window out-of-order: BrowserSiteChanged arrives 2ms before AppActivated.
        let mut single = SwitchEngine::new(PersistedConfig::default(), None);
        single.sync_input_sources(sample_sources(), Some(en.into()));
        single.set_rule(chrome, Some(en.into()));
        single.set_rule("site:feishu.cn", Some(zh.into()));
        single.on_app_activated(app(vscode, "VS Code"), 2_000);
        single.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 2_198, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            2_198,
        );
        let enter_single = single.on_app_activated(app(chrome, "Chrome"), 2_200);
        assert_eq!(enter_single.target_input.as_deref(), Some(zh));

        // Single-window live update >50ms before AppActivated must still promote after 150ms.
        let mut stalled = SwitchEngine::new(PersistedConfig::default(), None);
        stalled.sync_input_sources(sample_sources(), Some(en.into()));
        stalled.set_rule(chrome, Some(en.into()));
        stalled.set_rule("site:feishu.cn", Some(zh.into()));
        stalled.on_app_activated(app(chrome, "Chrome"), 3_000);
        stalled.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 3_050, 1, Some(10), 1, true, Some(true), None),
            None,
            3_050,
        );
        stalled.on_app_activated(app(vscode, "VS Code"), 3_100);
        // Arrives 100ms before AppActivated(Chrome), so outside the 50ms reorder window.
        stalled.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 3_200, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            3_200,
        );
        let enter_late = stalled.on_app_activated(app(chrome, "Chrome"), 3_300);
        assert_eq!(enter_late.target_input.as_deref(), Some(en));
        assert_eq!(stalled.next_deadline_ms(), Some(3_450));
        assert!(stalled.poll_deadlines(3_449).is_none());
        let promoted = stalled
            .poll_deadlines(3_450)
            .expect("resume promotion should reconcile stalled visit at 150ms");
        assert_eq!(promoted.target_input.as_deref(), Some(zh));
    }

    #[test]
    fn c4_apply_recommended_records_self_app_modifications_and_invalidates_parked_context() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let self_id = "com.switchinput.app";
        let editor = "com.microsoft.VSCode";

        let mut cfg = PersistedConfig::default();
        cfg.stats.insert(
            "site:feishu.cn".into(),
            stats_from_explicit_samples(&[(zh, UNCONFIGURED_MIN_SAMPLES, true)], 1_000),
        );
        cfg.stats.insert(
            editor.into(),
            stats_from_explicit_samples(&[(zh, UNCONFIGURED_MIN_SAMPLES, true)], 1_000),
        );
        let mut engine = SwitchEngine::new(cfg, Some(self_id.into()));
        engine.sync_input_sources(sample_sources(), Some(en.into()));

        // Enter Chrome on feishu.cn, override to EN, and park via blur.
        engine.on_app_activated(app(chrome, "Chrome"), 1_000);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 1_050, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_050,
        );
        engine.on_input_source_changed(Some(en.into()), 1_060);
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 2, 1_100, 1, Some(10), 1, false, Some(false), Some("feishu.cn")),
            None,
            1_100,
        );
        engine.poll_deadlines(1_220);
        assert!(engine.parked_site_context.is_some());

        // Activate self_app and apply recommended sites: must invalidate parked context
        // and track modification in self_app_modified_rule_keys.
        engine.on_app_activated(app(self_id, "SwitchInput"), 1_300);
        let site_res = engine.apply_recommended_sites();
        assert_eq!(site_res.updated, 1);
        assert!(engine.parked_site_context.is_none());
        assert!(engine.self_app_modified_rule_keys.contains("site:feishu.cn"));

        let app_res = engine.apply_recommended_all();
        assert_eq!(app_res.updated, 1);
        assert!(engine.self_app_modified_rule_keys.contains(editor));

        // Re-focus feishu.cn inside Chrome and return from self_app -> applies new ZH rule.
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 3, 1_400, 1, Some(10), 1, true, Some(true), Some("feishu.cn")),
            None,
            1_400,
        );
        let back = engine.on_app_activated(app(chrome, "Chrome"), 1_500);
        assert_eq!(back.target_input.as_deref(), Some(zh));
    }

    #[test]
    fn c9_newer_conn_id_accepts_seq_reset_and_ignores_stale_disconnect() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));
        engine.on_app_activated(app(chrome, "Chrome"), 1_000);

        let mut old_ev = site_event(chrome, "inst1", 50, 1_100, 1, Some(10), 1, true, Some(true), None);
        old_ev.conn_id = 1;
        engine.on_browser_site_changed(old_ev, None, 1_100);

        // SW restart reconnects with conn_id=2 and resets seq=1 (even with earlier ts).
        let mut new_ev = site_event(
            chrome,
            "inst1",
            1,
            1_050,
            1,
            Some(10),
            1,
            true,
            Some(true),
            Some("feishu.cn"),
        );
        new_ev.conn_id = 2;
        let switched = engine.on_browser_site_changed(new_ev, None, 1_200);
        assert_eq!(switched.target_input.as_deref(), Some(zh));

        // Delayed frame from old conn_id=1 must be ignored.
        let mut late_old_ev =
            site_event(chrome, "inst1", 99, 9_999, 1, Some(10), 1, true, Some(true), None);
        late_old_ev.conn_id = 1;
        assert_eq!(engine.on_browser_site_changed(late_old_ev, None, 1_250).target_input, None);
        assert_eq!(
            engine.active_browser_site_context().0.as_deref(),
            Some("feishu.cn")
        );

        // Delayed non-exit and exit disconnects from old conn_id=1 must not mark or evict conn_id=2.
        let stale_soft = engine.on_browser_host_disconnected(
            BrowserHostDisconnect {
                conn_id: 1,
                browser_app_id: chrome.into(),
                instance_id: "inst1".into(),
                browser_exited: false,
            },
            1_300,
        );
        assert_eq!(stale_soft.target_input, None);
        assert!(engine.browser_states[chrome]["inst1"].stale_until_ms.is_none());

        let stale_exit = engine.on_browser_host_disconnected(
            BrowserHostDisconnect {
                conn_id: 1,
                browser_app_id: chrome.into(),
                instance_id: "inst1".into(),
                browser_exited: true,
            },
            1_350,
        );
        assert_eq!(stale_exit.target_input, None);
        assert!(engine.browser_states[chrome].contains_key("inst1"));
        assert_eq!(
            engine.active_browser_site_context().0.as_deref(),
            Some("feishu.cn")
        );
    }

    #[test]
    fn c10_active_browser_site_context_does_not_leak_unfocused_or_older_host() {
        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.on_app_activated(app(chrome, "Chrome"), 1_000);

        // Unfocused instance has feishu.cn; focused instance has host: None (e.g. newtab).
        engine.on_browser_site_changed(
            site_event(chrome, "inst_old", 1, 1_050, 1, Some(1), 1, false, Some(false), Some("feishu.cn")),
            None,
            1_050,
        );
        engine.on_browser_site_changed(
            site_event(chrome, "inst_focused", 2, 1_100, 2, Some(2), 1, true, Some(true), None),
            None,
            1_100,
        );
        assert_eq!(engine.active_browser_site_context(), (None, None, None));

        // All instances unfocused; most recent instance has host: None.
        engine.on_browser_site_changed(
            site_event(chrome, "inst_focused", 3, 1_200, 2, Some(2), 1, false, Some(false), None),
            None,
            1_200,
        );
        assert_eq!(engine.active_browser_site_context(), (None, None, None));
    }

    #[test]
    fn multi_window_browser_resolving_fallback_is_not_overturned_by_pre_visit_live_snapshot() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let vscode = "com.microsoft.VSCode";

        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        // Two browser instances: inst1 starts on an unfocused non-site tab so resume != live later.
        engine.on_browser_site_changed(
            site_event(chrome, "inst1", 1, 900, 1, Some(1), 1, false, Some(false), None),
            None,
            900,
        );
        engine.on_browser_site_changed(
            site_event(chrome, "inst2", 1, 950, 2, Some(2), 1, false, Some(false), None),
            None,
            950,
        );
        engine.on_app_activated(app(vscode, "VS Code"), 1_000);

        // inst1 reports focused feishu.cn 100ms before Chrome activation (outside reorder window).
        engine.on_browser_site_changed(
            site_event(
                chrome,
                "inst1",
                2,
                1_100,
                1,
                Some(1),
                1,
                true,
                Some(true),
                Some("feishu.cn"),
            ),
            None,
            1_100,
        );

        let enter = engine.on_app_activated(app(chrome, "Chrome"), 1_200);
        assert_eq!(enter.target_input, None);
        assert_eq!(engine.next_deadline_ms(), Some(1_250));

        let fallback = engine
            .poll_deadlines(1_250)
            .expect("BrowserResolving must fall back to Chrome rule at +50ms");
        assert_eq!(fallback.target_input.as_deref(), Some(en));
        assert_eq!(engine.next_deadline_ms(), None);
        assert!(engine.poll_deadlines(1_350).is_none());

        let snap = engine.snapshot(
            permission(),
            true,
            SyncRuntimeState::Idle,
            None,
            None,
            SyncSecretsPresence::default(),
        );
        assert_eq!(snap.active_target_id.as_deref(), Some(chrome));
    }

    #[test]
    fn multi_window_unchanged_stale_frame_does_not_bypass_browser_resolving() {
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let chrome = "com.google.Chrome";
        let vscode = "com.microsoft.VSCode";

        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some(en.into()));
        engine.set_rule(chrome, Some(en.into()));
        engine.set_rule("site:feishu.cn", Some(zh.into()));

        engine.on_browser_site_changed(
            site_event(
                chrome,
                "inst1",
                1,
                1_000,
                1,
                Some(1),
                1,
                true,
                Some(true),
                Some("feishu.cn"),
            ),
            None,
            1_000,
        );
        engine.on_browser_site_changed(
            site_event(chrome, "inst2", 1, 1_010, 2, Some(2), 1, false, Some(false), None),
            None,
            1_010,
        );
        engine.on_app_activated(app(vscode, "VS Code"), 1_050);

        // Identical frame with old ts=1000 arrives just before Chrome reactivation.
        engine.on_browser_site_changed(
            site_event(
                chrome,
                "inst1",
                2,
                1_000,
                1,
                Some(1),
                1,
                true,
                Some(true),
                Some("feishu.cn"),
            ),
            None,
            1_190,
        );
        let enter_old_ts = engine.on_app_activated(app(chrome, "Chrome"), 1_200);
        assert_eq!(enter_old_ts.target_input, None);
        assert!(engine.browser_resolving.is_some());

        // Leave again and send an unchanged frame with fresh ts=1390 -> still must enter BrowserResolving.
        engine.on_app_activated(app(vscode, "VS Code"), 1_250);
        engine.on_browser_site_changed(
            site_event(
                chrome,
                "inst1",
                3,
                1_390,
                1,
                Some(1),
                1,
                true,
                Some(true),
                Some("feishu.cn"),
            ),
            None,
            1_390,
        );
        let enter_fresh_ts = engine.on_app_activated(app(chrome, "Chrome"), 1_400);
        assert_eq!(enter_fresh_ts.target_input, None);
        assert!(engine.browser_resolving.is_some());
    }
}
