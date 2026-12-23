use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::model::PersistedConfig;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct ConfigStorage {
    path: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl ConfigStorage {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn default_location() -> Self {
        if let Ok(override_path) = std::env::var("SWITCHINPUT_CONFIG_PATH") {
            let trimmed = override_path.trim();
            if !trimmed.is_empty() {
                return Self::new(PathBuf::from(trimmed));
            }
        }
        let base = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
        Self::new(base.join("SwitchInput").join("config.json"))
    }

    pub fn load(&self) -> (PersistedConfig, Option<String>) {
        if !self.path.exists() {
            return (PersistedConfig::default(), None);
        }
        match fs::read_to_string(&self.path) {
            Ok(content) => match serde_json::from_str::<PersistedConfig>(&content) {
                Ok(mut config) => {
                    config.normalize();
                    (config, None)
                }
                Err(err) => (
                    PersistedConfig::default(),
                    Some(format!(
                        "Failed to parse config file; using defaults: {err}"
                    )),
                ),
            },
            Err(err) => (
                PersistedConfig::default(),
                Some(format!("Failed to read config file: {err}")),
            ),
        }
    }

    #[allow(dead_code)]
    pub fn save(&self, config: &PersistedConfig) -> Result<(), String> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_config_locked(config)
    }

    pub fn save_with<F>(&self, capture: F) -> Result<(), String>
    where
        F: FnOnce() -> Option<PersistedConfig>,
    {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(config) = capture() else {
            return Ok(());
        };
        self.write_config_locked(&config)
    }

    fn write_config_locked(&self, config: &PersistedConfig) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("Failed to create config directory: {err}"))?;
        }
        let payload = serde_json::to_string_pretty(config)
            .map_err(|err| format!("Failed to serialize config: {err}"))?;
        let file_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config.json");
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
        let tmp_path = match self.path.parent() {
            Some(parent) => parent.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };
        if let Err(err) = fs::write(&tmp_path, payload) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to write temporary config file: {err}"));
        }
        if let Err(err) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to replace config file: {err}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AppEntry, CONFIG_VERSION, InputPreferenceStats, PREFERENCE_WINDOW_CAPACITY,
    };

    fn temp_config_path(suffix: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("switchinput-test-{suffix}-{unique}.json"))
    }

    #[test]
    fn saves_and_loads_config_roundtrip() {
        let path = temp_config_path("roundtrip");
        let storage = ConfigStorage::new(path.clone());

        let mut cfg = PersistedConfig::default();
        cfg.enabled = false;
        cfg.apps.insert(
            "com.microsoft.VSCode".into(),
            AppEntry {
                id: "com.microsoft.VSCode".into(),
                name: "Visual Studio Code".into(),
                use_count: 120,
                last_used_ms: 1_700_000_000_000,
                icon_uri: Some("file:///tmp/vscode@2x.png".into()),
                is_running: false,
            },
        );
        cfg.rules
            .insert("com.microsoft.VSCode".into(), "com.apple.keylayout.ABC".into());
        let mut stats = InputPreferenceStats::default();
        stats.record_preferences("com.apple.keylayout.ABC", 9, true, 1_700_000_000_000);
        stats.last_seen_ms = 1_700_000_000_000;
        cfg.stats.insert("com.microsoft.VSCode".into(), stats);

        storage.save(&cfg).expect("save should succeed");
        let (loaded, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.version, CONFIG_VERSION);
        assert!(loaded.stats["com.microsoft.VSCode"].total <= PREFERENCE_WINDOW_CAPACITY);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn recovers_gracefully_from_corrupted_json() {
        let path = temp_config_path("corrupt");
        fs::write(&path, "{ invalid json").expect("write corrupt fixture");
        let storage = ConfigStorage::new(path.clone());

        let (loaded, warning) = storage.load();
        assert!(warning.is_some());
        assert_eq!(loaded, PersistedConfig::default());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn loads_legacy_app_entries_without_usage_fields() {
        let path = temp_config_path("legacy");
        fs::write(
            &path,
            r#"{
  "version": 1,
  "enabled": true,
  "apps": {
    "com.microsoft.VSCode": {
      "id": "com.microsoft.VSCode",
      "name": "VS Code"
    }
  },
  "rules": {},
  "stats": {}
}"#,
        )
        .expect("write legacy fixture");
        let storage = ConfigStorage::new(path.clone());

        let (loaded, warning) = storage.load();
        assert!(warning.is_none());
        let entry = loaded.apps.get("com.microsoft.VSCode").expect("legacy app");
        assert_eq!(entry.use_count, 0);
        assert_eq!(entry.last_used_ms, 0);
        assert_eq!(entry.icon_uri, None);
        assert!(!entry.is_running);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn loads_legacy_first_input_counts_without_mixing_into_char_stats() {
        let path = temp_config_path("legacy-stats");
        fs::write(
            &path,
            r#"{
  "version": 1,
  "enabled": true,
  "apps": {
    "com.microsoft.VSCode": {
      "id": "com.microsoft.VSCode",
      "name": "VS Code",
      "use_count": 42,
      "last_used_ms": 1700000000000
    }
  },
  "rules": {
    "com.microsoft.VSCode": "com.apple.keylayout.ABC"
  },
  "stats": {
    "com.microsoft.VSCode": {
      "counts": {
        "com.apple.inputmethod.SCIM.ITABC": 9
      },
      "total": 9,
      "last_seen_ms": 1700000000100
    }
  }
}"#,
        )
        .expect("write legacy v1 fixture");
        let storage = ConfigStorage::new(path.clone());

        let (loaded, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(loaded.version, CONFIG_VERSION);
        assert_eq!(loaded.apps.len(), 1);
        assert_eq!(loaded.apps["com.microsoft.VSCode"].use_count, 42);
        assert_eq!(
            loaded.rules.get("com.microsoft.VSCode").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert!(loaded.stats.is_empty());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn loads_legacy_v2_char_runs_without_mixing_into_preference_stats() {
        let path = temp_config_path("legacy-v2-stats");
        fs::write(
            &path,
            r#"{
  "version": 2,
  "enabled": true,
  "apps": {
    "com.microsoft.VSCode": {
      "id": "com.microsoft.VSCode",
      "name": "VS Code",
      "use_count": 10,
      "last_used_ms": 1700000000000
    }
  },
  "rules": {
    "com.microsoft.VSCode": "com.apple.keylayout.ABC"
  },
  "stats": {
    "com.microsoft.VSCode": {
      "runs": [
        { "input_id": "com.apple.inputmethod.SCIM.ITABC", "count": 40 }
      ],
      "total": 40,
      "last_seen_ms": 1700000000100
    }
  }
}"#,
        )
        .expect("write legacy v2 fixture");
        let storage = ConfigStorage::new(path.clone());

        let (loaded, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(loaded.version, CONFIG_VERSION);
        assert_eq!(loaded.apps["com.microsoft.VSCode"].use_count, 10);
        assert_eq!(
            loaded.rules.get("com.microsoft.VSCode").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert!(loaded.stats.is_empty());

        let _ = fs::remove_file(path);
    }

    #[test]
    fn concurrent_saves_succeed_without_corrupting_config_or_leaving_temp_files() {
        let dir = std::env::temp_dir().join(format!(
            "switchinput-storage-race-{}-{}",
            std::process::id(),
            NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("config.json");
        let storage_shared = ConfigStorage::new(path.clone());
        let storage_cloned = storage_shared.clone();
        let storage_separate = ConfigStorage::new(path.clone());

        let mut cfg_a = PersistedConfig::default();
        for index in 0..50 {
            cfg_a.rules.insert(
                format!("com.example.app{index}"),
                "com.apple.keylayout.ABC".into(),
            );
        }
        let mut cfg_b = PersistedConfig::default();
        cfg_b.rules.insert(
            "com.tencent.xinWeChat".into(),
            "com.apple.inputmethod.SCIM.ITABC".into(),
        );

        let t1 = std::thread::spawn(move || {
            for _ in 0..120 {
                storage_shared.save(&cfg_a).expect("shared save A");
            }
        });
        let cfg_b_cloned = cfg_b.clone();
        let t2 = std::thread::spawn(move || {
            for _ in 0..120 {
                storage_cloned.save(&cfg_b_cloned).expect("cloned save B");
            }
        });
        let t3 = std::thread::spawn(move || {
            for _ in 0..80 {
                let (_, warning) = storage_separate.load();
                assert!(warning.is_none(), "concurrent load warning: {warning:?}");
                storage_separate.save(&cfg_b).expect("separate save B");
            }
        });
        t1.join().expect("t1 join");
        t2.join().expect("t2 join");
        t3.join().expect("t3 join");

        let (loaded, warning) = ConfigStorage::new(path.clone()).load();
        assert!(warning.is_none());
        assert!(loaded.rules.len() == 50 || loaded.rules.len() == 1);

        let leftovers: Vec<String> = fs::read_dir(&dir)
            .expect("read temp dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }
}
