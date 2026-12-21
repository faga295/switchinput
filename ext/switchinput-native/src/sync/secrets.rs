use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::process::Command;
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
fn get_os_secret(key: &str) -> Result<Option<String>, String> {
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", MAC_SERVICE, "-a", key, "-w"])
        .output()
        .map_err(|err| format!("Failed to query macOS Keychain: {err}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim_end().to_owned();
    Ok((!value.is_empty()).then_some(value))
}

#[cfg(target_os = "macos")]
fn set_os_secret(key: &str, value: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            MAC_SERVICE,
            "-a",
            key,
            "-w",
            value,
        ])
        .output()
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
}
