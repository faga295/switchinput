//! Native engine and platform bridge for SwitchInput (`switchinput-native`).

mod engine;
mod model;
mod platform;
mod storage;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;

use crate::engine::SwitchEngine;
use crate::model::{
    ActionResult, AppEntry, InputCharStats, InputSource, PermissionStatus, PersistedConfig,
};
use crate::platform::{EventCallback, PlatformBackend, PlatformEvent, create_platform_backend};
use crate::storage::ConfigStorage;

#[native_module("switchinput-native")]
fn native(registry: &mut Registry) {
    registry.class::<SwitchInputBridge>();
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

const DEMO_VSCODE_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='black'/%3E%3Cpath%20d='M21,5L10,15l4,5-4,5,11,10,4-3V8z'%20fill='white'/%3E%3Cpath%20d='M15,16l6,5V11z'%20fill='black'/%3E%3C/svg%3E";
const DEMO_WECHAT_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='white'/%3E%3Ccircle%20cx='12'%20cy='13'%20r='8'%20fill='black'/%3E%3Ccircle%20cx='21'%20cy='19'%20r='7'%20fill='white'%20stroke='black'%20stroke-width='2'/%3E%3Ccircle%20cx='9'%20cy='12'%20r='1.5'%20fill='white'/%3E%3Ccircle%20cx='15'%20cy='12'%20r='1.5'%20fill='white'/%3E%3Ccircle%20cx='18'%20cy='19'%20r='1.2'%20fill='black'/%3E%3Ccircle%20cx='23'%20cy='19'%20r='1.2'%20fill='black'/%3E%3C/svg%3E";
const DEMO_TERMINAL_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='black'/%3E%3Cpath%20d='M9,10L16,16L9,22'%20fill='none'%20stroke='white'%20stroke-width='3'%20stroke-linecap='round'%20stroke-linejoin='round'/%3E%3Crect%20x='17'%20y='20'%20width='8'%20height='3'%20rx='1.5'%20fill='white'/%3E%3C/svg%3E";
const DEMO_OBSIDIAN_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='white'/%3E%3Cpath%20d='M16,3L27,13L16,29L5,13z'%20fill='black'/%3E%3Cpath%20d='M16,3L21,13L16,29L11,13z'%20fill='white'/%3E%3Cpath%20d='M5,13L27,13'%20stroke='black'%20stroke-width='2'/%3E%3C/svg%3E";
const DEMO_FIGMA_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='white'/%3E%3Crect%20x='5'%20y='6'%20width='10'%20height='10'%20rx='5'%20fill='black'/%3E%3Ccircle%20cx='20'%20cy='11'%20r='5'%20fill='white'%20stroke='black'%20stroke-width='2'/%3E%3Crect%20x='5'%20y='18'%20width='10'%20height='8'%20rx='4'%20fill='white'%20stroke='black'%20stroke-width='2'/%3E%3Ccircle%20cx='20'%20cy='22'%20r='5'%20fill='black'/%3E%3C/svg%3E";
const DEMO_SAFARI_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='white'/%3E%3Ccircle%20cx='16'%20cy='16'%20r='11'%20fill='none'%20stroke='black'%20stroke-width='2'/%3E%3Cpath%20d='M21,11L18,18L11,21L14,14z'%20fill='black'/%3E%3Ccircle%20cx='16'%20cy='16'%20r='1.5'%20fill='white'/%3E%3C/svg%3E";
const DEMO_PINYIN_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='%231d1d1f'/%3E%3Crect%20x='7'%20y='8'%20width='18'%20height='16'%20rx='3'%20fill='none'%20stroke='white'%20stroke-width='2.5'/%3E%3Cpath%20d='M11,13h10M11,18h6'%20stroke='white'%20stroke-width='2.5'%20stroke-linecap='round'/%3E%3C/svg%3E";
const DEMO_WUBI_ICON: &str = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20viewBox='0,0,32,32'%3E%3Crect%20width='32'%20height='32'%20rx='7'%20fill='%231d1d1f'/%3E%3Cpath%20d='M10,8h12M16,8v16M10,16h12M10,24h12'%20stroke='white'%20stroke-width='2.5'%20stroke-linecap='round'/%3E%3C/svg%3E";

struct DemoBackend {
    sources: Vec<InputSource>,
    installed: Vec<AppEntry>,
    current: Mutex<String>,
    monitoring: Mutex<bool>,
}

impl DemoBackend {
    fn new() -> Self {
        Self {
            sources: vec![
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
                    icon_uri: Some(DEMO_PINYIN_ICON.into()),
                },
                InputSource {
                    id: "com.apple.inputmethod.SCIM.WBX".into(),
                    name: "Wubi".into(),
                    short_label: "Wubi".into(),
                    is_current: false,
                    icon_uri: Some(DEMO_WUBI_ICON.into()),
                },
            ],
            installed: vec![
                AppEntry {
                    id: "com.microsoft.VSCode".into(),
                    name: "VS Code".into(),
                    use_count: 200,
                    last_used_ms: 1_700_000_000_200,
                    icon_uri: Some(DEMO_VSCODE_ICON.into()),
                    is_running: false,
                },
                AppEntry {
                    id: "com.tencent.xinWeChat".into(),
                    name: "WeChat".into(),
                    use_count: 500,
                    last_used_ms: 1_700_000_000_500,
                    icon_uri: Some(DEMO_WECHAT_ICON.into()),
                    is_running: false,
                },
                AppEntry {
                    id: "com.apple.Terminal".into(),
                    name: "Terminal".into(),
                    use_count: 300,
                    last_used_ms: 1_700_000_000_300,
                    icon_uri: Some(DEMO_TERMINAL_ICON.into()),
                    is_running: false,
                },
                AppEntry {
                    id: "md.obsidian".into(),
                    name: "Obsidian".into(),
                    use_count: 80,
                    last_used_ms: 1_700_000_000_080,
                    icon_uri: Some(DEMO_OBSIDIAN_ICON.into()),
                    is_running: false,
                },
                AppEntry {
                    id: "com.figma.Desktop".into(),
                    name: "Figma".into(),
                    use_count: 40,
                    last_used_ms: 1_700_000_000_040,
                    icon_uri: Some(DEMO_FIGMA_ICON.into()),
                    is_running: false,
                },
                AppEntry {
                    id: "com.apple.Safari".into(),
                    name: "Safari".into(),
                    use_count: 120,
                    last_used_ms: 1_700_000_000_120,
                    icon_uri: Some(DEMO_SAFARI_ICON.into()),
                    is_running: true,
                },
            ],
            current: Mutex::new("com.apple.keylayout.ABC".into()),
            monitoring: Mutex::new(false),
        }
    }
}

