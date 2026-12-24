//! Native engine and platform bridge for SwitchInput (`switchinput-native`).

mod browser_install;
mod browser_ipc;
mod engine;
mod model;
mod platform;
mod site_icons;
mod storage;
mod sync;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;

use crate::browser_ipc::{IpcServer, PeerIdentity};
use crate::engine::{AppActivationOutcome, SwitchEngine};
use crate::model::{
    ActionResult, AppEntry, AppSnapshot, BrowserExtensionStatus, InputPreferenceStats,
    InputSource, PermissionStatus, PersistedConfig, SaveSyncConfigRequest, SaveSyncConfigResult,
    TargetKind, canonicalize_site_host, site_key_for_host,
};
use crate::platform::{EventCallback, PlatformBackend, PlatformEvent, create_platform_backend};
use crate::site_icons::SiteIconStore;
use crate::storage::ConfigStorage;
use crate::sync::{MemorySecretStore, OsSecretStore, SecretStore, SyncCoordinator};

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
    input_monitoring_granted: AtomicBool,
    accessibility_granted: AtomicBool,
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
            input_monitoring_granted: AtomicBool::new(true),
            accessibility_granted: AtomicBool::new(true),
        }
    }

    fn with_permissions(input_monitoring: bool, accessibility: bool) -> Self {
        let backend = Self::new();
        backend
            .input_monitoring_granted
            .store(input_monitoring, Ordering::SeqCst);
        backend
            .accessibility_granted
            .store(accessibility, Ordering::SeqCst);
        backend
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
            input_monitoring_granted: self.input_monitoring_granted.load(Ordering::SeqCst),
            accessibility_granted: self.accessibility_granted.load(Ordering::SeqCst),
            message: None,
        }
    }

    fn request_input_monitoring_permission(&self) -> bool {
        self.input_monitoring_granted.store(true, Ordering::SeqCst);
        true
    }

    fn request_accessibility_permission(&self) -> bool {
        self.accessibility_granted.store(true, Ordering::SeqCst);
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
    let mut vscode_stats = InputPreferenceStats::default();
    vscode_stats.record_preferences(
        "com.apple.inputmethod.SCIM.ITABC",
        10,
        false,
        1_700_000_000_000,
    );
    vscode_stats.record_preferences("com.apple.keylayout.ABC", 2, false, 1_700_000_000_000);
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
    let mut wechat_stats = InputPreferenceStats::default();
    wechat_stats.record_preferences(
        "com.apple.inputmethod.SCIM.ITABC",
        8,
        false,
        1_700_000_100_000,
    );
    wechat_stats.record_preferences("com.apple.keylayout.ABC", 1, false, 1_700_000_100_000);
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
    let mut term_stats = InputPreferenceStats::default();
    term_stats.record_preferences("com.apple.keylayout.ABC", 6, false, 1_700_000_200_000);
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
    browser_ipc: Option<IpcServer>,
    storage: Option<ConfigStorage>,
    site_icons: Option<Arc<SiteIconStore>>,
    stats_dirty: Arc<AtomicBool>,
    last_key_at: Arc<Mutex<Option<Instant>>>,
    sync: SyncCoordinator,
}

fn apply_activation_outcome(
    outcome: AppActivationOutcome,
    engine_ref: &Arc<Mutex<SwitchEngine>>,
    backend_ref: &Arc<dyn PlatformBackend>,
    storage_ref: &Option<ConfigStorage>,
    site_icons_ref: &Option<Arc<SiteIconStore>>,
    stats_dirty_ref: &Arc<AtomicBool>,
) {
    if outcome.stats_recorded {
        stats_dirty_ref.store(true, Ordering::SeqCst);
    }
    flush_dirty_config_parts(engine_ref, storage_ref, site_icons_ref, stats_dirty_ref);
    if let Some(input_id) = outcome.target_input {
        let clear_older = !backend_ref.pushes_input_source_changes();
        match backend_ref.select_input_source(&input_id) {
            Ok(()) => {
                let actual = backend_ref
                    .current_input_source_id()
                    .or(Some(input_id));
                if let Ok(mut engine) = engine_ref.lock() {
                    let _ = engine.on_programmatic_input_source_sync_with_options(
                        actual,
                        now_ms(),
                        true,
                        clear_older,
                    );
                    engine.set_last_error(None);
                }
            }
            Err(err) => {
                let actual = backend_ref.current_input_source_id();
                let recorded = if let Ok(mut engine) = engine_ref.lock() {
                    let recorded = engine.on_programmatic_input_source_sync_with_options(
                        actual,
                        now_ms(),
                        false,
                        clear_older,
                    );
                    engine.set_last_error(Some(err));
                    recorded
                } else {
                    false
                };
                if recorded {
                    stats_dirty_ref.store(true, Ordering::SeqCst);
                    flush_dirty_config_parts(
                        engine_ref,
                        storage_ref,
                        site_icons_ref,
                        stats_dirty_ref,
                    );
                }
            }
        }
    }
}

fn poll_due_deadlines(
    engine_ref: &Arc<Mutex<SwitchEngine>>,
    backend_ref: &Arc<dyn PlatformBackend>,
    storage_ref: &Option<ConfigStorage>,
    site_icons_ref: &Option<Arc<SiteIconStore>>,
    stats_dirty_ref: &Arc<AtomicBool>,
) {
    let now = now_ms();
    let due_outcome = engine_ref.lock().ok().and_then(|mut engine| {
        if engine.next_deadline_ms().is_some_and(|deadline| now >= deadline) {
            engine.poll_deadlines(now)
        } else {
            None
        }
    });
    if let Some(outcome) = due_outcome {
        apply_activation_outcome(
            outcome,
            engine_ref,
            backend_ref,
            storage_ref,
            site_icons_ref,
            stats_dirty_ref,
        );
    }
}

fn persist_config_parts(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    site_icons: &Option<Arc<SiteIconStore>>,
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
    match result {
        Ok(()) => {
            if let Some(store) = site_icons {
                store.reconcile(engine, true);
            }
        }
        Err(err) => {
            stats_dirty.store(true, Ordering::SeqCst);
            if let Ok(mut engine) = engine.lock() {
                engine.set_last_error(Some(err));
            }
        }
    }
}

fn flush_dirty_config_parts(
    engine: &Arc<Mutex<SwitchEngine>>,
    storage: &Option<ConfigStorage>,
    site_icons: &Option<Arc<SiteIconStore>>,
    stats_dirty: &Arc<AtomicBool>,
) {
    if !stats_dirty.load(Ordering::SeqCst) {
        return;
    }
    let Some(storage) = storage else {
        stats_dirty.store(false, Ordering::SeqCst);
        return;
    };
    let mut saved = false;
    let result = storage.save_with(|| {
        let Ok(engine) = engine.lock() else {
            return None;
        };
        if !stats_dirty.swap(false, Ordering::SeqCst) {
            return None;
        }
        saved = true;
        Some(engine.config().clone())
    });
    match result {
        Ok(()) => {
            if saved
                && let Some(store) = site_icons
            {
                store.reconcile(engine, true);
            }
        }
        Err(err) => {
            stats_dirty.store(true, Ordering::SeqCst);
            if let Ok(mut engine) = engine.lock() {
                engine.set_last_error(Some(err));
            }
        }
    }
}

impl BridgeInner {
    fn persist_config(&self) {
        persist_config_parts(
            &self.engine,
            &self.storage,
            &self.site_icons,
            &self.stats_dirty,
        );
    }

    fn snapshot(&self) -> Option<AppSnapshot> {
        let permission = self.backend.permission_status();
        let running = self.backend.is_monitoring();
        let (sync_state, last_synced_ms, last_error, secrets_present) =
            self.sync.runtime_status();
        let ipc_rev = self
            .browser_ipc
            .as_ref()
            .map(IpcServer::connection_revision)
            .unwrap_or(0);
        let connected = self
            .browser_ipc
            .as_ref()
            .is_some_and(IpcServer::is_connected);
        let connected_browsers = self
            .browser_ipc
            .as_ref()
            .map(IpcServer::connected_browsers)
            .unwrap_or_default();
        let extension_dir = browser_install::resolve_local_extension_dir();
        self.engine.lock().ok().map(|engine| {
            let mut snapshot = engine.snapshot(
                permission,
                running,
                sync_state,
                last_synced_ms,
                last_error,
                secrets_present,
            );
            snapshot.revision = snapshot.revision.wrapping_add(ipc_rev);
            let (active_site_host, active_browser_app_id, active_browser_name) = if connected {
                engine.active_browser_site_context()
            } else {
                (None, None, None)
            };
            let active_site_icon_uri = active_site_host.as_deref().and_then(|host| {
                engine.site_icon_uri(host).or_else(|| {
                    if !engine.is_persisted_site(host) {
                        return None;
                    }
                    self.site_icons.as_ref().and_then(|store| {
                        site_icons::load_cached_site_icon_uri(store.cache_dir(), host)
                    })
                })
            });
            snapshot.browser_extension = BrowserExtensionStatus {
                connected,
                connected_browsers,
                active_site_host,
                active_site_icon_uri,
                active_browser_app_id,
                active_browser_name,
                extension_dir,
            };
            snapshot
        })
    }

    fn notify_rules_changed(&self) {
        self.sync.schedule_push();
    }

