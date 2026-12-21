use crate::model::AzureBlobConfig;
use crate::sync::backend::{
    RemoteFetch, SyncBackend, SyncError, encode_path, http_request, remote_relative_path,
    status_error,
};

pub struct AzureBlobBackend {
    container_url: String,
    sas_token: String,
    folder: String,
    platform: String,
}

impl AzureBlobBackend {
    pub fn new(
        config: &AzureBlobConfig,
        platform: &str,
        sas_token: &str,
    ) -> Result<Self, SyncError> {
        let url = config.container_url.trim().trim_end_matches('/');
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(SyncError::InvalidConfig(
                "Azure Blob container URL must start with http:// or https://".to_owned(),
            ));
        }
        let token = sas_token.trim().trim_start_matches('?');
        if token.is_empty() {
            return Err(SyncError::InvalidConfig(
                "Azure SAS token is required".to_owned(),
            ));
        }
        Ok(Self {
            container_url: url.to_owned(),
            sas_token: token.to_owned(),
            folder: config.folder.trim().to_owned(),
            platform: platform.to_owned(),
        })
    }

    fn file_url(&self) -> String {
        let relative = remote_relative_path(&self.folder, &self.platform);
        format!(
            "{}/{}?{}",
            self.container_url,
            encode_path(&relative),
            self.sas_token
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::backend::test_support::TestHttpServer;

    #[test]
    fn blob_fetch_and_conditioned_writes_over_tcp() {
        let server = TestHttpServer::start(3, |request, index| match index {
            0 => {
                assert_eq!(request.method, "GET");
                assert_eq!(
                    request.target,
                    "/container/switchinput/macos.json?sv=2024&sig=abc"
                );
                assert_eq!(request.header("if-none-match"), Some("\"az-1\""));
                (
                    200,
                    vec![("ETag".into(), "\"az-2\"".into())],
                    b"{}".to_vec(),
                )
            }
            1 => {
                assert_eq!(request.method, "PUT");
                assert_eq!(request.header("x-ms-blob-type"), Some("BlockBlob"));
                assert_eq!(request.header("content-type"), Some("application/json"));
                assert_eq!(request.header("if-match"), Some("\"az-2\""));
                assert_eq!(request.header("if-none-match"), None);
                assert_eq!(request.body, b"{}");
                (201, vec![], vec![])
            }
            _ => {
                assert_eq!(request.method, "PUT");
                assert_eq!(request.header("if-none-match"), Some("*"));
                assert_eq!(request.header("if-match"), None);
                (412, vec![], b"precondition".to_vec())
            }
        });
        let config = AzureBlobConfig {
            container_url: format!("{}/container/", server.base_url()),
            folder: String::new(),
        };
        let backend = AzureBlobBackend::new(&config, "macos", "?sv=2024&sig=abc").unwrap();
        assert_eq!(
            backend.fetch(Some("\"az-1\"")).unwrap(),
            RemoteFetch::Found {
                body: b"{}".to_vec(),
                version: Some("\"az-2\"".into()),
            }
        );
        backend.put(b"{}", Some("\"az-2\"")).expect("update blob");
        assert!(matches!(
            backend.put(b"{}", None),
            Err(SyncError::Conflict(_))
        ));
        assert_eq!(server.requests().len(), 3);
    }
}

impl SyncBackend for AzureBlobBackend {
    fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
        let mut headers = Vec::new();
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
            401 | 403 => Err(status_error(response.status, &response.body)),
            _ => Err(status_error(response.status, &response.body)),
        }
    }

    fn put(&self, body: &[u8], expected_version: Option<&str>) -> Result<(), SyncError> {
        let mut headers = vec![
            ("x-ms-blob-type", "BlockBlob".to_owned()),
            ("Content-Type", "application/json".to_owned()),
        ];
        if let Some(version) = expected_version {
            headers.push(("If-Match", version.to_owned()));
        } else {
            headers.push(("If-None-Match", "*".to_owned()));
        }
        let response = http_request("PUT", &self.file_url(), &headers, Some(body))?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(status_error(response.status, &response.body))
        }
    }
}
