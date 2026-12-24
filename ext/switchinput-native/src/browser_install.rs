//! Atomic Native Messaging host installer and browser manifest registrar.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/embedded_host.rs"));

pub const HOST_NAME_RELEASE: &str = "com.switchinput.host";
pub const HOST_NAME_DEV: &str = "com.switchinput.host.dev";
pub const HOST_DESCRIPTION: &str = "SwitchInput Native Messaging Host";
pub const CHROME_WEB_STORE_EXTENSION_URL: &str =
    "https://chromewebstore.google.com/detail/fhhnogedgmmglkhfeflbefbhpgnenkfk";

const DEFAULT_CHROMIUM_ALLOWED_ORIGINS: &[&str] = &[
    "chrome-extension://fhhnogedgmmglkhfeflbefbhpgnenkfk/",
    "chrome-extension://lbbcpdfniommgoaafnopdfmncgcpomfi/",
];
const DEFAULT_FIREFOX_ALLOWED_EXTENSIONS: &[&str] = &["switchinput@switchinput.dev"];

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ChromiumManifest<'a> {
    name: &'a str,
    description: &'a str,
    path: &'a str,
    #[serde(rename = "type")]
    host_type: &'static str,
    allowed_origins: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct FirefoxManifest<'a> {
    name: &'a str,
    description: &'a str,
    path: &'a str,
    #[serde(rename = "type")]
    host_type: &'static str,
    allowed_extensions: &'a [String],
}

pub fn is_dev_mode() -> bool {
    cfg!(debug_assertions) || std::env::var("SWITCHINPUT_IPC_DEV").is_ok_and(|value| value == "1")
}

pub fn host_name(dev: bool) -> &'static str {
    if dev {
        HOST_NAME_DEV
    } else {
        HOST_NAME_RELEASE
    }
}

pub fn host_binary_filename(dev: bool) -> &'static str {
    if cfg!(target_os = "windows") {
        if dev {
            "switchinput-host-dev.exe"
        } else {
            "switchinput-host.exe"
        }
    } else if dev {
        "switchinput-host-dev"
    } else {
        "switchinput-host"
    }
}

pub fn default_host_binary_path(dev: bool) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir()?;
        Some(
            home.join("Library")
                .join("Application Support")
                .join("SwitchInput")
                .join("bin")
                .join(host_binary_filename(dev)),
        )
    }
    #[cfg(target_os = "windows")]
    {
        let local = dirs::data_local_dir()?;
        Some(
            local
                .join("SwitchInput")
                .join("bin")
                .join(host_binary_filename(dev)),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = dev;
        None
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

fn next_tmp_suffix() -> String {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{ts}-{seq}", std::process::id())
}

fn temp_sibling_path(dest_path: &Path) -> PathBuf {
    let file_name = dest_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("switchinput-tmp");
    dest_path.with_file_name(format!(".{file_name}.{}.tmp", next_tmp_suffix()))
}

fn write_temp_file(tmp_path: &Path, bytes: &[u8], executable: bool) -> Result<(), String> {
    let mut file = File::create(tmp_path)
        .map_err(|err| format!("Failed to create temp file {}: {err}", tmp_path.display()))?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(tmp_path);
        return Err(format!(
            "Failed to write temp file {}: {err}",
            tmp_path.display()
        ));
    }
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        if let Err(err) = fs::set_permissions(tmp_path, fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(tmp_path);
            return Err(format!(
                "Failed to set permissions on {}: {err}",
                tmp_path.display()
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = executable;
    }
    Ok(())
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub fn sweep_old_host_binaries(bin_dir: &Path) {
    let Ok(entries) = fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.ends_with(".old.exe") {
            let _ = fs::remove_file(&path);
        }
    }
}

fn matches_existing_binary(dest_path: &Path, expected_hash: &[u8; 32]) -> bool {
    let Ok(existing) = fs::read(dest_path) else {
        return false;
    };
    if &sha256_bytes(&existing) != expected_hash {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = fs::metadata(dest_path) else {
            return false;
        };
        if meta.permissions().mode() & 0o777 != 0o755 {
            return false;
        }
    }
    true
}

pub fn install_host_binary_to(dest_path: &Path, bytes: &[u8]) -> Result<bool, String> {
    let expected_hash = sha256_bytes(bytes);
    if matches_existing_binary(dest_path, &expected_hash) {
        return Ok(false);
    }

    let parent = dest_path
        .parent()
        .ok_or_else(|| format!("Destination path has no parent: {}", dest_path.display()))?;
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Failed to create host binary directory {}: {err}",
            parent.display()
        )
    })?;

    #[cfg(target_os = "windows")]
    {
        sweep_old_host_binaries(parent);
    }

    let tmp_path = temp_sibling_path(dest_path);
    write_temp_file(&tmp_path, bytes, true)?;

    #[cfg(not(target_os = "windows"))]
    {
        if let Err(err) = fs::rename(&tmp_path, dest_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "Failed to atomically install host binary to {}: {err}",
                dest_path.display()
            ));
        }
        Ok(true)
    }

    #[cfg(target_os = "windows")]
    {
        match fs::rename(&tmp_path, dest_path) {
            Ok(()) => Ok(true),
            Err(_first_err) if dest_path.exists() => {
                let stem = dest_path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or("switchinput-host");
                let backup = parent.join(format!("{stem}.{}.old.exe", next_tmp_suffix()));
                if let Err(err) = fs::rename(dest_path, &backup) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!(
                        "Failed to move locked host binary {} aside to {}: {err}",
                        dest_path.display(),
                        backup.display()
                    ));
                }
                if let Err(err) = fs::rename(&tmp_path, dest_path) {
                    let _ = fs::rename(&backup, dest_path);
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!(
                        "Failed to install new host binary to {}: {err}",
                        dest_path.display()
                    ));
                }
                Ok(true)
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                Err(format!(
                    "Failed to install host binary to {}: {err}",
                    dest_path.display()
                ))
            }
        }
    }
}

