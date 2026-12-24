use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::model::WebDavConfig;
use crate::sync::backend::{
    PutCondition, RemoteFetch, SyncBackend, SyncError, encode_path, http_request,
    normalize_http_base_url, remote_relative_path_for_file, status_error,
};

pub struct WebDavBackend {
    base_url: String,
    username: String,
    password: String,
    folder: String,
    file_name: String,
}

impl WebDavBackend {
    pub fn new(
        config: &WebDavConfig,
        platform: &str,
        password: &str,
    ) -> Result<Self, SyncError> {
        Self::new_for_file(config, &format!("{platform}.json"), password)
    }

    pub fn new_for_file(
        config: &WebDavConfig,
        file_name: &str,
        password: &str,
    ) -> Result<Self, SyncError> {
        let base_url = normalize_http_base_url(
            &config.url,
            "WebDAV URL",
            "WebDAV URL must not include a query string or fragment",
        )?;
        if password.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "WebDAV password is required".to_owned(),
            ));
        }
        Ok(Self {
            base_url,
            username: config.username.trim().to_owned(),
            password: password.to_owned(),
            folder: config.folder.trim().to_owned(),
            file_name: file_name.to_owned(),
        })
    }

    fn auth_header(&self) -> String {
        let credentials = format!("{}:{}", self.username, self.password);
        format!("Basic {}", STANDARD.encode(credentials.as_bytes()))
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", self.auth_header()),
            ("Accept", "application/json".to_owned()),
        ]
    }

    pub(crate) fn file_url(&self) -> String {
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
        format!("{}/{}", self.base_url, encode_path(&relative))
    }

    fn ensure_parent_directories(&self) -> Result<(), SyncError> {
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
        let segments: Vec<&str> = relative.split('/').collect();
        if segments.len() <= 1 {
            return Ok(());
        }
        for index in 0..segments.len() - 1 {
            let partial = segments[..=index].join("/");
            let url = format!("{}/{}", self.base_url, encode_path(&partial));
            let response = http_request("MKCOL", &url, &self.headers(), None)?;
            match response.status {
                200 | 201 | 204 | 405 => {}
                401 | 403 => return Err(status_error(response.status, &response.body)),
                409 if index > 0 => {}
                _ => return Err(status_error(response.status, &response.body)),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::backend::test_support::TestHttpServer;

    #[test]
    fn fetch_mkcol_and_conditional_put_over_tcp() {
        let server = TestHttpServer::start(7, |request, index| {
            assert_eq!(
                request.header("authorization"),
                Some("Basic YWxpY2U6c2VjcmV0")
            );
            match index {
                0 => {
                    assert_eq!(request.method, "GET");
                    assert_eq!(request.target, "/dav/team/switchinput/macos.json");
                    assert_eq!(request.header("if-none-match"), Some("\"etag-1\""));
                    (
                        200,
                        vec![("ETag".into(), "\"etag-2\"".into())],
                        b"{\"schema_version\":1}".to_vec(),
                    )
                }
                1 => {
                    assert_eq!(request.method, "MKCOL");
                    assert_eq!(request.target, "/dav/team");
                    (201, vec![], vec![])
                }
                2 => {
                    assert_eq!(request.method, "MKCOL");
                    assert_eq!(request.target, "/dav/team/switchinput");
                    (405, vec![], vec![])
                }
                3 | 6 => {
                    assert_eq!(request.method, "PUT");
                    assert_eq!(request.target, "/dav/team/switchinput/macos.json");
                    assert_eq!(request.header("content-type"), Some("application/json"));
                    assert_eq!(request.header("if-match"), Some("\"etag-2\""));
                    assert_eq!(request.header("if-none-match"), None);
                    assert_eq!(request.body, b"{}");
                    if index == 3 {
                        (204, vec![], vec![])
                    } else {
                        (412, vec![], b"precondition".to_vec())
                    }
                }
                _ => {
                    assert_eq!(request.method, "MKCOL");
                    (405, vec![], vec![])
                }
            }
        });
        let config = WebDavConfig {
            url: format!("{}/dav/", server.base_url()),
            username: "alice".into(),
            folder: "team".into(),
        };
        let backend = WebDavBackend::new(&config, "macos", "secret").unwrap();
        assert_eq!(
            backend.fetch(Some("\"etag-1\"")).unwrap(),
            RemoteFetch::Found {
                body: b"{\"schema_version\":1}".to_vec(),
                version: Some("\"etag-2\"".into()),
            }
        );
        backend
            .put(b"{}", PutCondition::IfVersion("\"etag-2\""))
            .expect("conditional put");
        assert!(matches!(
            backend.put(b"{}", PutCondition::IfVersion("\"etag-2\"")),
            Err(SyncError::Conflict(_))
        ));
        let requests = server.requests();
        assert_eq!(requests.len(), 7);
    }

    #[test]
    fn maps_missing_auth_to_unauthorized() {
        let server = TestHttpServer::start(1, |_request, _index| (401, vec![], b"denied".to_vec()));
        let config = WebDavConfig {
            url: server.base_url(),
            username: "alice".into(),
            folder: String::new(),
        };
        let backend = WebDavBackend::new(&config, "macos", "secret").unwrap();
        assert!(matches!(
            backend.fetch(None),
            Err(SyncError::Unauthorized(_))
        ));
    }

    #[test]
    fn treats_missing_ancestor_409_on_fetch_as_not_found() {
        let server = TestHttpServer::start(2, |_request, index| match index {
            0 => (
                409,
                vec![],
                b"<d:error xmlns:d=\"DAV:\" xmlns:s=\"http://ns.jianguoyun.com\"><s:exception>AncestorsNotFound</s:exception><s:message>The ancestors of this location does not found</s:message></d:error>".to_vec(),
            ),
            _ => (409, vec![], b"generic conflict".to_vec()),
        });
        let config = WebDavConfig {
            url: server.base_url(),
            username: "alice".into(),
            folder: String::new(),
        };
        let backend = WebDavBackend::new(&config, "macos", "secret").unwrap();
        assert_eq!(backend.fetch(None).unwrap(), RemoteFetch::NotFound);
        assert!(matches!(backend.fetch(None), Err(SyncError::Conflict(_))));
    }

    #[test]
    fn percent_encodes_non_ascii_and_spaces_in_base_url_without_double_encoding() {
        let cases = [
            (
                "/dav/我的坚果云/",
                "/dav/%E6%88%91%E7%9A%84%E5%9D%9A%E6%9E%9C%E4%BA%91/switchinput/macos.json",
            ),
            (
                "/dav/my folder/",
                "/dav/my%20folder/switchinput/macos.json",
            ),
            (
                "/dav/%E6%88%91%E7%9A%84/",
                "/dav/%E6%88%91%E7%9A%84/switchinput/macos.json",
            ),
            (
                "/remote.php/dav/files/alice@example.com/",
                "/remote.php/dav/files/alice@example.com/switchinput/macos.json",
            ),
        ];
        for (raw_path, expected_target) in cases {
            let server = TestHttpServer::start(1, |_request, _index| (404, vec![], vec![]));
            let config = WebDavConfig {
                url: format!("{}{}", server.base_url(), raw_path),
                username: "alice".into(),
                folder: String::new(),
            };
            let backend = WebDavBackend::new(&config, "macos", "secret").unwrap();
            assert_eq!(backend.fetch(None).unwrap(), RemoteFetch::NotFound);
            let requests = server.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].target, expected_target);
        }
    }
}

fn is_missing_ancestor_error(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    text.contains("ancestorsnotfound")
        || (text.contains("ancestor") && text.contains("not found"))
        || text.contains("does not exist")
}

impl SyncBackend for WebDavBackend {
    fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
        let mut headers = self.headers();
        if let Some(etag) = if_none_match {
            headers.push(("If-None-Match", etag.to_owned()));
        }
        let response = http_request("GET", &self.file_url(), &headers, None)?;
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
            409 if is_missing_ancestor_error(&response.body) => Ok(RemoteFetch::NotFound),
            401 | 403 => Err(status_error(response.status, &response.body)),
            _ => Err(status_error(response.status, &response.body)),
        }
    }

    fn put(&self, body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError> {
        self.ensure_parent_directories()?;
        let mut headers = self.headers();
        headers.push(("Content-Type", "application/json".to_owned()));
        match condition {
            PutCondition::CreateOnly => headers.push(("If-None-Match", "*".to_owned())),
            PutCondition::IfVersion(version) => {
                headers.push(("If-Match", version.to_owned()));
            }
            PutCondition::OverwriteExisting => {}
        }
        let response = http_request("PUT", &self.file_url(), &headers, Some(body))?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(status_error(response.status, &response.body))
        }
    }
}