impl PlatformBackend for DemoBackend {
    fn list_input_sources(&self) -> Vec<InputSource> {
        let current = self.current_input_source_id();
        self.sources
            .iter()
            .cloned()
            .map(|mut source| {
                source.is_current = current.as_deref() == Some(source.id.as_str());
                source
            })
            .collect()
    }

    fn current_input_source_id(&self) -> Option<String> {
        self.current.lock().ok().map(|value| value.clone())
    }

    fn select_input_source(&self, input_id: &str) -> Result<(), String> {
        if let Ok(mut current) = self.current.lock() {
            *current = input_id.to_owned();
        }
        Ok(())
    }

    fn frontmost_app(&self) -> Option<AppEntry> {
        Some(AppEntry {
            id: "com.microsoft.VSCode".into(),
            name: "VS Code".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: true,
        })
    }

    fn self_app_id(&self) -> Option<String> {
        Some("com.switchinput.app".into())
    }

    fn list_installed_apps(&self) -> Vec<AppEntry> {
        self.installed.clone()
    }

    fn permission_status(&self) -> PermissionStatus {
        PermissionStatus {
            platform: "macos".into(),
            supported: true,
            input_monitoring_granted: true,
            message: None,
        }
    }

    fn request_input_monitoring_permission(&self) -> bool {
        true
    }

    fn start_monitoring(&self, _callback: EventCallback) -> Result<(), String> {
        if let Ok(mut active) = self.monitoring.lock() {
            *active = true;
        }
        Ok(())
    }

    fn stop_monitoring(&self) {
        if let Ok(mut active) = self.monitoring.lock() {
            *active = false;
        }
    }

    fn is_monitoring(&self) -> bool {
        self.monitoring.lock().map(|value| *value).unwrap_or(false)
    }
}