pub fn build_chromium_manifest_json(
    name: &str,
    binary_path: &Path,
    allowed_origins: &[String],
) -> Result<String, String> {
    let path_str = binary_path.to_string_lossy();
    let manifest = ChromiumManifest {
        name,
        description: HOST_DESCRIPTION,
        path: &path_str,
        host_type: "stdio",
        allowed_origins,
    };
    serde_json::to_string_pretty(&manifest)
        .map_err(|err| format!("Failed to serialize Chromium manifest: {err}"))
}

pub fn build_firefox_manifest_json(
    name: &str,
    binary_path: &Path,
    allowed_extensions: &[String],
) -> Result<String, String> {
    let path_str = binary_path.to_string_lossy();
    let manifest = FirefoxManifest {
        name,
        description: HOST_DESCRIPTION,
        path: &path_str,
        host_type: "stdio",
        allowed_extensions,
    };
    serde_json::to_string_pretty(&manifest)
        .map_err(|err| format!("Failed to serialize Firefox manifest: {err}"))
}

pub fn default_chromium_allowed_origins() -> Vec<String> {
    if let Ok(raw) = std::env::var("SWITCHINPUT_CHROMIUM_ORIGINS") {
        let parsed: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_CHROMIUM_ALLOWED_ORIGINS
        .iter()
        .map(|value| (*value).to_owned())
        .collect()
}

pub fn default_firefox_allowed_extensions() -> Vec<String> {
    if let Ok(raw) = std::env::var("SWITCHINPUT_FIREFOX_EXTENSIONS") {
        let parsed: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_FIREFOX_ALLOWED_EXTENSIONS
        .iter()
        .map(|value| (*value).to_owned())
        .collect()
}

pub fn write_manifest_if_changed(path: &Path, json: &str) -> Result<bool, String> {
    if let Ok(existing) = fs::read_to_string(path)
        && existing == json
    {
        return Ok(false);
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("Manifest path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Failed to create manifest directory {}: {err}",
            parent.display()
        )
    })?;
    let tmp_path = temp_sibling_path(path);
    write_temp_file(&tmp_path, json.as_bytes(), false)?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to write manifest {}: {err}",
            path.display()
        ));
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
const MACOS_CHROMIUM_MANIFEST_DIRS: &[&str] = &[
    "Google/Chrome/NativeMessagingHosts",
    "Microsoft Edge/NativeMessagingHosts",
    "Arc/User Data/NativeMessagingHosts",
    "BraveSoftware/Brave-Browser/NativeMessagingHosts",
    "Vivaldi/NativeMessagingHosts",
    "Chromium/NativeMessagingHosts",
    "Google/Chrome for Testing/NativeMessagingHosts",
    "Citro Labs/ego lite/NativeMessagingHosts",
];

