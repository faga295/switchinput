use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HDC, HGDIOBJ, ReleaseDC,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::Ime::{
    IMC_SETCONVERSIONMODE, IMC_SETOPENSTATUS, IME_CMODE_ALPHANUMERIC, IME_CMODE_NATIVE,
    ImmGetDefaultIMEWnd,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardLayoutList, HKL, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_RWIN,
};
use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DestroyIcon, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EnumWindows,
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetIconInfo, GetMessageW,
    GetWindowThreadProcessId, HHOOK, HICON, ICONINFO, IsWindowVisible, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
    PrivateExtractIconsW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WINEVENT_OUTOFCONTEXT, WM_IME_CONTROL,
    WM_INPUTLANGCHANGEREQUEST, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::model::{AppEntry, InputSource, KeyEventInfo, PermissionStatus};
use crate::platform::windows_helpers::{
    bgra_icon_to_rgba, build_windows_input_sources, canonical_windows_app_id, encode_rgba_png,
    extract_squirrel_process_start, fnv1a64, is_excluded_windows_exe,
    is_excluded_windows_shortcut_name, parse_icon_location, parse_lnk_bytes,
    resolve_windows_current_input_id, windows_path_to_file_uri,
};
use crate::platform::{EventCallback, PlatformBackend, PlatformEvent};

const IMC_GETCONVERSIONMODE: u32 = 0x0001;
const IMC_GETOPENSTATUS: u32 = 0x0005;
const MAX_LNK_FILE_BYTES: u64 = 256 * 1024;
const MAX_START_MENU_DEPTH: usize = 4;

static ICON_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);
static ICON_URI_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();

fn icon_uri_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    ICON_URI_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn to_wide_null(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn expand_env_vars(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_owned();
    }
    let wide = to_wide_null(raw);
    let required = unsafe { ExpandEnvironmentStringsW(wide.as_ptr(), ptr::null_mut(), 0) };
    if required == 0 || required > 32_768 {
        return raw.to_owned();
    }
    let mut buffer = vec![0u16; required as usize];
    let written =
        unsafe { ExpandEnvironmentStringsW(wide.as_ptr(), buffer.as_mut_ptr(), required) };
    if written == 0 || written > required {
        return raw.to_owned();
    }
    let slice_len = (written as usize).saturating_sub(1);
    OsString::from_wide(&buffer[..slice_len])
        .to_string_lossy()
        .into_owned()
}

struct IconGuard(HICON);
impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DestroyIcon(self.0) };
        }
    }
}

struct GdiObjGuard(HGDIOBJ);
impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DeleteObject(self.0) };
        }
    }
}

struct ScreenDcGuard(HDC);
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ReleaseDC(ptr::null_mut(), self.0) };
        }
    }
}

struct RegKeyGuard(HKEY);
impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { RegCloseKey(self.0) };
        }
    }
}