    fn flush_dirty_config(&self) {
        flush_dirty_config_parts(
            &self.engine,
            &self.storage,
            &self.site_icons,
            &self.stats_dirty,
        );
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

    fn refresh_permission_state(&self) {
        let permission = self.backend.permission_status();
        self.backend.sync_permission_panel(&permission);
        if permission.supported
            && self.backend.is_monitoring()
            && ((permission.input_monitoring_granted && !self.backend.has_key_listener())
                || (permission.accessibility_granted && !self.backend.has_focus_listener()))
        {
            self.backend.stop_monitoring();
            self.start_monitor();
        }
    }

    fn start_monitor(&self) {
        if self.backend.is_monitoring() {
            return;
        }
        let deadline_engine = Arc::clone(&self.engine);
        self.backend.set_deadline_provider(Some(Arc::new(move || {
            deadline_engine
                .lock()
                .ok()
                .and_then(|engine| engine.next_deadline_ms())
        })));

        let initial_frontmost = self.backend.frontmost_app();
        let replay = self
            .browser_ipc
            .as_ref()
            .map(IpcServer::replay_states)
            .unwrap_or_default();
        let observed_initial = if initial_frontmost.is_none()
            || self.backend.pushes_input_source_changes()
        {
            None
        } else {
            self.backend.current_input_source_id()
        };
        let same_browser_already_active = initial_frontmost.as_ref().is_some_and(|app| {
            self.engine
                .lock()
                .ok()
                .is_some_and(|engine| engine.is_app_actively_current(&app.id))
        });

        if same_browser_already_active {
            let active_id = initial_frontmost
                .as_ref()
                .map(|app| app.id.as_str())
                .unwrap_or_default();
            let now = now_ms();
            let mut outcomes = Vec::new();
            if let Ok(mut engine) = self.engine.lock() {
                for event in replay {
                    if event.browser_app_id == active_id {
                        outcomes.push(engine.on_browser_site_changed(
                            event,
                            observed_initial.clone(),
                            now,
                        ));
                    } else {
                        engine.update_browser_site_cache(event, now);
                    }
                }
            }
            for outcome in outcomes {
                apply_activation_outcome(
                    outcome,
                    &self.engine,
                    &self.backend,
                    &self.storage,
                    &self.site_icons,
                    &self.stats_dirty,
                );
            }
        } else {
            if !replay.is_empty()
                && let Ok(mut engine) = self.engine.lock()
            {
                let now = now_ms();
                for event in replay {
                    engine.update_browser_site_cache(event, now);
                }
            }
            if let Some(app) = initial_frontmost {
                let outcome = self.engine.lock().ok().map(|mut engine| {
                    engine.on_app_activated_with_observed_input(app, observed_initial, now_ms())
                });
                if let Some(outcome) = outcome {
                    apply_activation_outcome(
                        outcome,
                        &self.engine,
                        &self.backend,
                        &self.storage,
                        &self.site_icons,
                        &self.stats_dirty,
                    );
                }
            }
        }

        let engine_ref = Arc::clone(&self.engine);
        let backend_ref = Arc::clone(&self.backend);
        let storage_ref = self.storage.clone();
        let site_icons_ref = self.site_icons.clone();
        let stats_dirty_ref = Arc::clone(&self.stats_dirty);
        let last_key_at_ref = Arc::clone(&self.last_key_at);

        let callback: EventCallback = Arc::new(move |event| {
            if !matches!(event, PlatformEvent::DeadlineTick | PlatformEvent::IdleTick) {
                poll_due_deadlines(
                    &engine_ref,
                    &backend_ref,
                    &storage_ref,
                    &site_icons_ref,
                    &stats_dirty_ref,
                );
            }

            match event {
                PlatformEvent::AppActivated(app) => {
                    let observed_input = if backend_ref.pushes_input_source_changes() {
                        None
                    } else {
                        backend_ref.current_input_source_id()
                    };
                    let outcome = {
                        let Ok(mut engine) = engine_ref.lock() else {
                            return;
                        };
                        engine.on_app_activated_with_observed_input(app, observed_input, now_ms())
                    };
                    apply_activation_outcome(
                        outcome,
                        &engine_ref,
                        &backend_ref,
                        &storage_ref,
                        &site_icons_ref,
                        &stats_dirty_ref,
                    );
                }
                PlatformEvent::InputSourceChanged(input_id) => {
                    let recorded = {
                        let Ok(mut engine) = engine_ref.lock() else {
                            return;
                        };
                        engine.on_input_source_changed(input_id, now_ms())
                    };
                    if recorded {
                        stats_dirty_ref.store(true, Ordering::SeqCst);
                        if let Ok(mut last_key_at) = last_key_at_ref.lock() {
                            *last_key_at = Some(Instant::now());
                        }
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
                PlatformEvent::BrowserSiteChanged(event) => {
                    let is_foreground = backend_ref
                        .frontmost_app()
                        .is_some_and(|app| app.id == event.browser_app_id);
                    if !is_foreground {
                        if let Ok(mut engine) = engine_ref.lock() {
                            engine.update_browser_site_cache(event, now_ms());
                        }
                    } else {
                        let observed_input = if backend_ref.pushes_input_source_changes() {
                            None
                        } else {
                            backend_ref.current_input_source_id()
                        };
                        let outcome = engine_ref.lock().ok().map(|mut engine| {
                            engine.on_browser_site_changed(event, observed_input, now_ms())
                        });
                        if let Some(outcome) = outcome {
                            apply_activation_outcome(
                                outcome,
                                &engine_ref,
                                &backend_ref,
                                &storage_ref,
                                &site_icons_ref,
                                &stats_dirty_ref,
                            );
                        }
                    }
                }
                PlatformEvent::BrowserHostDisconnected(disconnect) => {
                    let outcome = engine_ref
                        .lock()
                        .ok()
                        .map(|mut engine| engine.on_browser_host_disconnected(disconnect, now_ms()));
                    if let Some(outcome) = outcome {
                        apply_activation_outcome(
                            outcome,
                            &engine_ref,
                            &backend_ref,
                            &storage_ref,
                            &site_icons_ref,
                            &stats_dirty_ref,
                        );
                    }
                }
                PlatformEvent::DeadlineTick => {
                    let outcome = engine_ref
                        .lock()
                        .ok()
                        .and_then(|mut engine| engine.poll_deadlines(now_ms()));
                    if let Some(outcome) = outcome {
                        apply_activation_outcome(
                            outcome,
                            &engine_ref,
                            &backend_ref,
                            &storage_ref,
                            &site_icons_ref,
                            &stats_dirty_ref,
                        );
                    }
                }
                PlatformEvent::IdleTick => {
                    if !backend_ref.pushes_input_source_changes() {
                        let needs_poll = engine_ref
                            .lock()
                            .map(|engine| engine.needs_input_source_poll())
                            .unwrap_or(false);
                        if needs_poll {
                            let polled = backend_ref.current_input_source_id();
                            let polled_recorded = engine_ref
                                .lock()
                                .map(|mut engine| engine.on_input_source_changed(polled, now_ms()))
                                .unwrap_or(false);
                            if polled_recorded {
                                stats_dirty_ref.store(true, Ordering::SeqCst);
                                if let Ok(mut last_key_at) = last_key_at_ref.lock() {
                                    *last_key_at = Some(Instant::now());
                                }
                            }
                        }
                    }
                    let deadline_outcome = engine_ref
                        .lock()
                        .ok()
                        .and_then(|mut engine| engine.poll_deadlines(now_ms()));
                    if let Some(outcome) = deadline_outcome {
                        apply_activation_outcome(
                            outcome,
                            &engine_ref,
                            &backend_ref,
                            &storage_ref,
                            &site_icons_ref,
                            &stats_dirty_ref,
                        );
                    } else {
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
                                    &site_icons_ref,
                                    &stats_dirty_ref,
                                );
                            }
                        }
                    }
                }
            }

            poll_due_deadlines(
                &engine_ref,
                &backend_ref,
                &storage_ref,
                &site_icons_ref,
                &stats_dirty_ref,
            );
        });

        if let Err(err) = self.backend.start_monitoring(callback)
            && let Ok(mut engine) = self.engine.lock()
        {
            engine.set_last_error(Some(err));
        }
    }

    fn save_sync_config(&self, request: SaveSyncConfigRequest) -> Result<(), String> {
        let new_secret = request
            .secret
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let previous_settings = self
            .engine
            .lock()
            .map(|engine| engine.sync_settings())
            .unwrap_or_default();
        let mut candidate = previous_settings.clone();
        if let Some(webdav) = request.webdav.clone() {
            candidate.webdav = webdav;
        }
        if let Some(s3) = request.s3.clone() {
            candidate.s3 = s3;
        }
        if let Some(github) = request.github.clone() {
            candidate.github = github;
        }
        if let Some(azure) = request.azure.clone() {
            candidate.azure = azure;
        }
        candidate.active_backend = Some(request.backend);
        candidate.last_active_backend = Some(request.backend);

        self.sync
            .validate_settings_with_secret(&candidate, new_secret)?;
        if let Some(secret) = new_secret {
            self.sync.set_secret(request.backend, secret)?;
        }
        if let Ok(mut engine) = self.engine.lock() {
            engine.update_sync_settings(candidate);
            self.sync.invalidate_inflight();
        }
        self.persist_config();
        self.sync.reconfigure();
        Ok(())
    }
}

/// Native SwitchInput bridge exposed to TSX.
#[class]
pub struct SwitchInputBridge {
    inner: Arc<BridgeInner>,
}

fn rpc_error_bytes(req_id: serde_json::Value, error: impl Into<String>) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "req_id": req_id,
        "ok": false,
        "error": error.into(),
    }))
    .unwrap_or_default()
}

fn build_sites_rpc_response(
    inner: &Arc<BridgeInner>,
    peer: &PeerIdentity,
    req_id: serde_json::Value,
    active_host_param: Option<&str>,
) -> Vec<u8> {
    let Some(snapshot) = inner.snapshot() else {
        return rpc_error_bytes(req_id, "Failed to read SwitchInput snapshot");
    };
    let (engine_active_host, active_browser_id, active_browser_name, browser_app_input_id) = inner
        .engine
        .lock()
        .ok()
        .map(|engine| {
            let (host, browser_id, browser_name) = engine.active_browser_site_context();
            (
                host,
                browser_id,
                browser_name,
                engine.site_rule_effective_for_browser(&peer.browser_app_id),
            )
        })
        .unwrap_or((None, None, None, None));
    let active_site_host = active_host_param
        .and_then(canonicalize_site_host)
        .or(engine_active_host);
    let browser_app_name = active_browser_name
        .filter(|name| {
            !name.is_empty() && active_browser_id.as_deref() == Some(peer.browser_app_id.as_str())
        })
        .or_else(|| {
            snapshot
                .rows
                .iter()
                .find(|row| row.kind == TargetKind::App && row.id == peer.browser_app_id)
                .map(|row| row.name.clone())
        })
        .unwrap_or_else(|| peer.browser_app_id.clone());
    let mut site_rows: Vec<_> = snapshot
        .rows
        .into_iter()
        .filter(|row| row.kind == TargetKind::Site)
        .collect();
    let site_icon_sources: Vec<Option<String>> =
        site_rows.iter_mut().map(|row| row.icon_uri.take()).collect();
    let mut input_sources: Vec<InputSource> = snapshot.input_sources;
    let input_icon_sources: Vec<Option<String>> = input_sources
        .iter_mut()
        .map(|source| source.icon_uri.take())
        .collect();

    let make_payload = |input_sources: &[InputSource], site_rows: &[crate::model::AppRowSnapshot]| {
        serde_json::json!({
            "req_id": &req_id,
            "ok": true,
            "data": {
                "input_sources": input_sources,
                "site_rows": site_rows,
                "pending_site_recommend_count": snapshot.pending_site_recommend_count,
                "active_site_host": &active_site_host,
                "browser_app_input_id": &browser_app_input_id,
                "browser_app_name": &browser_app_name,
            }
        })
    };

    let base_bytes = match serde_json::to_vec(&make_payload(&input_sources, &site_rows)) {
        Ok(bytes) => bytes,
        Err(err) => {
            return rpc_error_bytes(req_id, format!("Failed to serialize sites snapshot: {err}"));
        }
    };
    if base_bytes.len() > crate::browser_ipc::MAX_IPC_FRAME_BYTES {
        return rpc_error_bytes(req_id, "Sites snapshot exceeds IPC frame limit");
    }

    let mut remaining_bytes = crate::browser_ipc::MAX_IPC_FRAME_BYTES - base_bytes.len();
    let mut try_inline_icon = |orig_uri: Option<&str>| -> Option<String> {
        let data_uri = site_icons::inline_local_png_data_uri(orig_uri)?;
        let encoded_len = serde_json::to_vec(&data_uri).ok()?.len();
        let delta = encoded_len.saturating_sub(4);
        if delta <= remaining_bytes {
            remaining_bytes -= delta;
            Some(data_uri)
        } else {
            None
        }
    };

    for (source, orig_uri) in input_sources.iter_mut().zip(input_icon_sources.iter()) {
        source.icon_uri = try_inline_icon(orig_uri.as_deref());
    }

    let mut site_inline_order: Vec<usize> = (0..site_rows.len()).collect();
    site_inline_order.sort_by_key(|&idx| (!site_rows[idx].is_active, idx));
    for idx in site_inline_order {
        site_rows[idx].icon_uri = try_inline_icon(site_icon_sources[idx].as_deref());
    }

    match serde_json::to_vec(&make_payload(&input_sources, &site_rows)) {
        Ok(bytes) if bytes.len() <= crate::browser_ipc::MAX_IPC_FRAME_BYTES => bytes,
        _ => base_bytes,
    }
}

