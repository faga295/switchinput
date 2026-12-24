use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::model::S3Config;
use crate::sync::backend::{
    PutCondition, RemoteFetch, SyncBackend, SyncError, encode_component, encode_path, http_request,
    normalize_http_base_url, remote_relative_path_for_file, status_error,
};

type HmacSha256 = Hmac<Sha256>;

pub struct S3Backend {
    endpoint: String,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    folder: String,
    file_name: String,
}

impl S3Backend {
    pub fn new(
        config: &S3Config,
        platform: &str,
        secret_access_key: &str,
    ) -> Result<Self, SyncError> {
        Self::new_for_file(config, &format!("{platform}.json"), secret_access_key)
    }

    pub fn new_for_file(
        config: &S3Config,
        file_name: &str,
        secret_access_key: &str,
    ) -> Result<Self, SyncError> {
        let bucket = config.bucket.trim().to_owned();
        let access_key_id = config.access_key_id.trim().to_owned();
        if bucket.is_empty() || access_key_id.is_empty() {
            return Err(SyncError::InvalidConfig(
                "S3 bucket and access key ID are required".to_owned(),
            ));
        }
        if secret_access_key.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "S3 secret access key is required".to_owned(),
            ));
        }
        let region_input = config.region.trim();
        let region = if region_input.is_empty() {
            "us-east-1".to_owned()
        } else {
            region_input.to_owned()
        };
        let endpoint = config.endpoint.trim();
        let endpoint = if endpoint.is_empty() {
            format!("https://s3.{region}.amazonaws.com")
        } else {
            normalize_http_base_url(
                endpoint,
                "S3 endpoint",
                "S3 endpoint must not include a query string or fragment",
            )?
        };
        Ok(Self {
            endpoint,
            bucket,
            region,
            access_key_id,
            secret_access_key: secret_access_key.to_owned(),
            folder: config.folder.trim().to_owned(),
            file_name: file_name.to_owned(),
        })
    }

    pub(crate) fn object_url(&self) -> String {
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
        format!(
            "{}/{}/{}",
            self.endpoint,
            encode_component(&self.bucket),
            encode_path(&relative)
        )
    }

    fn signed_headers(
        &self,
        method: &str,
        url: &str,
        payload: &[u8],
        content_type: Option<&str>,
        conditional: Option<(&str, &str)>,
    ) -> Result<Vec<(&'static str, String)>, SyncError> {
        let uri = url
            .parse::<ureq::http::Uri>()
            .map_err(|err| SyncError::InvalidConfig(format!("Invalid S3 endpoint URL: {err}")))?;
        let host = canonical_sigv4_host(&uri)?;
        let now = now_utc();
        let authorization = sigv4_authorization(
            method,
            uri.path(),
            &host,
            &self.region,
            &self.access_key_id,
            &self.secret_access_key,
            &now.datetime,
            payload,
            content_type,
            conditional,
        );

        let mut headers = Vec::new();
        headers.push(("Authorization", authorization));
        headers.push(("x-amz-date", now.datetime));
        headers.push(("x-amz-content-sha256", hex_sha256(payload)));
        if let Some(content_type) = content_type {
            headers.push(("Content-Type", content_type.to_owned()));
        }
        if let Some((name, value)) = conditional {
            headers.push((if name.eq_ignore_ascii_case("if-match") { "If-Match" } else { "If-None-Match" }, value.to_owned()));
        }
        Ok(headers)
    }
}

fn canonical_sigv4_host(uri: &ureq::http::Uri) -> Result<String, SyncError> {
    let authority = uri
        .authority()
        .ok_or_else(|| SyncError::InvalidConfig("S3 endpoint has no host".to_owned()))?;
    let host = authority.host();
    let default_port = match uri.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    };
    match authority.port_u16() {
        Some(port) if Some(port) != default_port => Ok(format!("{host}:{port}")),
        _ => Ok(host.to_owned()),
    }
}

