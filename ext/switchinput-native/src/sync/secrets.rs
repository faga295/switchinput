use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::io::Write;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::Mutex;

use crate::model::{SyncBackendKind, SyncSecretsPresence};

pub const SECRET_KEY_WEBDAV: &str = "webdav_password";
pub const SECRET_KEY_S3: &str = "s3_secret_key";
pub const SECRET_KEY_GITHUB: &str = "github_token";
pub const SECRET_KEY_AZURE: &str = "azure_sas_token";

pub fn backend_secret_key(backend: SyncBackendKind) -> &'static str {
    match backend {
        SyncBackendKind::Webdav => SECRET_KEY_WEBDAV,
        SyncBackendKind::S3 => SECRET_KEY_S3,
        SyncBackendKind::Github => SECRET_KEY_GITHUB,
        SyncBackendKind::Azure => SECRET_KEY_AZURE,
    }
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    #[allow(dead_code)]
    fn delete(&self, key: &str) -> Result<(), String>;

    fn presence(&self) -> SyncSecretsPresence {
        SyncSecretsPresence {
            webdav: self
                .get(SECRET_KEY_WEBDAV)
                .ok()
                .flatten()
                .is_some_and(|value| !value.is_empty()),
            s3: self
                .get(SECRET_KEY_S3)
                .ok()
                .flatten()
                .is_some_and(|value| !value.is_empty()),
            github: self
                .get(SECRET_KEY_GITHUB)
                .ok()
                .flatten()
                .is_some_and(|value| !value.is_empty()),
            azure: self
                .get(SECRET_KEY_AZURE)
                .ok()
                .flatten()
                .is_some_and(|value| !value.is_empty()),
        }
    }
}

#[derive(Debug, Default)]
pub struct MemorySecretStore {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .values
            .lock()
            .map_err(|_| "Secret store lock poisoned".to_owned())?
            .get(key)
            .cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.values
            .lock()
            .map_err(|_| "Secret store lock poisoned".to_owned())?
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.values
            .lock()
            .map_err(|_| "Secret store lock poisoned".to_owned())?
            .remove(key);
        Ok(())
    }
}

pub struct OsSecretStore;

impl OsSecretStore {
    pub fn new() -> Self {
        Self
    }
}

impl SecretStore for OsSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        get_os_secret(key)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        set_os_secret(key, value)
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        delete_os_secret(key)
    }
}

#[cfg(target_os = "macos")]
const MAC_SERVICE: &str = "com.switchinput.sync";

#[cfg(target_os = "macos")]
fn validate_macos_account_key(key: &str) -> Result<(), String> {
    if key.is_empty()
        || key
            .chars()
            .any(|ch| matches!(ch, '"' | '\\' | '\r' | '\n' | '\0'))
    {
        return Err("Invalid macOS Keychain account key".to_owned());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(target_os = "macos")]
fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for pair in raw.chunks_exact(2) {
        let text = std::str::from_utf8(pair).ok()?;
        let byte = u8::from_str_radix(text, 16).ok()?;
        bytes.push(byte);
    }
    Some(bytes)
}

