//! Local disk cache for browser-supplied site favicon PNGs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::model::canonicalize_site_host;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MIN_PNG_BYTES: usize = 8;
const MAX_PNG_BYTES: usize = 32 * 1024;
const MAX_INLINE_PNG_BYTES: usize = 128 * 1024;
const DATA_URI_PREFIX: &str = "data:image/png;base64,";
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct SiteIconStore {
    cache_dir: PathBuf,
    io_lock: Arc<Mutex<()>>,
}

impl SiteIconStore {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            io_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn default_location() -> Self {
        Self::new(default_site_icon_cache_dir())
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn remove_site_icon_file(cache_dir: &Path, canonical_host: &str) {
        let path = site_icon_path(cache_dir, canonical_host);
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            let _ = err;
        }
    }

    pub fn preload_and_prune(&self, engine: &mut crate::engine::SwitchEngine) {
        let _io_guard = self.io_lock.lock().unwrap_or_else(|poison| poison.into_inner());
        engine.preload_site_icons_from_dir(&self.cache_dir);
        prune_unreferenced_site_icons(&self.cache_dir, &engine.persisted_site_hosts());
    }

    pub fn reconcile(
        &self,
        engine: &Arc<Mutex<crate::engine::SwitchEngine>>,
        preserve_removed_in_memory: bool,
    ) {
        let _io_guard = self.io_lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let (promotable, removed_entries) = match engine.lock() {
            Ok(engine) => {
                let promotable = engine.promotable_ephemeral_site_icons();
                let initial_keep = engine.persisted_site_hosts();
                let removed_entries = if preserve_removed_in_memory {
                    engine.unreferenced_site_icon_uris(&initial_keep)
                } else {
                    Vec::new()
                };
                (promotable, removed_entries)
            }
            Err(_) => return,
        };

        let mut promoted = Vec::new();
        for (host, data_uri) in promotable {
            if let Ok(file_uri) = save_site_icon_png(&self.cache_dir, &host, &data_uri) {
                promoted.push((host, file_uri));
            }
        }
        let mut downgraded = Vec::new();
        for (host, uri) in removed_entries {
            if let Some(data_uri) = inline_local_png_data_uri(Some(&uri)) {
                downgraded.push((host, data_uri));
            }
        }

        let keep_hosts = match engine.lock() {
            Ok(mut engine) => {
                let keep_hosts = engine.persisted_site_hosts();
                for (host, file_uri) in promoted {
                    if keep_hosts.contains(&host) {
                        engine.set_site_icon_uri(&host, file_uri);
                    }
                }
                engine.prune_unreferenced_site_icon_uris(&keep_hosts);
                for (host, data_uri) in downgraded {
                    if !keep_hosts.contains(&host) {
                        engine.set_ephemeral_site_icon_uri(&host, data_uri);
                    }
                }
                keep_hosts
            }
            Err(_) => return,
        };

        prune_unreferenced_site_icons(&self.cache_dir, &keep_hosts);
    }

    pub fn cache_site_icon(
        &self,
        engine: &Arc<Mutex<crate::engine::SwitchEngine>>,
        host: &str,
        png_base64: &str,
    ) -> Result<(), String> {
        let (canonical_host, png_bytes) = validate_and_decode_site_icon_png(host, png_base64)?;
        let _io_guard = self.io_lock.lock().unwrap_or_else(|poison| poison.into_inner());
        {
            let mut locked = engine
                .lock()
                .map_err(|_| "Engine lock unavailable".to_owned())?;
            if !locked.is_persisted_site(&canonical_host) {
                locked.set_ephemeral_site_icon_uri(
                    &canonical_host,
                    encode_site_icon_data_uri(&png_bytes),
                );
                return Ok(());
            }
        }
        let file_uri = save_site_icon_bytes(&self.cache_dir, &canonical_host, &png_bytes)?;
        let mut locked = match engine.lock() {
            Ok(guard) => guard,
            Err(_) => {
                Self::remove_site_icon_file(&self.cache_dir, &canonical_host);
                return Err("Engine lock unavailable".to_owned());
            }
        };
        if locked.is_persisted_site(&canonical_host) {
            locked.set_site_icon_uri(&canonical_host, file_uri);
            return Ok(());
        }
        locked.set_ephemeral_site_icon_uri(&canonical_host, encode_site_icon_data_uri(&png_bytes));
        drop(locked);
        Self::remove_site_icon_file(&self.cache_dir, &canonical_host);
        Ok(())
    }
}