impl SyncBackend for S3Backend {
    fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
        let url = self.object_url();
        let conditional = if_none_match.map(|etag| ("if-none-match", etag));
        let headers = self.signed_headers("GET", &url, &[], None, conditional)?;
        let response = http_request("GET", &url, &headers, None)?;
        match response.status {
            200 => {
                let version = response.header("etag").map(str::to_owned);
                Ok(RemoteFetch::Found {
                    body: response.body,
                    version,
                })
            }
            304 => Ok(RemoteFetch::NotModified),
            404 => Ok(RemoteFetch::NotFound),
            401 | 403 => Err(status_error(response.status, &response.body)),
            _ => Err(status_error(response.status, &response.body)),
        }
    }

    fn put(&self, body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError> {
        let url = self.object_url();
        let conditional = match condition {
            PutCondition::CreateOnly => Some(("if-none-match", "*")),
            PutCondition::IfVersion(version) => Some(("if-match", version)),
            PutCondition::OverwriteExisting => None,
        };
        let headers = self.signed_headers(
            "PUT",
            &url,
            body,
            Some("application/json"),
            conditional,
        )?;
        let response = http_request("PUT", &url, &headers, Some(body))?;
        if (200..300).contains(&response.status) {
            return Ok(());
        }
        if response.status == 501 && conditional.is_some() {
            let retry_headers =
                self.signed_headers("PUT", &url, body, Some("application/json"), None)?;
            let retry = http_request("PUT", &url, &retry_headers, Some(body))?;
            if (200..300).contains(&retry.status) {
                return Ok(());
            }
            return Err(status_error(retry.status, &retry.body));
        }
        Err(status_error(response.status, &response.body))
    }
}

struct UtcNow {
    datetime: String,
}

fn now_utc() -> UtcNow {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    utc_from_unix(secs)
}

fn utc_from_unix(secs: u64) -> UtcNow {
    let days = (secs / 86_400) as i64;
    let day_secs = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = day_secs / 3_600;
    let minute = (day_secs % 3_600) / 60;
    let second = day_secs % 60;
    let date = format!("{year:04}{month:02}{day:02}");
    UtcNow {
        datetime: format!("{date}T{hour:02}{minute:02}{second:02}Z"),
    }
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        year + if month <= 2 { 1 } else { 0 },
        month as u32,
        day as u32,
    )
}

