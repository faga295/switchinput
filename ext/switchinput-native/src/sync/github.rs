use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::model::GitHubConfig;
use crate::sync::backend::{
    PutCondition, RemoteFetch, SyncBackend, SyncError, encode_component, encode_path, http_request,
    remote_relative_path_for_file, status_error,
};

const GITHUB_COMMIT_AUTHOR_NAME: &str = "github-actions[bot]";
const GITHUB_COMMIT_AUTHOR_EMAIL: &str = "41898282+github-actions[bot]@users.noreply.github.com";

pub struct GitHubBackend {
    api_base: String,
    owner: String,
    repo: String,
    branch: String,
    folder: String,
    file_name: String,
    token: String,
    last_sha: Mutex<Option<String>>,
}

impl GitHubBackend {
    pub fn new(config: &GitHubConfig, platform: &str, token: &str) -> Result<Self, SyncError> {
        Self::with_api_base(config, platform, token, "https://api.github.com")
    }

    pub fn new_for_file(
        config: &GitHubConfig,
        file_name: &str,
        token: &str,
    ) -> Result<Self, SyncError> {
        Self::with_api_base_for_file(config, file_name, token, "https://api.github.com")
    }

    pub fn with_api_base(
        config: &GitHubConfig,
        platform: &str,
        token: &str,
        api_base: &str,
    ) -> Result<Self, SyncError> {
        Self::with_api_base_for_file(config, &format!("{platform}.json"), token, api_base)
    }

    pub fn with_api_base_for_file(
        config: &GitHubConfig,
        file_name: &str,
        token: &str,
        api_base: &str,
    ) -> Result<Self, SyncError> {
        let repo_value = config.repo.trim();
        let mut parts = repo_value.split('/');
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default();
        let valid_component = |value: &str| {
            !value.is_empty()
                && value != "."
                && value != ".."
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        };
        if !valid_component(owner) || !valid_component(repo) || parts.next().is_some() {
            return Err(SyncError::InvalidConfig(
                "GitHub repository must use owner/repo format".to_owned(),
            ));
        }
        if token.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "GitHub token is required".to_owned(),
            ));
        }
        Ok(Self {
            api_base: api_base.trim_end_matches('/').to_owned(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: config.branch.trim().to_owned(),
            folder: config.folder.trim().to_owned(),
            file_name: file_name.to_owned(),
            token: token.trim().to_owned(),
            last_sha: Mutex::new(None),
        })
    }

    fn request_headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Bearer {}", self.token)),
            ("Accept", "application/vnd.github+json".to_owned()),
            ("User-Agent", "SwitchInput".to_owned()),
            ("X-GitHub-Api-Version", "2022-11-28".to_owned()),
        ]
    }

    fn repo_path(&self) -> String {
        format!("/repos/{}/{}", self.owner, self.repo)
    }

    fn resolve_branch(&self) -> Result<String, SyncError> {
        if !self.branch.is_empty() {
            return Ok(self.branch.clone());
        }
        let url = format!("{}{}", self.api_base, self.repo_path());
        let response = http_request("GET", &url, &self.request_headers(), None)?;
        if response.status != 200 {
            return Err(status_error(response.status, &response.body));
        }
        let payload: Value = serde_json::from_slice(&response.body).map_err(|err| {
            SyncError::Network(format!("Invalid GitHub repository response: {err}"))
        })?;
        Ok(payload
            .get("default_branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("main")
            .to_owned())
    }

    pub(crate) fn contents_url(&self, branch: &str) -> String {
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
        format!(
            "{}{}/contents/{}?ref={}",
            self.api_base,
            self.repo_path(),
            encode_path(&relative),
            encode_component(branch)
        )
    }

    fn cached_sha(&self, expected_version: Option<&str>) -> Option<String> {
        self.last_sha
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .or_else(|| expected_version.and_then(sha_from_version))
    }
}

