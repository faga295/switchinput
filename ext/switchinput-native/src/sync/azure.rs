use crate::model::AzureBlobConfig;
use crate::sync::backend::{
    PutCondition, RemoteFetch, SyncBackend, SyncError, encode_path, http_request,
    normalize_http_base_url, remote_relative_path_for_file, status_error,
};

pub struct AzureBlobBackend {
    container_url: String,
    sas_token: String,
    folder: String,
    file_name: String,
}

impl AzureBlobBackend {
    pub fn new(
        config: &AzureBlobConfig,
        platform: &str,
        sas_token: &str,
    ) -> Result<Self, SyncError> {
        Self::new_for_file(config, &format!("{platform}.json"), sas_token)
    }

    pub fn new_for_file(
        config: &AzureBlobConfig,
        file_name: &str,
        sas_token: &str,
    ) -> Result<Self, SyncError> {
        let container_url = normalize_http_base_url(
            &config.container_url,
            "Azure Blob container URL",
            "Azure Blob container URL must not include a query string or SAS token; enter the SAS token in the SAS token field",
        )?;
        let token = sas_token.trim().trim_start_matches('?');
        if token.is_empty() {
            return Err(SyncError::InvalidConfig(
                "Azure SAS token is required".to_owned(),
            ));
        }
        if token.chars().any(char::is_whitespace) {
            return Err(SyncError::InvalidConfig(
                "Azure SAS token must not contain whitespace".to_owned(),
            ));
        }
        Ok(Self {
            container_url,
            sas_token: token.to_owned(),
            folder: config.folder.trim().to_owned(),
            file_name: file_name.to_owned(),
        })
    }

    pub(crate) fn file_url(&self) -> String {
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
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
        backend
            .put(b"{}", PutCondition::IfVersion("\"az-2\""))
            .expect("update blob");
        assert!(matches!(
            backend.put(b"{}", PutCondition::CreateOnly),
            Err(SyncError::Conflict(_))
        ));
        assert_eq!(server.requests().len(), 3);
    }

    #[test]
    fn rejects_container_url_with_query_or_fragment() {
        let with_query = AzureBlobConfig {
            container_url: "https://acct.blob.core.windows.net/container?sv=2024&sig=TOPSECRET"
                .to_owned(),
            folder: String::new(),
        };
        assert!(matches!(
            AzureBlobBackend::new(&with_query, "macos", "sv=2024&sig=TOPSECRET"),
            Err(SyncError::InvalidConfig(_))
        ));

        let with_fragment = AzureBlobConfig {
            container_url: "https://acct.blob.core.windows.net/container#frag".to_owned(),
            folder: String::new(),
        };
        assert!(matches!(
            AzureBlobBackend::new(&with_fragment, "macos", "sv=2024&sig=TOPSECRET"),
            Err(SyncError::InvalidConfig(_))
        ));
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

    fn put(&self, body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError> {
        let mut headers = vec![
            ("x-ms-blob-type", "BlockBlob".to_owned()),
            ("Content-Type", "application/json".to_owned()),
        ];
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
