use std::collections::{BTreeMap, btree_map::Entry};

use crate::model::{
    ActionResult, AppEntry, AppRowSnapshot, AppSnapshot, HABIT_CHANGE_MIN_CHARS,
    HABIT_CHANGE_RATIO_DEN, HABIT_CHANGE_RATIO_NUM, InputCharStats, InputSource, KeyEventInfo,
    PermissionStatus, PersistedConfig, UNCONFIGURED_MIN_CHARS, merge_app_entry,
    normalized_icon_uri,
};

#[derive(Debug, Clone)]
struct AppVisit {
    app: AppEntry,
}

#[derive(Debug, Clone)]
struct UndoState {
    description: String,
    previous_rules: BTreeMap<String, String>,
    previous_apps: BTreeMap<String, AppEntry>,
    previous_stats: BTreeMap<String, InputCharStats>,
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
    undo_state: Option<UndoState>,
    revision: u64,
    last_error: Option<String>,
}

impl SwitchEngine {
    pub fn new(mut config: PersistedConfig, self_app_id: Option<String>) -> Self {
        for app in config.apps.values_mut() {
            app.is_running = false;
        }
        Self {
            config,
            discovered_apps: BTreeMap::new(),
            input_sources: Vec::new(),
            current_input_id: None,
            current_visit: None,
            self_app_id,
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

    pub fn set_current_input_id(&mut self, input_id: Option<String>) {
        if self.current_input_id != input_id {
            self.current_input_id = input_id.clone();
            for source in &mut self.input_sources {
                source.is_current = input_id.as_deref() == Some(source.id.as_str());
            }
            self.bump_revision();
        }
    }

    pub fn current_input_id(&self) -> Option<&str> {
        self.current_input_id.as_deref()
    }

    pub fn on_app_activated(&mut self, app: AppEntry) -> Option<String> {
        if app.id.trim().is_empty() {
            return None;
        }
        if self.self_app_id.as_deref() == Some(app.id.as_str()) {
            if self.current_visit.take().is_some() {
                self.bump_revision();
            }
            return None;
        }
        if let Some(visit) = &self.current_visit
            && visit.app.id == app.id
        {
            return None;
        }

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

        let target_input = if self.config.enabled {
            self.config.rules.get(&app.id).cloned()
        } else {
            None
        };

        self.current_visit = Some(AppVisit { app });
        self.bump_revision();
        target_input
    }

    pub fn on_key_event(
        &mut self,
        key: KeyEventInfo,
        observed_input_id: Option<&str>,
        now_ms: u64,
    ) -> bool {
        if !key.is_real_char_input() {
            return false;
        }

        let Some(visit_app) = self.current_visit.as_ref().map(|visit| visit.app.clone()) else {
            return false;
        };

        let input_id = observed_input_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or(self.current_input_id.as_deref())
            .map(str::to_owned);
        let Some(input_id) = input_id else {
            return false;
        };

        let app_id = visit_app.id.clone();
        let previous_recommended = self
            .recommended_input_for(&app_id)
            .map(|(input_id, _)| input_id);
        let was_unseen = !self.config.apps.contains_key(&app_id);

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
            .record_char(&input_id, now_ms);

        let next_recommended = self
            .recommended_input_for(&app_id)
            .map(|(input_id, _)| input_id);
        if previous_recommended != next_recommended || was_unseen {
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
        let conflicts = self
            .leading_input_for(app_id)
            .is_some_and(|(best_id, _, _)| best_id != new_input_id);
        self.config.rules.insert(app_id.to_owned(), new_input_id);
        if conflicts {
            self.reset_stats_window(app_id);
        }
    }

    pub fn recommended_input_for(&self, app_id: &str) -> Option<(String, u32)> {
        let (best_id, best_count, considered_total) = self.leading_input_for(app_id)?;

        if let Some(configured_id) = self.config.rules.get(app_id) {
            if &best_id == configured_id
                || considered_total < HABIT_CHANGE_MIN_CHARS
                || best_count.saturating_mul(HABIT_CHANGE_RATIO_DEN)
                    < considered_total.saturating_mul(HABIT_CHANGE_RATIO_NUM)
            {
                return None;
            }
            return Some((best_id, best_count));
        }

        if considered_total >= UNCONFIGURED_MIN_CHARS && best_count > 0 {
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
        self.save_undo(&description);

        for (app_id, input_id) in &to_apply {
            self.config.rules.insert(app_id.clone(), input_id.clone());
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
        self.save_undo(&description);

        match normalized {
            Some(value) => {
                let entry = self.resolve_config_entry(app_id, &app_name);
                self.config
                    .apps
                    .entry(app_id.to_owned())
                    .or_insert(entry);
                self.apply_rule_and_reset_if_conflicting(app_id, value);
            }
            None => {
                self.config.rules.remove(app_id);
            }
        }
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
        self.save_undo(&description);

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
                }
                None => {
                    self.config.rules.remove(app_id);
                }
            }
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
        self.save_undo(&description);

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
            self.apply_rule_and_reset_if_conflicting(&app_id, input_id);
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
        self.config.rules = undo.previous_rules;
        self.config.apps = undo.previous_apps;
        self.config.stats = undo.previous_stats;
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
    ) -> AppSnapshot {
        let active_app_id = self
            .current_visit
            .as_ref()
            .map(|visit| visit.app.id.as_str());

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
            active_app: self.current_visit.as_ref().map(|visit| visit.app.clone()),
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
        }
    }

    fn save_undo(&mut self, description: &str) {
        self.undo_state = Some(UndoState {
            description: description.to_owned(),
            previous_rules: self.config.rules.clone(),
            previous_apps: self.config.apps.clone(),
            previous_stats: self.config.stats.clone(),
        });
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

    fn bump_revision(&mut self) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    use crate::model::{
        CHAR_WINDOW_CAPACITY, InputCharRun, InputCharStats,
        HABIT_CHANGE_MIN_CHARS, UNCONFIGURED_MIN_CHARS,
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

    fn stats_from_runs(runs: &[(&str, u32)], last_seen_ms: u64) -> InputCharStats {
        let mut stats = InputCharStats::default();
        for (input_id, count) in runs {
            stats.record_chars(input_id, *count, last_seen_ms);
        }
        stats
    }

    fn permission() -> PermissionStatus {
        PermissionStatus {
            platform: "macos".into(),
            supported: true,
            input_monitoring_granted: true,
            message: None,
        }
    }

    #[test]
    fn records_every_real_char_input_and_filters_autorepeat_and_shortcuts() {
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        assert_eq!(engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat")), None);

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

        assert!(engine.on_key_event(char_key(), pinyin, 1010));
        assert!(engine.on_key_event(char_key(), pinyin, 1020));
        assert!(engine.on_key_event(
            char_key(),
            Some("com.apple.keylayout.ABC"),
            1030,
        ));
        assert!(engine.on_key_event(char_key(), None, 1040));

        let stats = engine
            .config()
            .stats
            .get("com.tencent.xinWeChat")
            .expect("stats should be recorded");
        assert_eq!(stats.total, 4);
        assert_eq!(
            stats.runs,
            VecDeque::from([
                InputCharRun {
                    input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                    count: 2,
                },
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 2,
                },
            ])
        );
        assert_eq!(
            stats.counts(),
            BTreeMap::from([
                ("com.apple.keylayout.ABC".into(), 2),
                ("com.apple.inputmethod.SCIM.ITABC".into(), 2),
            ])
        );
    }

    #[test]
    fn char_window_evicts_oldest_chars_fifo_at_500() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"));

        for index in 0..300 {
            assert!(engine.on_key_event(
                char_key(),
                Some("com.apple.keylayout.ABC"),
                index,
            ));
        }
        for index in 0..250 {
            assert!(engine.on_key_event(
                char_key(),
                Some("com.apple.inputmethod.SCIM.ITABC"),
                1_000 + index,
            ));
        }
        for index in 0..100 {
            assert!(engine.on_key_event(
                char_key(),
                Some("com.apple.inputmethod.SCIM.ITABC"),
                2_000 + index,
            ));
        }

        let stats = engine
            .config()
            .stats
            .get("com.tencent.xinWeChat")
            .expect("stats should be recorded");
        assert_eq!(stats.total, CHAR_WINDOW_CAPACITY);
        assert_eq!(
            stats.counts(),
            BTreeMap::from([
                ("com.apple.keylayout.ABC".into(), 150),
                ("com.apple.inputmethod.SCIM.ITABC".into(), 350),
            ])
        );
        assert_eq!(
            stats.runs,
            VecDeque::from([
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 150,
                },
                InputCharRun {
                    input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                    count: 350,
                },
            ])
        );
    }

    #[test]
    fn revision_only_bumps_for_new_app_or_recommendation_changes() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));
        engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat"));
        let after_activation = engine.revision();