fn sha_from_version(version: &str) -> Option<String> {
    let trimmed = version
        .trim()
        .strip_prefix("W/")
        .or_else(|| version.trim().strip_prefix("w/"))
        .unwrap_or_else(|| version.trim())
        .trim_matches('"');
    (trimmed.len() == 40 && trimmed.chars().all(|ch| ch.is_ascii_hexdigit()))
        .then(|| trimmed.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::backend::test_support::TestHttpServer;
    use serde_json::Value;

    #[test]
    fn fetch_304_200_and_put_with_sha_over_tcp() {
        let remote_body = br#"{"schema_version":1,"platform":"macos","rules":{}}"#;
        let server = TestHttpServer::start(3, move |request, index| match index {
            0 => (304, vec![], vec![]),
            1 => {
                let payload = json!({
                    "content": STANDARD.encode(remote_body),
                    "sha": "0123456789abcdef0123456789abcdef01234567",
                    "encoding": "base64",
                });
                (
                    200,
                    vec![("ETag".into(), "\"etag-2\"".into())],
                    serde_json::to_vec(&payload).unwrap(),
                )
            }
            _ => {
                assert_eq!(request.method, "PUT");
                assert_eq!(request.header("authorization"), Some("Bearer token-123"));
                assert_eq!(
                    request.header("accept"),
                    Some("application/vnd.github+json")
                );
                assert_eq!(request.header("user-agent"), Some("SwitchInput"));
                assert_eq!(request.header("x-github-api-version"), Some("2022-11-28"));
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(payload["branch"], "feature-x");
                assert_eq!(
                    payload["sha"],
                    "0123456789abcdef0123456789abcdef01234567"
                );
                assert_eq!(payload["author"]["name"], GITHUB_COMMIT_AUTHOR_NAME);
                assert_eq!(payload["author"]["email"], GITHUB_COMMIT_AUTHOR_EMAIL);
                assert_eq!(payload["committer"]["name"], GITHUB_COMMIT_AUTHOR_NAME);
                assert_eq!(payload["committer"]["email"], GITHUB_COMMIT_AUTHOR_EMAIL);
                assert_eq!(
                    payload["content"].as_str().unwrap(),
                    STANDARD.encode(b"{\"schema_version\":1}")
                );
                (
                    200,
                    vec![],
                    br#"{"content":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}"#.to_vec(),
                )
            }
        });
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: "feature-x".into(),
            folder: "/team/".into(),
        };
        let backend =
            GitHubBackend::with_api_base(&config, "macos", "token-123", &server.base_url())
                .expect("github backend");

        assert_eq!(
            backend.fetch(Some("\"etag-1\"")).unwrap(),
            RemoteFetch::NotModified
        );
        assert_eq!(
            backend.fetch(None).unwrap(),
            RemoteFetch::Found {
                body: remote_body.to_vec(),
                version: Some("\"etag-2\"".into()),
            }
        );
        backend
            .put(br#"{"schema_version":1}"#, PutCondition::IfVersion("\"etag-2\""))
            .expect("put succeeds");

        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[0].target,
            "/repos/owner/repo/contents/team/switchinput/macos.json?ref=feature-x"
        );
        assert_eq!(requests[0].header("if-none-match"), Some("\"etag-1\""));
        assert_eq!(requests[2].header("if-none-match"), None);
    }

    #[test]
    fn resolves_default_branch_and_first_commit_omits_sha() {
        let server = TestHttpServer::start(4, |request, index| match index {
            0 | 2 => {
                assert_eq!(request.method, "GET");
                assert_eq!(request.target, "/repos/owner/repo");
                (200, vec![], br#"{"default_branch":"trunk"}"#.to_vec())
            }
            1 => {
                assert_eq!(
                    request.target,
                    "/repos/owner/repo/contents/switchinput/macos.json?ref=trunk"
                );
                (404, vec![], b"{}".to_vec())
            }
            _ => {
                assert_eq!(request.method, "PUT");
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(payload["branch"], "trunk");
                assert!(payload.get("sha").is_none());
                assert_eq!(payload["author"]["name"], GITHUB_COMMIT_AUTHOR_NAME);
                assert_eq!(payload["author"]["email"], GITHUB_COMMIT_AUTHOR_EMAIL);
                assert_eq!(payload["committer"]["name"], GITHUB_COMMIT_AUTHOR_NAME);
                assert_eq!(payload["committer"]["email"], GITHUB_COMMIT_AUTHOR_EMAIL);
                (201, vec![], b"{}".to_vec())
            }
        });
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: String::new(),
            folder: String::new(),
        };
        let backend =
            GitHubBackend::with_api_base(&config, "macos", "token", &server.base_url()).unwrap();
        assert_eq!(backend.fetch(None).unwrap(), RemoteFetch::NotFound);
        backend
            .put(b"{}", PutCondition::CreateOnly)
            .expect("first commit");
        let requests = server.requests();
        assert_eq!(requests.len(), 4);
    }

    #[test]
    fn maps_auth_and_conflict_statuses() {
        let unauthorized = TestHttpServer::start(1, |_request, _index| (401, vec![], b"no".to_vec()));
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: "main".into(),
            folder: String::new(),
        };
        let backend = GitHubBackend::with_api_base(
            &config,
            "macos",
            "token",
            &unauthorized.base_url(),
        )
        .unwrap();
        assert!(matches!(
            backend.fetch(None),
            Err(SyncError::Unauthorized(_))
        ));

        let conflict = TestHttpServer::start(1, |_request, _index| (422, vec![], b"conflict".to_vec()));
        let backend =
            GitHubBackend::with_api_base(&config, "macos", "token", &conflict.base_url()).unwrap();
        assert!(matches!(
            backend.put(b"{}", PutCondition::CreateOnly),
            Err(SyncError::Conflict(_))
        ));
    }

    #[test]
    fn push_after_304_reuses_content_sha_from_previous_fetch() {
        let remote_body = br#"{"schema_version":1,"platform":"macos","rules":{}}"#;
        let server = TestHttpServer::start(3, move |request, index| match index {
            0 => {
                assert_eq!(request.header("if-none-match"), None);
                let payload = json!({
                    "content": STANDARD.encode(remote_body),
                    "sha": "0123456789abcdef0123456789abcdef01234567",
                });
                (
                    200,
                    vec![("ETag".into(), "\"etag-1\"".into())],
                    serde_json::to_vec(&payload).unwrap(),
                )
            }
            1 => {
                assert_eq!(request.header("if-none-match"), Some("\"etag-1\""));
                (304, vec![], vec![])
            }
            _ => {
                assert_eq!(request.method, "PUT");
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(
                    payload["sha"],
                    "0123456789abcdef0123456789abcdef01234567"
                );
                (200, vec![], b"{}".to_vec())
            }
        });
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: "main".into(),
            folder: String::new(),
        };
        let backend =
            GitHubBackend::with_api_base(&config, "macos", "token", &server.base_url()).unwrap();
        let found = backend.fetch(None).expect("initial fetch");
        let RemoteFetch::Found { version, .. } = found else {
            panic!("expected found");
        };
        assert_eq!(version.as_deref(), Some("\"etag-1\""));
        assert_eq!(
            backend.fetch(version.as_deref()).unwrap(),
            RemoteFetch::NotModified
        );
        backend
            .put(
                b"{}",
                PutCondition::IfVersion(version.as_deref().unwrap()),
            )
            .expect("304 push uses cached sha");
    }

    #[test]
    fn conditional_put_without_cached_sha_requests_refetch() {
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: "main".into(),
            folder: String::new(),
        };
        let backend = GitHubBackend::with_api_base(
            &config,
            "macos",
            "token",
            "http://127.0.0.1:1",
        )
        .unwrap();
        assert!(matches!(
            backend.put(b"{}", PutCondition::IfVersion("\"opaque-etag\"")),
            Err(SyncError::Conflict(_))
        ));
    }

    #[test]
    fn resolve_branch_returns_error_on_non_200_instead_of_falling_back_to_main() {
        let config = GitHubConfig {
            repo: "owner/repo".into(),
            branch: String::new(),
            folder: String::new(),
        };

        for status in [404u16, 429, 503] {
            let server = TestHttpServer::start(1, move |_request, _index| {
                (status, vec![], b"repo metadata failed".to_vec())
            });
            let backend =
                GitHubBackend::with_api_base(&config, "macos", "token", &server.base_url())
                    .unwrap();
            let result = backend.fetch(None);
            assert!(
                matches!(result, Err(SyncError::Network(_))),
                "expected Network error for status {status}, got {result:?}"
            );
            let requests = server.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].target, "/repos/owner/repo");
        }
    }

    #[test]
    fn rejects_malformed_repo_slugs() {
        for repo in [
            "git@github.com:owner/repo",
            "owner/repo?tab=readme-ov-file",
            "owner/repo#readme",
            "owner/..",
            "./repo",
            "owner/.",
            "owner/repo/extra",
            "owner / repo",
            "",
        ] {
            let config = GitHubConfig {
                repo: repo.to_owned(),
                branch: "main".into(),
                folder: String::new(),
            };
            let err = GitHubBackend::with_api_base(
                &config,
                "macos",
                "token",
                "https://api.github.com",
            )
            .err()
            .unwrap_or_else(|| panic!("expected repo {repo:?} to be rejected"));
            assert_eq!(
                err,
                SyncError::InvalidConfig(
                    "GitHub repository must use owner/repo format".to_owned()
                ),
                "unexpected error for repo {repo:?}"
            );
        }
    }
}

