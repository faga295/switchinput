use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFetch {
    NotFound,
    NotModified,
    Found {
        body: Vec<u8>,
        version: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutCondition<'a> {
    CreateOnly,
    IfVersion(&'a str),
    OverwriteExisting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    Unauthorized(String),
    Conflict(String),
    InvalidConfig(String),
    Network(String),
}

impl SyncError {
    pub fn message(&self) -> &str {
        match self {
            Self::Unauthorized(message)
            | Self::Conflict(message)
            | Self::InvalidConfig(message)
            | Self::Network(message) => message,
        }
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SyncError {}

pub trait SyncBackend: Send + Sync {
    fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError>;
    fn put(&self, body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError>;
}

pub fn remote_relative_path(folder: &str, platform: &str) -> String {
    remote_relative_path_for_file(folder, &format!("{platform}.json"))
}

pub fn sites_remote_file_name(platform: &str) -> String {
    format!("{platform}.sites.json")
}

pub fn remote_relative_path_for_file(folder: &str, file_name: &str) -> String {
    let folder = folder.trim().trim_matches('/');
    if folder.is_empty() {
        format!("switchinput/{file_name}")
    } else {
        format!("{folder}/switchinput/{file_name}")
    }
}

pub(crate) fn encode_component(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

pub(crate) fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn is_pchar_unencoded(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
        )
}

fn encode_base_path_segment(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut output = String::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            output.push('%');
            output.push(bytes[index + 1] as char);
            output.push(bytes[index + 2] as char);
            index += 3;
        } else if is_pchar_unencoded(byte) {
            output.push(byte as char);
            index += 1;
        } else {
            output.push_str(&format!("%{byte:02X}"));
            index += 1;
        }
    }
    output
}

pub(crate) fn normalize_http_base_url(
    raw: &str,
    label: &str,
    query_error: &str,
) -> Result<String, SyncError> {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(rest) = trimmed.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err(SyncError::InvalidConfig(format!(
            "{label} must start with http:// or https://"
        )));
    };
    if rest.contains('?') || rest.contains('#') {
        return Err(SyncError::InvalidConfig(query_error.to_owned()));
    }
    let (authority, raw_path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return Err(SyncError::InvalidConfig(format!("{label} has an invalid host")));
    }
    let authority_probe = format!("{scheme}://{authority}/");
    let parsed_authority = authority_probe
        .parse::<ureq::http::Uri>()
        .map_err(|err| SyncError::InvalidConfig(format!("Invalid {label}: {err}")))?;
    if parsed_authority.authority().is_none() || parsed_authority.host().unwrap_or("").is_empty() {
        return Err(SyncError::InvalidConfig(format!("{label} has no host")));
    }
    let trimmed_path = raw_path.trim_end_matches('/');
    let normalized = if trimmed_path.is_empty() {
        format!("{scheme}://{authority}")
    } else {
        let encoded_path = trimmed_path
            .split('/')
            .map(encode_base_path_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{scheme}://{authority}{encoded_path}")
    };
    normalized
        .parse::<ureq::http::Uri>()
        .map_err(|err| SyncError::InvalidConfig(format!("Invalid {label}: {err}")))?;
    Ok(normalized)
}

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&lower))
            .map(|(_, value)| value.as_str())
    }
}

pub(crate) fn http_request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&[u8]>,
) -> Result<HttpResponse, SyncError> {
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .allow_non_standard_methods(true);
    if url.contains("127.0.0.1") || url.contains("localhost") {
        config = config.proxy(None);
    }
    let agent: ureq::Agent = config.build().into();

    let mut builder = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        if let Ok(header_value) = ureq::http::HeaderValue::from_str(value.as_str()) {
            builder = builder.header(*name, header_value);
        }
    }
    let response = match body {
        Some(body) => {
            let request = builder
                .body(body)
                .map_err(|err| SyncError::Network(err.to_string()))?;
            agent.run(request)
        }
        None => {
            let request = builder
                .body(())
                .map_err(|err| SyncError::Network(err.to_string()))?;
            agent.run(request)
        }
    };

    let response = response.map_err(|err| SyncError::Network(err.to_string()))?;
    let status = response.status().as_u16();
    let mut response_headers = BTreeMap::new();
    for (name, value) in response.headers() {
        if let Ok(value) = value.to_str() {
            response_headers.insert(name.as_str().to_ascii_lowercase(), value.to_owned());
        }
    }
    let mut response = response;
    let body = response
        .body_mut()
        .read_to_vec()
        .map_err(|err| SyncError::Network(err.to_string()))?;
    Ok(HttpResponse {
        status,
        headers: response_headers,
        body,
    })
}