#[cfg(target_os = "macos")]
const MACOS_FIREFOX_MANIFEST_DIR: &str = "Mozilla/NativeMessagingHosts";

#[cfg(target_os = "macos")]
pub fn register_manifests_for_binary(
    dev: bool,
    binary_path: &Path,
    chromium_origins: &[String],
    firefox_extensions: &[String],
) -> Result<usize, String> {
    let home = dirs::home_dir().ok_or_else(|| "Unable to locate home directory".to_owned())?;
    let app_support = home.join("Library").join("Application Support");
    let name = host_name(dev);
    let file_name = format!("{name}.json");
    let chromium_json = build_chromium_manifest_json(name, binary_path, chromium_origins)?;
    let firefox_json = build_firefox_manifest_json(name, binary_path, firefox_extensions)?;

    let mut updated = 0usize;
    for rel_dir in MACOS_CHROMIUM_MANIFEST_DIRS {
        let target_dir = app_support.join(rel_dir);
        let browser_dir = target_dir.parent().unwrap_or(&target_dir);
        if browser_dir.exists()
            && write_manifest_if_changed(&target_dir.join(&file_name), &chromium_json)?
        {
            updated += 1;
        }
    }

    let firefox_dir = app_support.join(MACOS_FIREFOX_MANIFEST_DIR);
    let mozilla_dir = firefox_dir.parent().unwrap_or(&firefox_dir);
    if mozilla_dir.exists()
        && write_manifest_if_changed(&firefox_dir.join(&file_name), &firefox_json)?
    {
        updated += 1;
    }

    Ok(updated)
}

#[cfg(target_os = "windows")]
const WINDOWS_CHROMIUM_REGISTRY_KEYS: &[&str] = &[
    "Software\\Google\\Chrome\\NativeMessagingHosts",
    "Software\\Microsoft\\Edge\\NativeMessagingHosts",
    "Software\\BraveSoftware\\Brave-Browser\\NativeMessagingHosts",
    "Software\\Vivaldi\\NativeMessagingHosts",
];

#[cfg(target_os = "windows")]
const WINDOWS_FIREFOX_REGISTRY_KEY: &str = "Software\\Mozilla\\NativeMessagingHosts";

#[cfg(target_os = "windows")]
fn to_wide_null(value: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(target_os = "windows")]
fn set_hkcu_default_string_if_changed(subkey: &str, value: &str) -> Result<bool, String> {
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    let subkey_w = to_wide_null(subkey);
    let mut key: HKEY = ptr::null_mut();
    let open_rc: WIN32_ERROR =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut key) };
    if open_rc == ERROR_SUCCESS {
        let mut reg_type = 0u32;
        let mut byte_len = 0u32;
        let q_rc = unsafe {
            RegQueryValueExW(
                key,
                ptr::null(),
                ptr::null_mut(),
                &mut reg_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if q_rc == ERROR_SUCCESS && reg_type == REG_SZ && byte_len >= 2 {
            let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
            let q2_rc = unsafe {
                RegQueryValueExW(
                    key,
                    ptr::null(),
                    ptr::null_mut(),
                    &mut reg_type,
                    buf.as_mut_ptr() as *mut u8,
                    &mut byte_len,
                )
            };
            if q2_rc == ERROR_SUCCESS {
                let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                let current = String::from_utf16_lossy(&buf[..end]);
                if current == value {
                    unsafe { RegCloseKey(key) };
                    return Ok(false);
                }
            }
        }
        unsafe { RegCloseKey(key) };
    }

    let mut created_key: HKEY = ptr::null_mut();
    let create_rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            ptr::null(),
            &mut created_key,
            ptr::null_mut(),
        )
    };
    if create_rc != ERROR_SUCCESS {
        return Err(format!(
            "Failed to open/create HKCU\\{subkey} (error {create_rc})"
        ));
    }
    let data = to_wide_null(value);
    let set_rc = unsafe {
        RegSetValueExW(
            created_key,
            ptr::null(),
            0,
            REG_SZ,
            data.as_ptr() as *const u8,
            (data.len() * std::mem::size_of::<u16>()) as u32,
        )
    };
    unsafe { RegCloseKey(created_key) };
    if set_rc != ERROR_SUCCESS {
        return Err(format!(
            "Failed to set HKCU\\{subkey} default value (error {set_rc})"
        ));
    }
    Ok(true)
}

