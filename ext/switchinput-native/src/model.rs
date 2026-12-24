use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;
pub const PREFERENCE_WINDOW_CAPACITY: u32 = 20;
pub const UNCONFIGURED_MIN_SAMPLES: u32 = 3;
pub const UNCONFIGURED_RATIO_NUM: u32 = 7;
pub const UNCONFIGURED_RATIO_DEN: u32 = 10;
pub const HABIT_CHANGE_MIN_SAMPLES: u32 = 6;
pub const HABIT_CHANGE_RATIO_NUM: u32 = 3;
pub const HABIT_CHANGE_RATIO_DEN: u32 = 5;
pub const HABIT_OVERRIDE_STREAK_MIN: u32 = 3;
pub const IMPLICIT_MIN_CHARS: u32 = 2;
pub const VISIT_SETTLE_CHARS: u32 = 6;
pub const VISIT_IDLE_SETTLE_MS: u64 = 3_000;
pub const EARLY_SWITCH_WINDOW_MS: u64 = 5_000;
pub const PRE_LEAVE_SWITCH_GUARD_MS: u64 = 1_000;
pub const AUTO_SWITCH_SUPPRESS_MS: u64 = 1_000;
pub const SITE_KEY_PREFIX: &str = "site:";
pub const SITE_UNCONFIGURED_MAX_ENTRIES: usize = 200;
pub const SITE_UNCONFIGURED_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    #[default]
    App,
    Site,
}

pub fn canonicalize_site_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if trimmed.starts_with('.') || trimmed.contains("..") {
        return None;
    }
    if trimmed.chars().any(|ch| {
        ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | ':' | '?' | '#')
    }) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = match lower.strip_prefix("www.") {
        Some(rest) if rest.contains('.') => rest.to_owned(),
        _ => lower,
    };
    if canonical.is_empty() || canonical.len() > 253 {
        return None;
    }
    Some(canonical)
}

pub fn site_key_for_host(raw: &str) -> Option<String> {
    canonicalize_site_host(raw).map(|host| format!("{SITE_KEY_PREFIX}{host}"))
}

pub fn is_site_key(id: &str) -> bool {
    id.starts_with(SITE_KEY_PREFIX)
}

pub fn site_host_from_key(id: &str) -> Option<String> {
    id.strip_prefix(SITE_KEY_PREFIX)
        .and_then(canonicalize_site_host)
}