fn demo_config() -> PersistedConfig {
    let mut cfg = PersistedConfig::default();
    cfg.apps.insert(
        "com.microsoft.VSCode".into(),
        AppEntry {
            id: "com.microsoft.VSCode".into(),
            name: "VS Code".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        },
    );
    cfg.rules
        .insert("com.microsoft.VSCode".into(), "com.apple.keylayout.ABC".into());
    let mut vscode_stats = InputCharStats::default();
    vscode_stats.record_chars(
        "com.apple.inputmethod.SCIM.ITABC",
        40,
        1_700_000_000_000,
    );
    vscode_stats.record_chars("com.apple.keylayout.ABC", 5, 1_700_000_000_000);
    cfg.stats.insert("com.microsoft.VSCode".into(), vscode_stats);

    cfg.apps.insert(
        "com.tencent.xinWeChat".into(),
        AppEntry {
            id: "com.tencent.xinWeChat".into(),
            name: "WeChat".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        },
    );
    let mut wechat_stats = InputCharStats::default();
    wechat_stats.record_chars(
        "com.apple.inputmethod.SCIM.ITABC",
        20,
        1_700_000_100_000,
    );
    wechat_stats.record_chars("com.apple.keylayout.ABC", 2, 1_700_000_100_000);
    cfg.stats.insert("com.tencent.xinWeChat".into(), wechat_stats);

    cfg.apps.insert(
        "com.apple.Terminal".into(),
        AppEntry {
            id: "com.apple.Terminal".into(),
            name: "Terminal".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        },
    );
    let mut term_stats = InputCharStats::default();
    term_stats.record_chars("com.apple.keylayout.ABC", 15, 1_700_000_200_000);
    cfg.stats.insert("com.apple.Terminal".into(), term_stats);

    cfg.apps.insert(
        "com.figma.Desktop".into(),
        AppEntry {
            id: "com.figma.Desktop".into(),
            name: "Figma".into(),
            use_count: 0,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        },
    );

    cfg
}

struct BridgeInner {
    engine: Arc<Mutex<SwitchEngine>>,
    backend: Arc<dyn PlatformBackend>,
    storage: Option<ConfigStorage>,
    stats_dirty: Arc<AtomicBool>,
    last_key_at: Arc<Mutex<Option<Instant>>>,
}

fn persist_config_parts(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    stats_dirty: &Arc<AtomicBool>,
) {
    let Some(storage) = storage else {
        stats_dirty.store(false, Ordering::SeqCst);
        return;
    };
    let result = storage.save_with(|| {
        let Ok(engine) = engine.lock() else {
            return None;
        };
        stats_dirty.store(false, Ordering::SeqCst);
        Some(engine.config().clone())
    });
    if let Err(err) = result {
        stats_dirty.store(true, Ordering::SeqCst);
        if let Ok(mut engine) = engine.lock() {
            engine.set_last_error(Some(err));
        }
    }
}

fn flush_dirty_config_parts(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    stats_dirty: &Arc<AtomicBool>,
) {
    if !stats_dirty.load(Ordering::SeqCst) {
        return;
    }
    let Some(storage) = storage else {
        stats_dirty.store(false, Ordering::SeqCst);
        return;
    };
    let result = storage.save_with(|| {
        let Ok(engine) = engine.lock() else {
            return None;
        };
        if !stats_dirty.swap(false, Ordering::SeqCst) {
            return None;
        }
        Some(engine.config().clone())
    });
    if let Err(err) = result {
        stats_dirty.store(true, Ordering::SeqCst);
        if let Ok(mut engine) = engine.lock() {
            engine.set_last_error(Some(err));
        }
    }
}

impl BridgeInner {
    fn persist_config(&self) {
        persist_config_parts(&self.engine, &self.storage, &self.stats_dirty);
    }

    fn flush_dirty_config(&self) {
        flush_dirty_config_parts(&self.engine, &self.storage, &self.stats_dirty);
    }

    fn sync_platform_inputs(&self) {
        let sources = self.backend.list_input_sources();
        let current = self.backend.current_input_source_id();
        if let Ok(mut engine) = self.engine.lock() {
            engine.sync_input_sources(sources, current);
        }
    }

    fn sync_discovered_apps(&self) {
        let apps = self.backend.list_installed_apps();
        if let Ok(mut engine) = self.engine.lock() {
            engine.sync_discovered_apps(apps);
        }
    }

