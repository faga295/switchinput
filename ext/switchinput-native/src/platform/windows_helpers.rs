use std::path::Path;

use crate::model::{InputSource, derive_short_label};

const FNV1A64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

const LNK_HEADER_SIZE: usize = 0x4C;
const LNK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

const LINK_FLAG_HAS_ID_LIST: u32 = 0x0001;
const LINK_FLAG_HAS_LINK_INFO: u32 = 0x0002;
const LINK_FLAG_HAS_NAME: u32 = 0x0004;
const LINK_FLAG_HAS_RELATIVE_PATH: u32 = 0x0008;
const LINK_FLAG_HAS_WORKING_DIR: u32 = 0x0010;
const LINK_FLAG_HAS_ARGUMENTS: u32 = 0x0020;
const LINK_FLAG_HAS_ICON_LOCATION: u32 = 0x0040;
const LINK_FLAG_IS_UNICODE: u32 = 0x0080;

const EXTRA_SIG_ENV_TARGET: u32 = 0xA000_0001;
const EXTRA_SIG_ICON_ENV: u32 = 0xA000_0007;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ParsedLnk {
    pub target_path: Option<String>,
    pub env_target_path: Option<String>,
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
    pub arguments: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV1A64_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV1A64_PRIME);
    }
    hash
}

pub fn canonical_windows_app_id(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_verbatim = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    let normalized = without_verbatim.replace('/', "\\").to_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

pub fn windows_path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .unwrap_or_else(|| {
            raw.strip_prefix(r"\\?\")
                .unwrap_or(raw.as_ref())
                .to_owned()
        });
    let slashed = stripped.replace('\\', "/");
    let (prefix, remainder) = if let Some(unc_rest) = slashed.strip_prefix("//") {
        ("file://", unc_rest)
    } else if let Some(abs_rest) = slashed.strip_prefix('/') {
        ("file:///", abs_rest)
    } else {
        ("file:///", slashed.as_str())
    };

    let mut uri = String::with_capacity(prefix.len() + remainder.len() + 16);
    uri.push_str(prefix);
    for byte in remainder.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'/' | b':' | b'-' | b'_' | b'.' | b'~' | b'@');
        if keep {
            uri.push(*byte as char);
        } else {
            uri.push_str(&format!("%{:02X}", byte));
        }
    }
    uri
}

pub fn parse_icon_location(raw: &str) -> Option<(String, i32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(after_open) = trimmed.strip_prefix('"') {
        if let Some(close_idx) = after_open.find('"') {
            let inside = after_open[..close_idx].trim();
            let trailing = after_open[close_idx + 1..].trim();
            if let Some(after_comma) = trailing.strip_prefix(',') {
                if let Ok(index) = after_comma.trim().parse::<i32>() {
                    return (!inside.is_empty()).then(|| (inside.to_owned(), index));
                }
            }
            if let Some((path_part, index)) = split_trailing_icon_index(inside) {
                return Some((path_part, index));
            }
            return (!inside.is_empty()).then(|| (inside.to_owned(), 0));
        }
    }

    if let Some((path_part, index)) = split_trailing_icon_index(trimmed) {
        return Some((path_part, index));
    }

    let clean = trimmed.trim_matches('"').trim();
    (!clean.is_empty()).then(|| (clean.to_owned(), 0))
}

fn split_trailing_icon_index(input: &str) -> Option<(String, i32)> {
    let comma_idx = input.rfind(',')?;
    let index_str = input[comma_idx + 1..].trim();
    let index = index_str.parse::<i32>().ok()?;
    let path_part = input[..comma_idx].trim().trim_matches('"').trim();
    if path_part.is_empty() {
        None
    } else {
        Some((path_part.to_owned(), index))
    }
}

