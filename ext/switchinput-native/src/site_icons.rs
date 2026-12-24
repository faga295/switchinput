//! Local disk cache for browser-supplied site favicon PNGs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::model::canonicalize_site_host;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MIN_PNG_BYTES: usize = 8;
const MAX_PNG_BYTES: usize = 32 * 1024;
const MAX_INLINE_PNG_BYTES: usize = 128 * 1024;
const DATA_URI_PREFIX: &str = "data:image/png;base64,";
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

pub fn save_site_icon_png(
    cache_dir: &Path,
    host: &str,
    png_base64: &str,
) -> Result<String, String> {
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

    std::fs::create_dir_all(cache_dir).map_err(|err| {
        format!(
            "Failed to create site icon cache directory {}: {err}",
            cache_dir.display()
        )
    })?;

    let dest_path = site_icon_path(cache_dir, &canonical_host);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_dir.join(format!(
        ".{}-{}-{seq}.tmp",
        dest_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("icon"),
        std::process::id()
    ));

    if let Err(err) = std::fs::write(&tmp_path, &decoded) {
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

    Ok(format!("file://{}", dest_path.display()))
}

pub fn load_cached_site_icon_uri(cache_dir: &Path, canonical_host: &str) -> Option<String> {
    let path = site_icon_path(cache_dir, canonical_host);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.is_file() && meta.len() > 0 {
        Some(format!("file://{}", path.display()))
    } else {
        None
    }
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    if rest.is_empty() {
        return None;
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(PathBuf::from(&rest[1..]));
    }
    Some(PathBuf::from(rest))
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
}