    fn start_monitor(&self) {
        if self.backend.is_monitoring() {
            return;
        }
        let initial_frontmost = self.backend.frontmost_app();
        if let Some(app) = initial_frontmost
            && let Ok(mut engine) = self.engine.lock()
        {
            let _ = engine.on_app_activated(app);
        }

        let engine_ref = Arc::clone(&self.engine);
        let backend_ref = Arc::clone(&self.backend);
        let storage_ref = self.storage.clone();
        let stats_dirty_ref = Arc::clone(&self.stats_dirty);
        let last_key_at_ref = Arc::clone(&self.last_key_at);

        let callback: EventCallback = Arc::new(move |event| match event {
            PlatformEvent::AppActivated(app) => {
                flush_dirty_config_parts(&engine_ref, &storage_ref, &stats_dirty_ref);
                let target_input = {
                    let Ok(mut engine) = engine_ref.lock() else {
                        return;
                    };
                    engine.on_app_activated(app)
                };
                if let Some(input_id) = target_input {
                    match backend_ref.select_input_source(&input_id) {
                        Ok(()) => {
                            let actual = backend_ref
                                .current_input_source_id()
                                .or(Some(input_id));
                            if let Ok(mut engine) = engine_ref.lock() {
                                engine.set_current_input_id(actual);
                                engine.set_last_error(None);
                            }
                        }
                        Err(err) => {
                            let actual = backend_ref.current_input_source_id();
                            if let Ok(mut engine) = engine_ref.lock() {
                                if actual.is_some() {
                                    engine.set_current_input_id(actual);
                                }
                                engine.set_last_error(Some(err));
                            }
                        }
                    }
                }
            }
            PlatformEvent::InputSourceChanged(input_id) => {
                if let Ok(mut engine) = engine_ref.lock() {
                    engine.set_current_input_id(input_id);
                }
            }
            PlatformEvent::KeyPressed(key_info) => {
                let observed_input = if backend_ref.pushes_input_source_changes() {
                    let current_missing = engine_ref
                        .lock()
                        .map(|engine| engine.current_input_id().is_none())
                        .unwrap_or(true);
                    if current_missing {
                        backend_ref.current_input_source_id()
                    } else {
                        None
                    }
                } else {
                    backend_ref.current_input_source_id()
                };
                let recorded = {
                    let Ok(mut engine) = engine_ref.lock() else {
                        return;
                    };
                    engine.on_key_event(key_info, observed_input.as_deref(), now_ms())
                };
                if recorded {
                    stats_dirty_ref.store(true, Ordering::SeqCst);
                    if let Ok(mut last_key_at) = last_key_at_ref.lock() {
                        *last_key_at = Some(Instant::now());
                    }
                }
            }
            PlatformEvent::IdleTick => {
                if stats_dirty_ref.load(Ordering::SeqCst) {
                    let should_flush = last_key_at_ref
                        .lock()
                        .ok()
                        .and_then(|last_key_at| *last_key_at)
                        .is_some_and(|last_key_at| {
                            last_key_at.elapsed() >= Duration::from_secs(3)
                        });
                    if should_flush {
                        flush_dirty_config_parts(
                            &engine_ref,
                            &storage_ref,
                            &stats_dirty_ref,
                        );
                    }
                }
            }
        });

        if let Err(err) = self.backend.start_monitoring(callback)
            && let Ok(mut engine) = self.engine.lock()
        {
            engine.set_last_error(Some(err));
        }
    }
}

/// Native SwitchInput bridge exposed to TSX.
#[class]
pub struct SwitchInputBridge {
    inner: Arc<BridgeInner>,
}