pub fn default_site_icon_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("SwitchInput")
        .join("site-icons")
}

pub fn site_icon_path(cache_dir: &Path, canonical_host: &str) -> PathBuf {
    let hash = fnv1a_64(canonical_host.as_bytes());
    cache_dir.join(format!("{hash:016x}.png"))
}

pub fn validate_and_decode_site_icon_png(
    host: &str,
    png_base64: &str,
) -> Result<(String, Vec<u8>), String> {
    let canonical_host =
        canonicalize_site_host(host).ok_or_else(|| "Invalid site host".to_owned())?;
    let trimmed = png_base64.trim();
    let encoded = if trimmed
        .get(..DATA_URI_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(DATA_URI_PREFIX))
    {
        &trimmed[DATA_URI_PREFIX.len()..]
    } else {
        trimmed
    };
    let decoded = STANDARD
        .decode(encoded.trim())
        .map_err(|err| format!("Invalid PNG base64: {err}"))?;
    if !(MIN_PNG_BYTES..=MAX_PNG_BYTES).contains(&decoded.len()) {
        return Err(format!(
            "PNG icon size {} bytes out of range ({MIN_PNG_BYTES}..={MAX_PNG_BYTES})",
            decoded.len()
        ));
    }
    if decoded[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err("Icon payload is not a valid PNG".to_owned());
    }
    Ok((canonical_host, decoded))
}

pub fn encode_site_icon_data_uri(png_bytes: &[u8]) -> String {
    format!("{DATA_URI_PREFIX}{}", STANDARD.encode(png_bytes))
}

pub fn save_site_icon_bytes(
    cache_dir: &Path,
    canonical_host: &str,
    png_bytes: &[u8],
) -> Result<String, String> {
    std::fs::create_dir_all(cache_dir).map_err(|err| {
        format!(
            "Failed to create site icon cache directory {}: {err}",
            cache_dir.display()
        )
    })?;

    let dest_path = site_icon_path(cache_dir, canonical_host);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_dir.join(format!(
        ".{}-{}-{seq}.tmp",
        dest_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("icon"),
        std::process::id()
    ));

    if let Err(err) = std::fs::write(&tmp_path, png_bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to write temporary site icon {}: {err}",
            tmp_path.display()
        ));
    }
    if let Err(err) = std::fs::rename(&tmp_path, &dest_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to finalize site icon {}: {err}",
            dest_path.display()
        ));
    }

    Ok(path_to_file_uri(&dest_path))
}

pub fn save_site_icon_png(
    cache_dir: &Path,
    host: &str,
    png_base64: &str,
) -> Result<String, String> {
    let (canonical_host, decoded) = validate_and_decode_site_icon_png(host, png_base64)?;
    save_site_icon_bytes(cache_dir, &canonical_host, &decoded)
}

pub fn prune_unreferenced_site_icons(cache_dir: &Path, keep_hosts: &BTreeSet<String>) -> usize {
    if !cache_dir.exists() {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return 0;
    };
    let allowed: BTreeSet<String> = keep_hosts
        .iter()
        .filter_map(|host| canonicalize_site_host(host))
        .map(|host| format!("{:016x}.png", fnv1a_64(host.as_bytes())))
        .collect();
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let is_png = Path::new(name_str)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
        if is_png && !allowed.contains(name_str) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn load_cached_site_icon_uri(cache_dir: &Path, canonical_host: &str) -> Option<String> {
    let path = site_icon_path(cache_dir, canonical_host);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.is_file() && meta.len() > 0 {
        Some(path_to_file_uri(&path))
    } else {
        None
    }
}

fn is_uri_path_unencoded(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b':' | b'-' | b'_' | b'.' | b'~' | b'@')
}