fn handle_cache_site_icon_rpc(
    inner: &Arc<BridgeInner>,
    req_id: serde_json::Value,
    host: &str,
    png_base64: &str,
    site_icons: &SiteIconStore,
) -> Vec<u8> {
    if let Err(err) = site_icons.cache_site_icon(&inner.engine, host, png_base64) {
        return rpc_error_bytes(req_id, err);
    }
    serde_json::to_vec(&serde_json::json!({
        "req_id": req_id,
        "ok": true,
    }))
    .unwrap_or_default()
}

fn handle_cache_site_icon_ephemeral_rpc(
    inner: &Arc<BridgeInner>,
    req_id: serde_json::Value,
    host: &str,
    png_base64: &str,
) -> Vec<u8> {
    let (canonical_host, png_bytes) =
        match site_icons::validate_and_decode_site_icon_png(host, png_base64) {
            Ok(decoded) => decoded,
            Err(err) => return rpc_error_bytes(req_id, err),
        };
    let Ok(mut engine) = inner.engine.lock() else {
        return rpc_error_bytes(req_id, "Engine lock unavailable");
    };
    engine.set_ephemeral_site_icon_uri(
        &canonical_host,
        site_icons::encode_site_icon_data_uri(&png_bytes),
    );
    serde_json::to_vec(&serde_json::json!({
        "req_id": req_id,
        "ok": true,
    }))
    .unwrap_or_default()
}

fn handle_browser_rpc(inner: &Arc<BridgeInner>, peer: &PeerIdentity, raw: &[u8]) -> Vec<u8> {
    let req: serde_json::Value = match serde_json::from_slice(raw) {
        Ok(value) => value,
        Err(err) => {
            return rpc_error_bytes(serde_json::Value::Null, format!("Invalid RPC JSON: {err}"));
        }
    };
    let req_id = req
        .get("req_id")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let rpc_name = req
        .get("rpc")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let params = req.get("params");
    let active_host_param = params
        .and_then(|value| value.get("active_host"))
        .and_then(serde_json::Value::as_str);

    match rpc_name {
        "get_sites_snapshot" => build_sites_rpc_response(inner, peer, req_id, active_host_param),
        "set_site_rule" => {
            let Some(host) = params
                .and_then(|value| value.get("host"))
                .and_then(serde_json::Value::as_str)
            else {
                return rpc_error_bytes(req_id, "Missing host parameter");
            };
            let Some(site_key) = site_key_for_host(host) else {
                return rpc_error_bytes(req_id, "Invalid site host");
            };
            let input_id = match params.and_then(|value| value.get("input_id")) {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(value)) => Some(value.clone()),
                Some(_) => {
                    return rpc_error_bytes(req_id, "Invalid input_id parameter");
                }
            };
            let updated = inner
                .engine
                .lock()
                .ok()
                .map(|mut engine| engine.set_rule(&site_key, input_id).updated)
                .unwrap_or(0);
            if updated > 0 {
                inner.persist_config();
                inner.notify_rules_changed();
            }
            build_sites_rpc_response(inner, peer, req_id, active_host_param)
        }
        "apply_recommended_sites" => {
            let updated = inner
                .engine
                .lock()
                .ok()
                .map(|mut engine| engine.apply_recommended_sites().updated)
                .unwrap_or(0);
            if updated > 0 {
                inner.persist_config();
                inner.notify_rules_changed();
            }
            build_sites_rpc_response(inner, peer, req_id, active_host_param)
        }
        "cache_site_icon" => {
            let Some(host) = params
                .and_then(|value| value.get("host"))
                .and_then(serde_json::Value::as_str)
            else {
                return rpc_error_bytes(req_id, "Missing host parameter");
            };
            let Some(png_base64) = params
                .and_then(|value| value.get("png_base64"))
                .and_then(serde_json::Value::as_str)
            else {
                return rpc_error_bytes(req_id, "Missing png_base64 parameter");
            };
            match inner.site_icons.as_deref() {
                Some(site_icons) => {
                    handle_cache_site_icon_rpc(inner, req_id, host, png_base64, site_icons)
                }
                None => handle_cache_site_icon_ephemeral_rpc(inner, req_id, host, png_base64),
            }
        }
        other => rpc_error_bytes(req_id, format!("Unknown RPC method: {other}")),
    }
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
        let site_icons = Arc::new(SiteIconStore::default_location());
        site_icons.preload_and_prune(&mut engine);
        match load_warning {
            Some(warning) => engine.set_last_error(Some(warning)),
            None => {
                if let Err(err) = storage.save(engine.config()) {
                    engine.set_last_error(Some(err));
                }
            }
        }
        let engine = Arc::new(Mutex::new(engine));
        let platform = backend.permission_status().platform;
        let secrets: Arc<dyn SecretStore> = Arc::new(OsSecretStore::new());
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            Some(storage.clone()),
            Some(Arc::clone(&site_icons)),
            platform,
            secrets,
            false,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: Some(IpcServer::new()),
            storage: Some(storage),
            site_icons: Some(site_icons),
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_discovered_apps();
        inner.sync_platform_inputs();
        Self { inner }
    }

    /// Creates an isolated in-memory bridge with deterministic fixtures for tests.
    pub fn create_demo() -> Self {
        Self::create_demo_with_permissions(true, true)
    }

    /// Creates an isolated in-memory demo bridge with custom initial permission flags for tests.
    pub fn create_demo_with_permissions(input_monitoring: bool, accessibility: bool) -> Self {
        let backend: Arc<dyn PlatformBackend> = Arc::new(DemoBackend::with_permissions(
            input_monitoring,
            accessibility,
        ));
        let self_id = backend.self_app_id();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(demo_config(), self_id)));
        let platform = backend.permission_status().platform;
        let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
        let sync = SyncCoordinator::new(Arc::clone(&engine), None, None, platform, secrets, true);
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_discovered_apps();
        inner.sync_platform_inputs();
        Self { inner }
    }

    /// Starts background app-switch and typed-input habit monitoring.
    pub fn start(&self) {
        if let Err(err) = browser_install::ensure_installed_if_embedded()
            && let Ok(mut engine) = self.inner.engine.lock()
        {
            engine.set_last_error(Some(err));
        }
        if let Some(ipc) = self.inner.browser_ipc.as_ref() {
            let ipc_backend = Arc::clone(&self.inner.backend);
            let rpc_inner = Arc::downgrade(&self.inner);
            let rpc_handler = Arc::new(move |peer: &PeerIdentity, raw: &[u8]| {
                let Some(inner) = rpc_inner.upgrade() else {
                    return rpc_error_bytes(serde_json::Value::Null, "SwitchInput bridge shutting down");
                };
                handle_browser_rpc(&inner, peer, raw)
            });
            if let Err(err) = ipc.start_with_rpc(
                Arc::new(move |event| {
                    ipc_backend.inject_event(event);
                }),
                Some(rpc_handler),
            ) && let Ok(mut engine) = self.inner.engine.lock()
            {
                engine.set_last_error(Some(err));
            }
        }
        self.inner.start_monitor();
        self.inner.sync.start();
    }

    /// Stops background monitoring cleanly.
    pub fn stop(&self) {
        self.inner.backend.close_permission_panel();
        self.inner.backend.stop_monitoring();
        self.inner.backend.set_deadline_provider(None);
        if let Some(ipc) = self.inner.browser_ipc.as_ref() {
            ipc.stop();
        }
        self.inner.flush_dirty_config();
        self.inner.sync.stop();
    }

    /// Refreshes system input sources, permission status, and restarts tap if newly granted.
    pub fn refresh(&self) -> String {
        self.inner.sync_discovered_apps();
        self.inner.sync_platform_inputs();
        self.inner.refresh_permission_state();
        self.inner.sync.pull_now();
        self.snapshot_json()
    }

    /// Refreshes permission state, updates the native permission guide panel, and restarts missing listeners.
    pub fn refresh_permissions(&self) -> String {
        self.inner.refresh_permission_state();
        self.snapshot_json()
    }

    /// Flushes dirty config, schedules a detached relaunch of the current macOS app bundle, and stops sync if scheduled.
    pub fn relaunch_app(&self) -> bool {
        self.inner.flush_dirty_config();
        if self.inner.backend.relaunch_app() {
            self.inner.sync.stop();
            true
        } else {
            false
        }
    }

    /// Current monotonic state revision for lightweight UI change checks.
    #[getter]
    pub fn revision(&self) -> u64 {
        let engine_rev = self
            .inner
            .engine
            .lock()
            .map(|engine| engine.revision())
            .unwrap_or(0);
        let ipc_rev = self
            .inner
            .browser_ipc
            .as_ref()
            .map(IpcServer::connection_revision)
            .unwrap_or(0);
        engine_rev.wrapping_add(ipc_rev)
    }

    /// Full JSON snapshot of SwitchInput state for TSX.
    pub fn snapshot_json(&self) -> String {
        serde_json::to_string(&self.inner.snapshot()).unwrap_or_else(|_| "null".to_owned())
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
            self.inner.notify_rules_changed();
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
            self.inner.notify_rules_changed();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Applies recommended first-input defaults to all unconfigured browser sites without overwriting existing rules.
    pub fn apply_recommended_sites_json(&self) -> String {
        let result = self
            .inner
            .engine
            .lock()
            .map(|mut engine| engine.apply_recommended_sites())
            .unwrap_or_else(|_| ActionResult {
                updated: 0,
                skipped_existing: 0,
                message: "Failed to apply site defaults".to_owned(),
                can_undo: false,
            });
        if result.updated > 0 {
            self.inner.persist_config();
            self.inner.notify_rules_changed();
        }
        serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Opens the Chrome Web Store extension listing in the system default browser.
    pub fn open_extension_install_guide(&self) -> bool {
        let url = browser_install::CHROME_WEB_STORE_EXTENSION_URL;
        #[cfg(target_os = "macos")]
        {
            return std::process::Command::new("open")
                .arg(url)
                .status()
                .is_ok_and(|status| status.success());
        }
        #[cfg(target_os = "windows")]
        {
            return std::process::Command::new("cmd")
                .args(["/C", "start", "", url])
                .spawn()
                .is_ok();
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = url;
            false
        }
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
            self.inner.notify_rules_changed();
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
            self.inner.notify_rules_changed();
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
            self.inner.notify_rules_changed();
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

    /// Requests Accessibility permission on macOS (returns whether currently granted).
    pub fn request_accessibility_permission(&self) -> bool {
        let granted = self.inner.backend.request_accessibility_permission();
        if granted
            && self.inner.backend.is_monitoring()
            && !self.inner.backend.has_focus_listener()
        {
            self.inner.backend.stop_monitoring();
            self.inner.start_monitor();
        }
        granted
    }

    /// Saves the selected sync backend configuration and secret, then starts automatic syncing.
    pub fn save_sync_config_json(&self, payload_json: String) -> String {
        let result = match serde_json::from_str::<SaveSyncConfigRequest>(&payload_json) {
            Ok(request) => self.inner.save_sync_config(request),
            Err(err) => Err(format!("Invalid sync config request: {err}")),
        };
        let (ok, error) = match result {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err)),
        };
        let response = self.inner.snapshot().map(|snapshot| SaveSyncConfigResult {
            ok,
            error,
            snapshot,
        });
        serde_json::to_string(&response).unwrap_or_else(|_| "null".to_owned())
    }

    /// Disables automatic cross-device syncing while preserving saved backend fields.
    pub fn disable_sync_json(&self) -> String {
        if let Ok(mut engine) = self.inner.engine.lock() {
            let mut settings = engine.sync_settings();
            if let Some(previous) = settings.active_backend {
                settings.last_active_backend = Some(previous);
            }
            settings.active_backend = None;
            engine.update_sync_settings(settings);
            self.inner.sync.invalidate_inflight();
        }
        self.inner.persist_config();
        self.inner.sync.disable();
        self.snapshot_json()
    }
}