#[class]
impl SwitchInputBridge {
    /// Creates the live native bridge with local persistence and OS backend.
    pub fn new() -> Self {
        let backend = create_platform_backend();
        let storage = ConfigStorage::default_location();
        let (config, load_warning) = storage.load();
        let self_id = backend.self_app_id();
        let mut engine = SwitchEngine::new(config, self_id);
        if let Some(warning) = load_warning {
            engine.set_last_error(Some(warning));
        }
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(engine)),
            backend,
            storage: Some(storage),
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        inner.sync_discovered_apps();
        inner.sync_platform_inputs();
        Self { inner }
    }

    /// Creates an isolated in-memory bridge with deterministic fixtures for tests.
    pub fn create_demo() -> Self {
        let backend: Arc<dyn PlatformBackend> = Arc::new(DemoBackend::new());
        let self_id = backend.self_app_id();
        let engine = SwitchEngine::new(demo_config(), self_id);
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(engine)),
            backend,
            storage: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        inner.sync_discovered_apps();
        inner.sync_platform_inputs();
        Self { inner }
    }

    /// Starts background app-switch and typed-input habit monitoring.
    pub fn start(&self) {
        self.inner.start_monitor();
    }

    /// Stops background monitoring cleanly.
    pub fn stop(&self) {
        self.inner.backend.stop_monitoring();
        self.inner.flush_dirty_config();
    }

    /// Refreshes system input sources, permission status, and restarts tap if newly granted.
    pub fn refresh(&self) -> String {
        self.inner.sync_discovered_apps();
        self.inner.sync_platform_inputs();
        let permission = self.inner.backend.permission_status();
        if permission.supported
            && permission.input_monitoring_granted
            && self.inner.backend.is_monitoring()
            && !self.inner.backend.has_key_listener()
        {
            self.inner.backend.stop_monitoring();
            self.inner.start_monitor();
        }
        self.snapshot_json()
    }

    /// Current monotonic state revision for lightweight UI change checks.
    #[getter]
    pub fn revision(&self) -> u64 {
        self.inner
            .engine
            .lock()
            .map(|engine| engine.revision())
            .unwrap_or(0)
    }

    /// Full JSON snapshot of SwitchInput state for TSX.
    pub fn snapshot_json(&self) -> String {
        let permission = self.inner.backend.permission_status();
        let running = self.inner.backend.is_monitoring();
        let snapshot = self
            .inner
            .engine
            .lock()
            .map(|engine| engine.snapshot(permission, running))
            .ok();
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "null".to_owned())
    }

    /// JSON list of installed or running apps available to add manually.
    pub fn installed_apps_json(&self) -> String {
        let apps = self.inner.backend.list_installed_apps();
        serde_json::to_string(&apps).unwrap_or_else(|_| "[]".to_owned())
    }

    /// Toggles global automatic input-source switching.
    pub fn set_enabled(&self, enabled: bool) -> String {
        let changed = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.set_enabled(enabled))
            .unwrap_or(false);
        if changed {
            self.inner.persist_config();
        }
        self.snapshot_json()
    }

    /// Sets or clears the default input source for a single app. Pass null/empty to clear.
    pub fn set_rule_json(&self, app_id: String, input_id: Option<String>) -> String {
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.set_rule(&app_id, input_id))
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to update status".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Applies recommended first-input defaults to all unconfigured apps without overwriting existing rules.
    pub fn apply_recommended_json(&self) -> String {
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.apply_recommended_all())
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to apply defaults".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Batch-sets or clears the default input source for a JSON array of app IDs.
    pub fn batch_set_rule_json(&self, app_ids_json: String, input_id: Option<String>) -> String {
        let app_ids: Vec<String> = serde_json::from_str(&app_ids_json).unwrap_or_default();
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.batch_set_rule(&app_ids, input_id))
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to batch update".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Adds an app manually to the list with an optional initial default input source.
    pub fn add_app_json(
        &self,
        app_id: String,
        app_name: String,
        input_id: Option<String>,
    ) -> String {
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| {
                engine.add_app(
                    AppEntry {
                        id: app_id,
                        name: app_name,
                        use_count: 0,
                        last_used_ms: 0,
                        icon_uri: None,
                        is_running: false,
                    },
                    input_id,
                )
            })
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to add app".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Undoes the last rule/app mutation.
    pub fn undo_json(&self) -> String {
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.undo())
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to undo".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Requests input monitoring permission on macOS (returns whether currently granted).
    pub fn request_permission(&self) -> bool {
        let granted = self.inner.backend.request_input_monitoring_permission();
        if granted && self.inner.backend.is_monitoring() {
            self.inner.backend.stop_monitoring();
            self.inner.start_monitor();
        }
        granted
    }
}

impl Drop for BridgeInner {
    fn drop(&mut self) {
        self.backend.stop_monitoring();
        self.flush_dirty_config();
    }
}