fn percent_encode_uri_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if is_uri_path_unencoded(byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_uri_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex_value(bytes[idx + 1]), hex_value(bytes[idx + 2]))
        {
            out.push((high << 4) | low);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn path_to_file_uri_str(raw_path: &str) -> String {
    let stripped = if let Some(rest) = raw_path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw_path.strip_prefix("//?/UNC/"))
    {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw_path
        .strip_prefix(r"\\?\")
        .or_else(|| raw_path.strip_prefix("//?/"))
    {
        rest.to_owned()
    } else {
        raw_path.to_owned()
    };
    let slashed = stripped.replace('\\', "/");
    let (prefix, remainder) = if let Some(unc_rest) = slashed.strip_prefix("//") {
        ("file://", unc_rest)
    } else if let Some(abs_rest) = slashed.strip_prefix('/') {
        ("file:///", abs_rest)
    } else {
        ("file:///", slashed.as_str())
    };
    format!("{prefix}{}", percent_encode_uri_path(remainder))
}

pub(crate) fn path_to_file_uri(path: &Path) -> String {
    path_to_file_uri_str(&path.to_string_lossy())
}

pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    if !uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        return None;
    }
    let rest = &uri[7..];
    if rest.is_empty() {
        return None;
    }
    let rest = if rest
        .get(.."localhost/".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("localhost/"))
    {
        &rest["localhost".len()..]
    } else {
        rest
    };
    if rest.starts_with('/') {
        let decoded = percent_decode_uri_path(rest)?;
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return Some(PathBuf::from(&decoded[1..]));
        }
        return Some(PathBuf::from(decoded));
    }
    let decoded = percent_decode_uri_path(rest)?;
    Some(PathBuf::from(format!("//{decoded}")))
}

