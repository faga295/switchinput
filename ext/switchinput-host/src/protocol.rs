use std::fmt;
use std::io::{self, ErrorKind, Read, Write};

pub const MAX_FRAME_BYTES: usize = 512 * 1024;
pub const IPC_PROTO_VERSION: u32 = 1;

#[derive(Debug)]
pub enum FrameError {
    Empty,
    TooLarge(usize),
    Truncated,
    InvalidUtf8,
    Io(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("frame payload is empty"),
            Self::TooLarge(len) => write!(
                formatter,
                "frame payload length {len} exceeds maximum {MAX_FRAME_BYTES}"
            ),
            Self::Truncated => formatter.write_str("frame ended unexpectedly"),
            Self::InvalidUtf8 => formatter.write_str("frame payload is not valid UTF-8"),
            Self::Io(err) => write!(formatter, "frame I/O error: {err}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub fn read_native_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    read_frame(reader, u32::from_ne_bytes)
}

pub fn write_native_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), FrameError> {
    write_frame(writer, payload, u32::to_ne_bytes)
}

pub fn read_ipc_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    read_frame(reader, u32::from_le_bytes)
}

pub fn write_ipc_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), FrameError> {
    write_frame(writer, payload, u32::to_le_bytes)
}

pub fn handshake_payload(host_version: &str) -> Vec<u8> {
    let mut json = String::with_capacity(32 + host_version.len());
    json.push_str("{\"proto\":");
    json.push_str(&IPC_PROTO_VERSION.to_string());
    json.push_str(",\"host_version\":\"");
    escape_json_string(&mut json, host_version);
    json.push_str("\"}");
    json.into_bytes()
}

fn escape_json_string(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            code if (code as u32) < 0x20 => {
                let byte = code as u8;
                out.push_str(&format!("\\u{byte:04x}"));
            }
            other => out.push(other),
        }
    }
}

fn read_frame<R, F>(reader: &mut R, decode_len: F) -> Result<Option<Vec<u8>>, FrameError>
where
    R: Read,
    F: FnOnce([u8; 4]) -> u32,
{
    let mut header = [0u8; 4];
    let mut header_read = 0usize;
    while header_read < header.len() {
        match reader.read(&mut header[header_read..]) {
            Ok(0) => {
                if header_read == 0 {
                    return Ok(None);
                }
                return Err(FrameError::Truncated);
            }
            Ok(count) => header_read += count,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(FrameError::Io(err)),
        }
    }

    let len = decode_len(header) as usize;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(len));
    }

    let mut payload = vec![0u8; len];
    let mut body_read = 0usize;
    while body_read < len {
        match reader.read(&mut payload[body_read..]) {
            Ok(0) => return Err(FrameError::Truncated),
            Ok(count) => body_read += count,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(FrameError::Io(err)),
        }
    }

    if std::str::from_utf8(&payload).is_err() {
        return Err(FrameError::InvalidUtf8);
    }

    Ok(Some(payload))
}

fn write_frame<W, F>(writer: &mut W, payload: &[u8], encode_len: F) -> Result<(), FrameError>
where
    W: Write,
    F: FnOnce(u32) -> [u8; 4],
{
    if payload.is_empty() {
        return Err(FrameError::Empty);
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(payload.len()));
    }
    if std::str::from_utf8(payload).is_err() {
        return Err(FrameError::InvalidUtf8);
    }

    let header = encode_len(payload.len() as u32);
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn native_frame_roundtrip_and_eof() {
        let sample = br#"{"v":1,"host":"feishu.cn"}"#;
        let mut wire = Vec::new();
        write_native_frame(&mut wire, sample).expect("write native frame");

        assert_eq!(
            &wire[..4],
            &(sample.len() as u32).to_ne_bytes(),
            "native-endian length prefix"
        );

        let mut cursor = Cursor::new(wire);
        let read_back = read_native_frame(&mut cursor)
            .expect("read native frame")
            .expect("expected frame");
        assert_eq!(read_back, sample);
        assert!(read_native_frame(&mut cursor).expect("eof read").is_none());
    }

    #[test]
    fn native_frame_rejects_empty_oversized_and_invalid_utf8() {
        let mut empty = Cursor::new(0u32.to_ne_bytes());
        assert!(matches!(read_native_frame(&mut empty), Err(FrameError::Empty)));

        let oversized_len = (MAX_FRAME_BYTES + 1) as u32;
        let mut oversized = Cursor::new(oversized_len.to_ne_bytes());
        assert!(matches!(
            read_native_frame(&mut oversized),
            Err(FrameError::TooLarge(len)) if len == MAX_FRAME_BYTES + 1
        ));

        let mut out = Vec::new();
        assert!(matches!(write_native_frame(&mut out, b""), Err(FrameError::Empty)));
        let big = vec![b'a'; MAX_FRAME_BYTES + 1];
        assert!(matches!(
            write_native_frame(&mut out, &big),
            Err(FrameError::TooLarge(len)) if len == MAX_FRAME_BYTES + 1
        ));

        let mut bad_utf8 = Vec::new();
        bad_utf8.extend_from_slice(&2u32.to_ne_bytes());
        bad_utf8.extend_from_slice(&[0xff, 0xfe]);
        let mut bad_cursor = Cursor::new(bad_utf8);
        assert!(matches!(
            read_native_frame(&mut bad_cursor),
            Err(FrameError::InvalidUtf8)
        ));
    }

    #[test]
    fn native_frame_rejects_truncated_header_and_body() {
        let mut short_header = Cursor::new([0x01u8, 0x00]);
        assert!(matches!(
            read_native_frame(&mut short_header),
            Err(FrameError::Truncated)
        ));

        let mut short_body = Vec::new();
        short_body.extend_from_slice(&5u32.to_ne_bytes());
        short_body.extend_from_slice(b"ab");
        let mut body_cursor = Cursor::new(short_body);
        assert!(matches!(
            read_native_frame(&mut body_cursor),
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn ipc_frame_roundtrip_and_handshake_json() {
        let handshake = handshake_payload(env!("CARGO_PKG_VERSION"));
        let handshake_str = std::str::from_utf8(&handshake).expect("utf8 handshake");
        assert_eq!(
            handshake_str,
            format!(r#"{{"proto":1,"host_version":"{}"}}"#, env!("CARGO_PKG_VERSION"))
        );

        let mut wire = Vec::new();
        write_ipc_frame(&mut wire, &handshake).expect("write ipc frame");
        assert_eq!(&wire[..4], &(handshake.len() as u32).to_le_bytes());

        let mut cursor = Cursor::new(wire);
        let decoded = read_ipc_frame(&mut cursor)
            .expect("read ipc frame")
            .expect("expected handshake");
        assert_eq!(decoded, handshake);
        assert!(read_ipc_frame(&mut cursor).expect("eof").is_none());
    }

    #[test]
    fn handshake_escapes_special_characters() {
        let payload = handshake_payload("1.0\"\\a\n\u{07}");
        let text = std::str::from_utf8(&payload).expect("utf8");
        assert_eq!(
            text,
            r#"{"proto":1,"host_version":"1.0\"\\a\n\u0007"}"#
        );
    }

    #[test]
    fn max_frame_size_is_accepted() {
        let payload = vec![b'x'; MAX_FRAME_BYTES];
        let mut wire = Vec::new();
        write_ipc_frame(&mut wire, &payload).expect("max size write");
        let mut cursor = Cursor::new(wire);
        let decoded = read_ipc_frame(&mut cursor)
            .expect("max size read")
            .expect("frame present");
        assert_eq!(decoded.len(), MAX_FRAME_BYTES);
    }
}
