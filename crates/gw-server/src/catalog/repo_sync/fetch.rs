//! Where the catalog comes from and how its archive is fetched.
//!
//! Requests go through the SSRF-guarded client. The two public addresses answer directly, so a
//! redirect of them is refused; a custom address may redirect within its own host only.

use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use gw_common::net::{CallerHosts, NetClientBuilder, NetError, Url, encode_component};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::copy::MAX_ARCHIVE_BYTES;

/// Time for one archive.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest `ETag` that is kept.
const MAX_ETAG: usize = 256;

/// One address the catalog is read from.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
#[schema(as = CatalogSite)]
pub enum Site {
    /// The public repository on GitHub.
    Github,
    /// The public repository on the project's GitLab.
    Gitlab,
    /// The address in `catalog.custom_url`.
    Custom,
}

impl Site {
    /// Name for people.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
            Self::Custom => "the custom source",
        }
    }

    /// The other public repository.
    pub const fn other(self) -> Option<Self> {
        match self {
            Self::Github => Some(Self::Gitlab),
            Self::Gitlab => Some(Self::Github),
            Self::Custom => None,
        }
    }
}

/// The addresses of the public archives.
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// The one on GitHub.
    pub github: String,
    /// The one on GitLab.
    pub gitlab: String,
    /// Asked in place of every custom address, which has to be https outside tests.
    #[cfg(any(test, feature = "test-support"))]
    pub custom: Option<String>,
}

impl Endpoints {
    /// The address to ask for a custom source at `archive`.
    #[allow(clippy::unused_self, reason = "only tests answer with another address")]
    pub fn custom<'a>(&'a self, archive: &'a str) -> &'a str {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(url) = &self.custom {
            return url;
        }
        archive
    }
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            github:
                "https://codeload.github.com/rwobig93/Gameweaver-Catalog/tar.gz/refs/heads/stable"
                    .to_owned(),
            gitlab: "https://gitlab.wobig.tech/api/v4/projects/\
                     applications%2Fgameweaver-catalog/repository/archive.tar.gz?sha=stable"
                .to_owned(),
            #[cfg(any(test, feature = "test-support"))]
            custom: None,
        }
    }
}