impl SyncBackend for GitHubBackend {
    fn fetch(&self, if_none_match: Option<&str>) -> Result<RemoteFetch, SyncError> {
        let branch = self.resolve_branch()?;
        let url = self.contents_url(&branch);
        let mut headers = self.request_headers();
        if let Some(etag) = if_none_match {
            headers.push(("If-None-Match", etag.to_owned()));
        }
        let response = http_request("GET", &url, &headers, None)?;
        match response.status {
            200 => {
                let payload: Value = serde_json::from_slice(&response.body).map_err(|err| {
                    SyncError::Network(format!("Invalid GitHub contents response: {err}"))
                })?;
                let encoded = payload
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SyncError::Network("GitHub response is missing content".to_owned())
                    })?;
                let compact: String = encoded.chars().filter(|ch| !ch.is_whitespace()).collect();
                let body = STANDARD
                    .decode(compact.as_bytes())
                    .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(compact.as_bytes()))
                    .map_err(|err| {
                        SyncError::Network(format!("Invalid GitHub base64 content: {err}"))
                    })?;
                let sha = payload
                    .get("sha")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Ok(mut guard) = self.last_sha.lock() {
                    *guard = sha.clone();
                }
                let etag = response.header("etag").map(str::to_owned);
                Ok(RemoteFetch::Found {
                    body,
                    version: etag.or(sha),
                })
            }
            304 => Ok(RemoteFetch::NotModified),
            404 => Ok(RemoteFetch::NotFound),
            401 | 403 => Err(status_error(response.status, &response.body)),
            _ => Err(status_error(response.status, &response.body)),
        }
    }

    fn put(&self, body: &[u8], condition: PutCondition<'_>) -> Result<(), SyncError> {
        let branch = self.resolve_branch()?;
        let relative = remote_relative_path_for_file(&self.folder, &self.file_name);
        let url = format!(
            "{}{}/contents/{}",
            self.api_base,
            self.repo_path(),
            encode_path(&relative)
        );
        let sha = match condition {
            PutCondition::CreateOnly => None,
            PutCondition::IfVersion(version) => {
                let Some(sha) = self.cached_sha(Some(version)) else {
                    return Err(SyncError::Conflict(
                        "GitHub content sha is unavailable; refetch is required".to_owned(),
                    ));
                };
                Some(sha)
            }
            PutCondition::OverwriteExisting => {
                let Some(sha) = self.cached_sha(None) else {
                    return Err(SyncError::Conflict(
                        "GitHub content sha is unavailable; refetch is required".to_owned(),
                    ));
                };
                Some(sha)
            }
        };
        let mut payload = json!({
            "message": "Update SwitchInput rules",
            "content": STANDARD.encode(body),
            "branch": branch,
            "author": {
                "name": GITHUB_COMMIT_AUTHOR_NAME,
                "email": GITHUB_COMMIT_AUTHOR_EMAIL,
            },
            "committer": {
                "name": GITHUB_COMMIT_AUTHOR_NAME,
                "email": GITHUB_COMMIT_AUTHOR_EMAIL,
            },
        });
        if let Some(sha) = sha
            && let Some(object) = payload.as_object_mut()
        {
            object.insert("sha".to_owned(), Value::String(sha));
        }
        let payload_bytes = serde_json::to_vec(&payload)
            .map_err(|err| SyncError::Network(format!("Failed to encode GitHub request: {err}")))?;
        let mut headers = self.request_headers();
        headers.push(("Content-Type", "application/json".to_owned()));
        let response = http_request("PUT", &url, &headers, Some(&payload_bytes))?;
        if (200..300).contains(&response.status) {
            if let Ok(payload) = serde_json::from_slice::<Value>(&response.body)
                && let Some(sha) = payload
                    .get("content")
                    .and_then(|content| content.get("sha"))
                    .and_then(Value::as_str)
                && let Ok(mut guard) = self.last_sha.lock()
            {
                *guard = Some(sha.to_owned());
            }
            Ok(())
        } else {
            Err(status_error(response.status, &response.body))
        }
    }
}
