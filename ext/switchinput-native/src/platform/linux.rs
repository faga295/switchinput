use crate::model::{AppEntry, InputSource, PermissionStatus};
use crate::platform::{EventCallback, PlatformBackend};

pub struct LinuxStubBackend;

impl LinuxStubBackend {
    pub fn new() -> Self {
        Self
    }
}

impl PlatformBackend for LinuxStubBackend {
    fn list_input_sources(&self) -> Vec<InputSource> {
        Vec::new()
    }

    fn current_input_source_id(&self) -> Option<String> {
        None
    }

    fn select_input_source(&self, _input_id: &str) -> Result<(), String> {
        Err("Auto-switching input sources is not yet available on Linux".to_owned())
    }

    fn frontmost_app(&self) -> Option<AppEntry> {
        None
    }

    fn self_app_id(&self) -> Option<String> {
        None
    }

    fn list_installed_apps(&self) -> Vec<AppEntry> {
        Vec::new()
    }

    fn permission_status(&self) -> PermissionStatus {
        PermissionStatus {
            platform: "linux".to_owned(),
            supported: false,
            input_monitoring_granted: false,
            accessibility_granted: false,
            message: Some(
                "Linux support (Wayland/X11 with IBus/Fcitx5) is not available yet.".to_owned(),
            ),
        }
    }

    fn request_input_monitoring_permission(&self) -> bool {
        false
    }

    fn request_accessibility_permission(&self) -> bool {
        false
    }

    fn start_monitoring(&self, _callback: EventCallback) -> Result<(), String> {
        Ok(())
    }

    fn stop_monitoring(&self) {}

    fn is_monitoring(&self) -> bool {
        false
    }
}