impl Drop for BridgeInner {
    fn drop(&mut self) {
        self.backend.stop_monitoring();
        self.backend.set_deadline_provider(None);
        if let Some(ipc) = self.browser_ipc.as_ref() {
            ipc.stop();
        }
        self.flush_dirty_config();
        self.sync.stop();
    }
}

impl Drop for SwitchInputBridge {
    fn drop(&mut self) {
        self.inner.backend.stop_monitoring();
        self.inner.backend.set_deadline_provider(None);
        if let Some(ipc) = self.inner.browser_ipc.as_ref() {
            ipc.stop();
        }
        self.inner.flush_dirty_config();
        self.inner.sync.stop();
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

    fn save_sync_payload(
        bridge: &SwitchInputBridge,
        payload: serde_json::Value,
    ) -> SaveSyncConfigResult {
        serde_json::from_str(&bridge.save_sync_config_json(payload.to_string()))
            .expect("valid save sync config result")
    }

    fn save_sync_request(
        bridge: &SwitchInputBridge,
        request: &SaveSyncConfigRequest,
    ) -> SaveSyncConfigResult {
        save_sync_payload(
            bridge,
            serde_json::to_value(request).expect("serialize save sync config request"),
        )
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
                accessibility_granted: true,
                message: None,
            }
        }

        fn request_input_monitoring_permission(&self) -> bool {
            true
        }

        fn request_accessibility_permission(&self) -> bool {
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
        installed_app_queries: AtomicU32,
        permission_panel_syncs: AtomicU32,
        panel_visible: AtomicBool,
        close_panel_calls: AtomicU32,
        key_listener_active: AtomicBool,
        focus_listener_active: AtomicBool,
        input_monitoring_granted: AtomicBool,
        accessibility_granted: AtomicBool,
        start_calls: AtomicU32,
        stop_calls: AtomicU32,
        fail_select_target: Mutex<Option<String>>,
        pushes_input_changes: AtomicBool,
    }

    impl EventBackend {
        fn new(current: Option<String>, frontmost: Option<AppEntry>) -> Self {
            Self {
                callback: Mutex::new(None),
                current: Mutex::new(current),
                current_queries: AtomicU32::new(0),
                frontmost: Mutex::new(frontmost),
                monitoring: AtomicBool::new(false),
                installed_app_queries: AtomicU32::new(0),
                permission_panel_syncs: AtomicU32::new(0),
                panel_visible: AtomicBool::new(false),
                close_panel_calls: AtomicU32::new(0),
                key_listener_active: AtomicBool::new(true),
                focus_listener_active: AtomicBool::new(true),
                input_monitoring_granted: AtomicBool::new(true),
                accessibility_granted: AtomicBool::new(true),
                start_calls: AtomicU32::new(0),
                stop_calls: AtomicU32::new(0),
                fail_select_target: Mutex::new(None),
                pushes_input_changes: AtomicBool::new(true),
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
            self.installed_app_queries.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }

        fn permission_status(&self) -> PermissionStatus {
            PermissionStatus {
                platform: "test".into(),
                supported: true,
                input_monitoring_granted: self.input_monitoring_granted.load(Ordering::SeqCst),
                accessibility_granted: self.accessibility_granted.load(Ordering::SeqCst),
                message: None,
            }
        }

        fn request_input_monitoring_permission(&self) -> bool {
            if self.input_monitoring_granted.load(Ordering::SeqCst) {
                true
            } else {
                self.panel_visible.store(true, Ordering::SeqCst);
                false
            }
        }

        fn request_accessibility_permission(&self) -> bool {
            self.accessibility_granted.store(true, Ordering::SeqCst);
            true
        }

        fn sync_permission_panel(&self, _permission: &PermissionStatus) {
            self.permission_panel_syncs.fetch_add(1, Ordering::SeqCst);
        }

        fn close_permission_panel(&self) {
            self.close_panel_calls.fetch_add(1, Ordering::SeqCst);
            self.panel_visible.store(false, Ordering::SeqCst);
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

        fn has_focus_listener(&self) -> bool {
            self.is_monitoring() && self.focus_listener_active.load(Ordering::SeqCst)
        }

        fn pushes_input_source_changes(&self) -> bool {
            self.pushes_input_changes.load(Ordering::SeqCst)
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
        assert_eq!(snap.rows[0].recommended_count, 10);
        assert_eq!(snap.rows[0].total_samples, 12);
        assert_eq!(snap.rows[1].total_samples, 9);
        assert_eq!(snap.rows[2].total_samples, 6);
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
        assert_eq!(vscode.recommended_count, 10);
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
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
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
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            Some(storage.clone()),
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: Some(storage.clone()),
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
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

        for _ in 0..6 {
            callback(PlatformEvent::KeyPressed(key));
        }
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

        callback(PlatformEvent::AppActivated(app_entry(
            "com.microsoft.VSCode",
            "VS Code",
            0,
        )));
        assert_eq!(backend.current_queries.load(Ordering::SeqCst), 1);
        callback(PlatformEvent::KeyPressed(key));
        callback(PlatformEvent::KeyPressed(key));
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load()
                .0
                .stats
                .get("com.microsoft.VSCode")
                .map(|stats| stats.total)
                .unwrap_or(0),
            0
        );

        callback(PlatformEvent::AppActivated(app_entry(
            "com.apple.Safari",
            "Safari",
            0,
        )));
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load().0.stats["com.microsoft.VSCode"].total,
            1
        );

        for _ in 0..6 {
            callback(PlatformEvent::KeyPressed(key));
        }
        assert!(inner.stats_dirty.load(Ordering::SeqCst));
        let bridge = SwitchInputBridge {
            inner: Arc::clone(&inner),
        };
        bridge.stop();
        assert!(!inner.stats_dirty.load(Ordering::SeqCst));
        assert_eq!(
            storage.load()
                .0
                .stats
                .get("com.apple.Safari")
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
        let engine = Arc::new(Mutex::new(engine));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        let callback = backend.callback();

        callback(PlatformEvent::AppActivated(app_entry(
            "com.example.App",
            "Example",
            0,
        )));
        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };
        for _ in 0..6 {
            callback(PlatformEvent::KeyPressed(key));
        }

        let engine = inner.engine.lock().expect("engine lock");
        assert_eq!(
            engine.current_input_id(),
            Some("com.apple.keylayout.ABC")
        );
        assert_eq!(
            engine
                .snapshot(
                    backend.permission_status(),
                    true,
                    crate::model::SyncRuntimeState::Idle,
                    None,
                    None,
                    crate::model::SyncSecretsPresence::default(),
                )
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
    fn polling_backend_detects_manual_switch_on_idle_tick() {
        let path = temp_config_path("idle-poll");
        let storage = ConfigStorage::new(path.clone());
        let mut frontmost = app_entry("com.tencent.xinWeChat", "WeChat", 0);
        frontmost.is_running = true;
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            Some(frontmost),
        ));
        backend
            .pushes_input_changes
            .store(false, Ordering::SeqCst);
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            Some(storage.clone()),
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: Some(storage.clone()),
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        let callback = backend.callback();

        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };
        for _ in 0..3 {
            callback(PlatformEvent::KeyPressed(key));
        }
        *backend.current.lock().expect("current lock") =
            Some("com.apple.inputmethod.SCIM.ITABC".into());
        callback(PlatformEvent::IdleTick);
        callback(PlatformEvent::AppActivated(app_entry(
            "com.apple.Safari",
            "Safari",
            0,
        )));

        let (saved, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(saved.stats["com.tencent.xinWeChat"].total, 1);
        assert_eq!(
            saved.stats["com.tencent.xinWeChat"].counts(),
            std::collections::BTreeMap::from([("com.apple.inputmethod.SCIM.ITABC".into(), 1)])
        );
        assert!(saved.stats["com.tencent.xinWeChat"].samples[0].explicit);

        drop(inner);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn refresh_only_restarts_monitor_when_key_listener_is_missing() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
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

    #[test]
    fn refresh_permissions_restarts_missing_listeners_without_scanning_apps() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let bridge = SwitchInputBridge {
            inner: Arc::new(BridgeInner {
                engine,
                backend: backend.clone(),
                browser_ipc: None,
                storage: None,
                site_icons: None,
                stats_dirty: Arc::new(AtomicBool::new(false)),
                last_key_at: Arc::new(Mutex::new(None)),
                sync,
            }),
        };
        bridge.start();
        backend.key_listener_active.store(false, Ordering::SeqCst);

        let _ = bridge.refresh_permissions();

        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.permission_panel_syncs.load(Ordering::SeqCst), 1);
        assert_eq!(backend.installed_app_queries.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn refresh_permissions_restarting_missing_listener_preserves_newly_opened_panel() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        backend
            .accessibility_granted
            .store(true, Ordering::SeqCst);
        backend
            .input_monitoring_granted
            .store(false, Ordering::SeqCst);
        backend.focus_listener_active.store(false, Ordering::SeqCst);
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let bridge = SwitchInputBridge {
            inner: Arc::new(BridgeInner {
                engine,
                backend: backend.clone(),
                browser_ipc: None,
                storage: None,
                site_icons: None,
                stats_dirty: Arc::new(AtomicBool::new(false)),
                last_key_at: Arc::new(Mutex::new(None)),
                sync,
            }),
        };
        bridge.start();
        assert!(!bridge.request_permission());
        assert!(backend.panel_visible.load(Ordering::SeqCst));

        let _ = bridge.refresh_permissions();

        assert!(backend.stop_calls.load(Ordering::SeqCst) >= 1);
        assert!(backend.start_calls.load(Ordering::SeqCst) >= 2);
        assert_eq!(backend.close_panel_calls.load(Ordering::SeqCst), 0);
        assert!(backend.panel_visible.load(Ordering::SeqCst));
    }

    #[test]
    fn stop_closes_permission_panel() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let bridge = SwitchInputBridge {
            inner: Arc::new(BridgeInner {
                engine,
                backend: backend.clone(),
                browser_ipc: None,
                storage: None,
                site_icons: None,
                stats_dirty: Arc::new(AtomicBool::new(false)),
                last_key_at: Arc::new(Mutex::new(None)),
                sync,
            }),
        };
        bridge.start();
        bridge.stop();