impl Drop for SwitchInputBridge {
    fn drop(&mut self) {
        self.inner.backend.stop_monitoring();
        self.inner.flush_dirty_config();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    use crate::model::{AppSnapshot, KeyEventInfo};

    fn app_entry(id: &str, name: &str, use_count: u64) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: name.into(),
            use_count,
            last_used_ms: 0,
            icon_uri: None,
            is_running: false,
        }
    }

    struct RefreshBackend {
        apps: Mutex<Vec<AppEntry>>,
    }

    impl PlatformBackend for RefreshBackend {
        fn list_input_sources(&self) -> Vec<InputSource> {
            Vec::new()
        }

        fn current_input_source_id(&self) -> Option<String> {
            None
        }

        fn select_input_source(&self, _input_id: &str) -> Result<(), String> {
            Ok(())
        }

        fn frontmost_app(&self) -> Option<AppEntry> {
            None
        }

        fn self_app_id(&self) -> Option<String> {
            None
        }

        fn list_installed_apps(&self) -> Vec<AppEntry> {
            self.apps.lock().map(|apps| apps.clone()).unwrap_or_default()
        }

        fn permission_status(&self) -> PermissionStatus {
            PermissionStatus {
                platform: "test".into(),
                supported: true,
                input_monitoring_granted: true,
                message: None,
            }
        }

        fn request_input_monitoring_permission(&self) -> bool {
            true
        }

        fn start_monitoring(&self, _callback: EventCallback) -> Result<(), String> {
            Ok(())
        }

        fn stop_monitoring(&self) {}

        fn is_monitoring(&self) -> bool {
            false
        }
    }

    struct EventBackend {
        callback: Mutex<Option<EventCallback>>,
        current: Mutex<Option<String>>,
        current_queries: AtomicU32,
        frontmost: Mutex<Option<AppEntry>>,
        monitoring: AtomicBool,
        key_listener_active: AtomicBool,
        start_calls: AtomicU32,
        stop_calls: AtomicU32,
        fail_select_target: Mutex<Option<String>>,
    }

    impl EventBackend {
        fn new(current: Option<String>, frontmost: Option<AppEntry>) -> Self {
            Self {
                callback: Mutex::new(None),
                current: Mutex::new(current),
                current_queries: AtomicU32::new(0),
                frontmost: Mutex::new(frontmost),
                monitoring: AtomicBool::new(false),
                key_listener_active: AtomicBool::new(true),
                start_calls: AtomicU32::new(0),
                stop_calls: AtomicU32::new(0),
                fail_select_target: Mutex::new(None),
            }
        }

        fn callback(&self) -> EventCallback {
            self.callback
                .lock()
                .expect("callback lock")
                .as_ref()
                .expect("monitor callback")
                .clone()
        }
    }

    impl PlatformBackend for EventBackend {
        fn list_input_sources(&self) -> Vec<InputSource> {
            vec![
                InputSource {
                    id: "com.apple.keylayout.ABC".into(),
                    name: "ABC".into(),
                    short_label: "ABC".into(),
                    is_current: false,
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

        fn current_input_source_id(&self) -> Option<String> {
            self.current_queries.fetch_add(1, Ordering::SeqCst);
            self.current.lock().ok().and_then(|value| value.clone())
        }

        fn select_input_source(&self, input_id: &str) -> Result<(), String> {
            if self
                .fail_select_target
                .lock()
                .ok()
                .and_then(|target| target.clone())
                .as_deref()
                == Some(input_id)
            {
                return Err(format!("Input source unavailable: {input_id}"));
            }
            if let Ok(mut current) = self.current.lock() {
                *current = Some(input_id.to_owned());
            }
            Ok(())
        }

        fn frontmost_app(&self) -> Option<AppEntry> {
            self.frontmost.lock().ok().and_then(|value| value.clone())
        }

        fn self_app_id(&self) -> Option<String> {
            None
        }

        fn list_installed_apps(&self) -> Vec<AppEntry> {
            Vec::new()
        }

        fn permission_status(&self) -> PermissionStatus {
            PermissionStatus {
                platform: "test".into(),
                supported: true,
                input_monitoring_granted: true,
                message: None,
            }
        }

        fn request_input_monitoring_permission(&self) -> bool {
            true
        }

        fn start_monitoring(&self, callback: EventCallback) -> Result<(), String> {
            *self.callback.lock().map_err(|_| "callback lock".to_owned())? = Some(callback);
            self.monitoring.store(true, Ordering::SeqCst);
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn stop_monitoring(&self) {
            self.monitoring.store(false, Ordering::SeqCst);
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
        }

        fn is_monitoring(&self) -> bool {
            self.monitoring.load(Ordering::SeqCst)
        }

        fn has_key_listener(&self) -> bool {
            self.is_monitoring() && self.key_listener_active.load(Ordering::SeqCst)
        }

        fn pushes_input_source_changes(&self) -> bool {
            true
        }
    }

    fn temp_config_path(suffix: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("switchinput-lib-test-{suffix}-{unique}.json"))
    }

    #[test]
    fn demo_bridge_snapshot_apply_batch_and_undo() {
        let bridge = SwitchInputBridge::create_demo();
        let snap: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid snapshot json");
        assert_eq!(snap.pending_recommend_count, 2);
        assert_eq!(snap.rows.len(), 6);
        let initial_ids: Vec<&str> = snap.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            initial_ids,
            vec![
                "com.microsoft.VSCode",
                "com.tencent.xinWeChat",
                "com.apple.Terminal",
                "com.apple.Safari",
                "md.obsidian",
                "com.figma.Desktop",
            ]
        );
        assert_eq!(snap.rows[0].use_count, 200);
        assert_eq!(snap.rows[1].use_count, 500);
        assert_eq!(snap.rows[2].use_count, 300);
        assert_eq!(snap.rows[3].use_count, 120);
        assert_eq!(snap.rows[4].use_count, 80);
        assert_eq!(snap.rows[5].use_count, 40);
        assert!(snap.rows[3].is_running);
        assert!(!snap.rows[4].is_running);
        assert!(!snap.rows[5].is_running);
        assert_eq!(
            snap.rows[0].recommended_input_id.as_deref(),
            Some("com.apple.inputmethod.SCIM.ITABC")
        );
        assert_eq!(snap.rows[0].recommended_count, 40);
        assert_eq!(snap.rows[0].total_samples, 45);
        assert_eq!(snap.rows[1].total_samples, 22);
        assert_eq!(snap.rows[2].total_samples, 15);
        assert_eq!(snap.rows[0].icon_uri.as_deref(), Some(DEMO_VSCODE_ICON));
        assert!(snap.rows.iter().all(|row| {
            row.icon_uri
                .as_deref()
                .is_some_and(|uri| uri.starts_with("data:image/svg+xml;utf8,"))
        }));

        // Apply recommended must fill WeChat + Terminal without overwriting VS Code (ABC)
        let apply_res: ActionResult =
            serde_json::from_str(&bridge.apply_recommended_json()).expect("valid apply json");
        assert_eq!(apply_res.updated, 2);
        assert_eq!(apply_res.skipped_existing, 1);
        assert_eq!(apply_res.message, "Applied to 2 apps, kept 1 existing");

        let after_apply: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid snapshot json");
        assert_eq!(after_apply.pending_recommend_count, 0);
        let applied_ids: Vec<&str> = after_apply
            .rows
            .iter()
            .take(3)
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(
            applied_ids,
            vec![
                "com.microsoft.VSCode",
                "com.tencent.xinWeChat",
                "com.apple.Terminal",
            ]
        );
        let vscode = after_apply
            .rows
            .iter()
            .find(|row| row.id == "com.microsoft.VSCode")
            .expect("vscode row");
        assert_eq!(
            vscode.configured_input_id.as_deref(),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            vscode.recommended_input_id.as_deref(),
            Some("com.apple.inputmethod.SCIM.ITABC")
        );
        assert_eq!(vscode.recommended_count, 40);
        let wechat = after_apply
            .rows
            .iter()
            .find(|row| row.id == "com.tencent.xinWeChat")
            .expect("wechat row");
        assert_eq!(
            wechat.configured_input_id.as_deref(),
            Some("com.apple.inputmethod.SCIM.ITABC")
        );
        let terminal = after_apply
            .rows
            .iter()
            .find(|row| row.id == "com.apple.Terminal")
            .expect("terminal row");
        assert_eq!(
            terminal.configured_input_id.as_deref(),
            Some("com.apple.keylayout.ABC")
        );

        // Nothing left to apply once every app has a rule
        let no_pending: ActionResult =
            serde_json::from_str(&bridge.apply_recommended_json()).expect("valid noop apply json");
        assert_eq!(no_pending.updated, 0);
        assert_eq!(no_pending.message, "No unconfigured apps to apply");

        // Undo restores pending recommendations
        let undo_res: ActionResult =
            serde_json::from_str(&bridge.undo_json()).expect("valid undo json");
        assert_eq!(undo_res.updated, 1);
        assert_eq!(undo_res.message, "Undid: Applied to 2 apps, kept 1 existing");
        let after_undo: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid snapshot json");
        assert_eq!(after_undo.pending_recommend_count, 2);
        let undo_ids: Vec<&str> = after_undo.rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(undo_ids, initial_ids);

        let noop_res: ActionResult =
            serde_json::from_str(&bridge.undo_json()).expect("valid noop undo json");
        assert_eq!(noop_res.message, "Nothing to undo");
    }

    #[test]
    fn refresh_rescans_discovered_apps() {
        let backend = Arc::new(RefreshBackend {
            apps: Mutex::new(vec![app_entry("com.example.alpha", "Alpha", 10)]),
        });
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(SwitchEngine::new(
                PersistedConfig::default(),
                None,
            ))),
            backend: backend.clone(),
            storage: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        inner.sync_discovered_apps();
        let bridge = SwitchInputBridge { inner };

        let before: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid initial snapshot");
        assert_eq!(before.rows.len(), 1);

        if let Ok(mut apps) = backend.apps.lock() {
            let mut beta = app_entry("com.example.beta", "Beta", 20);
            beta.icon_uri = Some("file:///tmp/beta@2x.png".into());
            *apps = vec![app_entry("com.example.alpha", "Alpha", 10), beta];
        }

        let after: AppSnapshot =
            serde_json::from_str(&bridge.refresh()).expect("valid refreshed snapshot");
        assert_eq!(after.rows.len(), 2);
        assert_eq!(after.rows[0].id, "com.example.beta");
        assert_eq!(after.rows[1].id, "com.example.alpha");
        assert_eq!(
            after.rows[0].icon_uri.as_deref(),
            Some("file:///tmp/beta@2x.png")
        );
    }

    #[test]
    fn bridge_debounces_stats_and_flushes_on_idle_activation_and_stop() {
        let path = temp_config_path("debounce");
        let storage = ConfigStorage::new(path.clone());
        let mut frontmost = app_entry("com.tencent.xinWeChat", "WeChat", 0);
        frontmost.is_running = true;
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            Some(frontmost),
        ));
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(SwitchEngine::new(
                PersistedConfig::default(),
                None,
            ))),
            backend: backend.clone(),
            storage: Some(storage.clone()),
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        inner.sync_discovered_apps();
        inner.sync_platform_inputs();
        assert_eq!(backend.current_queries.load(Ordering::SeqCst), 1);
        inner.start_monitor();
        let callback = backend.callback();
        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };

        callback(PlatformEvent::KeyPressed(key));
        assert!(inner.stats_dirty.load(Ordering::SeqCst));
        assert!(!path.exists());
        assert_eq!(backend.current_queries.load(Ordering::SeqCst), 1);

        callback(PlatformEvent::IdleTick);
        assert!(inner.stats_dirty.load(Ordering::SeqCst));
        assert!(!path.exists());

        *inner.last_key_at.lock().expect("last key lock") = Some(
            Instant::now()
                .checked_sub(Duration::from_secs(4))
                .expect("instant in range"),
        );
        callback(PlatformEvent::IdleTick);
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert!(path.exists());
        let (saved, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(saved.stats["com.tencent.xinWeChat"].total, 1);

        callback(PlatformEvent::KeyPressed(key));
        assert!(inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(backend.current_queries.load(Ordering::SeqCst), 1);
        assert_eq!(
            storage.load().0.stats["com.tencent.xinWeChat"].total,
            1
        );

        callback(PlatformEvent::AppActivated(app_entry(
            "com.microsoft.VSCode",
            "VS Code",
            0,
        )));
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load().0.stats["com.tencent.xinWeChat"].total,
            2
        );

        callback(PlatformEvent::KeyPressed(key));
        assert!(inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load()
                .0
                .stats
                .get("com.microsoft.VSCode")
                .map(|stats| stats.total)
                .unwrap_or(0),
            0
        );

        let bridge = SwitchInputBridge {
            inner: Arc::clone(&inner),
        };
        bridge.stop();
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load()
                .0
                .stats
                .get("com.microsoft.VSCode")
                .map(|stats| stats.total),
            Some(1)
        );
        drop(bridge);
        drop(inner);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_auto_switch_preserves_current_input_id_and_records_error() {
        let invalid_ime = "com.invalid.disabled.ime";
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        *backend.fail_select_target.lock().expect("fail target lock") =
            Some(invalid_ime.to_owned());

        let mut engine = SwitchEngine::new(
            PersistedConfig::default(),
            Some("com.switchinput.app".into()),
        );
        engine.set_rule("com.example.App", Some(invalid_ime.into()));
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(engine)),
            backend: backend.clone(),
            storage: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        let callback = backend.callback();

        callback(PlatformEvent::AppActivated(app_entry(
            "com.example.App",
            "Example",
            0,
        )));
        callback(PlatformEvent::KeyPressed(KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        }));

        let engine = inner.engine.lock().expect("engine lock");
        assert_eq!(
            engine.current_input_id(),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            engine
                .snapshot(backend.permission_status(), true)
                .last_error
                .as_deref(),
            Some("Input source unavailable: com.invalid.disabled.ime")
        );
        assert_eq!(
            engine.config().stats["com.example.App"].counts(),
            std::collections::BTreeMap::from([("com.apple.keylayout.ABC".into(), 1)])
        );
    }

    #[test]
    fn refresh_only_restarts_monitor_when_key_listener_is_missing() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        let inner = Arc::new(BridgeInner {
            engine: Arc::new(Mutex::new(SwitchEngine::new(
                PersistedConfig::default(),
                None,
            ))),
            backend: backend.clone(),
            storage: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
        });
        let bridge = SwitchInputBridge { inner };
        bridge.start();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        let _ = bridge.refresh();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        backend.key_listener_active.store(false, Ordering::SeqCst);
        let _ = bridge.refresh();
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
    }
}