#[cfg(target_os = "macos")]
fn parse_macos_security_password_output(stderr: &str) -> Option<String> {
    for line in stderr.lines() {
        let Some(rest) = line.strip_prefix("password: ") else {
            continue;
        };
        if let Some(hex_rest) = rest.strip_prefix("0x") {
            let hex = hex_rest.split_whitespace().next()?;
            let bytes = decode_hex(hex)?;
            let decoded = String::from_utf8(bytes)
                .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
            return (!decoded.is_empty()).then_some(decoded);
        }
        if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
            let value = &rest[1..rest.len() - 1];
            return (!value.is_empty()).then(|| value.to_owned());
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn get_os_secret(key: &str) -> Result<Option<String>, String> {
    validate_macos_account_key(key)?;
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", MAC_SERVICE, "-a", key, "-g"])
        .output()
        .map_err(|err| format!("Failed to query macOS Keychain: {err}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(parse_macos_security_password_output(&stderr))
}

#[cfg(target_os = "macos")]
fn set_os_secret(key: &str, value: &str) -> Result<(), String> {
    validate_macos_account_key(key)?;
    let command_line = if value.is_empty() {
        format!("add-generic-password -U -s \"{MAC_SERVICE}\" -a \"{key}\" -w \"\"\n")
    } else {
        format!(
            "add-generic-password -U -s \"{MAC_SERVICE}\" -a \"{key}\" -X {}\n",
            encode_hex(value.as_bytes())
        )
    };
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Failed to save macOS Keychain secret: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(command_line.as_bytes())
            .map_err(|err| format!("Failed to send macOS Keychain secret: {err}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("Failed to save macOS Keychain secret: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Failed to save macOS Keychain secret: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
fn delete_os_secret(key: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", MAC_SERVICE, "-a", key])
        .output()
        .map_err(|err| format!("Failed to delete macOS Keychain secret: {err}"))?;
    if output.status.success() || !get_os_secret(key)?.map(|_| ()).is_some() {
        Ok(())
    } else {
        Err(format!(
            "Failed to delete macOS Keychain secret: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(target_os = "windows")]
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn target_name(key: &str) -> Vec<u16> {
    wide(&format!("SwitchInput/sync/{key}"))
}

#[cfg(target_os = "windows")]
fn get_os_secret(key: &str) -> Result<Option<String>, String> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    let target = target_name(key);
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe {
        CredReadW(
            target.as_ptr(),
            CRED_TYPE_GENERIC,
            0,
            &mut credential as *mut *mut CREDENTIALW,
        )
    };
    if ok == 0 || credential.is_null() {
        return Ok(None);
    }
    let result = unsafe {
        let cred = &*credential;
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            Ok(None)
        } else {
            let bytes = std::slice::from_raw_parts(
                cred.CredentialBlob,
                cred.CredentialBlobSize as usize,
            );
            let value = String::from_utf8_lossy(bytes).into_owned();
            Ok((!value.is_empty()).then_some(value))
        }
    };
    unsafe { CredFree(credential as *const _) };
    result
}

#[cfg(target_os = "windows")]
fn set_os_secret(key: &str, value: &str) -> Result<(), String> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
    };
    let mut target = target_name(key);
    let mut username = wide("SwitchInput");
    let mut blob = value.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        Comment: std::ptr::null_mut(),
        LastWritten: Default::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: username.as_mut_ptr(),
    };
    let ok = unsafe { CredWriteW(&credential, 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(format!(
            "Failed to save Windows Credential Manager secret: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
fn delete_os_secret(key: &str) -> Result<(), String> {
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
    let target = target_name(key);
    let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok != 0 || get_os_secret(key)?.is_none() {
        Ok(())
    } else {
        Err(format!(
            "Failed to delete Windows Credential Manager secret: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use std::fs;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use std::path::PathBuf;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use serde::{Deserialize, Serialize};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[derive(Debug, Default, Serialize, Deserialize)]
struct FallbackSecrets {
    #[serde(default)]
    values: BTreeMap<String, String>,
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn fallback_secret_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("SwitchInput")
        .join("secrets.json")
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn read_fallback_secrets() -> Result<FallbackSecrets, String> {
    let path = fallback_secret_path();
    if !path.exists() {
        return Ok(FallbackSecrets::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("Failed to read secrets file: {err}"))?;
    serde_json::from_str(&raw).map_err(|err| format!("Failed to parse secrets file: {err}"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn write_fallback_secrets(values: &FallbackSecrets) -> Result<(), String> {
    let path = fallback_secret_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create secrets directory: {err}"))?;
    }
    let payload = serde_json::to_string_pretty(values)
        .map_err(|err| format!("Failed to serialize secrets: {err}"))?;
    fs::write(&path, payload).map_err(|err| format!("Failed to write secrets file: {err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("Failed to secure secrets file: {err}"))?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn get_os_secret(key: &str) -> Result<Option<String>, String> {
    Ok(read_fallback_secrets()?.values.get(key).cloned())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn set_os_secret(key: &str, value: &str) -> Result<(), String> {
    let mut secrets = read_fallback_secrets()?;
    secrets.values.insert(key.to_owned(), value.to_owned());
    write_fallback_secrets(&secrets)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(dead_code)]
fn delete_os_secret(key: &str) -> Result<(), String> {
    let mut secrets = read_fallback_secrets()?;
    secrets.values.remove(key);
    write_fallback_secrets(&secrets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_tracks_secrets_and_presence() {
        let store = MemorySecretStore::new();
        assert_eq!(store.get(SECRET_KEY_GITHUB).unwrap(), None);
        store.set(SECRET_KEY_GITHUB, "secret").unwrap();
        assert_eq!(store.get(SECRET_KEY_GITHUB).unwrap().as_deref(), Some("secret"));
        let presence = store.presence();
        assert!(presence.github);
        assert!(!presence.webdav);
        store.delete(SECRET_KEY_GITHUB).unwrap();
        assert_eq!(store.get(SECRET_KEY_GITHUB).unwrap(), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_security_password_output_parses_plain_hex_and_utf8() {
        assert_eq!(
            parse_macos_security_password_output("keychain: \"login\"\npassword: \"simple-token\""),
            Some("simple-token".to_owned())
        );
        assert_eq!(
            parse_macos_security_password_output(
                "password: \"0123456789abcdef0123456789abcdef\""
            ),
            Some("0123456789abcdef0123456789abcdef".to_owned())
        );
        assert_eq!(
            parse_macos_security_password_output("password: \"abc\"def\"ghi\""),
            Some("abc\"def\"ghi".to_owned())
        );
        assert_eq!(
            parse_macos_security_password_output(
                "password: 0xE5AF86E7A0812D313233  \"\\345\\257\\206\\347\\240\\201-123\""
            ),
            Some("密码-123".to_owned())
        );
        assert_eq!(parse_macos_security_password_output("password: \"\""), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_os_secret_roundtrip_does_not_expose_secret_in_argv() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::thread;

        struct CleanupGuard(String);
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                let _ = delete_os_secret(&self.0);
            }
        }

        let account = format!("switchinput_test_c4_{}", std::process::id());
        let _guard = CleanupGuard(account.clone());
        let store = OsSecretStore::new();
        let probe_secret = "SWITCHINPUT_TEST_SECRET_ARGV_GUARD_9f8e7d6c";

        let stop = Arc::new(AtomicBool::new(false));
        let leaked = Arc::new(Mutex::new(None::<String>));
        let stop_watch = Arc::clone(&stop);
        let leaked_watch = Arc::clone(&leaked);
        let account_watch = account.clone();
        let watcher = thread::spawn(move || {
            while !stop_watch.load(Ordering::Relaxed) {
                if let Ok(output) = Command::new("/bin/ps")
                    .args(["-axo", "pid,command"])
                    .output()
                {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    for line in stdout.lines() {
                        if line.contains("/usr/bin/security")
                            && (line.contains(probe_secret) || line.contains(&account_watch))
                        {
                            if let Ok(mut slot) = leaked_watch.lock()
                                && slot.is_none()
                            {
                                *slot = Some(line.trim().to_owned());
                            }
                            stop_watch.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
            }
        });

        for _ in 0..8 {
            store
                .set(&account, probe_secret)
                .expect("save macOS secret via stdin");
        }
        stop.store(true, Ordering::Relaxed);
        let _ = watcher.join();
        assert_eq!(
            leaked.lock().unwrap().clone(),
            None,
            "secret or account must not appear in security process argv"
        );
        assert_eq!(store.get(&account).unwrap().as_deref(), Some(probe_secret));

        for sample in [
            "0123456789abcdef0123456789abcdef",
            "ghp_AbC!@# ?=&/+\"'\\",
            "密码-测试-123",
        ] {
            store.set(&account, sample).expect("save sample secret");
            assert_eq!(store.get(&account).unwrap().as_deref(), Some(sample));
        }
    }
}
