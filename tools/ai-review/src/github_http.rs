//! GitHub REST adapter: the only place that talks HTTP to the forge for pull
//! request data, issue comments and file contents.

use std::time::Duration;

use anyhow::Context;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use reqwest::{RequestBuilder, Url};
use serde::de::DeserializeOwned;

/// Production endpoint of the GitHub REST API.
const API_BASE: &str = "https://api.github.com";

/// Upper bound for one GitHub request, so a stalled call cannot hold the job.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest page GitHub serves on the list endpoints used here.
const PER_PAGE: usize = 100;

/// GitHub REST client bound to one token and one API base.
pub struct GitHubHttp {
    client: reqwest::Client,
    api_base: Url,
    token: String,
}

/// The pull request fields the review reads.
#[derive(Debug, serde::Deserialize)]
pub struct PullRequest {
    #[serde(default)]
    pub changed_files: Option<u64>,
    #[serde(default)]
    pub body: Option<String>,
    pub head: PullRequestHead,
}

/// The head commit of a pull request.
#[derive(Debug, serde::Deserialize)]
pub struct PullRequestHead {
    pub sha: String,
}

/// One changed file as listed by the pull request files endpoint.
#[derive(Debug, serde::Deserialize)]
pub struct PullRequestFile {
    pub filename: String,
    pub status: String,
    #[serde(default)]
    pub previous_filename: Option<String>,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub patch: Option<String>,
}

/// One issue comment on the pull request conversation.
#[derive(Debug, serde::Deserialize)]
pub struct IssueComment {
    pub id: u64,
    #[serde(default)]
    pub user: Option<CommentAuthor>,
    #[serde(default)]
    pub body: Option<String>,
}

impl IssueComment {
    /// Login of the comment author, empty when GitHub reports no user
    /// (a deleted account), which never matches a trusted author.
    #[must_use]
    pub fn author_login(&self) -> &str {
        self.user.as_ref().map_or("", |user| user.login.as_str())
    }
}

/// The author of a comment.
#[derive(Debug, serde::Deserialize)]
pub struct CommentAuthor {
    pub login: String,
}

/// A contents endpoint answer for a single path.
#[derive(Debug, serde::Deserialize)]
struct FileContent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    encoding: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

impl GitHubHttp {
    /// Builds the adapter against the production GitHub API.
    pub fn new(token: String) -> anyhow::Result<Self> {
        Self::with_api_base(API_BASE, token)
    }

