use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::{
    AUTO_SWITCH_SUPPRESS_MS, ActionResult, AppEntry, AppRowSnapshot, AppSnapshot,
    EARLY_SWITCH_WINDOW_MS, HABIT_CHANGE_MIN_SAMPLES, HABIT_CHANGE_RATIO_DEN,
    HABIT_CHANGE_RATIO_NUM, HABIT_OVERRIDE_STREAK_MIN, IMPLICIT_MIN_CHARS, InputPreferenceStats,
    InputSource, KeyEventInfo, PRE_LEAVE_SWITCH_GUARD_MS, PermissionStatus, PersistedConfig,
    RuleRevision, SyncBackendKind, SyncDocument, SyncRuntimeState, SyncSecretsPresence,
    SyncSettings, SyncStatusSnapshot, UNCONFIGURED_MIN_SAMPLES, UNCONFIGURED_RATIO_DEN,
    UNCONFIGURED_RATIO_NUM, VISIT_IDLE_SETTLE_MS, VISIT_SETTLE_CHARS, merge_app_entry,
    normalized_icon_uri,
};

const TOMBSTONE_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const SYNC_SCHEMA_VERSION: u32 = 1;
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
struct AutoSwitchSuppression {
    target_input_id: String,
    expires_at_ms: u64,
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
    app: AppEntry,
    entered_at_ms: u64,
    paused_ms: u64,
    entry_input_id: Option<String>,
    settled: bool,
    pending: Option<PendingPreference>,
    auto_switch: Option<AutoSwitchSuppression>,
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

#[derive(Debug)]
pub struct SwitchEngine {
    config: PersistedConfig,
    discovered_apps: BTreeMap<String, AppEntry>,
    input_sources: Vec<InputSource>,
    current_input_id: Option<String>,
    current_visit: Option<AppVisit>,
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

    pub fn export_sync_document(&self, platform: &str) -> SyncDocument {
        SyncDocument {
            schema_version: SYNC_SCHEMA_VERSION,
            platform: platform.to_owned(),
            rules: self.config.rule_revisions.clone(),
        }
    }

    pub fn merge_sync_document(
        &mut self,
        remote: &SyncDocument,
        expected_platform: &str,
        now_ms: u64,
    ) -> Result<(bool, bool), String> {
        if remote.platform != expected_platform {
            return Err(format!(
                "Sync platform mismatch: expected {expected_platform}, got {}",
                remote.platform
            ));
        }

        let mut remote_rules = remote.rules.clone();
        let remote_had_stale = remote.rules.values().any(|revision| {
            revision.input_id.is_none()
                && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS
        });
        remote_rules.retain(|_, revision| {
            !(revision.input_id.is_none()
                && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS)
        });

        let cleanup_local = self.config.rule_revisions.iter().any(|(_, revision)| {
            revision.input_id.is_none()
                && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS
        });
        if cleanup_local {
            self.config.rule_revisions.retain(|_, revision| {
                !(revision.input_id.is_none()
                    && now_ms.saturating_sub(revision.updated_at_ms) > TOMBSTONE_TTL_MS)
            });
        }

        let mut app_ids: Vec<String> = self
            .config
            .rule_revisions
            .keys()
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

        if local_changed {
            self.bump_revision();
        }
        let remote_needs_push =
            self.config.rule_revisions != remote_rules || remote_had_stale;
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
        let app_name = self
            .config
            .apps
            .get(app_id)
            .map(|entry| entry.name.clone())
            .or_else(|| {
                self.discovered_apps
                    .get(app_id)
                    .map(|entry| entry.name.clone())
            })
            .unwrap_or_else(|| app_id.to_owned());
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
        let local_rule = self.config.rules.get(app_id).cloned();
        let local_revision = self.config.rule_revisions.get(app_id).cloned();
        let mut changed = local_rule != revision.input_id || local_revision.as_ref() != Some(revision);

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
            }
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

