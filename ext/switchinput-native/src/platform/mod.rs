use std::sync::Arc;

use crate::model::{AppEntry, InputSource, KeyEventInfo, PermissionStatus};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_permission_panel;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "windows", test))]
mod windows_helpers;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    AppActivated(AppEntry),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    InputSourceChanged(Option<String>),
    KeyPressed(KeyEventInfo),
    IdleTick,
}

pub type EventCallback = Arc<dyn Fn(PlatformEvent) + Send + Sync>;

pub trait PlatformBackend: Send + Sync {
    fn list_input_sources(&self) -> Vec<InputSource>;
    fn current_input_source_id(&self) -> Option<String>;
    fn select_input_source(&self, input_id: &str) -> Result<(), String>;
    fn frontmost_app(&self) -> Option<AppEntry>;
    fn self_app_id(&self) -> Option<String>;
    fn list_installed_apps(&self) -> Vec<AppEntry>;
    fn permission_status(&self) -> PermissionStatus;
    fn request_input_monitoring_permission(&self) -> bool;
    fn request_accessibility_permission(&self) -> bool;
    fn sync_permission_panel(&self, _permission: &PermissionStatus) {}
    fn close_permission_panel(&self) {}
    fn relaunch_app(&self) -> bool {
        false
    }
    fn start_monitoring(&self, callback: EventCallback) -> Result<(), String>;
    fn stop_monitoring(&self);
    fn is_monitoring(&self) -> bool;
    fn has_key_listener(&self) -> bool {
        self.is_monitoring()
    }
    fn has_focus_listener(&self) -> bool {
        self.is_monitoring()
    }
    fn pushes_input_source_changes(&self) -> bool {
        false
    }
}

pub fn create_platform_backend() -> Arc<dyn PlatformBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsBackend::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(linux::LinuxStubBackend::new())
    }
}