/// The archive of `branch` of the repository at `url`, an address [`check_custom_url`] accepted.
/// An address that ends in `.tar.gz` or `.tgz` is an archive already.
pub fn custom_archive(url: &str, branch: &str) -> Result<String, String> {
    let parsed = Url::parse(url).map_err(|_| "must be a valid URL".to_owned())?;
    let host = parsed.host_str().unwrap_or_default();
    let path = parsed.path().trim_matches('/');
    if is_archive(path) {
        if is_github(host) {
            return github_archive(path).ok_or_else(|| GITHUB_ADDRESS.to_owned());
        }
        return Ok(url.to_owned());
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut encoded_branch = String::new();
    if is_github(host) {
        for (i, part) in branch.split('/').enumerate() {
            if i > 0 {
                encoded_branch.push('/');
            }
            encode_component(&mut encoded_branch, part);
        }
        return Ok(format!(
            "https://codeload.github.com/{path}/tar.gz/refs/heads/{encoded_branch}"
        ));
    }
    encode_component(&mut encoded_branch, branch);
    let mut project = String::new();
    encode_component(&mut project, path);
    let mut base = parsed;
    base.set_path("");
    Ok(format!(
        "{}/api/v4/projects/{project}/repository/archive.tar.gz?sha={encoded_branch}",
        base.as_str().trim_end_matches('/')
    ))
}

const GITHUB_ADDRESS: &str = "must be https://github.com/<owner>/<repository>, with the branch in \
     catalog.custom_branch; GitHub redirects its other downloads to another host, which is not \
     followed";

fn is_github(host: &str) -> bool {
    ["github.com", "www.github.com"]
        .iter()
        .any(|known| host.eq_ignore_ascii_case(known))
}

/// Where GitHub redirects the archive address `<owner>/<repository>/archive/<ref>.tar.gz` to.
fn github_archive(path: &str) -> Option<String> {
    let (repository, reference) = path.split_once("/archive/")?;
    let reference = reference
        .strip_suffix(".tar.gz")
        .filter(|r| !r.is_empty())?;
    (repository.split('/').count() == 2)
        .then(|| format!("https://codeload.github.com/{repository}/tar.gz/{reference}"))
}

fn is_archive(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    [".tar.gz", ".tgz"].iter().any(|end| path.ends_with(end))
}

/// Accept an empty value, or the https address of a GitHub or GitLab repository or of a
/// `.tar.gz` archive, without credentials, query or fragment.
pub fn check_custom_url(value: &str) -> Result<(), String> {
    crate::catalog::upstream_job::check_url(value)?;
    if value.is_empty() {
        return Ok(());
    }
    let url = Url::parse(value).map_err(|_| "must be a valid URL".to_owned())?;
    let path = url.path().trim_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    let plain = !path.contains('%') && parts.iter().all(|p| !p.is_empty());
    if url.host_str().is_some_and(is_github) {
        let known = if is_archive(path) {
            github_archive(path).is_some()
        } else {
            parts.len() == 2
        };
        return if plain && known {
            Ok(())
        } else {
            Err(GITHUB_ADDRESS.to_owned())
        };
    }
    if is_archive(path) || (plain && parts.len() >= 2) {
        Ok(())
    } else {
        Err(
            "must be the address of a GitHub or GitLab repository, such as \
             https://github.com/<owner>/<repository>, or of a .tar.gz archive"
                .into(),
        )
    }
}

/// Accept a branch name.
pub fn check_branch(value: &str) -> Result<(), String> {
    let fine = !value.is_empty()
        && !value.starts_with(['-', '/', '.'])
        && !value.ends_with(['/', '.'])
        && !value.contains("..")
        && !value.contains("//")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'));
    if fine {
        Ok(())
    } else {
        Err("must be a branch name of letters, digits and - _ . /".into())
    }
}

/// What an address answered.
#[derive(Debug)]
pub enum Answer {
    /// The archive.
    Archive {
        /// Its bytes.
        bytes: Vec<u8>,
        /// What to ask with the next time.
        etag: Option<String>,
    },
    /// Nothing changed since the archive the `ETag` belongs to.
    Unchanged,
    /// There is no such repository or branch.
    Missing,
}

/// Why an address gave no usable answer.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// No answer, or one that says to try later.
    #[error("{0}")]
    Unreachable(String),
    /// An answer that breaks a rule.
    #[error("{0}")]
    Refused(String),
}

impl From<NetError> for FetchError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::Timeout | NetError::Transport(_) | NetError::Setup(_) => {
                Self::Unreachable(error.to_string())
            }
            NetError::Blocked(_) | NetError::TooLarge(_) | NetError::InvalidUrl => {
                Self::Refused(error.to_string())
            }
        }
    }
}

/// Ask `url` for its archive, or whether it changed since `etag`.
pub async fn fetch(
    builder: NetClientBuilder,
    site: Site,
    url: &str,
    etag: Option<&str>,
) -> Result<Answer, FetchError> {
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .ok_or_else(|| FetchError::Refused("the address is not usable".into()))?;
    let mut builder = builder
        .caller_hosts(CallerHosts::new(&[host]))
        .timeout(FETCH_TIMEOUT);
    if site != Site::Custom {
        builder = builder.max_redirects(0);
    }
    let mut request = builder.build()?.get(url)?;
    if let Some(value) = etag.and_then(|e| HeaderValue::from_str(e).ok()) {
        request = request.header(header::IF_NONE_MATCH, value);
    }
    let reply = request.send(MAX_ARCHIVE_BYTES).await?;
    match reply.status {
        StatusCode::NOT_MODIFIED if etag.is_some() => Ok(Answer::Unchanged),
        StatusCode::OK => Ok(Answer::Archive {
            etag: text_of(&reply.headers, &header::ETAG),
            bytes: reply.body,
        }),
        StatusCode::NOT_FOUND => Ok(Answer::Missing),
        status if status.is_redirection() => Err(FetchError::Refused(
            "it answered with a redirect, which is not followed".into(),
        )),
        status => Err(FetchError::Unreachable(format!(
            "it answered {}",
            status.as_u16()
        ))),
    }
}