pub fn extract_squirrel_process_start(arguments: &str) -> Option<String> {
    let lower = arguments.to_ascii_lowercase();
    let marker = "--processstart";
    let pos = lower.find(marker)?;
    let rest = arguments[pos + marker.len()..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    if rest.is_empty() {
        return None;
    }
    let value = if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"')?;
        &after_quote[..end]
    } else {
        rest.split_whitespace().next()?
    };
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn is_excluded_windows_shortcut_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    let blocked_tokens = [
        "uninstall",
        "uninst",
        "readme",
        "release notes",
        "documentation",
        "manual",
        "license",
        "website",
        "homepage",
        "help",
        "卸载",
        "帮助",
        "说明文档",
    ];
    blocked_tokens.iter().any(|token| lower.contains(token))
}

pub fn is_excluded_windows_exe(path: &str) -> bool {
    let file_name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .trim()
        .to_ascii_lowercase();
    if !file_name.ends_with(".exe") {
        return true;
    }
    let stem = file_name.trim_end_matches(".exe");
    if stem.starts_with("unins")
        || stem.starts_with("uninstall")
        || stem.starts_with("vc_redist")
        || stem.ends_with("uninstaller")
    {
        return true;
    }
    matches!(
        stem,
        "msiexec"
            | "setup"
            | "install"
            | "installer"
            | "update"
            | "updater"
            | "squirrel"
            | "textinputhost"
            | "searchhost"
            | "shellexperiencehost"
            | "startmenuexperiencehost"
            | "lockapp"
            | "ctfmon"
            | "dllhost"
            | "werfault"
            | "consent"
            | "rundll32"
    )
}

fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_i32_le(data: &[u8], offset: usize) -> Option<i32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

