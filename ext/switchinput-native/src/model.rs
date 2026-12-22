use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

pub const CHAR_WINDOW_CAPACITY: u32 = 500;
pub const UNCONFIGURED_MIN_CHARS: u32 = 10;
pub const HABIT_CHANGE_MIN_CHARS: u32 = 30;
pub const HABIT_CHANGE_RATIO_NUM: u32 = 3;
pub const HABIT_CHANGE_RATIO_DEN: u32 = 5;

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
    #[serde(default)]
    pub use_count: u64,
    #[serde(default)]
    pub last_used_ms: u64,
    #[serde(default)]
    pub icon_uri: Option<String>,
    #[serde(default, skip_serializing)]
    pub is_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCharRun {
    pub input_id: String,
    pub count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCharStats {
    #[serde(default)]
    pub runs: VecDeque<InputCharRun>,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub last_seen_ms: u64,
}

impl InputCharStats {
    pub fn record_char(&mut self, input_id: &str, now_ms: u64) {
        self.record_chars(input_id, 1, now_ms);
    }

    pub fn record_chars(&mut self, input_id: &str, count: u32, now_ms: u64) {
        if input_id.trim().is_empty() || count == 0 {
            return;
        }

        let added = count.min(CHAR_WINDOW_CAPACITY);
        if count >= CHAR_WINDOW_CAPACITY {
            self.runs.clear();
            self.runs.push_back(InputCharRun {
                input_id: input_id.to_owned(),
                count: added,
            });
            self.total = CHAR_WINDOW_CAPACITY;
            self.last_seen_ms = now_ms;
            return;
        }

        if let Some(last) = self.runs.back_mut()
            && last.input_id == input_id
        {
            last.count = last.count.saturating_add(added);
        } else {
            self.runs.push_back(InputCharRun {
                input_id: input_id.to_owned(),
                count: added,
            });
        }

        let mut total = u64::from(self.total).saturating_add(u64::from(added));
        let mut excess = total.saturating_sub(u64::from(CHAR_WINDOW_CAPACITY));
        while excess > 0 {
            let Some(front) = self.runs.front_mut() else {
                total = 0;
                break;
            };
            if u64::from(front.count) <= excess {
                excess -= u64::from(front.count);
                total = total.saturating_sub(u64::from(front.count));
                self.runs.pop_front();
            } else {
                front.count -= excess as u32;
                total -= excess;
                excess = 0;
            }
        }
        self.total = total as u32;
        self.last_seen_ms = now_ms;
    }

    pub fn counts(&self) -> BTreeMap<String, u32> {
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        for run in &self.runs {
            let entry = counts.entry(run.input_id.clone()).or_insert(0);
            *entry = (*entry).saturating_add(run.count);
        }
        counts
    }

    pub fn clear_window(&mut self) {
        self.runs.clear();
        self.total = 0;
    }

    pub fn normalize(&mut self) {
        let mut normalized: VecDeque<(String, u64)> = VecDeque::new();
        let mut total = 0u64;

        for mut run in self.runs.drain(..) {
            if run.input_id.trim().is_empty() || run.count == 0 {
                continue;
            }
            run.count = run.count.min(CHAR_WINDOW_CAPACITY);
            let count = u64::from(run.count);
            total = total.saturating_add(count);
            if let Some(last) = normalized.back_mut()
                && last.0 == run.input_id
            {
                last.1 = last.1.saturating_add(count);
            } else {
                normalized.push_back((run.input_id, count));
            }
        }

        let mut excess = total.saturating_sub(u64::from(CHAR_WINDOW_CAPACITY));
        while excess > 0 {
            let Some(front) = normalized.front_mut() else {
                break;
            };
            if front.1 <= excess {
                excess -= front.1;
                normalized.pop_front();
            } else {
                front.1 -= excess;
                excess = 0;
            }
        }

        self.runs = normalized
            .into_iter()
            .map(|(input_id, count)| InputCharRun {
                input_id,
                count: count as u32,
            })
            .collect();
        self.total = self.runs.iter().map(|run| run.count).sum();
        if self.runs.is_empty() {
            self.last_seen_ms = 0;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedConfig {
    pub version: u32,
    pub enabled: bool,
    pub apps: BTreeMap<String, AppEntry>,
    pub rules: BTreeMap<String, String>,
    pub stats: BTreeMap<String, InputCharStats>,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub rule_revisions: BTreeMap<String, RuleRevision>,
    #[serde(default)]
    pub sync: SyncSettings,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            version: 2,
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
        self.version = 2;
        for app in self.apps.values_mut() {
            app.is_running = false;
        }
        for stats in self.stats.values_mut() {
            stats.normalize();
        }
        self.stats.retain(|_, stats| stats.total > 0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRowSnapshot {
    pub id: String,
    pub name: String,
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
}

pub fn merge_app_entry(existing: &mut AppEntry, incoming: &AppEntry) {
    if is_more_complete_name(existing, incoming) {
        existing.name = incoming.name.clone();
    }
    existing.use_count = existing.use_count.max(incoming.use_count);
    existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
    if let Some(icon_uri) = normalized_icon_uri(incoming.icon_uri.as_deref()) {
        existing.icon_uri = Some(icon_uri);
    }
    existing.is_running = existing.is_running || incoming.is_running;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSnapshot {
    pub revision: u64,
    pub enabled: bool,
    pub current_input_id: Option<String>,
    pub active_app: Option<AppEntry>,
    pub input_sources: Vec<InputSource>,
    pub rows: Vec<AppRowSnapshot>,
    pub pending_recommend_count: usize,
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
    fn char_stats_normalizes_runs_merges_neighbors_and_trims_fifo() {
        let mut stats = InputCharStats {
            runs: VecDeque::from([
                InputCharRun {
                    input_id: "   ".into(),
                    count: 50,
                },
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 0,
                },
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 200,
                },
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 200,
                },
                InputCharRun {
                    input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                    count: 200,
                },
            ]),
            total: 9_999,
            last_seen_ms: 777,
        };

        stats.normalize();

        assert_eq!(stats.total, CHAR_WINDOW_CAPACITY);
        assert_eq!(stats.last_seen_ms, 777);
        assert_eq!(
            stats.runs,
            VecDeque::from([
                InputCharRun {
                    input_id: "com.apple.keylayout.ABC".into(),
                    count: 300,
                },
                InputCharRun {
                    input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                    count: 200,
                },
            ])
        );
        assert_eq!(
            stats.counts(),
            BTreeMap::from([
                ("com.apple.keylayout.ABC".into(), 300),
                ("com.apple.inputmethod.SCIM.ITABC".into(), 200),
            ])
        );

        stats.clear_window();
        assert!(stats.runs.is_empty());
        assert_eq!(stats.total, 0);
    }

    #[test]
    fn char_stats_normalizes_legacy_counts_only_entry_to_empty() {
        let mut stats = InputCharStats {
            runs: VecDeque::new(),
            total: 9,
            last_seen_ms: 1_700_000_000_000,
        };

        stats.normalize();

        assert!(stats.runs.is_empty());
        assert_eq!(stats.total, 0);
        assert_eq!(stats.last_seen_ms, 0);
        assert!(stats.counts().is_empty());
    }

    #[test]
    fn record_chars_ignores_invalid_input_and_replaces_on_full_window_burst() {
        let mut stats = InputCharStats::default();
        stats.record_chars("", 3, 10);
        stats.record_chars("   ", 3, 20);
        stats.record_chars("abc", 0, 30);
        assert!(stats.runs.is_empty());
        assert_eq!(stats.total, 0);
        assert_eq!(stats.last_seen_ms, 0);

        stats.record_chars("com.apple.keylayout.ABC", 10, 40);
        stats.record_chars("com.apple.inputmethod.SCIM.ITABC", 600, 50);
        assert_eq!(
            stats.runs,
            VecDeque::from([InputCharRun {
                input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                count: CHAR_WINDOW_CAPACITY,
            }])
        );
        assert_eq!(stats.total, CHAR_WINDOW_CAPACITY);
        assert_eq!(stats.last_seen_ms, 50);
    }

    #[test]
    fn persisted_config_normalize_drops_empty_stats() {
        let mut config = PersistedConfig::default();
        config.version = 1;
        config.stats.insert(
            "app.empty".into(),
            InputCharStats {
                runs: VecDeque::new(),
                total: 9,
                last_seen_ms: 50,
            },
        );
        config.stats.insert(
            "app.valid".into(),
            InputCharStats {
                runs: VecDeque::from([
                    InputCharRun {
                        input_id: "com.apple.keylayout.ABC".into(),
                        count: 200,
                    },
                    InputCharRun {
                        input_id: "com.apple.keylayout.ABC".into(),
                        count: 200,
                    },
                    InputCharRun {
                        input_id: "com.apple.inputmethod.SCIM.ITABC".into(),
                        count: 200,
                    },
                ]),
                total: 600,
                last_seen_ms: 100,
            },
        );

        config.normalize();

        assert_eq!(config.version, 2);
        assert!(!config.stats.contains_key("app.empty"));
        let valid = &config.stats["app.valid"];
        assert_eq!(valid.total, CHAR_WINDOW_CAPACITY);
        assert_eq!(valid.counts()["com.apple.keylayout.ABC"], 300);
        assert_eq!(valid.counts()["com.apple.inputmethod.SCIM.ITABC"], 200);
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
}