pub fn site_parent_hosts(canonical_host: &str) -> Vec<String> {
    if canonical_host.parse::<std::net::Ipv4Addr>().is_ok() || !canonical_host.contains('.') {
        return Vec::new();
    }
    let mut parents = Vec::new();
    let mut current = canonical_host;
    while let Some((_, rest)) = current.split_once('.') {
        if rest.contains('.') {
            parents.push(rest.to_owned());
            current = rest;
        } else {
            break;
        }
    }
    parents
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSiteEvent {
    #[serde(default)]
    pub conn_id: u64,
    pub browser_app_id: String,
    pub instance_id: String,
    pub seq: u64,
    pub ts: u64,
    pub window_id: i64,
    #[serde(default)]
    pub tab_id: Option<i64>,
    pub window_count: u32,
    pub window_focused: bool,
    #[serde(default)]
    pub page_focused: Option<bool>,
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHostDisconnect {
    #[serde(default)]
    pub conn_id: u64,
    pub browser_app_id: String,
    pub instance_id: String,
    pub browser_exited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncBackendKind {
    Webdav,
    S3,
    Github,
    Azure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncRuntimeState {
    Idle,
    Syncing,
    Synced,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavConfig {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub folder: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Config {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub access_key_id: String,
    #[serde(default)]
    pub folder: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubConfig {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub folder: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AzureBlobConfig {
    #[serde(default)]
    pub container_url: String,
    #[serde(default)]
    pub folder: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSettings {
    #[serde(default)]
    pub active_backend: Option<SyncBackendKind>,
    #[serde(default)]
    pub last_active_backend: Option<SyncBackendKind>,
    #[serde(default)]
    pub webdav: WebDavConfig,
    #[serde(default)]
    pub s3: S3Config,
    #[serde(default)]
    pub github: GitHubConfig,
    #[serde(default)]
    pub azure: AzureBlobConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRevision {
    #[serde(default)]
    pub input_id: Option<String>,
    #[serde(default)]
    pub app_name: String,
    pub updated_at_ms: u64,
    pub updated_by: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDocument {
    pub schema_version: u32,
    pub platform: String,
    #[serde(default)]
    pub rules: BTreeMap<String, RuleRevision>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSecretsPresence {
    #[serde(default)]
    pub webdav: bool,
    #[serde(default)]
    pub s3: bool,
    #[serde(default)]
    pub github: bool,
    #[serde(default)]
    pub azure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusSnapshot {
    pub platform: String,
    pub remote_file_name: String,
    pub active_backend: Option<SyncBackendKind>,
    pub state: SyncRuntimeState,
    pub target_summary: Option<String>,
    pub last_synced_ms: Option<u64>,
    pub last_error: Option<String>,
    pub settings: SyncSettings,
    pub secrets_present: SyncSecretsPresence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSyncConfigRequest {
    pub backend: SyncBackendKind,
    #[serde(default)]
    pub webdav: Option<WebDavConfig>,
    #[serde(default)]
    pub s3: Option<S3Config>,
    #[serde(default)]
    pub github: Option<GitHubConfig>,
    #[serde(default)]
    pub azure: Option<AzureBlobConfig>,
    #[serde(default)]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSyncConfigResult {
    pub ok: bool,
    pub error: Option<String>,
    pub snapshot: AppSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSource {
    pub id: String,
    pub name: String,
    pub short_label: String,
    pub is_current: bool,
    #[serde(default)]
    pub icon_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub use_count: u64,
    pub last_used_ms: u64,
    pub icon_uri: Option<String>,
    #[serde(default, skip_serializing)]
    pub is_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreferenceSample {
    pub input_id: String,
    pub explicit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPreferenceStats {
    pub samples: VecDeque<PreferenceSample>,
    pub total: u32,
    pub last_seen_ms: u64,
    #[serde(default)]
    pub last_browser_app_id: Option<String>,
}

impl InputPreferenceStats {
    pub fn record_preference(&mut self, input_id: &str, explicit: bool, now_ms: u64) {
        if input_id.trim().is_empty() {
            return;
        }
        self.samples.push_back(PreferenceSample {
            input_id: input_id.to_owned(),
            explicit,
        });
        while self.samples.len() > PREFERENCE_WINDOW_CAPACITY as usize {
            self.samples.pop_front();
        }
        self.total = self.samples.len() as u32;
        self.last_seen_ms = now_ms;
    }

    pub fn record_preferences(&mut self, input_id: &str, count: u32, explicit: bool, now_ms: u64) {
        if input_id.trim().is_empty() || count == 0 {
            return;
        }
        let bounded = count.min(PREFERENCE_WINDOW_CAPACITY);
        for _ in 0..bounded {
            self.record_preference(input_id, explicit, now_ms);
        }
    }

    pub fn counts(&self) -> BTreeMap<String, u32> {
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        for sample in &self.samples {
            let entry = counts.entry(sample.input_id.clone()).or_insert(0);
            *entry = (*entry).saturating_add(1);
        }
        counts
    }

    pub fn trailing_explicit_streak(&self) -> Option<(String, u32)> {
        let last = self.samples.back()?;
        if !last.explicit {
            return None;
        }
        let target_id = last.input_id.as_str();
        let mut streak = 0u32;
        for sample in self.samples.iter().rev() {
            if sample.explicit && sample.input_id == target_id {
                streak = streak.saturating_add(1);
            } else {
                break;
            }
        }
        Some((target_id.to_owned(), streak))
    }

    pub fn clear_window(&mut self) {
        self.samples.clear();
        self.total = 0;
    }

    pub fn normalize(&mut self) {
        self.samples = self
            .samples
            .drain(..)
            .filter(|sample| !sample.input_id.trim().is_empty())
            .collect();
        while self.samples.len() > PREFERENCE_WINDOW_CAPACITY as usize {
            self.samples.pop_front();
        }
        self.total = self.samples.len() as u32;
        if self.samples.is_empty() {
            self.last_seen_ms = 0;
            self.last_browser_app_id = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedConfig {
    pub version: u32,
    pub enabled: bool,
    pub apps: BTreeMap<String, AppEntry>,
    pub rules: BTreeMap<String, String>,
    pub stats: BTreeMap<String, InputPreferenceStats>,
    pub device_id: String,
    pub rule_revisions: BTreeMap<String, RuleRevision>,
    pub sync: SyncSettings,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            enabled: true,
            apps: BTreeMap::new(),
            rules: BTreeMap::new(),
            stats: BTreeMap::new(),
            device_id: String::new(),
            rule_revisions: BTreeMap::new(),
            sync: SyncSettings::default(),
        }
    }
}

impl PersistedConfig {
    pub fn normalize(&mut self) {
        self.normalize_at(0);
    }

    pub fn normalize_at(&mut self, now_ms: u64) {
        self.version = CONFIG_VERSION;
        for (id, app) in self.apps.iter_mut() {
            app.is_running = false;
            if let Some(host) = site_host_from_key(id) {
                app.name = host;
            }
        }
        for stats in self.stats.values_mut() {
            stats.normalize();
        }
        self.stats.retain(|_, stats| stats.total > 0);

        if now_ms > 0 {
            self.stats.retain(|id, stats| {
                if !is_site_key(id) || self.rules.contains_key(id) {
                    return true;
                }
                !(stats.last_seen_ms > 0
                    && now_ms.saturating_sub(stats.last_seen_ms) > SITE_UNCONFIGURED_TTL_MS)
            });
        }

        let mut unconfigured_sites: Vec<(u64, String)> = self
            .stats
            .iter()
            .filter(|(id, _)| is_site_key(id) && !self.rules.contains_key(*id))
            .map(|(id, stats)| (stats.last_seen_ms, id.clone()))
            .collect();
        if unconfigured_sites.len() > SITE_UNCONFIGURED_MAX_ENTRIES {
            unconfigured_sites.sort_by(|left, right| {
                left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1))
            });
            let evict_count = unconfigured_sites.len() - SITE_UNCONFIGURED_MAX_ENTRIES;
            for (_, id) in unconfigured_sites.into_iter().take(evict_count) {
                self.stats.remove(&id);
            }
        }

        self.apps.retain(|id, _| {
            !is_site_key(id) || self.rules.contains_key(id) || self.stats.contains_key(id)
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRowSnapshot {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: TargetKind,
    pub icon_uri: Option<String>,
    pub configured_input_id: Option<String>,
    pub recommended_input_id: Option<String>,
    pub recommended_count: u32,
    pub use_count: u64,
    pub total_samples: u32,
    pub last_seen_ms: u64,
    pub is_active: bool,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub inherited_from: Option<String>,
}

pub fn merge_app_entry(existing: &mut AppEntry, incoming: &AppEntry) {
    existing.use_count = existing.use_count.max(incoming.use_count);
    existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
    if let Some(icon_uri) = normalized_icon_uri(incoming.icon_uri.as_deref()) {
        existing.icon_uri = Some(icon_uri);
    }
    if is_site_key(&existing.id) {
        existing.name = site_host_from_key(&existing.id).unwrap_or_else(|| {
            existing
                .id
                .strip_prefix(SITE_KEY_PREFIX)
                .unwrap_or(&existing.id)
                .to_owned()
        });
        existing.is_running = false;
    } else {
        if is_more_complete_name(existing, incoming) {
            existing.name = incoming.name.clone();
        }
        existing.is_running = existing.is_running || incoming.is_running;
    }
}

pub(crate) fn normalized_icon_uri(icon_uri: Option<&str>) -> Option<String> {
    icon_uri
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn is_more_complete_name(existing: &AppEntry, incoming: &AppEntry) -> bool {
    let incoming_name = incoming.name.trim();
    if incoming_name.is_empty() {
        return false;
    }
    let existing_name = existing.name.trim();
    if existing_name.is_empty() {
        return true;
    }

    let existing_is_fallback = existing_name == existing.id.trim();
    let incoming_is_fallback = incoming_name == incoming.id.trim();
    if existing_is_fallback != incoming_is_fallback {
        return existing_is_fallback;
    }

    incoming_name.chars().count() > existing_name.chars().count()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionStatus {
    pub platform: String,
    pub supported: bool,
    pub input_monitoring_granted: bool,
    #[serde(default)]
    pub accessibility_granted: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResult {
    pub updated: usize,
    pub skipped_existing: usize,
    pub message: String,
    pub can_undo: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserExtensionStatus {
    pub connected: bool,
    #[serde(default)]
    pub connected_browsers: Vec<String>,
    #[serde(default)]
    pub active_site_host: Option<String>,
    #[serde(default)]
    pub active_site_icon_uri: Option<String>,
    #[serde(default)]
    pub active_browser_app_id: Option<String>,
    #[serde(default)]
    pub active_browser_name: Option<String>,
    #[serde(default)]
    pub extension_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub revision: u64,
    pub enabled: bool,
    pub current_input_id: Option<String>,
    pub active_app: Option<AppEntry>,
    #[serde(default)]
    pub active_target_id: Option<String>,
    pub input_sources: Vec<InputSource>,
    pub rows: Vec<AppRowSnapshot>,
    pub pending_recommend_count: usize,
    #[serde(default)]
    pub pending_site_recommend_count: usize,
    #[serde(default)]
    pub browser_extension: BrowserExtensionStatus,
    pub can_undo: bool,
    pub undo_label: Option<String>,
    pub permission: PermissionStatus,
    pub listener_running: bool,
    pub last_error: Option<String>,
    pub sync: SyncStatusSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEventInfo {
    pub is_char_key: bool,
    pub has_cmd: bool,
    pub has_ctrl: bool,
    pub has_alt: bool,
    pub is_autorepeat: bool,
}

impl KeyEventInfo {
    pub fn is_real_char_input(self) -> bool {
        self.is_char_key
            && !self.has_cmd
            && !self.has_ctrl
            && !self.has_alt
            && !self.is_autorepeat
    }
}

pub fn derive_short_label(id: &str, name: &str) -> String {
    let id_lower = id.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();

    if id_lower.ends_with(".abc") || name_lower == "abc" {
        return "ABC".to_owned();
    }
    if id_lower.ends_with(".us") || name_lower == "u.s." || name_lower == "us" {
        return "US".to_owned();
    }
    if name.contains("五笔") || id_lower.contains("wubi") {
        return "五笔".to_owned();
    }
    if name.contains("双拼") || id_lower.contains("shuangpin") {
        return "双拼".to_owned();
    }
    if name.contains("注音") || id_lower.contains("zhuyin") {
        return "注音".to_owned();
    }
    if name.contains("仓颉") || id_lower.contains("cangjie") {
        return "仓颉".to_owned();
    }
    if name.contains("搜狗") || id_lower.contains("sogou") {
        return "搜狗".to_owned();
    }
    if name.contains("微信输入") || id_lower.contains("wetype") {
        return "微信".to_owned();
    }
    if name.contains("鼠须管") || name.contains("小狼毫") || id_lower.contains("rime") {
        return "Rime".to_owned();
    }
    if name.contains("拼音") || id_lower.contains("pinyin") || id_lower.contains("itabc") {
        if name.contains("英文") || id_lower.ends_with(":alnum") {
            return "EN".to_owned();
        }
        return "拼音".to_owned();
    }
    if id_lower.ends_with(":alnum") || name_lower.contains("english") || name.contains("英文") {
        return "EN".to_owned();
    }
    if name.contains("日文") || name.contains("日本語") || name_lower.contains("japanese") {
        return "日文".to_owned();
    }
    if name.contains("韩文") || name.contains("한국어") || name_lower.contains("korean") {
        return "韩文".to_owned();
    }
    if name.contains("中文") || name_lower.contains("chinese") {
        return "中文".to_owned();
    }

    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "IME".to_owned();
    }

    let ascii_only = trimmed.is_ascii();
    let max_chars = if ascii_only { 6 } else { 4 };
    let compact: String = trimmed.chars().take(max_chars).collect();
    compact
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_concise_short_labels() {
        assert_eq!(derive_short_label("com.apple.keylayout.ABC", "ABC"), "ABC");
        assert_eq!(
            derive_short_label("com.apple.inputmethod.SCIM.ITABC", "拼音 - 简体"),
            "拼音"
        );
        assert_eq!(
            derive_short_label("com.tencent.inputmethod.wetype.pinyin", "微信输入法"),
            "微信"
        );
        assert_eq!(
            derive_short_label("hkl:08040804:alnum", "微软拼音 (英文模式)"),
            "EN"
        );
        assert_eq!(
            derive_short_label("com.apple.keylayout.US", "U.S."),
            "US"
        );
    }

    #[test]
    fn preference_stats_normalizes_and_trims_fifo_at_capacity() {
        let mut samples = VecDeque::new();
        samples.push_back(PreferenceSample {
            input_id: "   ".into(),
            explicit: true,
        });
        for _ in 0..15 {
            samples.push_back(PreferenceSample {
                input_id: "com.apple.keylayout.ABC".into(),
                explicit: false,
            });
        }
        for _ in 0..10 {
            samples.push_back(PreferenceSample {
                input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                explicit: true,
            });
        }
        let mut stats = InputPreferenceStats {
            samples,
            total: 9_999,
            last_seen_ms: 777,
            last_browser_app_id: None,
        };

        stats.normalize();

        assert_eq!(stats.total, PREFERENCE_WINDOW_CAPACITY);
        assert_eq!(stats.last_seen_ms, 777);
        assert_eq!(
            stats.counts(),
            BTreeMap::from([
                ("com.apple.keylayout.ABC".into(), 10),
                ("com.apple.inputmethod.SCIM.ITABC".into(), 10),
            ])
        );

        stats.clear_window();
        assert!(stats.samples.is_empty());
        assert_eq!(stats.total, 0);
    }

    #[test]
    fn preference_stats_normalizes_empty_entry_and_resets_last_seen() {
        let mut stats = InputPreferenceStats {
            samples: VecDeque::new(),
            total: 9,
            last_seen_ms: 1_700_000_000_000,
            last_browser_app_id: Some("com.google.Chrome".into()),
        };

        stats.normalize();

        assert!(stats.samples.is_empty());
        assert_eq!(stats.total, 0);
        assert_eq!(stats.last_seen_ms, 0);
        assert_eq!(stats.last_browser_app_id, None);
        assert!(stats.counts().is_empty());
        assert_eq!(stats.trailing_explicit_streak(), None);
    }

    #[test]
    fn record_preferences_and_trailing_explicit_streak() {
        let mut stats = InputPreferenceStats::default();
        stats.record_preference("", true, 10);
        stats.record_preference("   ", false, 20);
        stats.record_preferences("abc", 0, true, 30);
        assert!(stats.samples.is_empty());
        assert_eq!(stats.total, 0);
        assert_eq!(stats.last_seen_ms, 0);

        stats.record_preferences("com.apple.keylayout.ABC", 19, false, 40);
        stats.record_preferences("com.apple.inputmethod.SCIM.ITABC", 2, true, 50);
        assert_eq!(stats.total, PREFERENCE_WINDOW_CAPACITY);
        assert_eq!(stats.last_seen_ms, 50);
        assert_eq!(stats.counts()["com.apple.keylayout.ABC"], 18);
        assert_eq!(stats.counts()["com.apple.inputmethod.SCIM.ITABC"], 2);
        assert_eq!(
            stats.trailing_explicit_streak(),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 2))
        );

        stats.record_preference("com.apple.inputmethod.SCIM.ITABC", false, 60);
        assert_eq!(stats.trailing_explicit_streak(), None);

        stats.record_preference("com.apple.inputmethod.SCIM.ITABC", true, 70);
        assert_eq!(
            stats.trailing_explicit_streak(),
            Some(("com.apple.inputmethod.SCIM.ITABC".into(), 1))
        );

        stats.record_preferences("com.apple.inputmethod.SCIM.WBX", 30, true, 80);
        assert_eq!(stats.total, PREFERENCE_WINDOW_CAPACITY);
        assert_eq!(
            stats.trailing_explicit_streak(),
            Some(("com.apple.inputmethod.SCIM.WBX".into(), PREFERENCE_WINDOW_CAPACITY))
        );
    }

    #[test]
    fn persisted_config_normalize_prunes_empty_stats_and_resets_running_flag() {
        let mut config = PersistedConfig::default();
        config.apps.insert(
            "app.valid".into(),
            AppEntry {
                id: "app.valid".into(),
                name: "Valid".into(),
                use_count: 12,
                last_used_ms: 123,
                icon_uri: None,
                is_running: true,
            },
        );
        config.stats.insert(
            "app.empty".into(),
            InputPreferenceStats {
                samples: VecDeque::new(),
                total: 3,
                last_seen_ms: 50,
                last_browser_app_id: None,
            },
        );
        let mut valid_stats = InputPreferenceStats::default();
        valid_stats.record_preferences("com.apple.keylayout.ABC", 4, false, 100);
        config.stats.insert("app.valid".into(), valid_stats);

        config.normalize();

        assert_eq!(config.version, CONFIG_VERSION);
        assert!(!config.apps["app.valid"].is_running);
        assert!(!config.stats.contains_key("app.empty"));
        let valid = &config.stats["app.valid"];
        assert_eq!(valid.total, 4);
        assert_eq!(valid.counts()["com.apple.keylayout.ABC"], 4);
    }

    #[test]
    fn key_event_info_rejects_autorepeat_and_modified_keys() {
        let real = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };
        assert!(real.is_real_char_input());
        assert!(!KeyEventInfo {
            is_autorepeat: true,
            ..real
        }
        .is_real_char_input());
        assert!(!KeyEventInfo {
            has_cmd: true,
            ..real
        }
        .is_real_char_input());
        assert!(!KeyEventInfo {
            has_ctrl: true,
            ..real
        }
        .is_real_char_input());
        assert!(!KeyEventInfo {
            has_alt: true,
            ..real
        }
        .is_real_char_input());
        assert!(!KeyEventInfo {
            is_char_key: false,
            ..real
        }
        .is_real_char_input());
    }

    #[test]
    fn canonicalize_site_host_and_parent_hosts_handle_edge_cases() {
        assert_eq!(canonicalize_site_host("  WWW.FeiShu.CN. "), Some("feishu.cn".into()));
        assert_eq!(canonicalize_site_host("www.com"), Some("www.com".into()));
        assert_eq!(canonicalize_site_host("a.b.example.com"), Some("a.b.example.com".into()));
        assert_eq!(canonicalize_site_host("localhost"), Some("localhost".into()));
        assert_eq!(canonicalize_site_host("127.0.0.1"), Some("127.0.0.1".into()));
        assert_eq!(site_key_for_host("www.GitHub.com"), Some("site:github.com".into()));
        assert_eq!(site_host_from_key("site:WWW.Docs.FeiShu.cn."), Some("docs.feishu.cn".into()));
        assert_eq!(site_host_from_key("com.google.Chrome"), None);

        assert_eq!(canonicalize_site_host(""), None);
        assert_eq!(canonicalize_site_host("   "), None);
        assert_eq!(canonicalize_site_host(".example.com"), None);
        assert_eq!(canonicalize_site_host("a..b.com"), None);
        assert_eq!(canonicalize_site_host("example.com/path"), None);
        assert_eq!(canonicalize_site_host("example.com:8080"), None);
        assert_eq!(canonicalize_site_host("example.com?a=1"), None);
        assert_eq!(canonicalize_site_host("example.com#hash"), None);
        assert_eq!(canonicalize_site_host("bad host.com"), None);
        assert_eq!(canonicalize_site_host("a\nb.com"), None);
        let too_long = format!("{}.com", "a".repeat(250));
        assert_eq!(canonicalize_site_host(&too_long), None);

        assert_eq!(
            site_parent_hosts("a.b.c.example.com"),
            vec!["b.c.example.com", "c.example.com", "example.com"]
        );
        assert!(site_parent_hosts("example.com").is_empty());
        assert!(site_parent_hosts("localhost").is_empty());
        assert!(site_parent_hosts("192.168.1.1").is_empty());
        assert!(site_parent_hosts("www.com").is_empty());
    }

    #[test]
    fn persisted_config_normalize_at_enforces_site_lru_ttl_canonical_name_and_orphan_prune() {
        let now = 40 * 24 * 60 * 60 * 1000u64;
        let expired_ts = now - SITE_UNCONFIGURED_TTL_MS - 1;
        let fresh_ts = now - 1_000;

        let mut config = PersistedConfig::default();
        let configured_key = "site:configured.example.com".to_owned();
        config.rules.insert(configured_key.clone(), "ime.zh".into());
        config.apps.insert(
            configured_key.clone(),
            AppEntry {
                id: configured_key.clone(),
                name: "Bad Page Title".into(),
                use_count: 10,
                last_used_ms: 1,
                icon_uri: None,
                is_running: true,
            },
        );
        let mut configured_stats = InputPreferenceStats::default();
        configured_stats.record_preference("ime.zh", true, expired_ts);
        config.stats.insert(configured_key.clone(), configured_stats);

        let expired_key = "site:expired.example.com".to_owned();
        config.apps.insert(
            expired_key.clone(),
            AppEntry {
                id: expired_key.clone(),
                name: "Expired".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            },
        );
        let mut expired_stats = InputPreferenceStats::default();
        expired_stats.record_preference("ime.en", true, expired_ts);
        config.stats.insert(expired_key.clone(), expired_stats);

        let orphan_key = "site:orphan.example.com".to_owned();
        config.apps.insert(
            orphan_key.clone(),
            AppEntry {
                id: orphan_key.clone(),
                name: "Orphan".into(),
                use_count: 0,
                last_used_ms: 0,
                icon_uri: None,
                is_running: false,
            },
        );

        for index in 0..(SITE_UNCONFIGURED_MAX_ENTRIES + 5) {
            let key = format!("site:s{index:03}.example.com");
            let mut stats = InputPreferenceStats::default();
            stats.record_preference("ime.en", true, fresh_ts + index as u64);
            config.stats.insert(key.clone(), stats);
            config.apps.insert(
                key.clone(),
                AppEntry {
                    id: key,
                    name: format!("Title {index}"),
                    use_count: 0,
                    last_used_ms: 0,
                    icon_uri: None,
                    is_running: true,
                },
            );
        }

        config.normalize_at(now);

        assert!(config.stats.contains_key(&configured_key));
        assert_eq!(config.apps[&configured_key].name, "configured.example.com");
        assert!(!config.apps[&configured_key].is_running);
        assert!(!config.stats.contains_key(&expired_key));
        assert!(!config.apps.contains_key(&expired_key));
        assert!(!config.apps.contains_key(&orphan_key));

        let remaining_unconfigured: Vec<&String> = config
            .stats
            .keys()
            .filter(|id| is_site_key(id) && !config.rules.contains_key(*id))
            .collect();
        assert_eq!(remaining_unconfigured.len(), SITE_UNCONFIGURED_MAX_ENTRIES);
        for evicted in 0..5 {
            let key = format!("site:s{evicted:03}.example.com");
            assert!(!config.stats.contains_key(&key));
            assert!(!config.apps.contains_key(&key));
        }
        let kept_key = "site:s005.example.com";
        assert!(config.stats.contains_key(kept_key));
        assert_eq!(config.apps[kept_key].name, "s005.example.com");
        assert!(!config.apps[kept_key].is_running);
    }
}