    /// Builds the adapter against `api_base`, used by tests to target a local
    /// server.
    pub fn with_api_base(api_base: &str, token: String) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("ai-review-bot/0.1")
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build GitHub HTTP client")?;
        let api_base = Url::parse(api_base).context("invalid GitHub API base URL")?;
        if api_base.cannot_be_a_base() {
            anyhow::bail!("GitHub API base URL cannot carry a path");
        }
        Ok(Self {
            client,
            api_base,
            token,
        })
    }

    /// Fetches one pull request.
    pub async fn pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> anyhow::Result<PullRequest> {
        let url = self.endpoint(&["repos", owner, repo, "pulls", &number.to_string()])?;
        self.send_json(self.authorized(self.client.get(url))).await
    }

    /// Lists every changed file of a pull request, across all pages.
    pub async fn pull_request_files(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> anyhow::Result<Vec<PullRequestFile>> {
        let url = self.endpoint(&["repos", owner, repo, "pulls", &number.to_string(), "files"])?;
        self.all_pages(url).await
    }

    /// Lists every issue comment of a pull request, across all pages.
    pub async fn issue_comments(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> anyhow::Result<Vec<IssueComment>> {
        let url = self.endpoint(&[
            "repos",
            owner,
            repo,
            "issues",
            &number.to_string(),
            "comments",
        ])?;
        self.all_pages(url).await
    }

    /// Creates an issue comment on a pull request.
    pub async fn create_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> anyhow::Result<()> {
        let url = self.endpoint(&[
            "repos",
            owner,
            repo,
            "issues",
            &number.to_string(),
            "comments",
        ])?;
        let request = self
            .client
            .post(url)
            .json(&serde_json::json!({ "body": body }));
        self.send_unit(self.authorized(request)).await
    }

    /// Replaces the body of an existing issue comment.
    pub async fn update_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        comment_id: u64,
        body: &str,
    ) -> anyhow::Result<()> {
        let url = self.endpoint(&[
            "repos",
            owner,
            repo,
            "issues",
            "comments",
            &comment_id.to_string(),
        ])?;
        let request = self
            .client
            .patch(url)
            .json(&serde_json::json!({ "body": body }));
        self.send_unit(self.authorized(request)).await
    }

    /// Replaces the description of a pull request.
    pub async fn update_pull_request_body(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> anyhow::Result<()> {
        let url = self.endpoint(&["repos", owner, repo, "pulls", &number.to_string()])?;
        let request = self
            .client
            .patch(url)
            .json(&serde_json::json!({ "body": body }));
        self.send_unit(self.authorized(request)).await
    }

    /// Fetches the text of `path` at commit `sha`. Returns `Ok(None)` when the
    /// path is not a regular file or its content is not UTF-8 text. A missing
    /// path surfaces as an `Err`.
    pub async fn file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        sha: &str,
    ) -> anyhow::Result<Option<String>> {
        let mut segments = vec!["repos", owner, repo, "contents"];
        segments.extend(path.split('/'));
        let mut url = self.endpoint(&segments)?;
        url.query_pairs_mut().append_pair("ref", sha);
        let content: serde_json::Value = self
            .send_json(self.authorized(self.client.get(url)))
            .await?;
        Ok(decode_file_content(content))
    }

    /// Builds an endpoint URL from raw path segments, each one percent-encoded
    /// so an owner, repository or file name can never alter the route.
    fn endpoint(&self, segments: &[&str]) -> anyhow::Result<Url> {
        let mut url = self.api_base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("GitHub API base URL cannot carry a path"))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    fn authorized(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    /// Reads every page of a list endpoint. A page shorter than [`PER_PAGE`]
    /// is the last one. Pages are requested by number on the same URL rather
    /// than by following a `Link` header, so the token is only ever sent to
    /// the configured API base.
    async fn all_pages<T: DeserializeOwned>(&self, url: Url) -> anyhow::Result<Vec<T>> {
        let mut all = Vec::new();
        let mut page = 1_usize;
        loop {
            let request = self
                .client
                .get(url.clone())
                .query(&[("per_page", PER_PAGE), ("page", page)]);
            let current: Vec<T> = self.send_json(self.authorized(request)).await?;
            let is_last = current.len() < PER_PAGE;
            all.extend(current);
            if is_last {
                return Ok(all);
            }
            page = page
                .checked_add(1)
                .context("GitHub pagination overflowed")?;
        }
    }

    async fn send_json<T: DeserializeOwned>(&self, request: RequestBuilder) -> anyhow::Result<T> {
        request
            .send()
            .await
            .context("GitHub request failed")?
            .error_for_status()
            .context("GitHub rejected the request")?
            .json()
            .await
            .context("failed to decode GitHub response")
    }

    async fn send_unit(&self, request: RequestBuilder) -> anyhow::Result<()> {
        request
            .send()
            .await
            .context("GitHub request failed")?
            .error_for_status()
            .context("GitHub rejected the request")?;
        Ok(())
    }
}

/// Decodes a contents endpoint answer into UTF-8 text. Anything other than a
/// base64-encoded regular file (a directory listing, a submodule, a symlink,
/// a file too large to be inlined) or a payload that is not UTF-8 yields
/// `None`.
fn decode_file_content(answer: serde_json::Value) -> Option<String> {
    let file: FileContent = serde_json::from_value(answer).ok()?;
    if file.kind != "file" || file.encoding.as_deref() != Some("base64") {
        return None;
    }
    let compact: String = file
        .content?
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect();
    let bytes = STANDARD.decode(compact).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> GitHubHttp {
        GitHubHttp::with_api_base("https://api.github.test", "token".to_string()).expect("client")
    }

    #[test]
    fn endpoint_percent_encodes_every_segment() {
        let url = client()
            .endpoint(&[
                "repos",
                "owner",
                "repo",
                "contents",
                "dir with space",
                "a?b#c.rs",
            ])
            .expect("url");
        assert_eq!(
            url.as_str(),
            "https://api.github.test/repos/owner/repo/contents/dir%20with%20space/a%3Fb%23c.rs"
        );
    }

    #[test]
    fn endpoint_keeps_a_segment_from_climbing_the_route() {
        let url = client()
            .endpoint(&["repos", "owner", "repo", "contents", "..", "x"])
            .expect("url");
        assert!(url.path().starts_with("/repos/owner/repo/contents/"));
    }

    #[test]
    fn endpoint_extends_a_base_that_carries_a_path() {
        let client = GitHubHttp::with_api_base("https://forge.test/api/v3/", "token".to_string())
            .expect("client");
        let url = client.endpoint(&["repos", "o", "r"]).expect("url");
        assert_eq!(url.as_str(), "https://forge.test/api/v3/repos/o/r");
    }

    #[test]
    fn decodes_a_base64_file_wrapped_over_several_lines() {
        let encoded = STANDARD.encode("fn main() {}\n");
        let wrapped = format!("{}\n{}\n", &encoded[..8], &encoded[8..]);
        let answer =
            serde_json::json!({ "type": "file", "encoding": "base64", "content": wrapped });
        assert_eq!(
            decode_file_content(answer).as_deref(),
            Some("fn main() {}\n")
        );
    }

    #[test]
    fn a_directory_listing_is_not_file_content() {
        let answer = serde_json::json!([{ "type": "file", "name": "a.rs" }]);
        assert_eq!(decode_file_content(answer), None);
    }

    #[test]
    fn a_submodule_or_an_uninlined_file_is_not_file_content() {
        let submodule = serde_json::json!({ "type": "submodule", "encoding": null });
        let too_large = serde_json::json!({ "type": "file", "encoding": "none", "content": "" });
        assert_eq!(decode_file_content(submodule), None);
        assert_eq!(decode_file_content(too_large), None);
    }

    #[test]
    fn binary_content_is_not_file_content() {
        let answer = serde_json::json!({
            "type": "file",
            "encoding": "base64",
            "content": STANDARD.encode([0xff_u8, 0xfe, 0x00])
        });
        assert_eq!(decode_file_content(answer), None);
    }

    #[test]
    fn a_comment_without_user_has_an_empty_author() {
        let comment: IssueComment =
            serde_json::from_value(serde_json::json!({ "id": 1, "user": null, "body": "x" }))
                .expect("comment");
        assert_eq!(comment.author_login(), "");
    }
}