fn read_cstr_ansi(slice: &[u8]) -> Option<String> {
    let end = slice.iter().position(|byte| *byte == 0).unwrap_or(slice.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}

fn read_cstr_utf16(slice: &[u8]) -> Option<String> {
    let mut units = Vec::new();
    for pair in slice.chunks_exact(2) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    if units.is_empty() {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

fn read_string_data(data: &[u8], cursor: &mut usize, is_unicode: bool) -> Option<String> {
    let char_count = read_u16_le(data, *cursor)? as usize;
    *cursor = cursor.checked_add(2)?;
    let byte_len = if is_unicode {
        char_count.checked_mul(2)?
    } else {
        char_count
    };
    let slice = data.get(*cursor..cursor.checked_add(byte_len)?)?;
    *cursor += byte_len;
    if char_count == 0 {
        return Some(String::new());
    }
    if is_unicode {
        let units: Vec<u16> = slice
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    } else {
        Some(String::from_utf8_lossy(slice).into_owned())
    }
}

pub fn parse_lnk_bytes(data: &[u8]) -> Option<ParsedLnk> {
    if data.len() < LNK_HEADER_SIZE {
        return None;
    }
    if read_u32_le(data, 0)? as usize != LNK_HEADER_SIZE {
        return None;
    }
    if data.get(4..20)? != LNK_CLSID {
        return None;
    }

    let flags = read_u32_le(data, 20)?;
    let icon_index = read_i32_le(data, 56).unwrap_or(0);
    let is_unicode = (flags & LINK_FLAG_IS_UNICODE) != 0;

    let mut parsed = ParsedLnk {
        icon_index,
        ..ParsedLnk::default()
    };
    let mut cursor = LNK_HEADER_SIZE;

    if (flags & LINK_FLAG_HAS_ID_LIST) != 0 {
        let id_list_size = read_u16_le(data, cursor)? as usize;
        cursor = cursor.checked_add(2)?.checked_add(id_list_size)?;
        if cursor > data.len() {
            return None;
        }
    }

    if (flags & LINK_FLAG_HAS_LINK_INFO) != 0 {
        let info_start = cursor;
        let info_size = read_u32_le(data, info_start)? as usize;
        if info_size < 0x1C || info_start.checked_add(info_size)? > data.len() {
            return None;
        }
        let info = &data[info_start..info_start + info_size];
        let header_size = read_u32_le(info, 4)? as usize;
        let info_flags = read_u32_le(info, 8)?;
        if (info_flags & 0x01) != 0 {
            let mut base_path: Option<String> = None;
            let mut suffix: Option<String> = None;
            if header_size >= 0x24 {
                let base_uni_off = read_u32_le(info, 28).unwrap_or(0) as usize;
                let suffix_uni_off = read_u32_le(info, 32).unwrap_or(0) as usize;
                if base_uni_off > 0 && base_uni_off < info.len() {
                    base_path = read_cstr_utf16(&info[base_uni_off..]);
                }
                if suffix_uni_off > 0 && suffix_uni_off < info.len() {
                    suffix = read_cstr_utf16(&info[suffix_uni_off..]);
                }
            }
            if base_path.is_none() {
                let base_off = read_u32_le(info, 16).unwrap_or(0) as usize;
                if base_off > 0 && base_off < info.len() {
                    base_path = read_cstr_ansi(&info[base_off..]);
                }
            }
            if suffix.is_none() {
                let suffix_off = read_u32_le(info, 24).unwrap_or(0) as usize;
                if suffix_off > 0 && suffix_off < info.len() {
                    suffix = read_cstr_ansi(&info[suffix_off..]);
                }
            }
            if let Some(mut path) = base_path {
                if let Some(extra) = suffix.filter(|value| !value.is_empty()) {
                    if !path.ends_with('\\') && !extra.starts_with('\\') {
                        path.push('\\');
                    }
                    path.push_str(&extra);
                }
                if !path.is_empty() {
                    parsed.target_path = Some(path);
                }
            }
        }
        cursor = info_start + info_size;
    }

    if (flags & LINK_FLAG_HAS_NAME) != 0 {
        let _ = read_string_data(data, &mut cursor, is_unicode)?;
    }
    if (flags & LINK_FLAG_HAS_RELATIVE_PATH) != 0 {
        let value = read_string_data(data, &mut cursor, is_unicode)?;
        if !value.is_empty() {
            parsed.relative_path = Some(value);
        }
    }
    if (flags & LINK_FLAG_HAS_WORKING_DIR) != 0 {
        let value = read_string_data(data, &mut cursor, is_unicode)?;
        if !value.is_empty() {
            parsed.working_dir = Some(value);
        }
    }
    if (flags & LINK_FLAG_HAS_ARGUMENTS) != 0 {
        let value = read_string_data(data, &mut cursor, is_unicode)?;
        if !value.is_empty() {
            parsed.arguments = Some(value);
        }
    }
    if (flags & LINK_FLAG_HAS_ICON_LOCATION) != 0 {
        let value = read_string_data(data, &mut cursor, is_unicode)?;
        if !value.is_empty() {
            parsed.icon_location = Some(value);
        }
    }

    while cursor + 4 <= data.len() {
        let block_size = read_u32_le(data, cursor).unwrap_or(0) as usize;
        if block_size < 4 || cursor.checked_add(block_size).is_none_or(|end| end > data.len()) {
            break;
        }
        if block_size >= 8 {
            let sig = read_u32_le(data, cursor + 4).unwrap_or(0);
            let block = &data[cursor..cursor + block_size];
            if (sig == EXTRA_SIG_ENV_TARGET || sig == EXTRA_SIG_ICON_ENV) && block.len() >= 788 {
                let value = read_cstr_utf16(&block[268..788])
                    .or_else(|| read_cstr_ansi(&block[8..268]));
                if let Some(path) = value.filter(|text| !text.trim().is_empty()) {
                    if sig == EXTRA_SIG_ENV_TARGET {
                        parsed.env_target_path = Some(path);
                    } else {
                        parsed.icon_location = Some(path);
                    }
                }
            }
        }
        cursor += block_size;
    }

    Some(parsed)
}

pub fn bgra_icon_to_rgba(
    width: usize,
    height: usize,
    color_bgra: &[u8],
    mask_bgra: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let expected = width.checked_mul(height)?.checked_mul(4)?;
    if color_bgra.len() < expected {
        return None;
    }
    let color = &color_bgra[..expected];
    let has_alpha = color.chunks_exact(4).any(|px| px[3] != 0);
    let mask = mask_bgra.filter(|bytes| bytes.len() >= expected);

    let mut rgba = Vec::with_capacity(expected);
    for (idx, px) in color.chunks_exact(4).enumerate() {
        let alpha = if has_alpha {
            px[3]
        } else if let Some(mask_bytes) = mask {
            if mask_bytes[idx * 4] == 0 { 255 } else { 0 }
        } else {
            255
        };
        rgba.push(px[2]);
        rgba.push(px[1]);
        rgba.push(px[0]);
        rgba.push(alpha);
    }
    Some(rgba)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in bytes {
        s1 = (s1 + u32::from(byte)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn append_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let checksum = crc32(&out[crc_start..]);
    out.extend_from_slice(&checksum.to_be_bytes());
}

pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let stride = (width as usize).checked_mul(4)?;
    let expected = stride.checked_mul(height as usize)?;
    if rgba.len() != expected {
        return None;
    }

    let mut raw = Vec::with_capacity(expected + height as usize);
    for row in rgba.chunks_exact(stride) {
        raw.push(0u8);
        raw.extend_from_slice(row);
    }

    let block_count = raw.len().div_ceil(65_535).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65_535);
        let is_final = offset + chunk_len == raw.len();
        let len_u16 = chunk_len as u16;
        zlib.push(if is_final { 0x01 } else { 0x00 });
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + zlib.len() + 12 + 12);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    append_png_chunk(&mut png, b"IHDR", &ihdr);
    append_png_chunk(&mut png, b"IDAT", &zlib);
    append_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn build_test_lnk(target: &str, args: Option<&str>, icon: Option<&str>, icon_index: i32) -> Vec<u8> {
        let mut flags = LINK_FLAG_HAS_LINK_INFO | LINK_FLAG_IS_UNICODE;
        if args.is_some() {
            flags |= LINK_FLAG_HAS_ARGUMENTS;
        }
        if icon.is_some() {
            flags |= LINK_FLAG_HAS_ICON_LOCATION;
        }
        let mut bytes = vec![0u8; LNK_HEADER_SIZE];
        bytes[0..4].copy_from_slice(&(LNK_HEADER_SIZE as u32).to_le_bytes());
        bytes[4..20].copy_from_slice(&LNK_CLSID);
        bytes[20..24].copy_from_slice(&flags.to_le_bytes());
        bytes[56..60].copy_from_slice(&icon_index.to_le_bytes());

        let mut target_utf16: Vec<u8> = target
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let header_size = 0x24u32;
        let base_uni_off = header_size;
        let suffix_uni_off = base_uni_off + target_utf16.len() as u32;
        let suffix_utf16 = [0u8, 0u8];
        let info_size = suffix_uni_off + suffix_utf16.len() as u32;

        let mut info = vec![0u8; header_size as usize];
        info[0..4].copy_from_slice(&info_size.to_le_bytes());
        info[4..8].copy_from_slice(&header_size.to_le_bytes());
        info[8..12].copy_from_slice(&1u32.to_le_bytes());
        info[28..32].copy_from_slice(&base_uni_off.to_le_bytes());
        info[32..36].copy_from_slice(&suffix_uni_off.to_le_bytes());
        info.append(&mut target_utf16);
        info.extend_from_slice(&suffix_utf16);
        bytes.extend_from_slice(&info);

        for value in [args, icon].into_iter().flatten() {
            let units: Vec<u16> = value.encode_utf16().collect();
            bytes.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for unit in units {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
        }
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn encodes_valid_rgba_png_with_expected_chunks() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 128, // row 0
            0, 0, 255, 64, 255, 255, 255, 0, // row 1
        ];
        let png = encode_rgba_png(2, 2, &rgba).expect("PNG encoding should succeed");
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert_eq!(png[24], 8);
        assert_eq!(png[25], 6);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        assert_eq!(encode_rgba_png(0, 2, &[]), None);
    }

    #[test]
    fn bgra_icon_to_rgba_handles_alpha_and_legacy_mask() {
        let modern = [10, 20, 30, 200, 40, 50, 60, 0];
        let out_modern = bgra_icon_to_rgba(2, 1, &modern, None).unwrap();
        assert_eq!(out_modern, vec![30, 20, 10, 200, 60, 50, 40, 0]);

        let legacy_color = [10, 20, 30, 0, 40, 50, 60, 0];
        let legacy_mask = [0, 0, 0, 0, 255, 255, 255, 0];
        let out_legacy = bgra_icon_to_rgba(2, 1, &legacy_color, Some(&legacy_mask)).unwrap();
        assert_eq!(out_legacy, vec![30, 20, 10, 255, 60, 50, 40, 0]);
    }

    #[test]
    fn formats_windows_paths_as_rfc8089_file_uris() {
        let local = PathBuf::from(r"C:\Users\my user\AppData\Local\SwitchInput\icons\a@2x.png");
        assert_eq!(
            windows_path_to_file_uri(&local),
            "file:///C:/Users/my%20user/AppData/Local/SwitchInput/icons/a@2x.png"
        );
        let verbatim = PathBuf::from(r"\\?\D:\Apps#1\icon.png");
        assert_eq!(
            windows_path_to_file_uri(&verbatim),
            "file:///D:/Apps%231/icon.png"
        );
        let unc = PathBuf::from(r"\\server\share\icon.png");
        assert_eq!(
            windows_path_to_file_uri(&unc),
            "file://server/share/icon.png"
        );
    }

    #[test]
    fn parses_icon_location_variants() {
        assert_eq!(
            parse_icon_location(r#""C:\Program Files\App\app.exe",0"#),
            Some((r"C:\Program Files\App\app.exe".to_owned(), 0))
        );
        assert_eq!(
            parse_icon_location(r"C:\Program Files\App\app.exe,-101"),
            Some((r"C:\Program Files\App\app.exe".to_owned(), -101))
        );
        assert_eq!(
            parse_icon_location(r"C:\Dir,With,Comma\app.exe"),
            Some((r"C:\Dir,With,Comma\app.exe".to_owned(), 0))
        );
        assert_eq!(parse_icon_location("   "), None);
    }

    #[test]
    fn parses_lnk_unicode_target_arguments_and_icon() {
        let raw = build_test_lnk(
            r"C:\Users\faga\AppData\Local\Discord\Update.exe",
            Some("--processStart Discord.exe"),
            Some(r"C:\Users\faga\AppData\Local\Discord\app.ico"),
            -2,
        );
        let parsed = parse_lnk_bytes(&raw).expect("valid lnk should parse");
        assert_eq!(
            parsed.target_path.as_deref(),
            Some(r"C:\Users\faga\AppData\Local\Discord\Update.exe")
        );
        assert_eq!(
            parsed.arguments.as_deref(),
            Some("--processStart Discord.exe")
        );
        assert_eq!(
            extract_squirrel_process_start(parsed.arguments.as_deref().unwrap()),
            Some("Discord.exe".to_owned())
        );
        assert_eq!(
            parsed.icon_location.as_deref(),
            Some(r"C:\Users\faga\AppData\Local\Discord\app.ico")
        );
        assert_eq!(parsed.icon_index, -2);
        assert_eq!(parse_lnk_bytes(&[0u8; 16]), None);
    }

    #[test]
    fn filters_uninstallers_and_system_overlays() {
        assert!(is_excluded_windows_shortcut_name("Uninstall VS Code"));
        assert!(is_excluded_windows_shortcut_name("卸载微信"));
        assert!(!is_excluded_windows_shortcut_name("Visual Studio Code"));

        assert!(is_excluded_windows_exe(r"C:\App\unins000.exe"));
        assert!(is_excluded_windows_exe(r"C:\Windows\System32\msiexec.exe"));
        assert!(is_excluded_windows_exe(r"C:\Windows\SystemApps\TextInputHost.exe"));
        assert!(!is_excluded_windows_exe(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
    }

    #[test]
    fn computes_stable_fnv1a_and_canonical_app_ids() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(
            canonical_windows_app_id(r#"  "\\?\C:/Program Files/App/App.EXE" "#),
            Some(r"c:\program files\app\app.exe".to_owned())
        );
        assert_eq!(canonical_windows_app_id("   "), None);
    }

    #[test]
    fn builds_deduplicated_windows_input_sources_without_duplicate_en() {
        let dual = build_windows_input_sources(
            &[0x0804_0804, 0x0409_0409, 0x0804_0804],
            Some("hkl:08040804:native"),
        );
        assert_eq!(dual.len(), 2);
        assert_eq!(dual[0].id, "hkl:08040804:native");
        assert_eq!(dual[0].short_label, "中");
        assert!(dual[0].is_current);
        assert_eq!(dual[1].id, "hkl:04090409");
        assert_eq!(dual[1].short_label, "EN");
        assert!(!dual[1].is_current);

        assert_eq!(
            resolve_windows_current_input_id(0x0804_0804, Some(false), &[0x0804_0804, 0x0409_0409]),
            "hkl:04090409"
        );

        let cjk_only = build_windows_input_sources(&[0x0804_0804], Some("hkl:08040804:alnum"));
        assert_eq!(cjk_only.len(), 2);
        assert_eq!(cjk_only[0].id, "hkl:08040804:native");
        assert_eq!(cjk_only[0].short_label, "中");
        assert_eq!(cjk_only[1].id, "hkl:08040804:alnum");
        assert_eq!(cjk_only[1].short_label, "EN");
        assert!(cjk_only[1].is_current);

        assert_eq!(
            resolve_windows_current_input_id(0x0804_0804, Some(false), &[0x0804_0804]),
            "hkl:08040804:alnum"
        );

        let multi_en = build_windows_input_sources(&[0x0804_0804, 0x0409_0409, 0x0809_0809], None);
        assert_eq!(
            multi_en
                .iter()
                .map(|s| s.short_label.as_str())
                .collect::<Vec<_>>(),
            vec!["中", "US", "UK"]
        );
    }
}
pub fn is_cjk_lang_id(lang_id: u16) -> bool {
    matches!(lang_id, 0x0804 | 0x0404 | 0x0C04 | 0x1004 | 0x0411 | 0x0412)
}

pub fn lang_display_name(lang_id: u16) -> String {
    match lang_id {
        0x0409 => "English (US)".to_owned(),
        0x0809 => "English (UK)".to_owned(),
        0x0804 => "Chinese (Simplified)".to_owned(),
        0x0404 => "Chinese (Traditional)".to_owned(),
        0x0C04 => "Chinese (Hong Kong)".to_owned(),
        0x1004 => "Chinese (Singapore)".to_owned(),
        0x0411 => "Japanese".to_owned(),
        0x0412 => "Korean".to_owned(),
        other => format!("Layout 0x{other:04X}"),
    }
}

fn windows_short_label(lang_id: u16, id: &str, name: &str, english_layout_count: usize) -> String {
    if id.ends_with(":alnum") {
        return "EN".to_owned();
    }
    match lang_id {
        0x0804 | 0x0404 | 0x0C04 | 0x1004 => "中".to_owned(),
        0x0411 => "日".to_owned(),
        0x0412 => "韩".to_owned(),
        0x0409 => {
            if english_layout_count > 1 {
                "US".to_owned()
            } else {
                "EN".to_owned()
            }
        }
        0x0809 => {
            if english_layout_count > 1 {
                "UK".to_owned()
            } else {
                "EN".to_owned()
            }
        }
        _ => derive_short_label(id, name),
    }
}

pub fn primary_non_cjk_input_id(hkls: &[u32]) -> Option<String> {
    let mut first_non_cjk: Option<String> = None;
    for &raw in hkls {
        let lang_id = (raw & 0xFFFF) as u16;
        if is_cjk_lang_id(lang_id) {
            continue;
        }
        let id = format!("hkl:{raw:08X}");
        if lang_id == 0x0409 {
            return Some(id);
        }
        if first_non_cjk.is_none() {
            first_non_cjk = Some(id);
        }
    }
    first_non_cjk
}

pub fn resolve_windows_current_input_id(
    active_hkl: u32,
    native_mode: Option<bool>,
    installed_hkls: &[u32],
) -> String {
    let hex = format!("{active_hkl:08X}");
    let lang_id = (active_hkl & 0xFFFF) as u16;
    if is_cjk_lang_id(lang_id) {
        if native_mode.unwrap_or(true) {
            format!("hkl:{hex}:native")
        } else if let Some(non_cjk) = primary_non_cjk_input_id(installed_hkls) {
            non_cjk
        } else {
            format!("hkl:{hex}:alnum")
        }
    } else {
        format!("hkl:{hex}")
    }
}

pub fn build_windows_input_sources(
    installed_hkls: &[u32],
    current_id: Option<&str>,
) -> Vec<InputSource> {
    let mut unique_hkls = Vec::new();
    for &raw in installed_hkls {
        if raw != 0 && !unique_hkls.contains(&raw) {
            unique_hkls.push(raw);
        }
    }

    let has_non_cjk = unique_hkls
        .iter()
        .any(|&raw| !is_cjk_lang_id((raw & 0xFFFF) as u16));
    let english_layout_count = unique_hkls
        .iter()
        .filter(|&&raw| matches!((raw & 0xFFFF) as u16, 0x0409 | 0x0809))
        .count();

    let mut results = Vec::new();
    let mut added_cjk_alnum = false;
    for raw in unique_hkls {
        let hex = format!("{raw:08X}");
        let lang_id = (raw & 0xFFFF) as u16;
        let base_name = lang_display_name(lang_id);
        if is_cjk_lang_id(lang_id) {
            let native_id = format!("hkl:{hex}:native");
            let native_name = if has_non_cjk {
                base_name.clone()
            } else {
                format!("{base_name} · Chinese/IME")
            };
            let short_label =
                windows_short_label(lang_id, &native_id, &native_name, english_layout_count);
            results.push(InputSource {
                is_current: current_id == Some(native_id.as_str()),
                short_label,
                id: native_id,
                name: native_name,
                icon_uri: None,
            });

            if !has_non_cjk && !added_cjk_alnum {
                added_cjk_alnum = true;
                let alnum_id = format!("hkl:{hex}:alnum");
                let alnum_name = format!("{base_name} · English Mode");
                let short_label =
                    windows_short_label(lang_id, &alnum_id, &alnum_name, english_layout_count);
                results.push(InputSource {
                    is_current: current_id == Some(alnum_id.as_str()),
                    short_label,
                    id: alnum_id,
                    name: alnum_name,
                    icon_uri: None,
                });
            }
        } else {
            let id = format!("hkl:{hex}");
            let short_label = windows_short_label(lang_id, &id, &base_name, english_layout_count);
            results.push(InputSource {
                is_current: current_id == Some(id.as_str()),
                short_label,
                id,
                name: base_name,
                icon_uri: None,
            });
        }
    }
    results
}