/// Converts a local cached `file://` PNG URI into a `data:image/png;base64,...` URI
/// for browser extension popups that cannot load `file://` URLs directly.
pub fn inline_local_png_data_uri(icon_uri: Option<&str>) -> Option<String> {
    let trimmed = icon_uri?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .get(.."data:image/".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:image/"))
    {
        return Some(trimmed.to_owned());
    }
    let path = file_uri_to_path(trimmed)?;
    let meta = std::fs::metadata(&path).ok()?;
    let len = usize::try_from(meta.len()).ok()?;
    if !meta.is_file() || !(MIN_PNG_BYTES..=MAX_INLINE_PNG_BYTES).contains(&len) {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if !(MIN_PNG_BYTES..=MAX_INLINE_PNG_BYTES).contains(&bytes.len())
        || bytes[..PNG_MAGIC.len()] != PNG_MAGIC
    {
        return None;
    }
    Some(format!("{DATA_URI_PREFIX}{}", STANDARD.encode(bytes)))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3u64);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_cache_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        std::env::temp_dir().join(format!("si-icons-{label}-{}-{unique}", std::process::id()))
    }

    #[test]
    fn saves_loads_and_validates_png_icons() {
        let dir = temp_cache_dir("valid");
        let _ = std::fs::remove_dir_all(&dir);

        let valid_png = [PNG_MAGIC.as_slice(), b"IHDRdata"].concat();
        let b64 = STANDARD.encode(&valid_png);
        let uri = save_site_icon_png(&dir, "WWW.Feishu.CN", &b64).expect("save raw png");
        assert!(uri.starts_with("file://"));
        assert_eq!(
            load_cached_site_icon_uri(&dir, "feishu.cn").as_deref(),
            Some(uri.as_str())
        );

        let data_uri = format!("data:image/png;base64,{b64}");
        let uri2 = save_site_icon_png(&dir, "github.com", &data_uri).expect("save data uri png");
        assert_eq!(
            load_cached_site_icon_uri(&dir, "github.com").as_deref(),
            Some(uri2.as_str())
        );
        assert_eq!(load_cached_site_icon_uri(&dir, "missing.example"), None);

        assert!(save_site_icon_png(&dir, "   ", &b64).is_err());
        assert!(save_site_icon_png(&dir, "feishu.cn", "not-base64!!!").is_err());
        assert!(save_site_icon_png(&dir, "feishu.cn", &STANDARD.encode(b"tiny")).is_err());
        assert!(save_site_icon_png(&dir, "feishu.cn", &STANDARD.encode(b"GIF89a1234")).is_err());

        let mut oversized = PNG_MAGIC.to_vec();
        oversized.resize(MAX_PNG_BYTES + 1, 0);
        assert!(save_site_icon_png(&dir, "feishu.cn", &STANDARD.encode(oversized)).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inlines_local_png_file_uris_and_passes_through_data_uris() {
        let dir = temp_cache_dir("inline");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let png_path = dir.join("pinyin@2x.png");
        let payload = [PNG_MAGIC.as_slice(), b"test-png-data"].concat();
        std::fs::write(&png_path, &payload).expect("write png");

        let file_uri = format!("file://{}", png_path.display());
        let expected = format!("{DATA_URI_PREFIX}{}", STANDARD.encode(&payload));
        assert_eq!(
            inline_local_png_data_uri(Some(&file_uri)).as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            inline_local_png_data_uri(Some(&expected)).as_deref(),
            Some(expected.as_str())
        );

        let invalid_path = dir.join("bad.png");
        std::fs::write(&invalid_path, b"GIF89a123456").expect("write invalid");
        let invalid_uri = format!("file://{}", invalid_path.display());
        assert_eq!(inline_local_png_data_uri(Some(&invalid_uri)), None);
        assert_eq!(
            inline_local_png_data_uri(Some("file:///nonexistent/switchinput.png")),
            None
        );
        assert_eq!(
            inline_local_png_data_uri(Some("https://example.com/icon.png")),
            None
        );
        assert_eq!(inline_local_png_data_uri(None), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c7_encodes_rfc8089_windows_uri_and_decodes_percent_encoded_paths() {
        assert_eq!(
            path_to_file_uri_str(r"C:\Users\my user\AppData\Local\SwitchInput\site-icons\abcd.png"),
            "file:///C:/Users/my%20user/AppData/Local/SwitchInput/site-icons/abcd.png"
        );

        let dir = temp_cache_dir("percent").join("my user 中文");
        std::fs::create_dir_all(&dir).expect("create spaced unicode dir");
        let payload = [PNG_MAGIC.as_slice(), b"encoded-body"].concat();
        let saved_uri =
            save_site_icon_png(&dir, "feishu.cn", &STANDARD.encode(&payload)).expect("save");
        assert!(saved_uri.contains("my%20user%20%E4%B8%AD%E6%96%87"));
        let expected = format!("{DATA_URI_PREFIX}{}", STANDARD.encode(&payload));
        assert_eq!(
            inline_local_png_data_uri(Some(&saved_uri)).as_deref(),
            Some(expected.as_str())
        );

        let png_path = dir.join("pinyin@2x.png");
        std::fs::write(&png_path, &payload).expect("write pinyin");
        let uri = path_to_file_uri(&png_path);
        assert!(uri.ends_with("/pinyin@2x.png"));
        assert_eq!(
            inline_local_png_data_uri(Some(&uri)).as_deref(),
            Some(expected.as_str())
        );

        let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
    }

    #[test]
    fn rfc8089_file_uri_codec_round_trips_unc_verbatim_and_localhost() {
        let unc = r"\\server\share\icon.png";
        let unc_uri = path_to_file_uri_str(unc);
        assert_eq!(unc_uri, "file://server/share/icon.png");
        assert_eq!(
            file_uri_to_path(&unc_uri),
            Some(PathBuf::from("//server/share/icon.png"))
        );

        let verbatim_unc = r"\\?\UNC\server\share\my icon.png";
        let verbatim_unc_uri = path_to_file_uri_str(verbatim_unc);
        assert_eq!(verbatim_unc_uri, "file://server/share/my%20icon.png");
        assert_eq!(
            file_uri_to_path(&verbatim_unc_uri),
            Some(PathBuf::from("//server/share/my icon.png"))
        );

        let verbatim_drive = r"\\?\C:\Users\my user\a.png";
        let verbatim_drive_uri = path_to_file_uri_str(verbatim_drive);
        assert_eq!(verbatim_drive_uri, "file:///C:/Users/my%20user/a.png");
        assert_eq!(
            file_uri_to_path(&verbatim_drive_uri),
            Some(PathBuf::from("C:/Users/my user/a.png"))
        );

        assert_eq!(
            file_uri_to_path("file://localhost/tmp/a%20b.png"),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        assert_eq!(
            file_uri_to_path("FILE://localhost/tmp/a%20b.png"),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        assert_eq!(file_uri_to_path("file://"), None);
        assert_eq!(file_uri_to_path("https://example.com/a.png"), None);
    }

    #[test]
    fn prune_unreferenced_site_icons_removes_only_orphan_pngs() {
        let dir = temp_cache_dir("prune");
        assert_eq!(prune_unreferenced_site_icons(&dir, &BTreeSet::new()), 0);

        let payload = [PNG_MAGIC.as_slice(), b"prune-data"].concat();
        let b64 = STANDARD.encode(&payload);
        save_site_icon_png(&dir, "github.com", &b64).expect("save keep");
        save_site_icon_png(&dir, "bank.example.com", &b64).expect("save orphan");
        std::fs::write(dir.join("notes.txt"), b"keep").expect("write txt");

        let mut keep = BTreeSet::new();
        keep.insert("WWW.github.com".to_owned());

        let removed = prune_unreferenced_site_icons(&dir, &keep);
        assert_eq!(removed, 1);
        assert!(load_cached_site_icon_uri(&dir, "github.com").is_some());
        assert!(load_cached_site_icon_uri(&dir, "bank.example.com").is_none());
        assert!(dir.join("notes.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
