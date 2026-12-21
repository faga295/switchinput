use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::Ime::{
    IMC_SETCONVERSIONMODE, IME_CMODE_ALPHANUMERIC, IME_CMODE_NATIVE,
    ImmGetDefaultIMEWnd,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardLayoutList, HKL, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_RWIN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EnumWindows, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, HHOOK, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WM_IME_CONTROL, WM_INPUTLANGCHANGEREQUEST, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::model::{AppEntry, InputSource, KeyEventInfo, PermissionStatus, derive_short_label};
use crate::platform::{EventCallback, PlatformBackend, PlatformEvent};

const IMC_GETCONVERSIONMODE: u32 = 0x0001;

#[derive(Default)]
struct KeyRepeatTracker {
    pressed: HashSet<u32>,
}

impl KeyRepeatTracker {
    fn on_key_down(&mut self, vk: u32) -> bool {
        !self.pressed.insert(vk)
    }

    fn on_key_up(&mut self, vk: u32) {
        self.pressed.remove(&vk);
    }

    fn clear(&mut self) {
        self.pressed.clear();
    }
}

static HOOK_EVENT_TX: OnceLock<Mutex<Option<mpsc::Sender<PlatformEvent>>>> = OnceLock::new();
static PRESSED_KEYS: OnceLock<Mutex<KeyRepeatTracker>> = OnceLock::new();

fn hook_tx_slot() -> &'static Mutex<Option<mpsc::Sender<PlatformEvent>>> {
    HOOK_EVENT_TX.get_or_init(|| Mutex::new(None))
}

fn pressed_keys_slot() -> &'static Mutex<KeyRepeatTracker> {
    PRESSED_KEYS.get_or_init(|| Mutex::new(KeyRepeatTracker::default()))
}

fn clear_pressed_keys() {
    if let Ok(mut tracker) = pressed_keys_slot().lock() {
        tracker.clear();
    }
}

fn is_cjk_lang_id(lang_id: u16) -> bool {
    matches!(lang_id, 0x0804 | 0x0404 | 0x0C04 | 0x1004 | 0x0411 | 0x0412)
}

fn lang_display_name(lang_id: u16) -> String {
    match lang_id {
        0x0409 => "English (US)".to_owned(),
        0x0809 => "English (UK)".to_owned(),
        0x0804 => "Chinese (Simplified)".to_owned(),
        0x0404 => "Chinese (Traditional)".to_owned(),
        0x0C04 => "Chinese (Hong Kong)".to_owned(),
        0x0411 => "Japanese".to_owned(),
        0x0412 => "Korean".to_owned(),
        other => format!("Layout 0x{other:04X}"),
    }
}

fn format_hkl_hex(hkl: HKL) -> String {
    format!("{:08X}", hkl as usize as u32)
}