fn extract_icon_png(icon_path: &str, icon_index: i32) -> Option<Vec<u8>> {
    let trimmed = icon_path.trim();
    if trimmed.is_empty() || !Path::new(trimmed).exists() {
        return None;
    }
    let wide = to_wide_null(trimmed);
    let mut hicon: HICON = ptr::null_mut();
    let mut icon_id: u32 = 0;
    let extracted = unsafe {
        PrivateExtractIconsW(wide.as_ptr(), icon_index, 64, 64, &mut hicon, &mut icon_id, 1, 0)
    };
    if (extracted == 0 || extracted == u32::MAX || hicon.is_null()) && icon_index == 0 {
        let mut shfi = SHFILEINFOW::default();
        let ok = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                0,
                &mut shfi,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok != 0 && !shfi.hIcon.is_null() {
            hicon = shfi.hIcon;
        }
    }
    if hicon.is_null() {
        return None;
    }
    let icon_guard = IconGuard(hicon);

    let mut icon_info = ICONINFO::default();
    if unsafe { GetIconInfo(icon_guard.0, &mut icon_info) } == 0 {
        return None;
    }
    let _color_guard = GdiObjGuard(icon_info.hbmColor as HGDIOBJ);
    let _mask_guard = GdiObjGuard(icon_info.hbmMask as HGDIOBJ);
    if icon_info.hbmColor.is_null() {
        return None;
    }

    let mut bmp = BITMAP::default();
    let got_obj = unsafe {
        GetObjectW(
            icon_info.hbmColor as HGDIOBJ,
            std::mem::size_of::<BITMAP>() as i32,
            (&mut bmp as *mut BITMAP).cast(),
        )
    };
    if got_obj <= 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 || bmp.bmWidth > 512 || bmp.bmHeight > 512 {
        return None;
    }

    let width = bmp.bmWidth as usize;
    let height = bmp.bmHeight as usize;
    let hdc = unsafe { GetDC(ptr::null_mut()) };
    if hdc.is_null() {
        return None;
    }
    let dc_guard = ScreenDcGuard(hdc);

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width as i32;
    bmi.bmiHeader.biHeight = -(height as i32);
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let byte_len = width.checked_mul(height)?.checked_mul(4)?;
    let mut color_bgra = vec![0u8; byte_len];
    let lines = unsafe {
        GetDIBits(
            dc_guard.0,
            icon_info.hbmColor,
            0,
            height as u32,
            color_bgra.as_mut_ptr().cast(),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    let has_alpha = color_bgra.chunks_exact(4).any(|px| px[3] != 0);
    let mask_bgra = if !has_alpha && !icon_info.hbmMask.is_null() {
        let mut mask_bmi = BITMAPINFO::default();
        mask_bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        mask_bmi.bmiHeader.biWidth = width as i32;
        mask_bmi.bmiHeader.biHeight = -(height as i32);
        mask_bmi.bmiHeader.biPlanes = 1;
        mask_bmi.bmiHeader.biBitCount = 32;
        mask_bmi.bmiHeader.biCompression = BI_RGB;
        let mut buf = vec![0u8; byte_len];
        let mask_lines = unsafe {
            GetDIBits(
                dc_guard.0,
                icon_info.hbmMask,
                0,
                height as u32,
                buf.as_mut_ptr().cast(),
                &mut mask_bmi,
                DIB_RGB_COLORS,
            )
        };
        (mask_lines > 0).then_some(buf)
    } else {
        None
    };

    let rgba = bgra_icon_to_rgba(width, height, &color_bgra, mask_bgra.as_deref())?;
    encode_rgba_png(width as u32, height as u32, &rgba)
}

fn write_cached_png(cache_dir: &Path, icon_path: &Path, hash: u64, png_bytes: &[u8]) -> bool {
    if fs::create_dir_all(cache_dir).is_err() {
        return false;
    }
    let temp_path = cache_dir.join(format!(
        "{hash:016x}@2x-{}-{}.tmp",
        std::process::id(),
        ICON_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::write(&temp_path, png_bytes).is_err() {
        let _ = fs::remove_file(&temp_path);
        return false;
    }
    if fs::rename(&temp_path, icon_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return fs::metadata(icon_path)
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false);
    }
    true
}

fn cache_app_icon_uri_in_dir(
    cache_dir: &Path,
    app_id: &str,
    icon_source: &str,
    icon_index: i32,
) -> Option<String> {
    if app_id.trim().is_empty() || icon_source.trim().is_empty() {
        return None;
    }
    let key = format!("{app_id}\0{icon_source}\0{icon_index}");
    let hash = fnv1a64(key.as_bytes());
    let icon_path = cache_dir.join(format!("{hash:016x}@2x.png"));
    if fs::metadata(&icon_path)
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false)
    {
        return Some(windows_path_to_file_uri(&icon_path));
    }
    let png_bytes = extract_icon_png(icon_source, icon_index)?;
    if png_bytes.is_empty() {
        return None;
    }
    if !write_cached_png(cache_dir, &icon_path, hash, &png_bytes) {
        return None;
    }
    Some(windows_path_to_file_uri(&icon_path))
}

fn cache_app_icon_uri(app_id: &str, icon_source: &str, icon_index: i32) -> Option<String> {
    let mem_key = format!("{app_id}\0{}\0{icon_index}", icon_source.to_lowercase());
    if let Ok(cache) = icon_uri_cache().lock()
        && let Some(cached) = cache.get(&mem_key)
    {
        return cached.clone();
    }
    let cache_dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("SwitchInput")
        .join("icons");
    let result = cache_app_icon_uri_in_dir(&cache_dir, app_id, icon_source, icon_index);
    if let Ok(mut cache) = icon_uri_cache().lock() {
        cache.insert(mem_key, result.clone());
    }
    result
}

fn reg_open_read(root: HKEY, subkey: &str) -> Option<RegKeyGuard> {
    let wide = to_wide_null(subkey);
    let mut handle: HKEY = ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut handle) };
    if status == ERROR_SUCCESS && !handle.is_null() {
        Some(RegKeyGuard(handle))
    } else {
        None
    }
}