fn hex_sha256(payload: &[u8]) -> String {
    Sha256::digest(payload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn canonical_header_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(clippy::too_many_arguments)]
fn sigv4_authorization(
    method: &str,
    canonical_uri: &str,
    host: &str,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    amz_datetime: &str,
    payload: &[u8],
    content_type: Option<&str>,
    conditional: Option<(&str, &str)>,
) -> String {
    sigv4_authorization_with_extra(
        method,
        canonical_uri,
        host,
        region,
        access_key_id,
        secret_access_key,
        amz_datetime,
        payload,
        content_type,
        conditional,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
fn sigv4_authorization_with_extra(
    method: &str,
    canonical_uri: &str,
    host: &str,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    amz_datetime: &str,
    payload: &[u8],
    content_type: Option<&str>,
    conditional: Option<(&str, &str)>,
    extra_headers: &[(&str, &str)],
) -> String {
    let date = &amz_datetime[..8];
    let payload_hash = hex_sha256(payload);
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    headers.insert("host".to_owned(), canonical_header_value(host));
    headers.insert("x-amz-content-sha256".to_owned(), payload_hash.clone());
    headers.insert("x-amz-date".to_owned(), amz_datetime.to_owned());
    if let Some(content_type) = content_type {
        headers.insert(
            "content-type".to_owned(),
            canonical_header_value(content_type),
        );
    }
    if let Some((name, value)) = conditional {
        headers.insert(
            name.to_ascii_lowercase(),
            canonical_header_value(value),
        );
    }
    for (name, value) in extra_headers {
        headers.insert(name.to_ascii_lowercase(), canonical_header_value(value));
    }
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let signed_headers = headers
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .join(";");
    let canonical_uri = if canonical_uri.is_empty() {
        "/"
    } else {
        canonical_uri
    };
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let credential_scope = format!("{date}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_datetime}\n{credential_scope}\n{}",
        hex_sha256(canonical_request.as_bytes())
    );
    let initial_key = format!("AWS4{secret_access_key}");
    let date_key = hmac_sha256(initial_key.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, b"s3");
    let signing_key = hmac_sha256(&service_key, b"aws4_request");
    let signature = hmac_sha256(&signing_key, string_to_sign.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::backend::test_support::TestHttpServer;

    #[test]
    fn formats_utc_sigv4_timestamps() {
        let utc = utc_from_unix(1_700_000_000);
        assert_eq!(utc.datetime, "20231114T221320Z");
    }

    #[test]
    fn sigv4_matches_aws_reference_example() {
        let authorization = sigv4_authorization_with_extra(
            "GET",
            "/test.txt",
            "examplebucket.s3.amazonaws.com",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "20130524T000000Z",
            b"",
            None,
            None,
            &[("range", "bytes=0-9")],
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn signed_fetch_and_conditional_put_fallback_over_tcp() {
        let server = TestHttpServer::start(3, |request, index| match index {
            0 => {
                assert_eq!(request.method, "GET");
                assert_eq!(request.target, "/bucket/team/switchinput/macos.json");
                let authorization = request.header("authorization").unwrap_or_default();
                assert!(
                    authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKID/20"),
                    "unexpected auth header: {authorization}"
                );
                assert!(authorization.contains("/us-east-1/s3/aws4_request"));
                assert!(authorization
                    .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
                assert_eq!(request.header("x-amz-date").map(str::len), Some(16));
                assert_eq!(request.header("x-amz-content-sha256").map(str::len), Some(64));
                assert!(request.header("host").is_some());
                (
                    200,
                    vec![("ETag".into(), "\"etag-s3\"".into())],
                    b"{}".to_vec(),
                )
            }
            1 => {
                assert_eq!(request.method, "PUT");
                assert_eq!(request.header("content-type"), Some("application/json"));
                assert_eq!(request.header("if-match"), Some("\"etag-s3\""));
                (501, vec![], b"not implemented".to_vec())
            }
            _ => {
                assert_eq!(request.method, "PUT");
                assert_eq!(request.header("content-type"), Some("application/json"));
                assert_eq!(request.header("if-match"), None);
                assert_eq!(request.header("if-none-match"), None);
                let authorization = request.header("authorization").unwrap_or_default();
                assert!(authorization
                    .contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date"));
                (200, vec![], vec![])
            }
        });
        let config = S3Config {
            endpoint: server.base_url(),
            bucket: "bucket".into(),
            region: "us-east-1".into(),
            access_key_id: "AKID".into(),
            folder: "team".into(),
        };
        let backend = S3Backend::new(&config, "macos", "SECRET").unwrap();
        assert_eq!(
            backend.fetch(None).unwrap(),
            RemoteFetch::Found {
                body: b"{}".to_vec(),
                version: Some("\"etag-s3\"".into()),
            }
        );
        backend
            .put(b"{}", PutCondition::IfVersion("\"etag-s3\""))
            .expect("501 falls back without conditional header");
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn put_maps_precondition_failure_to_conflict() {
        let server = TestHttpServer::start(1, |_request, _index| {
            (412, vec![], b"precondition".to_vec())
        });
        let config = S3Config {
            endpoint: server.base_url(),
            bucket: "bucket".into(),
            region: "us-east-1".into(),
            access_key_id: "AKID".into(),
            folder: String::new(),
        };
        let backend = S3Backend::new(&config, "macos", "SECRET").unwrap();
        assert!(matches!(
            backend.put(b"{}", PutCondition::IfVersion("\"etag\"")),
            Err(SyncError::Conflict(_))
        ));
    }

    #[test]
    fn sigv4_default_port_matches_ureq_wire_host() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::sync::{Arc, Mutex};
        use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
        use ureq::unversioned::transport::{
            Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
        };

        #[derive(Debug)]
        struct DummyResolver;
        impl Resolver for DummyResolver {
            fn resolve(
                &self,
                uri: &ureq::http::Uri,
                _config: &ureq::config::Config,
                _timeout: NextTimeout,
            ) -> Result<ResolvedSocketAddrs, ureq::Error> {
                let port = uri.port_u16().unwrap_or(80);
                let mut addrs = self.empty();
                addrs.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
                Ok(addrs)
            }
        }

        #[derive(Debug)]
        struct CaptureTransport {
            buffers: LazyBuffers,
            captured: Arc<Mutex<Vec<u8>>>,
            response_sent: bool,
            is_tls: bool,
        }
        impl Transport for CaptureTransport {
            fn buffers(&mut self) -> &mut dyn Buffers {
                &mut self.buffers
            }
            fn transmit_output(
                &mut self,
                amount: usize,
                _timeout: NextTimeout,
            ) -> Result<(), ureq::Error> {
                let bytes = &self.buffers.output()[..amount];
                self.captured.lock().unwrap().extend_from_slice(bytes);
                Ok(())
            }
            fn await_input(&mut self, _timeout: NextTimeout) -> Result<bool, ureq::Error> {
                if self.response_sent {
                    return Ok(false);
                }
                let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let dst = self.buffers.input_append_buf();
                dst[..resp.len()].copy_from_slice(resp);
                self.buffers.input_appended(resp.len());
                self.response_sent = true;
                Ok(true)
            }
            fn is_open(&mut self) -> bool {
                !self.response_sent
            }
            fn is_tls(&self) -> bool {
                self.is_tls
            }
        }

        #[derive(Debug)]
        struct CaptureConnector {
            captured: Arc<Mutex<Vec<u8>>>,
        }
        impl Connector for CaptureConnector {
            type Out = CaptureTransport;
            fn connect(
                &self,
                details: &ConnectionDetails,
                _chained: Option<()>,
            ) -> Result<Option<Self::Out>, ureq::Error> {
                Ok(Some(CaptureTransport {
                    buffers: LazyBuffers::new(8192, 8192),
                    captured: Arc::clone(&self.captured),
                    response_sent: false,
                    is_tls: details.uri.scheme_str() == Some("https"),
                }))
            }
        }

        fn header_in_raw(raw: &str, name: &str) -> Option<String> {
            raw.split("\r\n").skip(1).find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
        }

        for (endpoint, expected_host) in [
            (
                "https://s3.us-east-1.amazonaws.com:443",
                "s3.us-east-1.amazonaws.com",
            ),
            ("http://127.0.0.1:80", "127.0.0.1"),
            ("http://127.0.0.1:9000", "127.0.0.1:9000"),
            (
                "https://s3.us-east-1.amazonaws.com:8443",
                "s3.us-east-1.amazonaws.com:8443",
            ),
        ] {
            let config = S3Config {
                endpoint: endpoint.to_owned(),
                bucket: "my-bucket".to_owned(),
                region: "us-east-1".to_owned(),
                access_key_id: "AKIAEXAMPLE".to_owned(),
                folder: String::new(),
            };
            let backend = S3Backend::new(
                &config,
                "macos",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            )
            .unwrap();
            let url = backend.object_url();
            let headers = backend.signed_headers("GET", &url, &[], None, None).unwrap();

            let captured = Arc::new(Mutex::new(Vec::new()));
            let agent = ureq::Agent::with_parts(
                ureq::Agent::config_builder()
                    .http_status_as_error(false)
                    .proxy(None)
                    .build(),
                CaptureConnector {
                    captured: Arc::clone(&captured),
                },
                DummyResolver,
            );
            let mut builder = ureq::http::Request::builder().method("GET").uri(&url);
            for (name, value) in &headers {
                builder = builder.header(*name, value.as_str());
            }
            let _ = agent.run(builder.body(()).unwrap()).unwrap();
            let raw = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();

            let wire_host = header_in_raw(&raw, "host").expect("wire Host header");
            let wire_auth = header_in_raw(&raw, "authorization").expect("wire Authorization");
            let wire_date = header_in_raw(&raw, "x-amz-date").expect("wire x-amz-date");
            assert_eq!(wire_host, expected_host);

            let uri = url.parse::<ureq::http::Uri>().unwrap();
            let expected_auth = sigv4_authorization(
                "GET",
                uri.path(),
                &wire_host,
                "us-east-1",
                "AKIAEXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                &wire_date,
                &[],
                None,
                None,
            );
            assert_eq!(wire_auth, expected_auth);
        }
    }
}