    pub fn on_programmatic_input_source_sync(
        &mut self,
        input_id: Option<String>,
        now_ms: u64,
        switch_succeeded: bool,
    ) -> bool {
        let normalized = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if switch_succeeded || normalized.is_some() {
            self.update_current_input_id(normalized.clone());
        }
        if self.is_self_app_active() {
            return false;
        }
        if switch_succeeded {
            let Some(visit) = self.current_visit.as_mut() else {
                return false;
            };
            let suppressed_target = visit
                .auto_switch
                .as_ref()
                .map(|suppression| suppression.target_input_id.clone())
                .or_else(|| normalized.clone());
            if visit.pending.is_none() && !visit.settled && suppressed_target.is_some() {
                visit.entry_input_id = suppressed_target.clone();
            }
            if let Some(target_id) = suppressed_target {
                let active_now_ms = visit.active_now_ms(now_ms);
                visit.auto_switch = Some(AutoSwitchSuppression {
                    target_input_id: target_id,
                    expires_at_ms: active_now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS),
                });
            }
            return false;
        }
        if let Some(visit) = self.current_visit.as_mut() {
            visit.auto_switch = None;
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
        if self.self_app_id.as_deref() == Some(app.id.as_str()) {
            if self.self_app_entered_at_ms.is_none() {
                self.self_app_entered_at_ms = Some(now_ms);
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
            .is_some_and(|visit| visit.app.id == app.id);

        if same_as_current
            && let Some(self_entered_at) = self.self_app_entered_at_ms.take()
        {
            self.refresh_app_metadata(&app);
            let target_input = if self.config.enabled {
                self.config.rules.get(&app.id).cloned()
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
            let pause_ms = now_ms.saturating_sub(self_entered_at);
            if let Some(visit) = self.current_visit.as_mut() {
                if !app.name.trim().is_empty() && visit.app.name != app.name {
                    visit.app.name = app.name;
                }
                if normalized_icon_uri(visit.app.icon_uri.as_deref()).is_none()
                    && let Some(icon_uri) = normalized_icon_uri(app.icon_uri.as_deref())
                {
                    visit.app.icon_uri = Some(icon_uri);
                }
                visit.paused_ms = visit.paused_ms.saturating_add(pause_ms);
                if let Some(target_id) = target_input.as_ref() {
                    let active_now_ms = visit.active_now_ms(now_ms);
                    visit.auto_switch = Some(AutoSwitchSuppression {
                        target_input_id: target_id.clone(),
                        expires_at_ms: active_now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS),
                    });
                }
            }
            self.bump_revision();
            return AppActivationOutcome {
                target_input,
                stats_recorded,
            };
        }

        let leave_ms = self.self_app_entered_at_ms.take().unwrap_or(now_ms);
        if same_as_current {
            return AppActivationOutcome {
                target_input: None,
                stats_recorded: false,
            };
        }

        let stats_recorded = self.settle_current_visit(leave_ms, true);
        self.refresh_app_metadata(&app);

        let target_input = if self.config.enabled {
            self.config.rules.get(&app.id).cloned()
        } else {
            None
        };
        if target_input.is_none() && observed_input.is_some() {
            self.update_current_input_id(observed_input.clone());
        }
        let entry_input_id = target_input
            .clone()
            .or(observed_input)
            .or_else(|| self.current_input_id.clone());
        let auto_switch = target_input.as_ref().map(|target_id| AutoSwitchSuppression {
            target_input_id: target_id.clone(),
            expires_at_ms: now_ms.saturating_add(AUTO_SWITCH_SUPPRESS_MS),
        });

        self.current_visit = Some(AppVisit {
            app,
            entered_at_ms: now_ms,
            paused_ms: 0,
            entry_input_id,
            settled: false,
            pending: None,
            auto_switch,
        });
        self.bump_revision();
        AppActivationOutcome {
            target_input,
            stats_recorded,
        }
    }

    pub fn on_input_source_changed(&mut self, input_id: Option<String>, now_ms: u64) -> bool {
        let new_id = input_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let previous_input_id = self.current_input_id.clone();
        self.update_current_input_id(new_id.clone());

        if self.is_self_app_active() {
            return false;
        }
        let Some(new_id) = new_id else {
            return false;
        };
        if self
            .current_visit
            .as_ref()
            .is_none_or(|visit| visit.settled)
        {
            return false;
        }

        if let Some(visit) = self.current_visit.as_mut()
            && let Some(suppression) = visit.auto_switch.clone()
        {
            let active_now_ms = visit.active_now_ms(now_ms);
            if active_now_ms <= suppression.expires_at_ms && suppression.target_input_id == new_id {
                visit.auto_switch = None;
                if visit.pending.is_none() {
                    visit.entry_input_id = Some(new_id);
                } else if let Some(pending) = visit.pending.as_mut()
                    && !pending.explicit
                    && pending.input_id != new_id
                {
                    pending.input_id = new_id;
                }
                return false;
            }
            visit.auto_switch = None;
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

        let active_auto_switch_target = self
            .current_visit
            .as_ref()
            .and_then(|visit| {
                let active_now_ms = visit.active_now_ms(now_ms);
                visit
                    .auto_switch
                    .as_ref()
                    .filter(|suppression| active_now_ms <= suppression.expires_at_ms)
                    .map(|suppression| suppression.target_input_id.as_str())
            });
        let input_id = trimmed_observed
            .or(active_auto_switch_target)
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
            match visit.pending.as_mut() {
                Some(pending) if pending.input_id == input_id => {
                    pending.char_count = pending.char_count.saturating_add(1);
                    pending.typed_any_char = true;
                    pending.last_activity_ms = active_now_ms;
                }
                Some(_) | None => {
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
        let Some((visit_app, pending, active_now_ms)) = self.current_visit.as_mut().and_then(|visit| {
            if visit.settled {
                return None;
            }
            let active_now_ms = visit.active_now_ms(now_ms);
            let pending = visit.pending.take()?;
            Some((visit.app.clone(), pending, active_now_ms))
        }) else {
            return false;
        };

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

        let app_id = visit_app.id.clone();
        let previous_recommended = self
            .recommended_input_for(&app_id)
            .map(|(input_id, _)| input_id);
        let was_unseen = !self.config.apps.contains_key(&app_id);
        let had_no_samples = self
            .config
            .stats
            .get(&app_id)
            .is_none_or(|stats| stats.total == 0);

        let mut config_app = visit_app;
        config_app.is_running = false;
        self.config
            .apps
            .entry(app_id.clone())
            .or_insert(config_app);
        self.config
            .stats
            .entry(app_id.clone())
            .or_default()
            .record_preference(&pending.input_id, pending.explicit, now_ms);

        let next_recommended = self
            .recommended_input_for(&app_id)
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
            && visit.app.id == app_id
        {
            visit.pending = None;
        }
    }

    pub fn recommended_input_for(&self, app_id: &str) -> Option<(String, u32)> {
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

    pub fn set_rule(&mut self, app_id: &str, input_id: Option<String>) -> ActionResult {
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
            .config
            .apps
            .get(app_id)
            .map(|entry| entry.name.clone())
            .or_else(|| {
                self.discovered_apps
                    .get(app_id)
                    .map(|entry| entry.name.clone())
            })
            .unwrap_or_else(|| app_id.to_owned());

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
                self.record_rule_revision(app_id, None);
            }
        }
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

        let changed_ids: Vec<String> = app_ids
            .iter()
            .filter(|app_id| self.config.rules.get(*app_id) != normalized.as_ref())
            .cloned()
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
                    let app_name = self
                        .config
                        .apps
                        .get(app_id)
                        .map(|entry| entry.name.clone())
                        .or_else(|| {
                            self.discovered_apps
                                .get(app_id)
                                .map(|entry| entry.name.clone())
                        })
                        .unwrap_or_else(|| app_id.clone());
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
                    self.record_rule_revision(app_id, None);
                }
            }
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
        let app_id = app.id.trim().to_owned();
        if app_id.is_empty() {
            return ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "App ID cannot be empty".to_owned(),
                can_undo: self.undo_state.is_some(),
            };
        }
        let app_name = if app.name.trim().is_empty() {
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
                self.record_rule_revision(&app_id, snapshot.previous_rule);
            }
        }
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
                .map(|visit| visit.app.id.as_str())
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
                        name: app_id.clone(),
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
                let row = AppRowSnapshot {
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    icon_uri: normalized_icon_uri(entry.icon_uri.as_deref()),
                    configured_input_id,
                    recommended_input_id: recommended.as_ref().map(|(id, _)| id.clone()),
                    recommended_count: recommended.as_ref().map(|(_, count)| *count).unwrap_or(0),
                    use_count: entry.use_count,
                    total_samples,
                    last_seen_ms,
                    is_active: active_app_id == Some(entry.id.as_str()),
                    is_running: entry.is_running,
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
            .filter(|row| row.configured_input_id.is_none() && row.recommended_input_id.is_some())
            .count();

        AppSnapshot {
            revision: self.revision,
            enabled: self.config.enabled,
            current_input_id: self.current_input_id.clone(),
            active_app: if self.is_self_app_active() {
                None
            } else {
                self.current_visit.as_ref().map(|visit| visit.app.clone())
            },
            input_sources: self.input_sources.clone(),
            rows,
            pending_recommend_count,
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
                assert!(!engine.on_input_source_changed(Some(en.into()), 1_040));
                assert!(!engine.on_key_event(char_key(), None, 1_055));
                assert!(!engine.on_input_source_changed(Some(zh.into()), 1_070));
            }
            assert!(!engine.on_key_event(char_key(), None, 1_100));
            assert!(!engine.on_key_event(char_key(), None, 1_150));

            engine.on_app_activated(app(self_id, "SwitchInput"), 1_500);
            let returned = engine.on_app_activated(app(wechat, "WeChat"), 2_000);
            assert!(!returned.stats_recorded);
            assert_eq!(returned.target_input.as_deref(), Some(zh));

            assert!(engine.on_programmatic_input_source_sync(Some(en.into()), 2_001, false));
            assert_eq!(engine.current_input_id(), Some(en));
            assert!(!engine.on_input_source_changed(Some(en.into()), 2_300));
            assert!(!engine.on_idle_tick(5_400));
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
}