fn reg_query_string(hkey: HKEY, value_name: Option<&str>) -> Option<String> {
    let name_wide = value_name.map(to_wide_null);
    let name_ptr = name_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr());
    let mut value_type: u32 = 0;
    let mut byte_len: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            ptr::null(),
            &mut value_type,
            ptr::null_mut(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS
        || byte_len == 0
        || byte_len > 65_536
        || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
    {
        return None;
    }
    let mut buf = vec![0u8; byte_len as usize];
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            ptr::null(),
            &mut value_type,
            buf.as_mut_ptr(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let units: Vec<u16> = buf[..byte_len as usize]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    if units.is_empty() {
        return None;
    }
    let text = OsString::from_wide(&units).to_string_lossy().into_owned();
    let resolved = if value_type == REG_EXPAND_SZ {
        expand_env_vars(&text)
    } else {
        text
    };
    let trimmed = resolved.trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn reg_query_dword(hkey: HKEY, value_name: &str) -> Option<u32> {
    let name_wide = to_wide_null(value_name);
    let mut value_type: u32 = 0;
    let mut bytes = [0u8; 4];
    let mut byte_len = bytes.len() as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_wide.as_ptr(),
            ptr::null(),
            &mut value_type,
            bytes.as_mut_ptr(),
            &mut byte_len,
        )
    };
    if status == ERROR_SUCCESS && value_type == REG_DWORD && byte_len == 4 {
        Some(u32::from_le_bytes(bytes))
    } else {
        None
    }
}

fn reg_enum_subkeys(hkey: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    let mut index: u32 = 0;
    let mut buffer = vec![0u16; 512];
    loop {
        let mut name_len = buffer.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                buffer.as_mut_ptr(),
                &mut name_len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status == ERROR_SUCCESS && name_len > 0 {
            let name = OsString::from_wide(&buffer[..name_len as usize])
                .to_string_lossy()
                .into_owned();
            names.push(name);
        } else if status != ERROR_SUCCESS {
            break;
        }
        index = index.saturating_add(1);
    }
    names
}