#[cfg(target_os = "windows")]
pub fn register_manifests_for_binary(
    dev: bool,
    binary_path: &Path,
    chromium_origins: &[String],
    firefox_extensions: &[String],
) -> Result<usize, String> {
    let local = dirs::data_local_dir()
        .ok_or_else(|| "Unable to locate LOCALAPPDATA directory".to_owned())?;
    let manifests_dir = local.join("SwitchInput").join("manifests");
    let name = host_name(dev);
    let chromium_path = manifests_dir.join(format!("{name}.chromium.json"));
    let firefox_path = manifests_dir.join(format!("{name}.firefox.json"));
    let chromium_json = build_chromium_manifest_json(name, binary_path, chromium_origins)?;
    let firefox_json = build_firefox_manifest_json(name, binary_path, firefox_extensions)?;

    let mut updated = 0usize;
    if write_manifest_if_changed(&chromium_path, &chromium_json)? {
        updated += 1;
    }
    if write_manifest_if_changed(&firefox_path, &firefox_json)? {
        updated += 1;
    }

    let chromium_value = chromium_path.to_string_lossy();
    for base in WINDOWS_CHROMIUM_REGISTRY_KEYS {
        let subkey = format!("{base}\\{name}");
        if set_hkcu_default_string_if_changed(&subkey, &chromium_value)? {
            updated += 1;
        }
    }
    let firefox_value = firefox_path.to_string_lossy();
    let firefox_subkey = format!("{WINDOWS_FIREFOX_REGISTRY_KEY}\\{name}");
    if set_hkcu_default_string_if_changed(&firefox_subkey, &firefox_value)? {
        updated += 1;
    }
    Ok(updated)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn register_manifests_for_binary(
    _dev: bool,
    _binary_path: &Path,
    _chromium_origins: &[String],
    _firefox_extensions: &[String],
) -> Result<usize, String> {
    Ok(0)
}

/// Installs the embedded host binary and registers browser manifests if embedded bytes exist.
pub fn ensure_installed_if_embedded() -> Result<bool, String> {
    if EMBEDDED_HOST_BYTES.is_empty() {
        return Ok(false);
    }
    let dev = is_dev_mode();
    let dest_path = default_host_binary_path(dev)
        .ok_or_else(|| "Unsupported platform for Native Messaging host install".to_owned())?;
    let binary_changed = install_host_binary_to(&dest_path, EMBEDDED_HOST_BYTES)?;
    let origins = default_chromium_allowed_origins();
    let extensions = default_firefox_allowed_extensions();
    let manifests_changed =
        register_manifests_for_binary(dev, &dest_path, &origins, &extensions)?;
    Ok(binary_changed || manifests_changed > 0)
}

pub fn resolve_local_extension_dir() -> Option<String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut current = exe.parent().map(Path::to_path_buf);
        for _ in 0..6 {
            let Some(dir) = current else {
                break;
            };
            roots.push(dir.clone());
            current = dir.parent().map(Path::to_path_buf);
        }
    }
    for root in roots {
        let candidate = root.join("ext").join("browser-extension");
        if candidate.join("manifest.json").is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "switchinput-browser-install-{name}-{}",
            next_tmp_suffix()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn host_names_isolate_dev_and_release() {
        assert_eq!(host_name(false), "com.switchinput.host");
        assert_eq!(host_name(true), "com.switchinput.host.dev");
        assert_ne!(host_binary_filename(false), host_binary_filename(true));
    }

    #[test]
    fn install_host_binary_skips_unchanged_and_atomically_replaces() {
        let dir = temp_dir("atomic");
        let dest = dir.join("bin").join("switchinput-host");

        let first = install_host_binary_to(&dest, b"binary-v1").expect("first install");
        assert!(first);
        assert_eq!(fs::read(&dest).expect("read v1"), b"binary-v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
        #[cfg(unix)]
        let v1_inode = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&dest).expect("meta").ino()
        };

        let unchanged = install_host_binary_to(&dest, b"binary-v1").expect("second install");
        assert!(!unchanged);

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&dest).expect("meta").ino(), v1_inode);
        }

        let replaced = install_host_binary_to(&dest, b"binary-v2").expect("replace install");
        assert!(replaced);
        assert_eq!(fs::read(&dest).expect("read v2"), b"binary-v2");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_ne!(fs::metadata(&dest).expect("meta").ino(), v1_inode);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_old_host_binaries_removes_only_old_exe_suffix() {
        let dir = temp_dir("sweep");
        let old_one = dir.join("switchinput-host.123.old.exe");
        let current = dir.join("switchinput-host.exe");
        let unrelated = dir.join("notes.txt");
        fs::write(&old_one, b"old").expect("write old");
        fs::write(&current, b"cur").expect("write cur");
        fs::write(&unrelated, b"txt").expect("write txt");

        sweep_old_host_binaries(&dir);

        assert!(!old_one.exists());
        assert!(current.exists());
        assert!(unrelated.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_builders_and_idempotent_writer() {
        let dir = temp_dir("manifest");
        let bin_path = dir.join("switchinput-host");
        let origins = vec!["chrome-extension://abcdefghijklmnopabcdefghijklmnop/".to_owned()];
        let extensions = vec!["switchinput@example.com".to_owned()];

        let chromium_raw =
            build_chromium_manifest_json(HOST_NAME_DEV, &bin_path, &origins).expect("chromium");
        let chromium_val: serde_json::Value =
            serde_json::from_str(&chromium_raw).expect("parse chromium");
        assert_eq!(chromium_val["name"], HOST_NAME_DEV);
        assert_eq!(chromium_val["type"], "stdio");
        assert_eq!(chromium_val["allowed_origins"][0], origins[0]);
        assert!(chromium_val.get("allowed_extensions").is_none());

        let firefox_raw =
            build_firefox_manifest_json(HOST_NAME_DEV, &bin_path, &extensions).expect("firefox");
        let firefox_val: serde_json::Value =
            serde_json::from_str(&firefox_raw).expect("parse firefox");
        assert_eq!(firefox_val["name"], HOST_NAME_DEV);
        assert_eq!(firefox_val["type"], "stdio");
        assert_eq!(firefox_val["allowed_extensions"][0], extensions[0]);
        assert!(firefox_val.get("allowed_origins").is_none());

        let manifest_path = dir.join("NativeMessagingHosts").join("com.switchinput.host.dev.json");
        assert!(write_manifest_if_changed(&manifest_path, &chromium_raw).expect("first write"));
        assert!(!write_manifest_if_changed(&manifest_path, &chromium_raw).expect("skip rewrite"));
        assert!(write_manifest_if_changed(&manifest_path, &firefox_raw).expect("update write"));
        assert_eq!(fs::read_to_string(&manifest_path).expect("read"), firefox_raw);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn c6_default_chromium_allowed_origins_is_pinned_and_not_placeholder() {
        assert_eq!(
            DEFAULT_CHROMIUM_ALLOWED_ORIGINS,
            &[
                "chrome-extension://fhhnogedgmmglkhfeflbefbhpgnenkfk/",
                "chrome-extension://lbbcpdfniommgoaafnopdfmncgcpomfi/",
            ]
        );
        if std::env::var_os("SWITCHINPUT_CHROMIUM_ORIGINS").is_none() {
            assert_eq!(
                default_chromium_allowed_origins(),
                vec![
                    "chrome-extension://fhhnogedgmmglkhfeflbefbhpgnenkfk/".to_owned(),
                    "chrome-extension://lbbcpdfniommgoaafnopdfmncgcpomfi/".to_owned(),
                ]
            );
        }
        assert!(
            DEFAULT_CHROMIUM_ALLOWED_ORIGINS
                .iter()
                .all(|origin| !origin.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"))
        );
    }
}