pub(crate) fn status_error(status: u16, body: &[u8]) -> SyncError {
    let detail = String::from_utf8_lossy(body);
    let detail = detail.trim();
    let message = if detail.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {}", detail.chars().take(240).collect::<String>())
    };
    match status {
        401 | 403 => SyncError::Unauthorized(message),
        409 | 412 | 422 => SyncError::Conflict(message),
        _ => SyncError::Network(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_path_normalizes_slashes() {
        assert_eq!(
            remote_relative_path("", "macos"),
            "switchinput/macos.json"
        );
        assert_eq!(
            remote_relative_path("///", "windows"),
            "switchinput/windows.json"
        );
        assert_eq!(
            remote_relative_path("/team//sync/", "macos"),
            "team//sync/switchinput/macos.json"
        );
        assert_eq!(
            remote_relative_path("team/sync", "macos"),
            "team/sync/switchinput/macos.json"
        );
        assert_eq!(sites_remote_file_name("macos"), "macos.sites.json");
        assert_eq!(
            remote_relative_path_for_file("team/sync", "macos.sites.json"),
            "team/sync/switchinput/macos.sites.json"
        );
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    #[derive(Debug, Clone)]
    pub struct RecordedRequest {
        pub method: String,
        pub target: String,
        pub headers: BTreeMap<String, String>,
        pub body: Vec<u8>,
    }

    impl RecordedRequest {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
        }
    }

    pub struct TestHttpServer {
        addr: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        shutdown: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl TestHttpServer {
        pub fn start<F>(expected_requests: usize, handler: F) -> Self
        where
            F: Fn(&RecordedRequest, usize) -> (u16, Vec<(String, String)>, Vec<u8>)
                + Send
                + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test server");
            listener.set_nonblocking(true).expect("nonblocking listener");
            let addr = listener.local_addr().expect("local addr").to_string();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_clone = Arc::clone(&requests);
            let shutdown = Arc::new(AtomicBool::new(false));
            let shutdown_clone = Arc::clone(&shutdown);
            let handle = thread::spawn(move || {
                let mut handled = 0usize;
                while handled < expected_requests && !shutdown_clone.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                            if let Some(request) = read_request(&stream) {
                                requests_clone
                                    .lock()
                                    .expect("requests lock")
                                    .push(request.clone());
                                let (status, extra_headers, body) = handler(&request, handled);
                                let _ = write_response(&stream, status, &extra_headers, &body);
                                handled += 1;
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                addr,
                requests,
                shutdown,
                handle: Some(handle),
            }
        }

        pub fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }

        pub fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.lock().expect("requests lock").clone()
        }

    }

    impl Drop for TestHttpServer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_request(stream: &TcpStream) -> Option<RecordedRequest> {
        let mut stream = stream;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let read = stream.read(&mut chunk).ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
                header_end = index;
                break;
            }
        }
        let head = String::from_utf8_lossy(&buffer[..header_end]);
        let mut lines = head.split("\r\n");
        let request_line = lines.next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(
                    name.trim().to_ascii_lowercase(),
                    value.trim().to_owned(),
                );
            }
        }
        let content_length = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let body_start = header_end + 4;
        while buffer.len() < body_start + content_length {
            let read = stream.read(&mut chunk).ok()?;
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body_end = (body_start + content_length).min(buffer.len());
        Some(RecordedRequest {
            method,
            target,
            headers,
            body: buffer[body_start..body_end].to_vec(),
        })
    }

    fn write_response(
        stream: &TcpStream,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
    ) -> std::io::Result<()> {
        let reason = match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            304 => "Not Modified",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            412 => "Precondition Failed",
            422 => "Unprocessable Entity",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            _ => "Status",
        };
        let mut response = Vec::new();
        response.extend_from_slice(format!("HTTP/1.1 {status} {reason}\r\n").as_bytes());
        for (name, value) in headers {
            response.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        response.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        response.extend_from_slice(b"Connection: close\r\n\r\n");
        response.extend_from_slice(body);
        let mut stream = stream;
        stream.write_all(&response)?;
        stream.flush()
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }
}
