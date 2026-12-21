use std::fs;
use std::path::PathBuf;

use crate::model::PersistedConfig;

#[derive(Debug, Clone)]
pub struct ConfigStorage {
    path: PathBuf,
}

impl ConfigStorage {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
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

    pub fn save(&self, config: &PersistedConfig) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("Failed to create config directory: {err}"))?;
        }
        let payload = serde_json::to_string_pretty(config)
            .map_err(|err| format!("Failed to serialize config: {err}"))?;
        let tmp_path = self.path.with_extension("json.tmp");
        fs::write(&tmp_path, payload)
            .map_err(|err| format!("Failed to write temporary config file: {err}"))?;
        fs::rename(&tmp_path, &self.path)
            .map_err(|err| format!("Failed to replace config file: {err}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppEntry, CHAR_WINDOW_CAPACITY, InputCharStats};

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
        let mut stats = InputCharStats::default();
        stats.record_chars("com.apple.keylayout.ABC", 9, 1_700_000_000_000);
        stats.last_seen_ms = 1_700_000_000_000;
        cfg.stats.insert("com.microsoft.VSCode".into(), stats);

        storage.save(&cfg).expect("save should succeed");
        let (loaded, warning) = storage.load();
        assert!(warning.is_none());
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.version, 2);
        assert!(loaded.stats["com.microsoft.VSCode"].total <= CHAR_WINDOW_CAPACITY);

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
        assert_eq!(loaded.version, 2);
        assert_eq!(loaded.apps.len(), 1);
        assert_eq!(loaded.apps["com.microsoft.VSCode"].use_count, 42);
        assert_eq!(
            loaded.rules.get("com.microsoft.VSCode").map(String::as_str),
            Some("com.apple.keylayout.ABC")
        );
        assert!(loaded.stats.is_empty());

        let _ = fs::remove_file(path);
    }
}