fn resolve_squirrel_target(update_exe: &Path, arguments: &str) -> Option<PathBuf> {
    let process_name = extract_squirrel_process_start(arguments)?;
    let parent = update_exe.parent()?;
    let direct = parent.join(&process_name);
    if direct.is_file() {
        return Some(direct);
    }
    let mut version_dirs: Vec<PathBuf> = fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.to_ascii_lowercase().starts_with("app-"))
        })
        .collect();
    version_dirs.sort();
    for dir in version_dirs.into_iter().rev() {
        let candidate = dir.join(&process_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn merge_windows_app(
    apps: &mut BTreeMap<String, (AppEntry, bool)>,
    incoming: AppEntry,
    incoming_friendly: bool,
) {
    match apps.get_mut(&incoming.id) {
        Some((existing, existing_friendly)) => {
            existing.is_running |= incoming.is_running;
            existing.use_count = existing.use_count.max(incoming.use_count);
            existing.last_used_ms = existing.last_used_ms.max(incoming.last_used_ms);
            if incoming_friendly && !*existing_friendly && !incoming.name.trim().is_empty() {
                existing.name = incoming.name;
                *existing_friendly = true;
            }
            if existing.icon_uri.is_none() && incoming.icon_uri.is_some() {
                existing.icon_uri = incoming.icon_uri;
            }
        }
        None => {
            apps.insert(incoming.id.clone(), (incoming, incoming_friendly));
        }
    }
}

fn scan_start_menu_dir(
    dir: &Path,
    depth: usize,
    apps: &mut BTreeMap<String, (AppEntry, bool)>,
) {
    if depth > MAX_START_MENU_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            scan_start_menu_dir(&path, depth + 1, apps);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(display_name) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.trim().to_owned())
        else {
            continue;
        };
        if is_excluded_windows_shortcut_name(&display_name) {
            continue;
        }
        if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_LNK_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Some(parsed) = parse_lnk_bytes(&bytes) else {
            continue;
        };

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(target) = parsed.target_path.as_deref() {
            candidates.push(PathBuf::from(expand_env_vars(target)));
        }
        if let Some(env_target) = parsed.env_target_path.as_deref() {
            candidates.push(PathBuf::from(expand_env_vars(env_target)));
        }
        if let Some(relative) = parsed.relative_path.as_deref()
            && let Some(parent) = path.parent()
        {
            candidates.push(parent.join(relative));
        }

        let mut resolved_exe: Option<PathBuf> = None;
        for candidate in candidates {
            if !candidate.is_file() {
                continue;
            }
            let is_update = candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("update.exe"));
            if is_update {
                if let Some(args) = parsed.arguments.as_deref()
                    && let Some(real_exe) = resolve_squirrel_target(&candidate, args)
                {
                    resolved_exe = Some(real_exe);
                    break;
                }
                continue;
            }
            resolved_exe = Some(candidate);
            break;
        }
        let Some(exe_path) = resolved_exe else {
            continue;
        };
        let exe_str = exe_path.to_string_lossy().into_owned();
        if is_excluded_windows_exe(&exe_str) {
            continue;
        }
        let Some(app_id) = canonical_windows_app_id(&exe_str) else {
            continue;
        };

        let icon_uri = parsed
            .icon_location
            .as_deref()
            .map(expand_env_vars)
            .and_then(|loc| parse_icon_location(&loc))
            .and_then(|(loc_path, loc_idx)| {
                let idx = if loc_idx != 0 {
                    loc_idx
                } else {
                    parsed.icon_index
                };
                cache_app_icon_uri(&app_id, &loc_path, idx)
            })
            .or_else(|| cache_app_icon_uri(&app_id, &exe_str, 0));

        merge_windows_app(
            apps,
            AppEntry {
                id: app_id,
                name: display_name,
                use_count: 0,
                last_used_ms: 0,
                icon_uri,
                is_running: false,
            },
            true,
        );
    }
}