fn parse_input_id(input_id: &str) -> Option<(String, Option<bool>)> {
    let rest = input_id.strip_prefix("hkl:")?;
    let mut parts = rest.split(':');
    let hex = parts.next()?;
    if hex.is_empty() || hex.len() > 8 {
        return None;
    }
    let raw = u32::from_str_radix(hex, 16).ok()?;
    let mode = match parts.next() {
        None => None,
        Some("native") => Some(true),
        Some("alnum") => Some(false),
        Some(_) => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((format!("{raw:08X}"), mode))
}

fn installed_hkls() -> Vec<HKL> {
    let count = unsafe { GetKeyboardLayoutList(0, ptr::null_mut()) };
    if count <= 0 {
        return Vec::new();
    }
    let mut hkls: Vec<HKL> = vec![ptr::null_mut(); count as usize];
    let actual = unsafe { GetKeyboardLayoutList(count, hkls.as_mut_ptr()) };
    hkls.truncate(actual.max(0) as usize);
    hkls
}

fn query_ime_native_mode(hwnd: HWND) -> Option<bool> {
    if hwnd.is_null() {
        return None;
    }
    let ime_wnd = unsafe { ImmGetDefaultIMEWnd(hwnd) };
    if ime_wnd.is_null() {
        return None;
    }
    let mut mode: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            IMC_GETCONVERSIONMODE as WPARAM,
            0,
            SMTO_ABORTIFHUNG,
            150,
            &mut mode,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((mode as u32 & IME_CMODE_NATIVE) != 0)
}

fn app_entry_from_pid(pid: u32) -> Option<AppEntry> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 1024];
    let mut size = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
    unsafe { CloseHandle(handle) };
    if ok == 0 || size == 0 {
        return None;
    }
    let full_path = OsString::from_wide(&buffer[..size as usize])
        .to_string_lossy()
        .into_owned();
    let normalized = full_path
        .strip_prefix(r"\\?\")
        .unwrap_or(&full_path)
        .to_lowercase();
    let name = Path::new(&full_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(&normalized)
        .to_owned();
    Some(AppEntry {
        id: normalized,
        name,
        use_count: 0,
        last_used_ms: 0,
        icon_uri: None,
        is_running: true,
    })
}

fn app_entry_from_hwnd(hwnd: HWND) -> Option<AppEntry> {
    if hwnd.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    app_entry_from_pid(pid)
}

fn is_windows_char_vk(vk: u32) -> bool {
    if matches!(vk, 0x30..=0x39 | 0x41..=0x5A) {
        return true;
    }
    let Ok(key) = u16::try_from(vk) else {
        return false;
    };
    matches!(
        key,
        VK_OEM_1
            | VK_OEM_PLUS
            | VK_OEM_COMMA
            | VK_OEM_MINUS
            | VK_OEM_PERIOD
            | VK_OEM_2
            | VK_OEM_3
            | VK_OEM_4
            | VK_OEM_5
            | VK_OEM_6
            | VK_OEM_7
    )
}

fn key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND {
        return;
    }
    clear_pressed_keys();
    if let Some(app) = app_entry_from_hwnd(hwnd)
        && let Ok(guard) = hook_tx_slot().lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(PlatformEvent::AppActivated(app));
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let message = wparam as u32;
        if message == WM_KEYUP || message == WM_SYSKEYUP {
            if let Ok(mut tracker) = pressed_keys_slot().lock() {
                tracker.on_key_up(info.vkCode);
            }
        } else if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
            let injected = (info.flags & LLKHF_INJECTED) != 0;
            if !injected && is_windows_char_vk(info.vkCode) {
                let is_autorepeat = pressed_keys_slot()
                    .lock()
                    .map(|mut tracker| tracker.on_key_down(info.vkCode))
                    .unwrap_or(false);
                if !is_autorepeat {
                    let has_ctrl = key_down(VK_CONTROL);
                    let has_alt = key_down(VK_MENU);
                    let has_win = key_down(VK_LWIN) || key_down(VK_RWIN);
                    if !has_ctrl && !has_alt && !has_win {
                        if let Ok(guard) = hook_tx_slot().lock()
                            && let Some(tx) = guard.as_ref()
                        {
                            let _ = tx.send(PlatformEvent::KeyPressed(KeyEventInfo {
                                is_char_key: true,
                                has_cmd: has_win,
                                has_ctrl,
                                has_alt,
                                is_autorepeat: false,
                            }));
                        }
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

struct MonitorHandles {
    hook_thread_id: Arc<AtomicU32>,
    hook_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
}

pub struct WindowsBackend {
    monitoring: AtomicBool,
    key_listener_active: Arc<AtomicBool>,
    handles: Mutex<Option<MonitorHandles>>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            monitoring: AtomicBool::new(false),
            key_listener_active: Arc::new(AtomicBool::new(false)),
            handles: Mutex::new(None),
        }
    }
}

impl PlatformBackend for WindowsBackend {
    fn list_input_sources(&self) -> Vec<InputSource> {
        let current_id = self.current_input_source_id();
        let hkls = installed_hkls();

        let mut results = Vec::new();
        for hkl in hkls {
            let hex = format_hkl_hex(hkl);
            let lang_id = (hkl as usize & 0xFFFF) as u16;
            let base_name = lang_display_name(lang_id);
            if is_cjk_lang_id(lang_id) {
                let native_id = format!("hkl:{hex}:native");
                let native_name = format!("{base_name} · Chinese/IME");
                results.push(InputSource {
                    is_current: current_id.as_deref() == Some(native_id.as_str()),
                    short_label: derive_short_label(&native_id, &native_name),
                    id: native_id,
                    name: native_name,
                    icon_uri: None,
                });

                let alnum_id = format!("hkl:{hex}:alnum");
                let alnum_name = format!("{base_name} · English Mode");
                results.push(InputSource {
                    is_current: current_id.as_deref() == Some(alnum_id.as_str()),
                    short_label: derive_short_label(&alnum_id, &alnum_name),
                    id: alnum_id,
                    name: alnum_name,
                    icon_uri: None,
                });
            } else {
                let id = format!("hkl:{hex}");
                results.push(InputSource {
                    is_current: current_id.as_deref() == Some(id.as_str()),
                    short_label: derive_short_label(&id, &base_name),
                    id,
                    name: base_name,
                    icon_uri: None,
                });
            }
        }
        results
    }

    fn current_input_source_id(&self) -> Option<String> {
        let hwnd = unsafe { GetForegroundWindow() };
        let tid = if hwnd.is_null() {
            0
        } else {
            unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) }
        };
        let hkl = unsafe { GetKeyboardLayout(tid) };
        if hkl.is_null() {
            return None;
        }
        let hex = format_hkl_hex(hkl);
        let lang_id = (hkl as usize & 0xFFFF) as u16;
        if is_cjk_lang_id(lang_id) {
            let native = query_ime_native_mode(hwnd).unwrap_or(true);
            Some(if native {
                format!("hkl:{hex}:native")
            } else {
                format!("hkl:{hex}:alnum")
            })
        } else {
            Some(format!("hkl:{hex}"))
        }
    }

    fn select_input_source(&self, input_id: &str) -> Result<(), String> {
        let Some((target_hex, native_mode)) = parse_input_id(input_id) else {
            return Err(format!("Invalid Windows input source ID: {input_id}"));
        };
        let Some(hkl) = installed_hkls()
            .into_iter()
            .find(|candidate| format_hkl_hex(*candidate) == target_hex)
        else {
            return Err(format!("Windows input source is not installed: {input_id}"));
        };
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return Err("No active window detected".to_owned());
        }
        let tid = unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) };
        let current_hkl = unsafe { GetKeyboardLayout(tid) };
        let layout_changed = current_hkl != hkl;
        if layout_changed {
            let posted = unsafe { PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, hkl as isize) };
            if posted == 0 {
                return Err(format!(
                    "Failed to post WM_INPUTLANGCHANGEREQUEST for {input_id}"
                ));
            }
        }
        if let Some(native) = native_mode {
            if layout_changed {
                for _ in 0..8 {
                    if unsafe { GetKeyboardLayout(tid) } == hkl {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
            let ime_wnd = unsafe { ImmGetDefaultIMEWnd(hwnd) };
            if !ime_wnd.is_null() {
                let target_mode = if native {
                    IME_CMODE_NATIVE as isize
                } else {
                    IME_CMODE_ALPHANUMERIC as isize
                };
                let mut unused: usize = 0;
                unsafe {
                    SendMessageTimeoutW(
                        ime_wnd,
                        WM_IME_CONTROL,
                        IMC_SETCONVERSIONMODE as WPARAM,
                        target_mode,
                        SMTO_ABORTIFHUNG,
                        150,
                        &mut unused,
                    );
                }
            }
        }
        Ok(())
    }

    fn frontmost_app(&self) -> Option<AppEntry> {
        let hwnd = unsafe { GetForegroundWindow() };
        app_entry_from_hwnd(hwnd)
    }

    fn self_app_id(&self) -> Option<String> {
        let pid = unsafe { GetCurrentProcessId() };
        app_entry_from_pid(pid).map(|entry| entry.id)
    }

    fn list_installed_apps(&self) -> Vec<AppEntry> {
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                if let Some(mut entry) = app_entry_from_hwnd(hwnd) {
                    entry.use_count = 1;
                    let map = unsafe { &mut *(lparam as *mut BTreeMap<String, AppEntry>) };
                    map.entry(entry.id.clone()).or_insert(entry);
                }
            }
            1
        }

        let mut apps: BTreeMap<String, AppEntry> = BTreeMap::new();
        unsafe {
            EnumWindows(
                Some(enum_proc),
                (&mut apps as *mut BTreeMap<String, AppEntry>) as LPARAM,
            );
        }
        let self_id = self.self_app_id();
        let mut list: Vec<AppEntry> = apps
            .into_values()
            .filter(|entry| self_id.as_deref() != Some(entry.id.as_str()))
            .collect();
        list.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        list
    }

    fn permission_status(&self) -> PermissionStatus {
        PermissionStatus {
            platform: "windows".to_owned(),
            supported: true,
            input_monitoring_granted: true,
            message: None,
        }
    }

    fn request_input_monitoring_permission(&self) -> bool {
        true
    }

    fn start_monitoring(&self, callback: EventCallback) -> Result<(), String> {
        let mut guard = self
            .handles
            .lock()
            .map_err(|_| "Monitoring state lock poisoned".to_owned())?;
        if guard.is_some() {
            return Ok(());
        }

        clear_pressed_keys();
        self.key_listener_active.store(false, Ordering::SeqCst);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<PlatformEvent>();
        if let Ok(mut slot) = hook_tx_slot().lock() {
            *slot = Some(tx);
        }

        let worker_stop = Arc::clone(&stop_flag);
        let worker_cb = Arc::clone(&callback);
        let worker_thread = thread::Builder::new()
            .name("switchinput-win-worker".into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                        Ok(event) => worker_cb(event),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            worker_cb(PlatformEvent::IdleTick);
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|err| {
                if let Ok(mut slot) = hook_tx_slot().lock() {
                    *slot = None;
                }
                format!("Failed to start event worker thread: {err}")
            })?;

        let hook_thread_id = Arc::new(AtomicU32::new(0));
        let tid_slot = Arc::clone(&hook_thread_id);
        let hook_stop = Arc::clone(&stop_flag);
        let key_listener_flag = Arc::clone(&self.key_listener_active);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, bool), String>>(1);
        let hook_thread = match thread::Builder::new()
            .name("switchinput-win-hooks".into())
            .spawn(move || {
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                unsafe {
                    PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE);
                }
                let tid = unsafe { GetCurrentThreadId() };
                tid_slot.store(tid, Ordering::SeqCst);

                if hook_stop.load(Ordering::SeqCst) {
                    let _ = ready_tx.send(Err("Monitoring stopped during startup".to_owned()));
                    return;
                }

                let win_event_hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        ptr::null_mut(),
                        Some(win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                let hmod = unsafe { GetModuleHandleW(ptr::null()) };
                let kb_hook: HHOOK = unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0)
                };
                let has_win_event = !win_event_hook.is_null();
                let has_kb_hook = !kb_hook.is_null();
                if !has_win_event && !has_kb_hook {
                    key_listener_flag.store(false, Ordering::SeqCst);
                    let _ = ready_tx.send(Err(
                        "Failed to install Windows foreground and keyboard hooks".to_owned(),
                    ));
                    return;
                }

                key_listener_flag.store(has_kb_hook, Ordering::SeqCst);
                let _ = ready_tx.send(Ok((tid, has_kb_hook)));

                while !hook_stop.load(Ordering::SeqCst)
                    && unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0
                {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                key_listener_flag.store(false, Ordering::SeqCst);
                if !kb_hook.is_null() {
                    unsafe { UnhookWindowsHookEx(kb_hook) };
                }
                if !win_event_hook.is_null() {
                    unsafe { UnhookWinEvent(win_event_hook) };
                }
            })
        {
            Ok(handle) => handle,
            Err(err) => {
                stop_flag.store(true, Ordering::SeqCst);
                if let Ok(mut slot) = hook_tx_slot().lock() {
                    *slot = None;
                }
                let _ = worker_thread.join();
                return Err(format!("Failed to start Windows hook thread: {err}"));
            }
        };

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok((_tid, _has_kb))) => {}
            Ok(Err(err)) => {
                stop_flag.store(true, Ordering::SeqCst);
                self.key_listener_active.store(false, Ordering::SeqCst);
                if let Ok(mut slot) = hook_tx_slot().lock() {
                    *slot = None;
                }
                let _ = hook_thread.join();
                let _ = worker_thread.join();
                return Err(err);
            }
            Err(_) => {
                stop_flag.store(true, Ordering::SeqCst);
                self.key_listener_active.store(false, Ordering::SeqCst);
                if let Ok(mut slot) = hook_tx_slot().lock() {
                    *slot = None;
                }
                let tid = hook_thread_id.load(Ordering::SeqCst);
                if tid != 0 {
                    unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
                }
                let _ = hook_thread.join();
                let _ = worker_thread.join();
                return Err("Timed out waiting for Windows hook thread startup".to_owned());
            }
        }

        *guard = Some(MonitorHandles {
            hook_thread_id,
            hook_thread: Some(hook_thread),
            worker_thread: Some(worker_thread),
            stop_flag,
        });
        self.monitoring.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop_monitoring(&self) {
        self.monitoring.store(false, Ordering::SeqCst);
        self.key_listener_active.store(false, Ordering::SeqCst);
        clear_pressed_keys();
        if let Ok(mut slot) = hook_tx_slot().lock() {
            *slot = None;
        }
        let handles = self.handles.lock().ok().and_then(|mut guard| guard.take());
        let Some(mut handles) = handles else {
            return;
        };
        handles.stop_flag.store(true, Ordering::SeqCst);
        let tid = handles.hook_thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
        }
        if let Some(handle) = handles.hook_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = handles.worker_thread.take() {
            let _ = handle.join();
        }
    }

    fn is_monitoring(&self) -> bool {
        self.monitoring.load(Ordering::SeqCst)
    }

    fn has_key_listener(&self) -> bool {
        self.monitoring.load(Ordering::SeqCst)
            && self.key_listener_active.load(Ordering::SeqCst)
    }
}