        assert!(engine.on_key_event(
            char_key(),
            Some("com.apple.inputmethod.SCIM.ITABC"),
            1,
        ));
        assert_eq!(engine.revision(), after_activation + 1);

        let after_first_key = engine.revision();
        for index in 0..8 {
            assert!(engine.on_key_event(
                char_key(),
                Some("com.apple.inputmethod.SCIM.ITABC"),
                10 + index,
            ));
            assert_eq!(engine.revision(), after_first_key);
        }
        assert_eq!(
            engine.config().stats["com.tencent.xinWeChat"].total,
            UNCONFIGURED_MIN_CHARS - 1
        );

        assert!(engine.on_key_event(
            char_key(),
            Some("com.apple.inputmethod.SCIM.ITABC"),
            100,
        ));
        assert_eq!(engine.revision(), after_first_key + 1);

        let after_threshold = engine.revision();
        assert!(engine.on_key_event(
            char_key(),
            Some("com.apple.inputmethod.SCIM.ITABC"),
            200,
        ));
        assert_eq!(engine.revision(), after_threshold);
    }

    #[test]
    fn unconfigured_app_needs_ten_chars_and_prefers_known_input_sources() {
        let mut config = PersistedConfig::default();
        config.stats.insert(
            "app.below".into(),
            stats_from_runs(&[("com.apple.keylayout.ABC", 9)], 100),
        );
        config.stats.insert(
            "app.reached".into(),
            stats_from_runs(
                &[("com.apple.inputmethod.SCIM.ITABC", 10)],
                200,
            ),
        );
        config.stats.insert(
            "app.unknown-only".into(),
            stats_from_runs(
                &[("com.apple.inputmethod.SCIM.WBX", 12)],
                300,
            ),
        );
        config.stats.insert(
            "app.mixed".into(),
            stats_from_runs(
                &[
                    ("com.apple.inputmethod.SCIM.WBX", 40),
                    ("com.apple.keylayout.ABC", 10),
                ],
                400,
            ),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        assert_eq!(engine.recommended_input_for("app.below"), None);
        assert_eq!(
            engine.recommended_input_for("app.reached"),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 10))
        );
        assert_eq!(
            engine.recommended_input_for("app.unknown-only"),
            Some(("com.apple.inputmethod.SCIM.WBX".into(), 12))
        );
        assert_eq!(
            engine.recommended_input_for("app.mixed"),
            Some(("com.apple.keylayout.ABC".into(), 10))
        );
    }

    #[test]
    fn configured_habit_change_requires_30_chars_and_60_percent() {
        let app_id = "com.microsoft.VSCode";
        let configured = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let mut below_count = PersistedConfig::default();
        below_count.rules.insert(app_id.into(), configured.into());
        below_count
            .stats
            .insert(app_id.into(), stats_from_runs(&[(pinyin, 29)], 100));
        let below_count = SwitchEngine::new(below_count, None);
        assert_eq!(below_count.recommended_input_for(app_id), None);

        let mut below_ratio = PersistedConfig::default();
        below_ratio.rules.insert(app_id.into(), configured.into());
        below_ratio.stats.insert(
            app_id.into(),
            stats_from_runs(&[(pinyin, 30), (configured, 22)], 200),
        );
        let below_ratio = SwitchEngine::new(below_ratio, None);
        assert_eq!(below_ratio.recommended_input_for(app_id), None);

        let mut exact_ratio = PersistedConfig::default();
        exact_ratio.rules.insert(app_id.into(), configured.into());
        exact_ratio.stats.insert(
            app_id.into(),
            stats_from_runs(&[(pinyin, 30), (configured, 20)], 300),
        );
        let exact_ratio = SwitchEngine::new(exact_ratio, None);
        assert_eq!(
            exact_ratio.recommended_input_for(app_id),
            Some((pinyin.into(), HABIT_CHANGE_MIN_CHARS))
        );
    }

    #[test]
    fn ignores_self_app_activation() {
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        assert_eq!(engine.on_app_activated(app("com.switchinput.app", "SwitchInput")), None);
        assert!(!engine.on_key_event(char_key(), Some("com.apple.keylayout.ABC"), 100));
        assert!(engine.config().apps.is_empty());
    }

    #[test]
    fn auto_switches_only_when_enabled_and_rule_exists() {
        let mut engine = SwitchEngine::new(PersistedConfig::default(), None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));
        engine.set_rule("com.tencent.xinWeChat", Some("com.apple.inputmethod.SCIM.ITABC".into()));

        assert_eq!(
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat")),
            Some("com.apple.inputmethod.SCIM.ITABC".into())
        );

        engine.set_enabled(false);
        engine.on_app_activated(app("com.microsoft.VSCode", "VS Code"));
        assert_eq!(
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat")),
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
            stats_from_runs(
                &[
                    ("com.apple.inputmethod.SCIM.ITABC", 40),
                    ("com.apple.keylayout.ABC", 5),
                ],
                100,
            ),
        );
        config.stats.insert(
            "com.microsoft.VSCode".into(),
            stats_from_runs(
                &[
                    ("com.apple.keylayout.ABC", 10),
                    ("com.apple.inputmethod.SCIM.ITABC", 1),
                ],
                200,
            ),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), Some("com.apple.keylayout.ABC".into()));

        let before_snap = engine.snapshot(permission(), true);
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
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 40))
        );
        assert_eq!(engine.snapshot(permission(), true).pending_recommend_count, 0);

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
            Some(("com.apple.keylayout.ABC".into(), 10))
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
            stats_from_runs(&[(pinyin, 40), (abc, 5)], 100),
        );
        config.stats.insert(
            "app.choose-current".into(),
            stats_from_runs(&[(pinyin, 40), (abc, 5)], 200),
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
            Some((pinyin.into(), 40))
        );

        engine.set_rule("app.choose-current", Some(pinyin.into()));
        assert_eq!(
            engine.config().stats["app.choose-current"].total,
            45
        );
        assert_eq!(engine.recommended_input_for("app.choose-current"), None);
        engine.set_rule("app.choose-current", None);
        assert_eq!(
            engine.config().stats["app.choose-current"].total,
            45
        );
        assert_eq!(
            engine.recommended_input_for("app.choose-current"),
            Some((pinyin.into(), 40))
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
                stats_from_runs(&[(pinyin, 40), (abc, 5)], 100),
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
            .snapshot(permission(), true)
            .rows
            .iter()
            .all(|row| row.recommended_input_id.is_none()));

        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.one"),
            Some((pinyin.into(), 40))
        );
        assert_eq!(
            engine.recommended_input_for("app.two"),
            Some((pinyin.into(), 40))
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

        let snapshot = engine.snapshot(permission(), true);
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
            stats_from_runs(&[("com.apple.keylayout.ABC", 5)], 900),
        );
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_discovered_apps(vec![app_with_usage(
            "com.example.app",
            "Example Application",
            30,
            500,
        )]);

        let snapshot = engine.snapshot(permission(), true);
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

        let snapshot = engine.snapshot(permission(), true);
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

        let snapshot = engine.snapshot(permission(), true);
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
        engine.on_app_activated(AppEntry {
            id: "app.backfill".into(),
            name: "Backfill".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: Some("file:///backfilled@2x.png".into()),
            is_running: false,
        });
        engine.on_app_activated(AppEntry {
            id: "app.existing".into(),
            name: "Existing".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: Some("file:///replacement@2x.png".into()),
            is_running: false,
        });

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
            stats_from_runs(&[(pinyin, 40), (abc, 5)], 100),
        );
        config.stats.insert(
            "t0.input-recent".into(),
            stats_from_runs(&[(abc, 10)], 200),
        );
        config.stats.insert(
            "t0.input-old".into(),
            stats_from_runs(&[(abc, 10)], 100),
        );
        config.stats.insert(
            "t0.input-five".into(),
            stats_from_runs(&[(abc, 5)], 999),
        );
        config.stats.insert(
            "t1.rec-high".into(),
            stats_from_runs(&[(pinyin, 10)], 500),
        );
        config.stats.insert(
            "t1.rec-low".into(),
            stats_from_runs(&[(pinyin, 10)], 400),
        );
        config.stats.insert(
            "t1.input-8".into(),
            stats_from_runs(&[(abc, 8)], 300),
        );
        config.stats.insert(
            "t1.input-3-high-use".into(),
            stats_from_runs(&[(abc, 3)], 600),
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

        let snapshot = engine.snapshot(permission(), true);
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
        assert_eq!(row("t0.habit").total_samples, 45);
        assert_eq!(
            row("t0.habit").recommended_input_id.as_deref(),
            Some(pinyin)
        );
        assert_eq!(row("t1.input-3-high-use").use_count, 5_000);
        assert!(row("t2.running-high").is_running);
        assert!(!row("t2.stopped-recent").is_running);
    }

    #[test]
    fn self_activation_clears_current_visit_and_retriggers_return_auto_switch() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";
        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.sync_input_sources(sample_sources(), Some(abc.into()));
        engine.set_rule("com.tencent.xinWeChat", Some(pinyin.into()));

        assert_eq!(
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat")),
            Some(pinyin.into())
        );
        let rev_before_self = engine.revision();
        assert_eq!(
            engine.on_app_activated(app("com.switchinput.app", "SwitchInput")),
            None
        );
        assert_eq!(engine.revision(), rev_before_self + 1);

        assert!(!engine.on_key_event(char_key(), Some(abc), 1_000));
        assert!(!engine.config().stats.contains_key("com.tencent.xinWeChat"));

        assert_eq!(
            engine.on_app_activated(app("com.tencent.xinWeChat", "WeChat")),
            Some(pinyin.into())
        );
    }

    #[test]
    fn conflicting_rule_clears_sub_threshold_stats_across_set_batch_and_add_app() {
        let abc = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let mut config = PersistedConfig::default();
        config
            .stats
            .insert("app.single".into(), stats_from_runs(&[(pinyin, 20)], 100));
        config
            .stats
            .insert("app.batch".into(), stats_from_runs(&[(pinyin, 20)], 100));
        config
            .stats
            .insert("app.added".into(), stats_from_runs(&[(pinyin, 40)], 100));
        let mut engine = SwitchEngine::new(config, None);
        engine.sync_input_sources(sample_sources(), None);

        assert_eq!(
            engine.recommended_input_for("app.single"),
            Some((pinyin.into(), 20))
        );
        engine.set_rule("app.single", Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.single"));
        engine.on_app_activated(app("app.single", "Single"));
        for offset in 0..10 {
            assert!(engine.on_key_event(char_key(), Some(pinyin), 200 + offset));
        }
        assert_eq!(engine.recommended_input_for("app.single"), None);
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.single"),
            Some((pinyin.into(), 20))
        );

        engine.batch_set_rule(&["app.batch".into()], Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.batch"));
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.batch"),
            Some((pinyin.into(), 20))
        );

        engine.add_app(app("app.added", "Added"), Some(abc.into()));
        assert!(!engine.config().stats.contains_key("app.added"));
        assert_eq!(engine.recommended_input_for("app.added"), None);
        assert_eq!(engine.undo().updated, 1);
        assert_eq!(
            engine.recommended_input_for("app.added"),
            Some((pinyin.into(), 40))
        );
    }

    #[test]
    fn configured_habit_change_uses_total_chars_for_30_char_threshold() {
        let app_id = "com.microsoft.VSCode";
        let configured = "com.apple.keylayout.ABC";
        let pinyin = "com.apple.inputmethod.SCIM.ITABC";

        let case = |runs: &[(&str, u32)]| {
            let mut config = PersistedConfig::default();
            config.rules.insert(app_id.into(), configured.into());
            config.stats.insert(app_id.into(), stats_from_runs(runs, 100));
            let mut engine = SwitchEngine::new(config, None);
            engine.sync_input_sources(sample_sources(), None);
            engine.recommended_input_for(app_id)
        };

        assert_eq!(case(&[(pinyin, 24), (configured, 6)]), Some((pinyin.into(), 24)));
        assert_eq!(case(&[(pinyin, 18), (configured, 12)]), Some((pinyin.into(), 18)));
        assert_eq!(case(&[(pinyin, 17), (configured, 13)]), None);
        assert_eq!(case(&[(pinyin, 29)]), None);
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
        let snap = engine.snapshot(permission(), true);
        let ids: Vec<&str> = snap.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, vec!["app.obsidian", "app.safari"]);
        assert!(!snap.rows[1].is_running);

        engine.sync_discovered_apps(vec![app_with_usage("app.obsidian", "Obsidian", 500, 900)]);
        let snap_absent = engine.snapshot(permission(), true);
        let safari = snap_absent
            .rows
            .iter()
            .find(|row| row.id == "app.safari")
            .expect("safari row should remain from config.apps");
        assert!(!safari.is_running);
        assert_eq!(snap_absent.rows[0].id, "app.obsidian");
    }
}