fn collect_start_menu_apps(apps: &mut BTreeMap<String, (AppEntry, bool)>) {
    let mut dirs_to_scan = Vec::new();
    if let Ok(program_data) = std::env::var("ProgramData") {
        dirs_to_scan.push(
            PathBuf::from(program_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        dirs_to_scan.push(
            PathBuf::from(app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    for dir in dirs_to_scan {
        if dir.is_dir() {
            scan_start_menu_dir(&dir, 0, apps);
        }
    }
}

fn collect_registry_app_paths(apps: &mut BTreeMap<String, (AppEntry, bool)>) {
    let subkey = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let Some(parent) = reg_open_read(root, subkey) else {
            continue;
        };
        for child_name in reg_enum_subkeys(parent.0) {
            let Some(child) = reg_open_read(parent.0, &child_name) else {
                continue;
            };
            let Some(raw_exe) = reg_query_string(child.0, None) else {
                continue;
            };
            let Some((exe_path, _)) = parse_icon_location(&expand_env_vars(&raw_exe)) else {
                continue;
            };
            if is_excluded_windows_exe(&exe_path) || !Path::new(&exe_path).is_file() {
                continue;
            }
            let Some(app_id) = canonical_windows_app_id(&exe_path) else {
                continue;
            };
            let fallback_name = Path::new(&exe_path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(&app_id)
                .to_owned();
            let icon_uri = cache_app_icon_uri(&app_id, &exe_path, 0);
            merge_windows_app(
                apps,
                AppEntry {
                    id: app_id,
                    name: fallback_name,
                    use_count: 0,
                    last_used_ms: 0,
                    icon_uri,
                    is_running: false,
                },
                false,
            );
        }
    }
}

fn collect_registry_uninstall_apps(apps: &mut BTreeMap<String, (AppEntry, bool)>) {
    let roots_and_keys = [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
        (
            HKEY_CURRENT_USER,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ),
    ];
    for (root, subkey) in roots_and_keys {
        let Some(parent) = reg_open_read(root, subkey) else {
            continue;
        };
        for child_name in reg_enum_subkeys(parent.0) {
            let Some(child) = reg_open_read(parent.0, &child_name) else {
                continue;
            };
            if reg_query_dword(child.0, "SystemComponent") == Some(1) {
                continue;
            }
            let Some(display_name) = reg_query_string(child.0, Some("DisplayName")) else {
                continue;
            };
            if is_excluded_windows_shortcut_name(&display_name) {
                continue;
            }
            let Some(display_icon) = reg_query_string(child.0, Some("DisplayIcon")) else {
                continue;
            };
            let Some((icon_path, icon_index)) =
                parse_icon_location(&expand_env_vars(&display_icon))
            else {
                continue;
            };
            if is_excluded_windows_exe(&icon_path) || !Path::new(&icon_path).is_file() {
                continue;
            }
            let Some(app_id) = canonical_windows_app_id(&icon_path) else {
                continue;
            };
            let icon_uri = cache_app_icon_uri(&app_id, &icon_path, icon_index)
                .or_else(|| cache_app_icon_uri(&app_id, &icon_path, 0));
            merge_windows_app(
                apps,
                AppEntry {
                    id: app_id,
                    name: display_name,
                    use_count: 0,
                    last_used_ms: 0,
                    icon_uri,
                    is_running: false,
                },
                true,
            );
        }
    }
}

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

fn focused_hwnd_for_thread(tid: u32) -> Option<HWND> {
    if tid == 0 {
        return None;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..GUITHREADINFO::default()
    };
    let ok = unsafe { GetGUIThreadInfo(tid, &mut info) };
    if ok != 0 && !info.hwndFocus.is_null() {
        Some(info.hwndFocus)
    } else {
        None
    }
}

fn ime_windows_for_foreground(hwnd: HWND, tid: u32) -> Vec<HWND> {
    let mut targets = Vec::new();
    if let Some(focus_hwnd) = focused_hwnd_for_thread(tid) {
        let focus_ime = unsafe { ImmGetDefaultIMEWnd(focus_hwnd) };
        if !focus_ime.is_null() {
            targets.push(focus_ime);
        }
    }
    if !hwnd.is_null() {
        let top_ime = unsafe { ImmGetDefaultIMEWnd(hwnd) };
        if !top_ime.is_null() && !targets.contains(&top_ime) {
            targets.push(top_ime);
        }
    }
    targets
}

fn send_ime_control(ime_wnd: HWND, cmd: u32, value: isize) -> Option<usize> {
    let mut result: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            cmd as WPARAM,
            value,
            SMTO_ABORTIFHUNG,
            150,
            &mut result,
        )
    };
    (ok != 0).then_some(result)
}

fn query_ime_native_mode(hwnd: HWND, tid: u32) -> Option<bool> {
    if hwnd.is_null() {
        return None;
    }
    for ime_wnd in ime_windows_for_foreground(hwnd, tid) {
        if let Some(open_status) = send_ime_control(ime_wnd, IMC_GETOPENSTATUS, 0)
            && open_status == 0
        {
            return Some(false);
        }
        if let Some(mode) = send_ime_control(ime_wnd, IMC_GETCONVERSIONMODE, 0) {
            return Some((mode as u32 & IME_CMODE_NATIVE) != 0);
        }
    }
    None
}

fn app_entry_from_pid(pid: u32, with_icon: bool) -> Option<AppEntry> {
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
    let clean_path = full_path
        .strip_prefix(r"\\?\")
        .unwrap_or(&full_path)
        .to_owned();
    let normalized = canonical_windows_app_id(&clean_path)?;
    let name = Path::new(&full_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(&normalized)
        .to_owned();
    let icon_uri = if with_icon {
        cache_app_icon_uri(&normalized, &clean_path, 0)
    } else {
        None
    };
    Some(AppEntry {
        id: normalized,
        name,
        use_count: 0,
        last_used_ms: 0,
        icon_uri,
        is_running: true,
    })
}

fn app_entry_from_hwnd(hwnd: HWND, with_icon: bool) -> Option<AppEntry> {
    if hwnd.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    app_entry_from_pid(pid, with_icon)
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
    if let Some(app) = app_entry_from_hwnd(hwnd, false)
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
    injected_tx: Arc<Mutex<Option<mpsc::Sender<PlatformEvent>>>>,
    deadline_provider: Arc<Mutex<Option<super::DeadlineProvider>>>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            monitoring: AtomicBool::new(false),
            key_listener_active: Arc::new(AtomicBool::new(false)),
            handles: Mutex::new(None),
            injected_tx: Arc::new(Mutex::new(None)),
            deadline_provider: Arc::new(Mutex::new(None)),
        }
    }
}

impl PlatformBackend for WindowsBackend {
    fn list_input_sources(&self) -> Vec<InputSource> {
        let current_id = self.current_input_source_id();
        let raw_hkls: Vec<u32> = installed_hkls()
            .into_iter()
            .map(|hkl| hkl as usize as u32)
            .collect();
        build_windows_input_sources(&raw_hkls, current_id.as_deref())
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
        let raw_hkls: Vec<u32> = installed_hkls()
            .into_iter()
            .map(|candidate| candidate as usize as u32)
            .collect();
        let native = query_ime_native_mode(hwnd, tid);
        Some(resolve_windows_current_input_id(
            hkl as usize as u32,
            native,
            &raw_hkls,
        ))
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
            for _ in 0..20 {
                if unsafe { GetKeyboardLayout(tid) } == hkl {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if unsafe { GetKeyboardLayout(tid) } != hkl {
                return Err(format!(
                    "Windows keyboard layout did not switch to {input_id}"
                ));
            }
        }
        if let Some(native) = native_mode {
            let target_mode = if native {
                IME_CMODE_NATIVE as isize
            } else {
                IME_CMODE_ALPHANUMERIC as isize
            };
            for attempt in 0..8 {
                let ime_wnds = ime_windows_for_foreground(hwnd, tid);
                if ime_wnds.is_empty() {
                    break;
                }
                for ime_wnd in ime_wnds {
                    if native {
                        let _ = send_ime_control(ime_wnd, IMC_SETOPENSTATUS, 1);
                        let _ = send_ime_control(ime_wnd, IMC_SETCONVERSIONMODE, target_mode);
                    } else {
                        let _ = send_ime_control(ime_wnd, IMC_SETCONVERSIONMODE, target_mode);
                        if attempt >= 4 {
                            let _ = send_ime_control(ime_wnd, IMC_SETOPENSTATUS, 0);
                        }
                    }
                }
                if query_ime_native_mode(hwnd, tid) == Some(native) {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(25));
            }
            if let Some(actual_native) = query_ime_native_mode(hwnd, tid)
                && actual_native != native
            {
                return Err(format!(
                    "Windows IME conversion mode did not switch to {input_id}"
                ));
            }
        }
        Ok(())
    }

    fn frontmost_app(&self) -> Option<AppEntry> {
        let hwnd = unsafe { GetForegroundWindow() };
        app_entry_from_hwnd(hwnd, true)
    }

    fn self_app_id(&self) -> Option<String> {
        let pid = unsafe { GetCurrentProcessId() };
        app_entry_from_pid(pid, false).map(|entry| entry.id)
    }

    fn list_installed_apps(&self) -> Vec<AppEntry> {
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                if let Some(mut entry) = app_entry_from_hwnd(hwnd, true) {
                    if is_excluded_windows_exe(&entry.id) {
                        return 1;
                    }
                    entry.use_count = 1;
                    let map = unsafe { &mut *(lparam as *mut BTreeMap<String, (AppEntry, bool)>) };
                    merge_windows_app(map, entry, false);
                }
            }
            1
        }

        let mut apps: BTreeMap<String, (AppEntry, bool)> = BTreeMap::new();
        unsafe {
            EnumWindows(
                Some(enum_proc),
                (&mut apps as *mut BTreeMap<String, (AppEntry, bool)>) as LPARAM,
            );
        }
        collect_start_menu_apps(&mut apps);
        collect_registry_app_paths(&mut apps);
        collect_registry_uninstall_apps(&mut apps);

        let self_id = self.self_app_id();
        let mut list: Vec<AppEntry> = apps
            .into_values()
            .map(|(entry, _)| entry)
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
        if let Ok(mut injected) = self.injected_tx.lock() {
            *injected = Some(tx.clone());
        }
        if let Ok(mut slot) = hook_tx_slot().lock() {
            *slot = Some(tx);
        }

        let worker_stop = Arc::clone(&stop_flag);
        let worker_cb = Arc::clone(&callback);
        let worker_deadline = Arc::clone(&self.deadline_provider);
        let worker_thread = thread::Builder::new()
            .name("switchinput-win-worker".into())
            .spawn(move || {
                super::run_event_worker(
                    rx,
                    worker_stop,
                    worker_deadline,
                    super::current_wall_time_ms,
                    |event| match event {
                        PlatformEvent::AppActivated(mut app) => {
                            if app.icon_uri.is_none() {
                                app.icon_uri = cache_app_icon_uri(&app.id, &app.id, 0);
                            }
                            PlatformEvent::AppActivated(app)
                        }
                        other => other,
                    },
                    worker_cb,
                );
            })
            .map_err(|err| {
                if let Ok(mut injected) = self.injected_tx.lock() {
                    *injected = None;
                }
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
                if let Ok(mut injected) = self.injected_tx.lock() {
                    *injected = None;
                }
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
                if let Ok(mut injected) = self.injected_tx.lock() {
                    *injected = None;
                }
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
                if let Ok(mut injected) = self.injected_tx.lock() {
                    *injected = None;
                }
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
        if let Ok(mut injected) = self.injected_tx.lock() {
            *injected = None;
        }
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

    fn inject_event(&self, event: PlatformEvent) {
        if let Ok(guard) = self.injected_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(event);
        }
    }

    fn set_deadline_provider(&self, provider: Option<super::DeadlineProvider>) {
        if let Ok(mut guard) = self.deadline_provider.lock() {
            *guard = provider;
        }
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

    #[test]
    fn extracts_and_caches_real_windows_exe_icon_png() {
        let exe_path = [
            r"C:\Windows\explorer.exe",
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\cmd.exe",
        ]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .expect("standard Windows executable should exist");

        let temp_dir = std::env::temp_dir().join(format!(
            "switchinput-win-icon-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        let app_id = canonical_windows_app_id(exe_path).expect("valid app id");
        let uri = cache_app_icon_uri_in_dir(&temp_dir, &app_id, exe_path, 0)
            .expect("should extract and cache Windows exe icon");
        assert!(uri.starts_with("file:///"), "unexpected URI: {uri}");
        assert!(uri.ends_with("@2x.png"), "unexpected URI: {uri}");

        let mut png_files: Vec<PathBuf> = fs::read_dir(&temp_dir)
            .expect("cache dir should exist")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("png"))
            .collect();
        assert_eq!(png_files.len(), 1);
        let png_bytes = fs::read(png_files.pop().unwrap()).expect("should read cached PNG");
        assert!(png_bytes.len() > 64);
        assert_eq!(&png_bytes[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn list_installed_apps_discovers_windows_apps_with_icons() {
        let backend = WindowsBackend::new();
        let self_id = backend.self_app_id();
        let apps = backend.list_installed_apps();
        assert!(!apps.is_empty(), "should discover installed Windows apps");
        assert!(
            apps.iter()
                .all(|app| self_id.as_deref() != Some(app.id.as_str())),
            "should exclude self app"
        );
        assert!(
            apps.iter().any(|app| app
                .icon_uri
                .as_deref()
                .is_some_and(|uri| uri.starts_with("file:///") && uri.ends_with("@2x.png"))),
            "at least one discovered Windows app should have a cached PNG icon_uri"
        );
    }
}