fn text_of(headers: &axum::http::HeaderMap, name: &HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= MAX_ETAG)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_public_addresses_are_the_two_repositories() {
        let endpoints = Endpoints::default();
        for (url, host) in [
            (&endpoints.github, "codeload.github.com"),
            (&endpoints.gitlab, "gitlab.wobig.tech"),
        ] {
            let url = Url::parse(url).unwrap();
            assert_eq!((url.scheme(), url.host_str()), ("https", Some(host)));
        }
        assert!(!endpoints.gitlab.contains(' '));
    }

    #[test]
    fn a_custom_repository_becomes_the_address_of_its_archive() {
        for (url, branch, archive) in [
            (
                "https://github.com/me/my-catalog",
                "feat/x",
                "https://codeload.github.com/me/my-catalog/tar.gz/refs/heads/feat/x",
            ),
            (
                "https://www.github.com/me/my-catalog.git",
                "stable",
                "https://codeload.github.com/me/my-catalog/tar.gz/refs/heads/stable",
            ),
            (
                "https://git.example.test:8443/a/b/catalog/",
                "feat/x",
                "https://git.example.test:8443/api/v4/projects/a%2Fb%2Fcatalog/repository/archive.tar.gz?sha=feat%2Fx",
            ),
            (
                "https://files.example.test/catalog.tar.gz",
                "stable",
                "https://files.example.test/catalog.tar.gz",
            ),
        ] {
            assert!(check_custom_url(url).is_ok(), "{url}");
            assert_eq!(custom_archive(url, branch).as_deref(), Ok(archive));
        }
    }

    /// GitHub answers these with a redirect to another host, which is not followed.
    #[test]
    fn an_archive_address_of_github_becomes_the_one_it_redirects_to() {
        for (path, archive) in [
            (
                "archive/refs/heads/feat/x.tar.gz",
                "tar.gz/refs/heads/feat/x",
            ),
            ("archive/refs/tags/v1.tar.gz", "tar.gz/refs/tags/v1"),
            ("archive/v1.2.0.tar.gz", "tar.gz/v1.2.0"),
        ] {
            let url = format!("https://github.com/me/my-catalog/{path}");
            assert_eq!(check_custom_url(&url), Ok(()));
            assert_eq!(
                custom_archive(&url, "stable"),
                Ok(format!(
                    "https://codeload.github.com/me/my-catalog/{archive}"
                ))
            );
        }
        for path in [
            "releases/download/v1/catalog.tar.gz",
            "archive/v1.tgz",
            "archive/.tar.gz",
            "raw/main/catalog.tar.gz",
        ] {
            let url = format!("https://github.com/me/my-catalog/{path}");
            let reason = check_custom_url(&url).unwrap_err();
            assert!(
                reason.contains("https://github.com/<owner>/<repository>"),
                "{reason}"
            );
        }
        let direct = "https://codeload.github.com/me/my-catalog/tar.gz/refs/heads/x.tar.gz";
        assert_eq!(custom_archive(direct, "stable").as_deref(), Ok(direct));
    }

    #[test]
    fn other_addresses_and_branches_are_refused() {
        assert!(check_custom_url("").is_ok());
        for url in [
            "http://github.com/a/b",
            "https://user@github.com/a/b",
            "https://github.com/a",
            "https://github.com/a/b/tree/main",
            "https://git.example.test/a%2Fb",
            "https://git.example.test/a//b",
            "https://git.example.test/a/b?ref=x",
            "file:///etc/passwd",
        ] {
            assert!(check_custom_url(url).is_err(), "{url}");
        }
        assert!(check_branch("feat/repository-structure").is_ok());
        for branch in ["", "-x", "a..b", "a b", "a?b", "/a", "a/", "a#b", "a%2Fb"] {
            assert!(check_branch(branch).is_err(), "{branch}");
        }
    }
}