        assert_eq!(backend.close_panel_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn refresh_restarts_monitor_when_accessibility_listener_is_missing() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        let bridge = SwitchInputBridge { inner };
        bridge.start();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        let _ = bridge.refresh();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        backend.focus_listener_active.store(false, Ordering::SeqCst);
        let _ = bridge.refresh();
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn request_accessibility_permission_restarts_monitor_when_newly_granted() {
        let backend = Arc::new(EventBackend::new(
            Some("com.apple.keylayout.ABC".into()),
            None,
        ));
        backend
            .accessibility_granted
            .store(false, Ordering::SeqCst);
        backend
            .focus_listener_active
            .store(false, Ordering::SeqCst);
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            None,
        )));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        let bridge = SwitchInputBridge { inner };
        bridge.start();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        let _ = bridge.refresh();
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 0);

        assert!(bridge.request_accessibility_permission());
        assert!(backend.accessibility_granted.load(Ordering::SeqCst));
        assert_eq!(backend.stop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.start_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn demo_bridge_sync_config_validates_switches_and_disables() {
        use crate::model::{SyncBackendKind, SyncRuntimeState};

        let bridge = SwitchInputBridge::create_demo();
        let initial: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid initial snapshot");
        assert_eq!(initial.sync.state, SyncRuntimeState::Idle);
        assert_eq!(initial.sync.active_backend, None);
        assert_eq!(initial.sync.remote_file_name, "macos.json");
        assert_eq!(initial.sync.platform, "macos");

        let invalid_github = serde_json::json!({
            "backend": "github",
            "github": { "repo": "not-a-repo", "branch": "main", "folder": "" },
            "secret": "github-token"
        });
        let failed = save_sync_payload(&bridge, invalid_github);
        assert!(!failed.ok);
        assert!(
            failed
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("owner/repo")
        );
        assert_eq!(failed.snapshot.sync.state, SyncRuntimeState::Idle);
        assert_eq!(failed.snapshot.sync.last_error, None);
        assert_eq!(failed.snapshot.sync.active_backend, None);
        assert!(!failed.snapshot.sync.secrets_present.github);
        assert!(failed.snapshot.sync.settings.github.repo.is_empty());

        let github = serde_json::json!({
            "backend": "github",
            "github": { "repo": "owner/repo", "branch": "main", "folder": "team" },
            "secret": "github-token"
        });
        let synced = save_sync_payload(&bridge, github);
        assert!(synced.ok);
        assert_eq!(synced.error, None);
        assert_eq!(synced.snapshot.sync.state, SyncRuntimeState::Synced);
        assert_eq!(
            synced.snapshot.sync.active_backend,
            Some(SyncBackendKind::Github)
        );
        assert_eq!(synced.snapshot.sync.last_error, None);
        assert!(synced.snapshot.sync.last_synced_ms.is_some());
        assert_eq!(
            synced.snapshot.sync.target_summary.as_deref(),
            Some("github://owner/repo · main")
        );
        assert!(synced.snapshot.sync.secrets_present.github);

        let update_without_secret = serde_json::json!({
            "backend": "github",
            "github": { "repo": "owner/repo2", "branch": "dev", "folder": "team" },
            "secret": null
        });
        let updated = save_sync_payload(&bridge, update_without_secret);
        assert!(updated.ok);
        assert_eq!(updated.snapshot.sync.state, SyncRuntimeState::Synced);
        assert_eq!(updated.snapshot.sync.settings.github.repo, "owner/repo2");
        assert_eq!(updated.snapshot.sync.settings.github.branch, "dev");
        assert!(updated.snapshot.sync.secrets_present.github);

        let invalid_s3 = serde_json::json!({
            "backend": "s3",
            "s3": {
                "endpoint": "",
                "bucket": "bucket",
                "region": "us-east-1",
                "access_key_id": "AKID",
                "folder": ""
            },
            "secret": ""
        });
        let rejected = save_sync_payload(&bridge, invalid_s3);
        assert!(!rejected.ok);
        assert_eq!(
            rejected.snapshot.sync.state,
            SyncRuntimeState::Synced
        );
        assert_eq!(rejected.snapshot.sync.last_error, None);
        assert_eq!(
            rejected.snapshot.sync.active_backend,
            Some(SyncBackendKind::Github)
        );
        assert!(rejected.snapshot.sync.settings.s3.bucket.is_empty());
        assert!(!rejected.snapshot.sync.secrets_present.s3);
        assert!(
            rejected
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("secret")
        );

        let s3 = serde_json::json!({
            "backend": "s3",
            "s3": {
                "endpoint": "",
                "bucket": "bucket",
                "region": "us-east-1",
                "access_key_id": "AKID",
                "folder": "sync"
            },
            "secret": "s3-secret"
        });
        let switched = save_sync_payload(&bridge, s3);
        assert!(switched.ok);
        assert_eq!(switched.snapshot.sync.state, SyncRuntimeState::Synced);
        assert_eq!(
            switched.snapshot.sync.active_backend,
            Some(SyncBackendKind::S3)
        );
        assert!(switched.snapshot.sync.secrets_present.s3);
        assert_eq!(
            switched.snapshot.sync.target_summary.as_deref(),
            Some("s3://bucket · us-east-1")
        );
        let before_rule_sync = switched.snapshot.sync.last_synced_ms;

        let result: ActionResult = serde_json::from_str(&bridge.set_rule_json(
            "com.figma.Desktop".into(),
            Some("com.apple.keylayout.ABC".into()),
        ))
        .expect("valid rule action");
        assert_eq!(result.updated, 1);
        let after_rule: AppSnapshot =
            serde_json::from_str(&bridge.snapshot_json()).expect("valid snapshot");
        assert_eq!(after_rule.sync.state, SyncRuntimeState::Synced);
        assert!(after_rule.sync.last_synced_ms >= before_rule_sync);

        let disabled: AppSnapshot =
            serde_json::from_str(&bridge.disable_sync_json()).expect("valid disabled snapshot");
        assert_eq!(disabled.sync.state, SyncRuntimeState::Idle);
        assert_eq!(disabled.sync.active_backend, None);
        assert_eq!(disabled.sync.last_error, None);
        assert_eq!(disabled.sync.last_synced_ms, None);
        assert_eq!(disabled.sync.settings.s3.bucket, "bucket");
        assert_eq!(
            disabled.sync.settings.last_active_backend,
            Some(SyncBackendKind::S3)
        );
        assert!(disabled.sync.secrets_present.s3);
    }

    fn make_isolated_sync_bridge(
        path: std::path::PathBuf,
    ) -> (SwitchInputBridge, Arc<MemorySecretStore>) {
        let _ = std::fs::remove_file(&path);
        let storage = ConfigStorage::new(path);
        let backend: Arc<dyn PlatformBackend> = Arc::new(DemoBackend::new());
        let self_id = backend.self_app_id();
        let engine = Arc::new(Mutex::new(SwitchEngine::new(
            PersistedConfig::default(),
            self_id,
        )));
        let platform = backend.permission_status().platform;
        let secrets = Arc::new(MemorySecretStore::new());
        let secrets_dyn: Arc<dyn SecretStore> = secrets.clone();
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            Some(storage.clone()),
            None,
            platform,
            secrets_dyn,
            true,
        );
        let bridge = BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: Some(storage),
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        };
        (
            SwitchInputBridge {
                inner: Arc::new(bridge),
            },
            secrets,
        )
    }

    #[test]
    fn save_sync_config_rejects_invalid_updates_without_clobbering_secret_or_active_settings() {
        use crate::model::{
            AzureBlobConfig, GitHubConfig, SyncBackendKind, SyncRuntimeState,
        };
        use crate::sync::{SecretStore, backend_secret_key};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("switchinput-c2-test-{unique}.json"));
        let (bridge, secrets) = make_isolated_sync_bridge(path.clone());

        let saved_github = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Github,
            webdav: None,
            s3: None,
            github: Some(GitHubConfig {
                repo: "octo/rules".to_owned(),
                branch: "main".to_owned(),
                folder: String::new(),
            }),
            azure: None,
            secret: Some("ghp_good_secret".to_owned()),
        });
        assert!(saved_github.ok);
        assert_eq!(saved_github.snapshot.sync.state, SyncRuntimeState::Synced);
        assert_eq!(
            saved_github.snapshot.sync.active_backend,
            Some(SyncBackendKind::Github)
        );

        let rejected_github = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Github,
            webdav: None,
            s3: None,
            github: Some(GitHubConfig {
                repo: "broken".to_owned(),
                branch: "main".to_owned(),
                folder: String::new(),
            }),
            azure: None,
            secret: Some("ghp_clobbered_secret".to_owned()),
        });
        assert!(!rejected_github.ok);
        assert!(
            rejected_github
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("owner/repo")
        );
        assert_eq!(
            rejected_github.snapshot.sync.state,
            SyncRuntimeState::Synced
        );
        assert_eq!(rejected_github.snapshot.sync.last_error, None);
        assert_eq!(
            rejected_github.snapshot.sync.active_backend,
            Some(SyncBackendKind::Github)
        );

        let gh_settings = bridge.inner.engine.lock().unwrap().sync_settings();
        assert_eq!(gh_settings.active_backend, Some(SyncBackendKind::Github));
        assert_eq!(gh_settings.github.repo, "octo/rules");
        assert_eq!(
            secrets
                .get(backend_secret_key(SyncBackendKind::Github))
                .unwrap()
                .as_deref(),
            Some("ghp_good_secret")
        );
        let disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!disk.contains("\"broken\""));

        let saved_azure = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Azure,
            webdav: None,
            s3: None,
            github: None,
            azure: Some(AzureBlobConfig {
                container_url: "https://acct.blob.core.windows.net/c".to_owned(),
                folder: String::new(),
            }),
            secret: Some("sv=2024&sig=valid".to_owned()),
        });
        assert!(saved_azure.ok);
        assert_eq!(saved_azure.snapshot.sync.state, SyncRuntimeState::Synced);

        let rejected_azure = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Azure,
            webdav: None,
            s3: None,
            github: None,
            azure: Some(AzureBlobConfig {
                container_url: "https://acct.blob.core.windows.net/c".to_owned(),
                folder: String::new(),
            }),
            secret: Some("?".to_owned()),
        });
        assert!(!rejected_azure.ok);
        assert!(
            rejected_azure
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("SAS")
        );
        assert_eq!(
            rejected_azure.snapshot.sync.state,
            SyncRuntimeState::Synced
        );
        assert_eq!(rejected_azure.snapshot.sync.last_error, None);
        assert_eq!(
            rejected_azure.snapshot.sync.active_backend,
            Some(SyncBackendKind::Azure)
        );
        assert_eq!(
            secrets
                .get(backend_secret_key(SyncBackendKind::Azure))
                .unwrap()
                .as_deref(),
            Some("sv=2024&sig=valid")
        );

        let updated_azure = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Azure,
            webdav: None,
            s3: None,
            github: None,
            azure: Some(AzureBlobConfig {
                container_url: "https://acct.blob.core.windows.net/c".to_owned(),
                folder: "team".to_owned(),
            }),
            secret: None,
        });
        assert!(updated_azure.ok);
        let (state, _, err, presence) = bridge.inner.sync.runtime_status();
        assert_eq!(state, SyncRuntimeState::Synced);
        assert_eq!(err, None);
        assert!(presence.azure);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_sync_config_rejects_azure_url_with_sas_query_without_persisting_secret() {
        use crate::engine::target_summary;
        use crate::model::{AzureBlobConfig, SyncBackendKind, SyncRuntimeState};

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("switchinput-c7-test-{unique}.json"));
        let (bridge, _secrets) = make_isolated_sync_bridge(path.clone());

        let rejected = save_sync_request(&bridge, &SaveSyncConfigRequest {
            backend: SyncBackendKind::Azure,
            webdav: None,
            s3: None,
            github: None,
            azure: Some(AzureBlobConfig {
                container_url: "https://acct.blob.core.windows.net/container?sv=2024&sig=TOPSECRET_SAS"
                    .to_owned(),
                folder: String::new(),
            }),
            secret: Some("sv=2024&sig=TOPSECRET_SAS".to_owned()),
        });
        assert!(!rejected.ok);
        assert!(
            rejected
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("SAS")
        );
        assert_eq!(rejected.snapshot.sync.state, SyncRuntimeState::Idle);
        assert_eq!(rejected.snapshot.sync.last_error, None);
        assert_eq!(rejected.snapshot.sync.active_backend, None);
        assert!(rejected.snapshot.sync.settings.azure.container_url.is_empty());
        assert!(!rejected.snapshot.sync.secrets_present.azure);

        let settings = bridge.inner.engine.lock().unwrap().sync_settings();
        let (state, _, err, presence) = bridge.inner.sync.runtime_status();
        assert_eq!(state, SyncRuntimeState::Idle);
        assert_eq!(settings.active_backend, None);
        assert_eq!(settings.last_active_backend, None);
        assert!(!presence.azure);
        assert_eq!(err, None);
        assert_eq!(target_summary(&settings), None);
        let persisted = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!persisted.contains("TOPSECRET_SAS"));

        let _ = std::fs::remove_file(&path);
    }

    fn make_polling_bridge(
        suffix: &str,
        initial_current: &str,
        frontmost: AppEntry,
    ) -> (std::path::PathBuf, Arc<EventBackend>, Arc<BridgeInner>) {
        make_polling_bridge_with_options(
            suffix,
            initial_current,
            frontmost,
            PersistedConfig::default(),
            None,
        )
    }

    fn make_polling_bridge_with_options(
        suffix: &str,
        initial_current: &str,
        frontmost: AppEntry,
        config: PersistedConfig,
        self_app_id: Option<String>,
    ) -> (std::path::PathBuf, Arc<EventBackend>, Arc<BridgeInner>) {
        let path = temp_config_path(suffix);
        let storage = ConfigStorage::new(path.clone());
        let backend = Arc::new(EventBackend::new(
            Some(initial_current.into()),
            Some(frontmost),
        ));
        backend
            .pushes_input_changes
            .store(false, Ordering::SeqCst);
        let engine = Arc::new(Mutex::new(SwitchEngine::new(config, self_app_id)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            Some(storage.clone()),
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: Some(storage),
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        (path, backend, inner)
    }

    #[test]
    fn polling_backend_syncs_entry_input_on_unconfigured_app_activation() {
        let en = "hkl:00000409";
        let zh = "hkl:00000804:native";
        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };

        let mut vscode = app_entry("com.microsoft.VSCode", "VS Code", 0);
        vscode.is_running = true;
        let (path_a, backend_a, inner_a) =
            make_polling_bridge("poll-entry-silent", en, vscode.clone());
        let cb_a = backend_a.callback();
        *backend_a.current.lock().expect("current lock") = Some(zh.into());
        cb_a(PlatformEvent::AppActivated(app_entry(
            "com.tencent.xinWeChat",
            "WeChat",
            0,
        )));
        cb_a(PlatformEvent::IdleTick);
        std::thread::sleep(Duration::from_millis(1_150));
        cb_a(PlatformEvent::AppActivated(app_entry(
            "com.apple.Safari",
            "Safari",
            0,
        )));
        assert!(
            !inner_a
                .engine
                .lock()
                .expect("engine lock")
                .config()
                .stats
                .contains_key("com.tencent.xinWeChat")
        );
        drop(inner_a);
        let _ = std::fs::remove_file(path_a);

        let (path_b, backend_b, inner_b) =
            make_polling_bridge("poll-entry-switch", en, vscode.clone());
        let cb_b = backend_b.callback();
        *backend_b.current.lock().expect("current lock") = Some(zh.into());
        cb_b(PlatformEvent::AppActivated(app_entry(
            "com.tencent.xinWeChat",
            "WeChat",
            0,
        )));
        cb_b(PlatformEvent::IdleTick);
        *backend_b.current.lock().expect("current lock") = Some(en.into());
        cb_b(PlatformEvent::IdleTick);
        std::thread::sleep(Duration::from_millis(1_150));
        cb_b(PlatformEvent::AppActivated(app_entry(
            "com.apple.Safari",
            "Safari",
            0,
        )));
        assert_eq!(
            inner_b
                .engine
                .lock()
                .expect("engine lock")
                .config()
                .stats["com.tencent.xinWeChat"]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![crate::model::PreferenceSample {
                input_id: en.into(),
                explicit: true,
            }]
        );
        drop(inner_b);
        let _ = std::fs::remove_file(path_b);

        let (path_c, backend_c, inner_c) = make_polling_bridge("poll-entry-single-key", en, vscode);
        let cb_c = backend_c.callback();
        *backend_c.current.lock().expect("current lock") = Some(zh.into());
        cb_c(PlatformEvent::AppActivated(app_entry(
            "com.tencent.xinWeChat",
            "WeChat",
            0,
        )));
        cb_c(PlatformEvent::KeyPressed(key));
        cb_c(PlatformEvent::AppActivated(app_entry(
            "com.apple.Safari",
            "Safari",
            0,
        )));
        assert!(
            !inner_c
                .engine
                .lock()
                .expect("engine lock")
                .config()
                .stats
                .contains_key("com.tencent.xinWeChat")
        );
        drop(inner_c);
        let _ = std::fs::remove_file(path_c);
    }

    #[test]
    fn polling_bridge_reconciles_self_return_and_select_failure_without_explicit_fabrication() {
        let en = "hkl:00000409";
        let zh = "hkl:00000804:native";
        let self_id = "com.switchinput.app";
        let wechat = "com.tencent.xinWeChat";
        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };
        let mut vscode = app_entry("com.microsoft.VSCode", "VS Code", 0);
        vscode.is_running = true;

        let (path_return, backend_return, inner_return) = make_polling_bridge_with_options(
            "poll-self-return-conflict",
            en,
            vscode.clone(),
            PersistedConfig::default(),
            Some(self_id.into()),
        );
        let cb_return = backend_return.callback();
        cb_return(PlatformEvent::AppActivated(app_entry(wechat, "WeChat", 0)));
        cb_return(PlatformEvent::KeyPressed(key));
        cb_return(PlatformEvent::KeyPressed(key));
        cb_return(PlatformEvent::AppActivated(app_entry(
            self_id,
            "SwitchInput",
            0,
        )));
        *backend_return.current.lock().expect("current lock") = Some(zh.into());
        cb_return(PlatformEvent::AppActivated(app_entry(wechat, "WeChat", 0)));
        cb_return(PlatformEvent::IdleTick);
        assert_eq!(
            inner_return
                .engine
                .lock()
                .expect("engine lock")
                .config()
                .stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![crate::model::PreferenceSample {
                input_id: en.into(),
                explicit: false,
            }]
        );
        assert!(
            !inner_return
                .engine
                .lock()
                .expect("engine lock")
                .needs_input_source_poll()
        );
        drop(inner_return);
        let _ = std::fs::remove_file(path_return);

        let mut rule_config = PersistedConfig::default();
        rule_config.rules.insert(wechat.into(), zh.into());
        let (path_fail, backend_fail, inner_fail) = make_polling_bridge_with_options(
            "poll-select-failure-conflict",
            en,
            vscode,
            rule_config,
            Some(self_id.into()),
        );
        let cb_fail = backend_fail.callback();
        cb_fail(PlatformEvent::AppActivated(app_entry(wechat, "WeChat", 0)));
        cb_fail(PlatformEvent::KeyPressed(key));
        cb_fail(PlatformEvent::KeyPressed(key));
        cb_fail(PlatformEvent::AppActivated(app_entry(
            self_id,
            "SwitchInput",
            0,
        )));
        *backend_fail.current.lock().expect("current lock") = Some(en.into());
        *backend_fail
            .fail_select_target
            .lock()
            .expect("fail target lock") = Some(zh.into());
        cb_fail(PlatformEvent::AppActivated(app_entry(wechat, "WeChat", 0)));
        cb_fail(PlatformEvent::IdleTick);
        assert_eq!(
            inner_fail
                .engine
                .lock()
                .expect("engine lock")
                .config()
                .stats[wechat]
                .samples
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec![crate::model::PreferenceSample {
                input_id: zh.into(),
                explicit: false,
            }]
        );
        assert!(
            !inner_fail
                .engine
                .lock()
                .expect("engine lock")
                .needs_input_source_poll()
        );
        drop(inner_fail);
        let _ = std::fs::remove_file(path_fail);
    }

    fn test_site_event(
        browser_app_id: &str,
        instance_id: &str,
        seq: u64,
        ts: u64,
        window_count: u32,
        window_focused: bool,
        page_focused: Option<bool>,
        host: Option<&str>,
    ) -> crate::model::BrowserSiteEvent {
        crate::model::BrowserSiteEvent {
            conn_id: 0,
            browser_app_id: browser_app_id.to_owned(),
            instance_id: instance_id.to_owned(),
            seq,
            ts,
            window_id: 1,
            tab_id: Some(10),
            window_count,
            window_focused,
            page_focused,
            host: host.map(str::to_owned),
        }
    }

    #[test]
    fn browser_site_foreground_mismatch_updates_cache_only() {
        let chrome = "com.google.Chrome";
        let vscode = "com.microsoft.VSCode";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";

        let mut cfg = PersistedConfig::default();
        cfg.rules.insert(chrome.into(), en.into());
        cfg.rules.insert("site:feishu.cn".into(), zh.into());

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(vscode, "VS Code", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        let cb = backend.callback();

        // Physical foreground is VS Code, so Chrome site event MUST update cache without switching.
        cb(PlatformEvent::BrowserSiteChanged(test_site_event(
            chrome,
            "inst-1",
            1,
            now_ms(),
            1,
            true,
            Some(true),
            Some("feishu.cn"),
        )));
        assert_eq!(backend.current_input_source_id().as_deref(), Some(en));

        // Switching into Chrome now uses the cached site state and switches directly to Chinese.
        *backend.frontmost.lock().expect("frontmost lock") = Some(app_entry(chrome, "Chrome", 0));
        cb(PlatformEvent::AppActivated(app_entry(chrome, "Chrome", 0)));
        assert_eq!(backend.current_input_source_id().as_deref(), Some(zh));
    }

    #[cfg(unix)]
    #[test]
    fn browser_ipc_replays_live_states_across_monitor_restart() {
        use std::os::unix::net::UnixStream;

        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";

        let base = std::env::temp_dir().join(format!("si-lib-replay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock_path = base.join("ipc.sock");

        let ipc = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(crate::browser_ipc::PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(std::process::id()),
                })
            }),
        );

        let mut cfg = PersistedConfig::default();
        cfg.rules.insert(chrome.into(), en.into());
        cfg.rules.insert("site:feishu.cn".into(), zh.into());

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: Some(ipc),
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        inner
            .browser_ipc
            .as_ref()
            .expect("ipc")
            .start(Arc::new(|_| {}))
            .expect("start ipc");

        let mut client = UnixStream::connect(&sock_path).expect("connect");
        crate::browser_ipc::write_ipc_frame(
            &mut client,
            br#"{"proto":1,"host_version":"0.1.0"}"#,
        )
        .expect("handshake");
        let payload = serde_json::json!({
            "v": 1,
            "seq": 1,
            "ts": now_ms(),
            "instance_id": "inst-replay",
            "window_id": 1,
            "tab_id": 9,
            "window_count": 1,
            "window_focused": true,
            "page_focused": true,
            "host": "feishu.cn"
        })
        .to_string();
        crate::browser_ipc::write_ipc_frame(&mut client, payload.as_bytes()).expect("site frame");

        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(2) {
            if !inner
                .browser_ipc
                .as_ref()
                .expect("ipc")
                .replay_states()
                .is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            inner.browser_ipc.as_ref().expect("ipc").replay_states().len(),
            1
        );

        // Restart monitor; replay_states MUST populate engine before initial frontmost activation.
        backend.stop_monitoring();
        *backend.current.lock().expect("current lock") = Some(en.into());
        inner.start_monitor();
        assert_eq!(backend.current_input_source_id().as_deref(), Some(zh));

        drop(client);
        inner.browser_ipc.as_ref().expect("ipc").stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn continuous_key_events_still_fire_due_deadlines() {
        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";

        let mut cfg = PersistedConfig::default();
        cfg.rules.insert(chrome.into(), en.into());
        cfg.rules.insert("site:feishu.cn".into(), zh.into());

        let backend = Arc::new(EventBackend::new(
            Some(zh.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend: backend.clone(),
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        let cb = backend.callback();

        let base_ts = now_ms();
        cb(PlatformEvent::BrowserSiteChanged(test_site_event(
            chrome,
            "inst-1",
            1,
            base_ts,
            1,
            true,
            Some(true),
            Some("feishu.cn"),
        )));
        // Unextended profile / incognito blur starts the 120ms blur degradation deadline.
        cb(PlatformEvent::BrowserSiteChanged(test_site_event(
            chrome,
            "inst-1",
            2,
            base_ts + 1,
            1,
            false,
            Some(true),
            Some("feishu.cn"),
        )));
        assert_eq!(backend.current_input_source_id().as_deref(), Some(zh));

        let key = KeyEventInfo {
            is_char_key: true,
            has_cmd: false,
            has_ctrl: false,
            has_alt: false,
            is_autorepeat: false,
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(200) {
            cb(PlatformEvent::KeyPressed(key));
            if backend.current_input_source_id().as_deref() == Some(en) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(backend.current_input_source_id().as_deref(), Some(en));
    }

    #[test]
    fn browser_rpc_handles_sites_snapshot_rules_recommendations_and_errors() {
        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";

        let mut cfg = PersistedConfig::default();
        cfg.rules.insert(chrome.into(), en.into());
        let mut app_stats = InputPreferenceStats::default();
        app_stats.record_preferences(en, 3, true, 100);
        cfg.stats.insert("com.microsoft.VSCode".into(), app_stats);
        let mut site_stats = InputPreferenceStats::default();
        site_stats.record_preferences(en, 3, true, 200);
        cfg.stats.insert("site:docs.feishu.cn".into(), site_stats);
        cfg.rules.insert("site:feishu.cn".into(), zh.into());

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        let peer = PeerIdentity {
            browser_app_id: chrome.to_owned(),
            browser_pid: None,
        };

        let snap = inner.snapshot().expect("snapshot");
        assert_eq!(snap.pending_recommend_count, 1);
        assert_eq!(snap.pending_site_recommend_count, 1);
        assert!(!snap.browser_extension.connected);

        let get_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":1,"rpc":"get_sites_snapshot","params":{"active_host":"WWW.docs.feishu.cn"}}"#,
        ))
        .expect("get response");
        assert_eq!(get_res["ok"], true);
        assert_eq!(get_res["data"]["active_site_host"], "docs.feishu.cn");
        assert_eq!(get_res["data"]["browser_app_input_id"], en);
        assert_eq!(get_res["data"]["pending_site_recommend_count"], 1);
        let docs_row = get_res["data"]["site_rows"]
            .as_array()
            .expect("site_rows")
            .iter()
            .find(|row| row["id"] == "site:docs.feishu.cn")
            .expect("docs row");
        assert_eq!(docs_row["inherited_from"], "feishu.cn");

        let set_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":2,"rpc":"set_site_rule","params":{"host":"github.com","input_id":"com.apple.keylayout.ABC"}}"#,
        ))
        .expect("set response");
        assert_eq!(set_res["ok"], true);
        assert!(
            set_res["data"]["site_rows"]
                .as_array()
                .expect("site_rows")
                .iter()
                .any(|row| row["id"] == "site:github.com" && row["configured_input_id"] == en)
        );

        let apply_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":3,"rpc":"apply_recommended_sites"}"#,
        ))
        .expect("apply response");
        assert_eq!(apply_res["ok"], true);
        assert_eq!(apply_res["data"]["pending_site_recommend_count"], 0);
        let after_snap = inner.snapshot().expect("after snap");
        assert_eq!(after_snap.pending_recommend_count, 1);
        assert_eq!(after_snap.pending_site_recommend_count, 0);

        let err_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":4,"rpc":"unknown_op"}"#,
        ))
        .expect("err response");
        assert_eq!(err_res["ok"], false);
        assert_eq!(err_res["req_id"], 4);
    }

    #[test]
    fn browser_rpc_prefers_active_browser_name_when_missing_from_snapshot_rows() {
        let ego = "com.citro.egolite";
        let other_browser = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let backend = Arc::new(EventBackend::new(Some(en.into()), None));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();

        {
            let mut eng = inner.engine.lock().expect("engine lock");
            eng.on_app_activated(app_entry(ego, "ego lite", 0), 1_000);
            eng.on_browser_site_changed(
                test_site_event(
                    ego,
                    "inst-ego",
                    1,
                    1_000,
                    1,
                    true,
                    Some(true),
                    Some("example.com"),
                ),
                None,
                1_000,
            );
        }

        let snap = inner.snapshot().expect("snapshot");
        assert!(
            !snap
                .rows
                .iter()
                .any(|row| row.kind == TargetKind::App && row.id == ego)
        );

        let ego_peer = PeerIdentity {
            browser_app_id: ego.to_owned(),
            browser_pid: None,
        };
        let ego_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &ego_peer,
            br#"{"req_id":1,"rpc":"get_sites_snapshot"}"#,
        ))
        .expect("ego response");
        assert_eq!(ego_res["ok"], true);
        assert_eq!(ego_res["data"]["browser_app_name"], "ego lite");

        let other_peer = PeerIdentity {
            browser_app_id: other_browser.to_owned(),
            browser_pid: None,
        };
        let other_res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &other_peer,
            br#"{"req_id":2,"rpc":"get_sites_snapshot"}"#,
        ))
        .expect("other response");
        assert_eq!(other_res["ok"], true);
        assert_eq!(other_res["data"]["browser_app_name"], other_browser);
    }

    #[test]
    fn sites_rpc_inlines_local_input_source_png_icons_as_data_uris() {
        let dir = std::env::temp_dir().join(format!(
            "switchinput-rpc-icons-{}",
            now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let png_path = dir.join("pinyin@2x.png");
        let png_bytes = [
            &[0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..],
            b"rpc-icon-body",
        ]
        .concat();
        std::fs::write(&png_path, &png_bytes).expect("write png");

        let sources = vec![
            InputSource {
                id: "com.apple.inputmethod.SCIM.ITABC".into(),
                name: "Pinyin".into(),
                short_label: "中文".into(),
                icon_uri: Some(format!("file://{}", png_path.display())),
                is_current: true,
            },
            InputSource {
                id: "com.apple.keylayout.ABC".into(),
                name: "ABC".into(),
                short_label: "ABC".into(),
                icon_uri: Some("file:///definitely/missing/icon.png".into()),
                is_current: false,
            },
        ];

        let backend = Arc::new(EventBackend::new(
            Some("com.apple.inputmethod.SCIM.ITABC".into()),
            None,
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner
            .engine
            .lock()
            .expect("engine lock")
            .sync_input_sources(sources, Some("com.apple.inputmethod.SCIM.ITABC".into()));
        let peer = PeerIdentity {
            browser_app_id: "com.google.Chrome".into(),
            browser_pid: None,
        };
        let res: serde_json::Value = serde_json::from_slice(&handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":7,"rpc":"get_sites_snapshot"}"#,
        ))
        .expect("rpc response");
        assert_eq!(res["ok"], true);
        let first_icon = res["data"]["input_sources"][0]["icon_uri"]
            .as_str()
            .expect("first input source should have inline data uri");
        assert!(first_icon.starts_with("data:image/png;base64,"));
        assert!(res["data"]["input_sources"][1]["icon_uri"].is_null());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_carries_active_site_icon_uri_for_unconfigured_active_site() {
        use std::os::unix::net::UnixStream;

        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let base = std::env::temp_dir().join(format!("si-lib-active-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sock_path = base.join("ipc.sock");

        let ipc = IpcServer::with_custom_uds(
            sock_path.clone(),
            Arc::new(|_stream| {
                Ok(crate::browser_ipc::PeerIdentity {
                    browser_app_id: "com.google.Chrome".to_owned(),
                    browser_pid: Some(std::process::id()),
                })
            }),
        );

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: Some(ipc),
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        inner.sync_platform_inputs();
        inner.start_monitor();
        inner
            .browser_ipc
            .as_ref()
            .expect("ipc")
            .start(Arc::new(|_| {}))
            .expect("start ipc");

        let mut client = UnixStream::connect(&sock_path).expect("connect");
        crate::browser_ipc::write_ipc_frame(
            &mut client,
            br#"{"proto":1,"host_version":"0.1.0"}"#,
        )
        .expect("handshake");

        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(2) {
            if inner
                .browser_ipc
                .as_ref()
                .expect("ipc")
                .is_connected()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(inner.browser_ipc.as_ref().expect("ipc").is_connected());

        {
            let mut engine = inner.engine.lock().expect("engine lock");
            engine.on_app_activated(app_entry(chrome, "Chrome", 0), 1_000);
            engine.on_browser_site_changed(
                test_site_event(
                    chrome,
                    "inst-icon",
                    1,
                    1_050,
                    1,
                    true,
                    Some(true),
                    Some("unconfigured.example.com"),
                ),
                None,
                1_050,
            );
            assert!(engine.set_site_icon_uri(
                "WWW.unconfigured.example.com",
                "file:///tmp/unconfigured.png".into(),
            ));
        }

        let snap = inner.snapshot().expect("snapshot");
        assert!(snap.browser_extension.connected);
        assert_eq!(
            snap.browser_extension.active_site_host.as_deref(),
            Some("unconfigured.example.com")
        );
        assert_eq!(
            snap.browser_extension.active_site_icon_uri.as_deref(),
            Some("file:///tmp/unconfigured.png")
        );
        assert!(snap
            .rows
            .iter()
            .all(|row| row.id != "site:unconfigured.example.com"));

        drop(client);
        inner.browser_ipc.as_ref().expect("ipc").stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn c11_sites_rpc_inlines_site_row_icons_within_byte_budget() {
        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let dir = std::env::temp_dir().join(format!("si-lib-c11-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let mut payload = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        payload.resize(24 * 1024, 0x42);
        let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &payload);

        let mut cfg = PersistedConfig::default();
        let mut icon_uris = Vec::new();
        for idx in 0..18 {
            let host = format!("site{idx:02}.example.com");
            cfg.rules.insert(format!("site:{host}"), en.into());
            let uri = site_icons::save_site_icon_png(&dir, &host, &b64).expect("save site icon");
            icon_uris.push((host, uri));
        }
        let active_host = icon_uris.last().expect("last host").0.clone();

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        {
            let mut eng = engine.lock().expect("engine lock");
            for (host, uri) in &icon_uris {
                eng.set_site_icon_uri(host, uri.clone());
            }
            eng.on_app_activated(app_entry(chrome, "Chrome", 0), 1_000);
            eng.on_browser_site_changed(
                test_site_event(chrome, "inst1", 1, 1_050, 1, true, Some(true), Some(&active_host)),
                None,
                1_050,
            );
        }
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        let peer = PeerIdentity {
            browser_app_id: chrome.to_owned(),
            browser_pid: None,
        };

        let raw = handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":99,"rpc":"get_sites_snapshot"}"#,
        );
        assert!(raw.len() <= crate::browser_ipc::MAX_IPC_FRAME_BYTES);
        let res: serde_json::Value = serde_json::from_slice(&raw).expect("parse rpc json");
        assert_eq!(res["ok"], true);

        let rows = res["data"]["site_rows"].as_array().expect("site_rows");
        assert_eq!(rows.len(), 18);
        let mut inlined_count = 0usize;
        let mut null_count = 0usize;
        for row in rows {
            match row["icon_uri"].as_str() {
                Some(uri) => {
                    assert!(uri.starts_with("data:image/png;base64,"));
                    assert!(!uri.starts_with("file://"));
                    inlined_count += 1;
                }
                None => null_count += 1,
            }
        }
        assert!(inlined_count > 0 && null_count > 0);
        let active_row = rows
            .iter()
            .find(|r| r["id"] == format!("site:{active_host}"))
            .expect("active row");
        assert!(
            active_row["icon_uri"]
                .as_str()
                .is_some_and(|uri| uri.starts_with("data:image/png;base64,"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sites_rpc_budgets_whole_frame_including_input_source_icons() {
        let chrome = "com.google.Chrome";
        let en = "com.apple.keylayout.ABC";
        let zh = "com.apple.inputmethod.SCIM.ITABC";
        let dir = std::env::temp_dir().join(format!("si-lib-s3-3-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let mut site_png = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        site_png.resize(24 * 1024, 0x42);
        let site_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &site_png);

        let mut ime_png = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        ime_png.resize(100 * 1024, 0x55);
        let ime_path_en = dir.join("ime-en.png");
        let ime_path_zh = dir.join("ime-zh.png");
        std::fs::write(&ime_path_en, &ime_png).expect("write ime en png");
        std::fs::write(&ime_path_zh, &ime_png).expect("write ime zh png");
        let ime_uri_en = site_icons::path_to_file_uri(&ime_path_en);
        let ime_uri_zh = site_icons::path_to_file_uri(&ime_path_zh);

        let mut cfg = PersistedConfig::default();
        let mut icon_uris = Vec::new();
        for idx in 0..14 {
            let host = format!("site{idx:02}.example.com");
            cfg.rules.insert(format!("site:{host}"), en.into());
            let uri = site_icons::save_site_icon_png(&dir, &host, &site_b64).expect("save site icon");
            icon_uris.push((host, uri));
        }
        let active_host = icon_uris.last().expect("last host").0.clone();

        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry(chrome, "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(cfg, None)));
        {
            let mut eng = engine.lock().expect("engine lock");
            eng.sync_input_sources(
                vec![
                    InputSource {
                        id: en.into(),
                        name: "ABC".into(),
                        short_label: "EN".into(),
                        is_current: true,
                        icon_uri: Some(ime_uri_en),
                    },
                    InputSource {
                        id: zh.into(),
                        name: "Pinyin".into(),
                        short_label: "中".into(),
                        is_current: false,
                        icon_uri: Some(ime_uri_zh),
                    },
                ],
                Some(en.into()),
            );
            for (host, uri) in &icon_uris {
                eng.set_site_icon_uri(host, uri.clone());
            }
            eng.on_app_activated(app_entry(chrome, "Chrome", 0), 1_000);
            eng.on_browser_site_changed(
                test_site_event(chrome, "inst1", 1, 1_050, 1, true, Some(true), Some(&active_host)),
                None,
                1_050,
            );
        }
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine,
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });
        let peer = PeerIdentity {
            browser_app_id: chrome.to_owned(),
            browser_pid: None,
        };

        let raw = handle_browser_rpc(
            &inner,
            &peer,
            br#"{"req_id":100,"rpc":"get_sites_snapshot"}"#,
        );
        assert!(raw.len() <= crate::browser_ipc::MAX_IPC_FRAME_BYTES);
        assert!(crate::browser_ipc::write_ipc_frame(&mut Vec::new(), &raw).is_ok());

        let res: serde_json::Value = serde_json::from_slice(&raw).expect("parse rpc json");
        assert_eq!(res["ok"], true);

        let sources = res["data"]["input_sources"].as_array().expect("input_sources");
        assert_eq!(sources.len(), 2);
        for source in sources {
            assert!(
                source["icon_uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with("data:image/png;base64,"))
            );
        }

        let rows = res["data"]["site_rows"].as_array().expect("site_rows");
        assert_eq!(rows.len(), 14);
        let active_row = rows
            .iter()
            .find(|r| r["id"] == format!("site:{active_host}"))
            .expect("active row");
        assert!(
            active_row["icon_uri"]
                .as_str()
                .is_some_and(|uri| uri.starts_with("data:image/png;base64,"))
        );
        let null_count = rows.iter().filter(|r| r["icon_uri"].is_null()).count();
        let inlined_count = rows
            .iter()
            .filter(|r| {
                r["icon_uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with("data:image/png;base64,"))
            })
            .count();
        assert!(inlined_count > 0 && null_count > 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn passive_cache_site_icon_stays_in_memory_until_persisted_then_promotes_to_disk() {
        let dir = std::env::temp_dir().join(format!(
            "si-lib-ephemeral-icon-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");

        let png_bytes = [
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..],
            b"passive-icon-body",
        ]
        .concat();
        let png_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
        let expected_data_uri = format!("data:image/png;base64,{png_b64}");

        let en = "com.apple.keylayout.ABC";
        let backend = Arc::new(EventBackend::new(
            Some(en.into()),
            Some(app_entry("com.google.Chrome", "Chrome", 0)),
        ));
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let sync = SyncCoordinator::new(
            Arc::clone(&engine),
            None,
            None,
            "test".into(),
            Arc::new(MemorySecretStore::new()),
            true,
        );
        let inner = Arc::new(BridgeInner {
            engine: Arc::clone(&engine),
            backend,
            browser_ipc: None,
            storage: None,
            site_icons: None,
            stats_dirty: Arc::new(AtomicBool::new(false)),
            last_key_at: Arc::new(Mutex::new(None)),
            sync,
        });

        let store = SiteIconStore::new(dir.clone());
        let raw = handle_cache_site_icon_rpc(
            &inner,
            serde_json::json!("r1"),
            "bank.example.com",
            &png_b64,
            &store,
        );
        let res: serde_json::Value = serde_json::from_slice(&raw).expect("parse rpc json");
        assert_eq!(res["ok"], true);
        assert_eq!(std::fs::read_dir(&dir).expect("read dir").count(), 0);
        {
            let eng = engine.lock().expect("engine lock");
            assert_eq!(
                eng.site_icon_uri("bank.example.com").as_deref(),
                Some(expected_data_uri.as_str())
            );
        }

        {
            let mut eng = engine.lock().expect("engine lock");
            eng.set_rule("site:bank.example.com", Some(en.into()));
        }
        store.reconcile(&engine, true);
        assert_eq!(std::fs::read_dir(&dir).expect("read dir").count(), 1);
        assert!(site_icons::site_icon_path(&dir, "bank.example.com").exists());
        {
            let eng = engine.lock().expect("engine lock");
            assert!(
                eng.site_icon_uri("bank.example.com")
                    .is_some_and(|uri| uri.starts_with("file://"))
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_rule_clear_deletes_disk_icon_and_downgrades_to_ephemeral_for_readd() {
        let dir = std::env::temp_dir().join(format!(
            "si-lib-downgrade-icon-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");

        let png_bytes = [
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..],
            b"downgrade-icon-body",
        ]
        .concat();
        let png_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
        let expected_data_uri = format!("data:image/png;base64,{png_b64}");

        let en = "com.apple.keylayout.ABC";
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let store = SiteIconStore::new(dir.clone());

        engine
            .lock()
            .expect("engine lock")
            .set_rule("site:bank.example.com", Some(en.into()));
        store
            .cache_site_icon(&engine, "bank.example.com", &png_b64)
            .expect("cache persisted icon");
        let icon_path = site_icons::site_icon_path(&dir, "bank.example.com");
        assert!(icon_path.exists());
        assert!(
            engine
                .lock()
                .expect("engine lock")
                .site_icon_uri("bank.example.com")
                .is_some_and(|uri| uri.starts_with("file://"))
        );

        engine
            .lock()
            .expect("engine lock")
            .set_rule("site:bank.example.com", None);
        store.reconcile(&engine, true);
        assert!(!icon_path.exists());
        assert_eq!(
            engine
                .lock()
                .expect("engine lock")
                .site_icon_uri("bank.example.com")
                .as_deref(),
            Some(expected_data_uri.as_str())
        );

        engine
            .lock()
            .expect("engine lock")
            .set_rule("site:bank.example.com", Some(en.into()));
        store.reconcile(&engine, true);
        assert!(icon_path.exists());
        assert!(
            engine
                .lock()
                .expect("engine lock")
                .site_icon_uri("bank.example.com")
                .is_some_and(|uri| uri.starts_with("file://"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn site_icon_store_concurrent_cache_and_reconcile_never_leaves_orphans_or_dangling_uris() {
        let dir = std::env::temp_dir().join(format!(
            "si-lib-icon-race-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");

        let png_bytes = [
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..],
            b"race-icon-body",
        ]
        .concat();
        let png_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
        let host = "race.example.com";
        let site_key = "site:race.example.com";
        let en = "com.apple.keylayout.ABC";
        let engine = Arc::new(Mutex::new(SwitchEngine::new(PersistedConfig::default(), None)));
        let store = Arc::new(SiteIconStore::new(dir.clone()));
        let icon_path = site_icons::site_icon_path(&dir, host);

        let mut handles = Vec::new();
        {
            let engine = Arc::clone(&engine);
            let store = Arc::clone(&store);
            let png_b64 = png_b64.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..100 {
                    store
                        .cache_site_icon(&engine, host, &png_b64)
                        .expect("cache icon");
                }
            }));
        }
        {
            let engine = Arc::clone(&engine);
            let store = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for idx in 0..100 {
                    {
                        let mut locked = engine.lock().expect("engine lock");
                        if idx % 2 == 0 {
                            locked.set_rule(site_key, Some(en.into()));
                        } else {
                            locked.set_rule(site_key, None);
                        }
                    }
                    store.reconcile(&engine, idx % 4 == 0);
                }
            }));
        }

        for handle in handles {
            handle.join().expect("thread join");
        }
        store.reconcile(&engine, false);

        let (is_persisted, uri) = {
            let locked = engine.lock().expect("engine lock");
            (locked.is_persisted_site(host), locked.site_icon_uri(host))
        };
        if !is_persisted {
            assert!(!icon_path.exists(), "orphan PNG left on disk for unpersisted site");
            assert!(
                uri.as_deref().is_none_or(|value| !value.starts_with("file://")),
                "dangling file:// URI left for unpersisted site: {uri:?}"
            );
        } else if let Some(uri) = uri
            && uri.starts_with("file://")
        {
            assert!(
                site_icons::file_uri_to_path(&uri).is_some_and(|path| path.exists()),
                "dangling file:// URI points to missing file: {uri}"
            );
        }

        // Also assert final unpersisted teardown deletes everything cleanly
        engine.lock().expect("engine lock").set_rule(site_key, None);
        store.reconcile(&engine, false);
        assert!(!icon_path.exists());
        assert_eq!(
            engine.lock().expect("engine lock").site_icon_uri(host),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