impl Drop for WindowsBackend {
    fn drop(&mut self) {
        self.stop_monitoring();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_windows_char_vk_covers_alphanumeric_and_oem_only() {
        assert!(is_windows_char_vk(0x30));
        assert!(is_windows_char_vk(0x39));
        assert!(is_windows_char_vk(0x41));
        assert!(is_windows_char_vk(0x5A));
        assert!(is_windows_char_vk(VK_OEM_1 as u32));
        assert!(is_windows_char_vk(VK_OEM_PLUS as u32));
        assert!(is_windows_char_vk(VK_OEM_7 as u32));

        assert!(!is_windows_char_vk(0x08));
        assert!(!is_windows_char_vk(0x09));
        assert!(!is_windows_char_vk(0x0D));
        assert!(!is_windows_char_vk(0x10));
        assert!(!is_windows_char_vk(0x20));
        assert!(!is_windows_char_vk(0x1_0000));
    }

    #[test]
    fn parse_input_id_validates_format_and_mode() {
        assert_eq!(
            parse_input_id("hkl:04090409"),
            Some(("04090409".to_owned(), None))
        );
        assert_eq!(
            parse_input_id("hkl:f0c00804:native"),
            Some(("F0C00804".to_owned(), Some(true)))
        );
        assert_eq!(
            parse_input_id("hkl:08040804:alnum"),
            Some(("08040804".to_owned(), Some(false)))
        );
        assert_eq!(parse_input_id("invalid"), None);
        assert_eq!(parse_input_id("hkl:"), None);
        assert_eq!(parse_input_id("hkl:123456789"), None);
        assert_eq!(parse_input_id("hkl:08040804:bogus"), None);
        assert_eq!(parse_input_id("hkl:08040804:native:extra"), None);
    }

    #[test]
    fn key_repeat_tracker_filters_autorepeat_until_key_up_or_clear() {
        let mut tracker = KeyRepeatTracker::default();
        assert!(!tracker.on_key_down(0x41));
        assert!(tracker.on_key_down(0x41));
        assert!(tracker.on_key_down(0x41));
        assert!(!tracker.on_key_down(0x42));
        tracker.on_key_up(0x41);
        assert!(!tracker.on_key_down(0x41));
        tracker.clear();
        assert!(!tracker.on_key_down(0x41));
        assert!(!tracker.on_key_down(0x42));
    }

    #[test]
    fn select_input_source_rejects_malformed_and_uninstalled_ids() {
        let backend = WindowsBackend::new();
        assert!(backend.select_input_source("not-an-hkl").is_err());
        assert!(backend.select_input_source("hkl:00000000").is_err());
    }

    #[test]
    fn rapid_start_stop_monitoring_cycles_do_not_deadlock() {
        let backend = WindowsBackend::new();
        let callback: EventCallback = Arc::new(|_| {});
        for _ in 0..20 {
            backend
                .start_monitoring(Arc::clone(&callback))
                .expect("Windows monitoring should start cleanly");
            assert!(backend.is_monitoring());
            backend.stop_monitoring();
            assert!(!backend.is_monitoring());
            assert!(!backend.has_key_listener());
        }
    }
}
