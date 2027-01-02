//! Upstream version checks of manual games.
//!
//! A game's check names a URL and selectors for the version, and optionally for a download URL
//! and its hash. Every request goes through the SSRF-guarded client of `gw_common::net`: https
//! only (plain http only for hosts on `net.allowed_private_hosts`), at most 3 redirects, a 5 MiB
//! cap per response, and every request and redirect hop must stay on the game's
//! `allowed_download_hosts`. A hash published as SHA-1 only detects corruption; it does not
//! protect against a malicious mirror, and any hash that comes from the vendor's own host only
//! shows that the file is the one the vendor offers.
//!
//! An address that is built from the selected version, and the file a hash is read from, are
//! `https` in every case, redirects included.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gw_common::net::{
    CallerHosts, HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist, Url,
};
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_db::{Db, new_id};
use gw_gamedef::Os;
use gw_protocol::browser::NotificationLevel;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::files::{
    FileFormat, FileStore, HashAlgo, StoreError, clean_filename, clean_version, current_for,
};
use super::selectors::{Body, Selector};
use super::templates::{
    OS, VERSION, Values, check_pattern, digest, is_value_name, published_digest, version_in,
};
use crate::auth::oidc::ALLOWED_PRIVATE_HOSTS;
use crate::auth::{now, timestamp};
use crate::catalog::discovery::os_name;
use crate::catalog::source::{CheckFuture, SourceError, VersionInfo, VersionSource};
use crate::catalog::systems::Systems;
use crate::events::EventBus;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Schedule};
use crate::notifications::{NewNotification, Notifier};
use crate::settings::Settings;

/// Largest response of a check request.
pub const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
/// Most redirects followed per request.
pub const MAX_REDIRECTS: usize = 3;
/// Most allowed download hosts per game.
pub const MAX_HOSTS: usize = 16;
/// Time a check request may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// Time an artifact download may take.
const FETCH_TIMEOUT: Duration = Duration::from_mins(45);
/// How often enabled checks run.
const INTERVAL: Duration = Duration::from_hours(1);
/// Placeholder of a follow selector replaced by the version the first response named.
pub const VERSION_TOKEN: &str = "{version}";
/// Placeholder of the vendor's name of an operating system.
const OS_TOKEN: &str = "{os}";
/// Longest stored error text.
const MAX_ERROR_LEN: usize = 500;
/// Most named values besides the version.
const MAX_VALUES: usize = 8;

/// A second request to make after the first, such as Minecraft's version manifest pointing at
/// one JSON document per version. Exactly one of the two fields is set.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Follow {
    /// Selector on the first response giving the URL of the second. `{version}` stands for
    /// the selected version, for example `$.versions[?@.id=='{version}'].url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_selector: Option<String>,
    /// The https URL of the second response with `{version}` in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_template: Option<String>,
}

/// A file of the vendor that names the hash of the download: either nothing but the hash, or a
/// list with a hash and a file name per line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HashFile {
    /// Its https URL; `{version}` and the names in `values` stand for what was selected.
    pub url_template: String,
}

/// How the vendor names the operating systems in its downloads. A system without a name gets no
/// file.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct OsNames {
    /// The name for Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<String>,
    /// The name for Linux.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<String>,
}

impl OsNames {
    /// Every named system with its name.
    fn named(&self) -> impl Iterator<Item = (Os, &str)> {
        [(Os::Windows, &self.windows), (Os::Linux, &self.linux)]
            .into_iter()
            .filter_map(|(os, name)| Some((os, name.as_deref()?)))
    }
}

/// What to fetch and which parts of the answer to use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VersionCheckConfig {
    /// URL to fetch; https unless the host is on `net.allowed_private_hosts`.
    pub url: String,
    /// Selector of the version in the first response: `.` for the whole body or a `JSONPath`.
    pub version_selector: String,
    /// Where the version stands in the selected text, when that is a file name or an address:
    /// `game-server-{version}.zip` is compared with its last part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_pattern: Option<String>,
    /// For vendors with one file per operating system: the text that `{os}` stands for in the
    /// download URL, the file name and the hash, in selectors too. Each named system gets its
    /// own file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_names: Option<OsNames>,
    /// Selector of the download URL, in the second response when `follow` is set.
    #[serde(default)]
    pub download_url_selector: Option<String>,
    /// Selector of the published hash of the download, in the same response.
    #[serde(default)]
    pub hash_selector: Option<String>,
    /// Algorithm of the published hash.
    #[serde(default = "default_algo")]
    pub hash_algo: HashAlgo,
    /// One further request whose response the download selectors read.
    #[serde(default)]
    pub follow: Option<Follow>,
    /// Further values by name, each a selector on the response the download selectors read.
    /// The templates name them like `{version}`. A name is a lower-case letter followed by
    /// letters, digits and `_`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, String>,
    /// The version to record, built from `{version}` and `values`, for vendors that publish
    /// several builds of one version: `{version}-{build}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_template: Option<String>,
    /// The https download URL built from `{version}` and `values`, instead of
    /// `download_url_selector`. Its host is fixed and one of the allowed ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url_template: Option<String>,
    /// Name of the downloaded file when the URL does not end with it. It says how the file is
    /// unpacked and which line of a `hash_file` list belongs to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name_template: Option<String>,
    /// A file with the hash of the download, instead of `hash_selector`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_file: Option<HashFile>,
}

impl VersionCheckConfig {
    /// Whether the check uses what the first servers with version checks cannot read.
    pub fn builds_addresses(&self) -> bool {
        !self.values.is_empty()
            || self.version_pattern.is_some()
            || self.os_names.is_some()
            || self.version_template.is_some()
            || self.download_url_template.is_some()
            || self.file_name_template.is_some()
            || self.hash_file.is_some()
            || self
                .follow
                .as_ref()
                .is_some_and(|f| f.url_template.is_some())
    }

    /// Trim the optional texts; empty ones count as absent.
    fn normalize(&mut self) {
        let follow = self.follow.as_mut();
        let (selector, template) = follow.map_or((None, None), |f| {
            (Some(&mut f.url_selector), Some(&mut f.url_template))
        });
        let names = self.os_names.as_mut();
        let (windows, linux) =
            names.map_or((None, None), |n| (Some(&mut n.windows), Some(&mut n.linux)));
        for text in [
            &mut self.version_pattern,
            &mut self.version_template,
            &mut self.download_url_template,
            &mut self.file_name_template,
        ]
        .into_iter()
        .chain(selector)
        .chain(template)
        .chain(windows)
        .chain(linux)
        {
            *text = text
                .take()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty());
        }
        if let Some(file) = &mut self.hash_file {
            file.url_template = file.url_template.trim().to_owned();
        }
    }

    /// Check everything that is built from the selected values.
    fn check_templates(&self, hosts: &CallerHosts) -> Result<(), String> {
        if self.values.len() > MAX_VALUES {
            return Err(format!("config.values: at most {MAX_VALUES}"));
        }
        let reserved = |name: &str| [VERSION, OS].contains(&name);
        if let Some(bad) = (self.values.keys()).find(|n| !is_value_name(n) || reserved(n)) {
            return Err(format!("config.values: {bad:?} is not a usable name"));
        }
        if let Some(pattern) = &self.version_pattern {
            check_pattern(pattern).map_err(|e| format!("config.version_pattern: {e}"))?;
        }
        self.check_os_names()?;
        for (name, selector) in &self.values {
            Selector::parse(&selector.replace(VERSION_TOKEN, "x"))
                .map_err(|e| format!("config.values.{name}: {e}"))?;
        }
        let recorded = Values::sample(self.values.keys().map(String::as_str));
        let all = match &self.os_names {
            Some(_) => recorded.with_os("x")?,
            None => recorded.clone(),
        };
        let first = Values::sample([]);
        let url = |name: &str, text: &str, values: &Values| {
            let url = values
                .fill_url(text, false)
                .map_err(|e| format!("config.{name}: {e}"))?;
            if hosts.contains(url.host_str().unwrap_or_default()) {
                Ok(())
            } else {
                Err(format!(
                    "config.{name}: its host is not in allowed_download_hosts"
                ))
            }
        };
        if let Some(follow) = &self.follow {
            match (&follow.url_selector, &follow.url_template) {
                (Some(_), None) => {}
                (None, Some(text)) => url("follow.url_template", text, &first)?,
                _ => return Err("config.follow: needs url_selector or url_template".into()),
            }
        }
        if let Some(text) = &self.download_url_template {
            if self.download_url_selector.is_some() {
                return Err(
                    "config.download_url_template: not together with download_url_selector".into(),
                );
            }
            url("download_url_template", text, &all)?;
        }
        if let Some(file) = &self.hash_file {
            if self.hash_selector.is_some() {
                return Err("config.hash_file: not together with hash_selector".into());
            }
            if !self.names_download() {
                return Err("config.hash_file: needs a download URL".into());
            }
            url("hash_file.url_template", &file.url_template, &all)?;
        }
        if let Some(text) = &self.version_template {
            recorded
                .fill(text)
                .and_then(|version| Values::default().set(VERSION, &version))
                .map_err(|e| format!("config.version_template: {e}"))?;
            if !text.contains(VERSION_TOKEN) {
                return Err(format!(
                    "config.version_template: must contain {VERSION_TOKEN}"
                ));
            }
        }
        if let Some(text) = &self.file_name_template {
            all.fill_file_name(text)
                .map_err(|e| format!("config.file_name_template: {e}"))?;
        }
        Ok(())
    }

    /// `{os}` and the names it stands for need each other, and the download must depend on it:
    /// else two systems would get one file under different labels.
    fn check_os_names(&self) -> Result<(), String> {
        let uses = |text: &Option<String>| text.as_ref().is_some_and(|t| t.contains(OS_TOKEN));
        let in_download = uses(&self.download_url_selector) || uses(&self.download_url_template);
        let Some(names) = &self.os_names else {
            // The templates report an unknown value by themselves.
            return if uses(&self.download_url_selector) || uses(&self.hash_selector) {
                Err(format!("config.os_names: needed for {OS_TOKEN}"))
            } else {
                Ok(())
            };
        };
        if names.named().next().is_none() {
            return Err("config.os_names: names no system".into());
        }
        for (_, name) in names.named() {
            Values::default()
                .with_os(name)
                .map_err(|_| format!("config.os_names: {name:?} is not a plain name"))?;
        }
        if !in_download {
            return Err(format!(
                "config.os_names: the download URL must contain {OS_TOKEN}"
            ));
        }
        if self.hash_selector.is_some() && !uses(&self.hash_selector) {
            return Err(format!(
                "config.hash_selector: must contain {OS_TOKEN}, each file has its own hash"
            ));
        }
        Ok(())
    }

    const fn names_download(&self) -> bool {
        self.download_url_selector.is_some() || self.download_url_template.is_some()
    }

    const fn names_hash(&self) -> bool {
        self.hash_selector.is_some() || self.hash_file.is_some()
    }
}

const fn default_algo() -> HashAlgo {
    HashAlgo::Sha256
}

/// The complete check setup of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckSetup {
    /// The hourly job runs the check.
    pub enabled: bool,
    /// A new version's file is downloaded and stored; needs a download URL and its hash.
    #[serde(default)]
    pub auto_fetch: bool,
    /// Host names (or `*.suffix`) every request and redirect hop must stay within.
    pub allowed_download_hosts: Vec<String>,
    /// What to fetch.
    pub config: VersionCheckConfig,
}

/// Multi-label public suffixes (and shared hosting domains) that a wildcard entry must not
/// cover: `*.co.uk` would allow every site below it. Single-label suffixes (`com`, `io`,
/// `local`) are refused by the two-label rule.
const PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "ac.uk",
    "gov.uk",
    "me.uk",
    "ltd.uk",
    "plc.uk",
    "net.uk",
    "sch.uk",
    "com.au",
    "net.au",
    "org.au",
    "edu.au",
    "gov.au",
    "co.nz",
    "net.nz",
    "org.nz",
    "co.jp",
    "ne.jp",
    "or.jp",
    "co.kr",
    "or.kr",
    "com.br",
    "net.br",
    "org.br",
    "com.cn",
    "net.cn",
    "org.cn",
    "co.in",
    "net.in",
    "org.in",
    "co.za",
    "org.za",
    "com.mx",
    "com.ar",
    "com.tr",
    "com.tw",
    "com.hk",
    "com.sg",
    "com.my",
    "co.id",
    "co.il",
    "github.io",
    "gitlab.io",
    "pages.dev",
    "workers.dev",
    "netlify.app",
    "vercel.app",
    "web.app",
    "firebaseapp.com",
    "herokuapp.com",
    "appspot.com",
    "blogspot.com",
    "cloudfront.net",
    "azurewebsites.net",
    "amazonaws.com",
    "s3.amazonaws.com",
    "fly.dev",
    "onrender.com",
];

fn host_entry(text: &str) -> Result<String, String> {
    let host = text.trim().to_ascii_lowercase();
    let wildcard = host.strip_prefix("*.");
    let name = wildcard.unwrap_or(&host);
    let covers_a_suffix =
        wildcard.is_some_and(|rest| !rest.contains('.') || PUBLIC_SUFFIXES.contains(&rest));
    let valid = !covers_a_suffix
        && !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
    if valid {
        Ok(host)
    } else {
        Err(format!(
            "allowed_download_hosts: {text:?} is not a host name or a *.domain below a public suffix"
        ))
    }
}

impl CheckSetup {
    /// Validate and normalize: lower-case hosts, parsable selectors, an acceptable URL on an
    /// allowed host, and what `auto_fetch` needs.
    pub fn validated(mut self) -> Result<Self, String> {
        if self.allowed_download_hosts.is_empty() || self.allowed_download_hosts.len() > MAX_HOSTS {
            return Err(format!(
                "allowed_download_hosts: between 1 and {MAX_HOSTS} hosts"
            ));
        }
        self.allowed_download_hosts = self
            .allowed_download_hosts
            .iter()
            .map(|h| host_entry(h))
            .collect::<Result<_, _>>()?;
        let url = self.config.url.trim().to_owned();
        let parsed = Url::parse(&url).map_err(|_| "config.url: not a valid URL".to_owned())?;
        if url.len() > 2048
            || !matches!(parsed.scheme(), "https" | "http")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("config.url: needs an http(s) URL without credentials".into());
        }
        let host = parsed.host_str().unwrap_or_default();
        let hosts = CallerHosts::new(&self.allowed_download_hosts);
        if !hosts.contains(host) {
            return Err("config.url: its host is not in allowed_download_hosts".into());
        }
        self.config.url = url;
        self.config.normalize();
        let selector = |name: &str, text: &str| {
            Selector::parse(&text.replace(VERSION_TOKEN, "x").replace(OS_TOKEN, "x"))
                .map(|_| ())
                .map_err(|e| format!("config.{name}: {e}"))
        };
        selector("version_selector", &self.config.version_selector)?;
        for (name, value) in [
            ("download_url_selector", &self.config.download_url_selector),
            ("hash_selector", &self.config.hash_selector),
        ] {
            if let Some(text) = value {
                selector(name, text)?;
            }
        }
        if let Some(text) = self
            .config
            .follow
            .as_ref()
            .and_then(|f| f.url_selector.as_ref())
        {
            selector("follow.url_selector", text)?;
        }
        self.config.check_templates(&hosts)?;
        if self.auto_fetch && !(self.config.names_download() && self.config.names_hash()) {
            return Err(
                "auto_fetch: needs a download URL and a published hash so the file can be verified"
                    .into(),
            );
        }
        Ok(self)
    }

    /// The setup stored in `row`.
    pub fn from_row(row: &VersionCheckRow) -> Result<Self, String> {
        Ok(Self {
            enabled: row.enabled,
            auto_fetch: row.auto_fetch,
            allowed_download_hosts: serde_json::from_str(&row.allowed_download_hosts)
                .map_err(|e| e.to_string())?,
            config: serde_json::from_str(&row.config_json).map_err(|e| e.to_string())?,
        })
    }

    /// The row to store for `game_id`.
    pub fn to_row(&self, game_id: &str, by: Option<&str>, at: &str) -> VersionCheckRow {
        VersionCheckRow {
            game_id: game_id.to_owned(),
            enabled: self.enabled,
            auto_fetch: self.auto_fetch,
            config_json: serde_json::to_string(&self.config).unwrap_or_default(),
            allowed_download_hosts: serde_json::to_string(&self.allowed_download_hosts)
                .unwrap_or_default(),
            configured_by: by.map(str::to_owned),
            updated_at: at.to_owned(),
            last_checked_at: None,
            last_error: String::new(),
        }
    }
}

/// Why a check or fetch failed.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// The request was refused or failed.
    #[error("{0}")]
    Net(#[from] NetError),
    /// The server answered with a failure status.
    #[error("the server answered {0}")]
    Status(u16),
    /// A selector failed.
    #[error("{0}")]
    Selector(String),
    /// A selected value is unusable.
    #[error("{0}")]
    Value(String),
    /// The downloaded file does not match the published hash.
    #[error("the downloaded file does not match the published hash")]
    HashMismatch,
    /// Storing the file failed.
    #[error("{0}")]
    Store(#[from] StoreError),
    /// The stored setup cannot be read.
    #[error("the version check setup is invalid: {0}")]
    Setup(String),
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct CheckReport {
    /// The version to record.
    #[schema(required = true)]
    pub version: Option<String>,
    /// URL of the second request, when `follow` is set.
    #[schema(required = true)]
    pub follow_url: Option<String>,
    /// The selected or built download URL.
    #[schema(required = true)]
    pub download_url: Option<String>,
    /// Name the download gets.
    #[schema(required = true)]
    pub file_name: Option<String>,
    /// The published hash, lowercase hex.
    #[schema(required = true)]
    pub hash: Option<String>,
    /// The download of each named operating system; then the three fields above are null.
    pub systems: Vec<SystemDownload>,
    /// What went wrong, one entry per failed step or selector.
    pub errors: Vec<String>,
}

/// The download for one operating system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SystemDownload {
    /// `windows` or `linux`.
    pub os: String,
    /// The selected or built download URL.
    #[schema(required = true)]
    pub download_url: Option<String>,
    /// Name the download gets.
    #[schema(required = true)]
    pub file_name: Option<String>,
    /// The published hash, lowercase hex.
    #[schema(required = true)]
    pub hash: Option<String>,
}

/// A download of a version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Download {
    /// The system it is for; empty for all.
    pub os: String,
    /// Where to download it.
    pub url: Option<String>,
    /// Name the download gets.
    pub file_name: Option<String>,
    /// The published hash, when selected.
    pub hash: Option<String>,
}

/// A successful check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The newest version.
    pub version: String,
    /// Its files: one for every system, or one per operating system.
    pub downloads: Vec<Download>,
}

impl CheckReport {
    /// The report as a result: the version, and the download when all its parts were
    /// selected; an error when anything failed.
    pub fn into_found(self) -> Result<Found, CheckError> {
        if let Some(first) = self.errors.first() {
            return Err(CheckError::Value(first.clone()));
        }
        let version = self
            .version
            .ok_or_else(|| CheckError::Value("no version was selected".into()))?;
        let one = Download {
            os: String::new(),
            url: self.download_url,
            file_name: self.file_name,
            hash: self.hash,
        };
        let systems = self.systems.into_iter().map(|system| Download {
            os: system.os,
            url: system.download_url,
            file_name: system.file_name,
            hash: system.hash,
        });
        let downloads = systems.chain([one]).filter(|d| d.url.is_some()).collect();
        Ok(Found { version, downloads })
    }
}

impl CheckReport {
    /// The value of a step; its failure is added to the errors.
    fn take<T>(&mut self, step: Result<Option<T>, String>) -> Option<T> {
        step.unwrap_or_else(|error| {
            self.errors.push(error);
            None
        })
    }
}

/// What the selector `text` of the field `name` finds in `body`. `{version}` in it stands for
/// `version`.
fn pick(name: &str, text: &str, version: Option<&str>, body: &Body) -> Result<String, String> {
    let text = version.map_or_else(|| text.to_owned(), |v| text.replace(VERSION_TOKEN, v));
    Selector::parse(&text)
        .and_then(|selector| selector.select(body))
        .map_err(|e| format!("{name}: {e}"))
}

/// The plain file name at the end of `url`.
fn file_name_of(url: &str) -> String {
    let name = Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments()?.next_back().map(str::to_owned));
    clean_filename(&name.unwrap_or_default())
}

/// Runs checks and downloads through the guarded client.
#[derive(Debug, Clone)]
pub struct Fetcher {
    builder: NetClientBuilder,
    allow: SharedAllowlist,
    /// Built addresses may be plain http.
    plain_http: bool,
}

impl Default for Fetcher {
    fn default() -> Self {
        let allow = SharedAllowlist::default();
        Self {
            builder: NetClientBuilder::new(allow.clone()),
            allow,
            plain_http: false,
        }
    }
}

impl Fetcher {
    /// A fetcher on the system resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// A fetcher on `builder`, which must vet against `allow`; tests use it to resolve names
    /// through a stub.
    pub fn with_builder(builder: NetClientBuilder, allow: SharedAllowlist) -> Self {
        Self {
            builder,
            allow,
            plain_http: false,
        }
    }

    /// Accept plain http in built addresses, for tests that serve them on this machine.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_plain_http(mut self) -> Self {
        self.plain_http = true;
        self
    }

    /// Bring the allowlist up to date from `net.allowed_private_hosts`.
    pub fn sync(&self, settings: Option<&Settings>) {
        let entries: Vec<String> = settings
            .and_then(|s| s.get::<Vec<String>>(ALLOWED_PRIVATE_HOSTS).ok())
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    /// A client for the hosts of a check. With `https_only` not even a host on
    /// `net.allowed_private_hosts` is asked over plain http.
    fn client(
        &self,
        hosts: &[String],
        timeout: Duration,
        https_only: bool,
    ) -> Result<NetClient, NetError> {
        self.builder
            .clone()
            .https_only(https_only && !self.plain_http)
            .caller_hosts(CallerHosts::new(hosts))
            .max_redirects(MAX_REDIRECTS)
            .timeout(timeout)
            .build()
    }

    async fn get(client: &NetClient, url: &str) -> Result<Body, CheckError> {
        let reply = client.get(url)?.send(MAX_RESPONSE_BYTES).await?;
        if !reply.status.is_success() {
            return Err(CheckError::Status(reply.status.as_u16()));
        }
        Ok(Body::new(&reply.body))
    }

    /// Run the check and report every selector's outcome; nothing is stored.
    pub async fn evaluate(&self, setup: &CheckSetup) -> CheckReport {
        let mut report = CheckReport::default();
        if let Err(error) = self.evaluate_into(setup, &mut report).await {
            report.errors.push(error);
        }
        report
    }

    /// Fill `report`. An error ends the check; what a single selector does not find is only
    /// added to the errors of the report.
    async fn evaluate_into(
        &self,
        setup: &CheckSetup,
        report: &mut CheckReport,
    ) -> Result<(), String> {
        let config = &setup.config;
        let hosts = &setup.allowed_download_hosts;
        let client = self
            .client(hosts, CHECK_TIMEOUT, false)
            .map_err(|e| e.to_string())?;
        // For addresses that were built, and for hashes.
        let strict = self
            .client(hosts, CHECK_TIMEOUT, true)
            .map_err(|e| e.to_string())?;
        let first = Self::get(&client, &config.url)
            .await
            .map_err(|e| format!("request: {e}"))?;
        let mut values = Values::default();
        let selected =
            pick("version_selector", &config.version_selector, None, &first).and_then(|text| {
                let version = match &config.version_pattern {
                    Some(pattern) => {
                        version_in(&text, pattern).map_err(|e| format!("version_pattern: {e}"))?
                    }
                    None => text,
                };
                values
                    .set(VERSION, &version)
                    .and_then(|()| values.fill(VERSION_TOKEN))
                    .map(Some)
                    .map_err(|e| format!("version_selector: {e}"))
            });
        report.version = report.take(selected);
        if report.version.is_none() && (config.follow.is_some() || config.builds_addresses()) {
            return Ok(());
        }
        let version = report.version.clone();
        let version = version.as_deref();

        let body = match &config.follow {
            None => first,
            Some(follow) => {
                let (url, client) = match (&follow.url_selector, &follow.url_template) {
                    (Some(selector), _) => {
                        let name = "follow.url_selector";
                        (pick(name, selector, version, &first)?, &client)
                    }
                    (None, Some(template)) => {
                        let url = values
                            .fill_url(template, self.plain_http)
                            .map_err(|e| format!("follow.url_template: {e}"))?;
                        (url.to_string(), &strict)
                    }
                    (None, None) => return Err("follow: has no URL".into()),
                };
                report.follow_url = Some(url.clone());
                Self::get(client, &url)
                    .await
                    .map_err(|e| format!("follow request: {e}"))?
            }
        };
        for (name, selector) in &config.values {
            let value = pick(&format!("values.{name}"), selector, version, &body)?;
            values
                .set(name, &value)
                .map_err(|e| format!("values.{name}: {e}"))?;
        }
        if let Some(template) = &config.version_template {
            // Without it the check would record a version it was told to tell apart.
            report.version = None;
            let built = values
                .fill(template)
                .and_then(|text| clean_version(&text))
                .map_err(|e| format!("version_template: {e}"))?;
            report.version = Some(built);
        }

        let Some(names) = &config.os_names else {
            let all = self
                .download(config, &strict, &values, version, &body, report)
                .await;
            report.download_url = all.url;
            report.file_name = all.file_name;
            report.hash = all.hash;
            return Ok(());
        };
        for (os, name) in names.named() {
            let values = values.with_os(name).map_err(|e| format!("os_names: {e}"))?;
            let mut part = CheckReport::default();
            let one = self
                .download(config, &strict, &values, version, &body, &mut part)
                .await;
            let errors = part.errors.into_iter();
            report
                .errors
                .extend(errors.map(|e| format!("{}: {e}", os_name(os))));
            report.systems.push(SystemDownload {
                os: os_name(os).to_owned(),
                download_url: one.url,
                file_name: one.file_name,
                hash: one.hash,
            });
        }
        Ok(())
    }

    /// The download that `values` lead to; what is not found is added to the errors of
    /// `report`.
    async fn download(
        &self,
        config: &VersionCheckConfig,
        strict: &NetClient,
        values: &Values,
        version: Option<&str>,
        body: &Body,
        report: &mut CheckReport,
    ) -> Download {
        let mut one = Download::default();
        // The name was checked to be plain, like the version.
        let os = values.fill(OS_TOKEN).ok();
        let pick = |name: &str, text: &str| {
            let text = os
                .as_ref()
                .map_or_else(|| text.to_owned(), |os| text.replace(OS_TOKEN, os));
            pick(name, &text, version, body)
        };
        let found = match (&config.download_url_selector, &config.download_url_template) {
            (Some(text), _) => pick("download_url_selector", text).map(Some),
            (None, Some(template)) => values
                .fill_url(template, self.plain_http)
                .map(|url| Some(url.to_string()))
                .map_err(|e| format!("download_url_template: {e}")),
            (None, None) => Ok(None),
        };
        one.url = report.take(found);
        let name = match (&config.file_name_template, &one.url) {
            (Some(template), _) => values
                .fill_file_name(template)
                .map(Some)
                .map_err(|e| format!("file_name_template: {e}")),
            (None, url) => Ok(url.as_deref().map(file_name_of)),
        };
        one.file_name = report.take(name);

        let algo = config.hash_algo;
        let hash = match (&config.hash_selector, &config.hash_file, &one.file_name) {
            (Some(text), ..) => pick("hash_selector", text).and_then(|text| {
                digest(&text, algo)
                    .map(Some)
                    .ok_or_else(|| format!("hash_selector: not a {} digest", algo.name()))
            }),
            (None, Some(file), Some(name)) => self
                .published(strict, file, values, name, algo)
                .await
                .map(Some)
                .map_err(|e| format!("hash_file: {e}")),
            (None, ..) => Ok(None),
        };
        one.hash = report.take(hash);
        one
    }

    /// The hash that the file of the vendor has for the download `name`.
    async fn published(
        &self,
        client: &NetClient,
        file: &HashFile,
        values: &Values,
        name: &str,
        algo: HashAlgo,
    ) -> Result<String, String> {
        let url = values.fill_url(&file.url_template, self.plain_http)?;
        let body = Self::get(client, url.as_str())
            .await
            .map_err(|e| e.to_string())?;
        published_digest(body.text(), name, algo)
    }

    /// Fetch `download` into `store`, verify the published hash and return the stored file's
    /// properties. The file is placed under `game_id`/`file_id`.
    pub async fn fetch(
        &self,
        setup: &CheckSetup,
        download: &Download,
        store: &FileStore,
        cap: u64,
        ids: (&str, &str),
    ) -> Result<super::files::Stored, CheckError> {
        let (Some(url), Some(hash)) = (&download.url, &download.hash) else {
            return Err(CheckError::Value(
                "the check selected no download URL or hash".into(),
            ));
        };
        let built = setup.config.download_url_template.is_some();
        let client = self.client(&setup.allowed_download_hosts, FETCH_TIMEOUT, built)?;
        let mut stream = client.get(url)?.stream().await?;
        if !stream.status.is_success() {
            return Err(CheckError::Status(stream.status.as_u16()));
        }
        let mut incoming = store.begin(cap).await?.track_sha1();
        while let Some(chunk) = stream.chunk().await? {
            incoming.write(&chunk).await?;
        }
        if incoming.digest(setup.config.hash_algo).as_deref() != Some(hash.as_str()) {
            return Err(CheckError::HashMismatch);
        }
        Ok(incoming.finish(ids.0, ids.1).await?)
    }
}

/// The version source of manual games with a URL check.
#[derive(Debug, Clone)]
pub struct ManualUrlSource {
    db: Db,
    fetcher: Fetcher,
    settings: Option<Arc<Settings>>,
}

impl ManualUrlSource {
    /// The source over `db`.
    pub fn new(db: Db, fetcher: Fetcher, settings: Option<Arc<Settings>>) -> Self {
        Self {
            db,
            fetcher,
            settings,
        }
    }

    /// Run the stored check of `game_id`; `None` when it has none or it is disabled.
    pub async fn lookup(&self, game_id: &str) -> Result<Option<(CheckSetup, Found)>, CheckError> {
        let row = SqlGameFileRepo::new(self.db.clone())
            .check(game_id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        let Some(row) = row.filter(|r| r.enabled) else {
            return Ok(None);
        };
        let setup = CheckSetup::from_row(&row).map_err(CheckError::Setup)?;
        self.fetcher.sync(self.settings.as_deref());
        let found = self.fetcher.evaluate(&setup).await.into_found()?;
        Ok(Some((setup, found)))
    }
}

impl VersionSource for ManualUrlSource {
    fn check<'a>(&'a self, game: &'a GameRow) -> CheckFuture<'a> {
        Box::pin(async move {
            match self.lookup(&game.id).await {
                Ok(found) => Ok(found.map(|(_, found)| VersionInfo {
                    version: found.version,
                    build_id: String::new(),
                    notes: String::new(),
                })),
                Err(error) => Err(SourceError::Check(error.to_string())),
            }
        })
    }
}

fn short(text: &str) -> String {
    text.chars().take(MAX_ERROR_LEN).collect()
}

/// Hourly check of every game that opted in.
pub struct VersionCheckJob {
    db: Db,
    settings: Option<Arc<Settings>>,
    events: Option<Arc<EventBus>>,
    store: FileStore,
    fetcher: Fetcher,
}

impl VersionCheckJob {
    /// The job over the dependencies of the scheduler.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone(),
            store: FileStore::new(&deps.config.paths.data_dir),
            fetcher: Fetcher::new(),
        }
    }

    /// The same job that asks through `fetcher`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_fetcher(mut self, fetcher: Fetcher) -> Self {
        self.fetcher = fetcher;
        self
    }

    fn max_upload(&self) -> u64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(super::MAX_UPLOAD_SETTING).ok())
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(super::files::DEFAULT_MAX_UPLOAD_BYTES.unsigned_abs())
    }

    async fn record(&self, game_id: &str, error: &str) {
        let repo = SqlGameFileRepo::new(self.db.clone());
        let (id, at, error) = (game_id.to_owned(), timestamp(now()), short(error));
        let result = self
            .db
            .tx(move |tx| Box::pin(async move { repo.record_check_in(tx, &id, &at, &error).await }))
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, game = game_id, "cannot record a version check outcome");
        }
    }

    async fn notify(&self, row: &VersionCheckRow, game: &GameRow, found: &Found) {
        let (Some(user), Some(events)) = (&row.configured_by, &self.events) else {
            return;
        };
        let mut note = NewNotification::new(
            user.clone(),
            NotificationLevel::Info,
            format!("{} {} is available", game.name, found.version),
        )
        .link(format!("/games/{}", game.id));
        let urls: Vec<&str> = (found.downloads.iter())
            .filter_map(|d| d.url.as_deref())
            .collect();
        if !row.auto_fetch && !urls.is_empty() {
            note = note.body(match urls.as_slice() {
                [url] => format!("Get it from {url} and upload it as a version file."),
                several => format!(
                    "Get the file for each system and upload it as a version file: {}",
                    several.join(" , ")
                ),
            });
        }
        if let Err(error) = Notifier::new(self.db.clone(), Arc::clone(events))
            .notify(note)
            .await
        {
            tracing::warn!(%error, game = %game.id, "cannot notify about a new game version");
        }
    }

    /// Download each artifact of `found` unless a file of that version exists for its system;
    /// it becomes the current file. One system's failure does not keep the others back.
    async fn auto_fetch(
        &self,
        setup: &CheckSetup,
        found: &Found,
        game: &GameRow,
    ) -> Result<(), CheckError> {
        if found.downloads.is_empty() {
            return Err(CheckError::Value(
                "the check selected no download URL or hash".into(),
            ));
        }
        let mut outcome = Ok(());
        for download in &found.downloads {
            if let Err(error) = self.fetch_one(setup, &found.version, download, game).await {
                outcome = Err(error);
            }
        }
        outcome
    }

    async fn fetch_one(
        &self,
        setup: &CheckSetup,
        version: &str,
        download: &Download,
        game: &GameRow,
    ) -> Result<(), CheckError> {
        let files = SqlGameFileRepo::new(self.db.clone());
        let existing = files
            .list(&game.id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        let covers = |file: &GameFileRow| {
            file.version == version && (file.os.is_empty() || file.os == download.os)
        };
        if existing.iter().any(covers) {
            return Ok(());
        }
        let file_id = new_id();
        let stored = self
            .fetcher
            .fetch(
                setup,
                download,
                &self.store,
                self.max_upload(),
                (&game.id, &file_id),
            )
            .await?;
        let filename = clean_filename(download.file_name.as_deref().unwrap_or_default());
        let row = GameFileRow {
            id: file_id.clone(),
            game_id: game.id.clone(),
            version: version.to_owned(),
            os: download.os.clone(),
            format: FileFormat::from_filename(&filename).as_str().to_owned(),
            filename,
            size: i64::try_from(stored.size).unwrap_or(i64::MAX),
            sha256: stored.sha256,
            storage_path: stored.storage_path,
            uploaded_by: None,
            created_at: timestamp(now()),
            is_current: false,
            notes: "Fetched by the version check".into(),
        };
        let (repo, game_id) = (files, game.id.clone());
        let write = row.clone();
        let result = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &write).await?;
                    repo.set_current_in(tx, &game_id, &write.id).await
                })
            })
            .await;
        if let Err(error) = result {
            let _ = self.store.remove(&game.id, &file_id).await;
            return Err(CheckError::Setup(error.to_string()));
        }
        Ok(())
    }

    /// Whether the current file for each system of `game` has `version`.
    async fn is_current(&self, game: &GameRow, version: &str) -> Result<bool, CheckError> {
        let files = SqlGameFileRepo::new(self.db.clone())
            .list(&game.id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        let has = |os| current_for(&files, os).is_some_and(|file| file.version == version);
        let systems = Systems::of(game);
        Ok(systems.any()
            && (!systems.windows || has(Os::Windows))
            && (!systems.linux || has(Os::Linux)))
    }

    /// Check one game; returns whether it found a version that somebody still has to get.
    async fn check_one(&self, row: &VersionCheckRow, run: &JobContext) -> Result<bool, CheckError> {
        let games = SqlGameRepo::new(self.db.clone());
        let game = games
            .get(&row.game_id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        if game.source_kind != "manual" {
            return Ok(false);
        }
        let setup = CheckSetup::from_row(row).map_err(CheckError::Setup)?;
        self.fetcher.sync(self.settings.as_deref());
        run.progress.message(&game.name);
        let found = run
            .cancel
            .run_until_cancelled(self.fetcher.evaluate(&setup))
            .await
            .ok_or_else(|| CheckError::Setup("the check was canceled".into()))?
            .into_found()?;
        let mut is_new = found.version != game.latest_version;
        if is_new {
            // The last upload may have been an older file for one of several systems.
            is_new = !self.is_current(&game, &found.version).await?;
            let version = GameVersionRow {
                id: new_id(),
                game_id: game.id.clone(),
                version: found.version.clone(),
                build_id: String::new(),
                detected_at: timestamp(now()),
                source: "manual_url".into(),
                notes: String::new(),
                is_current: true,
            };
            self.db
                .tx(move |tx| Box::pin(async move { games.record_version_in(tx, &version).await }))
                .await
                .map_err(|e| CheckError::Setup(e.to_string()))?;
        }
        if is_new {
            run.progress.count("new versions", 1);
            run.progress
                .info(&format!("{}: version {} is out", game.name, found.version));
            self.notify(row, &game, &found).await;
        }
        if setup.auto_fetch {
            self.auto_fetch(&setup, &found, &game).await?;
        }
        Ok(is_new)
    }
}

impl Job for VersionCheckJob {
    fn name(&self) -> &'static str {
        "manual.version_check"
    }

    fn description(&self) -> &'static str {
        "Check the upstream version of manual games that have a version check enabled"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(INTERVAL)
    }

    fn timeout(&self) -> Duration {
        Duration::from_hours(2)
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let rows = SqlGameFileRepo::new(self.db.clone())
                .enabled_checks()
                .await?;
            let (mut checked, mut new, mut failed) = (0_u32, 0_u32, 0_u32);
            if !rows.is_empty() {
                ctx.progress.stage("checking versions", Some(rows.len()));
            }
            for row in &rows {
                if ctx.cancel.is_cancelled() {
                    break;
                }
                checked += 1;
                match self.check_one(row, ctx).await {
                    Ok(is_new) => {
                        new += u32::from(is_new);
                        self.record(&row.game_id, "").await;
                    }
                    Err(_) if ctx.cancel.is_cancelled() => {
                        checked -= 1;
                        break;
                    }
                    Err(error) => {
                        failed += 1;
                        let game = SqlGameRepo::new(self.db.clone()).get(&row.game_id).await;
                        let name = game.map_or_else(|_| row.game_id.clone(), |game| game.name);
                        ctx.progress.warn(&format!("{name}: {error}"));
                        ctx.progress.count("failed", 1);
                        tracing::info!(game = %row.game_id, %error, "version check failed");
                        self.record(&row.game_id, &error.to_string()).await;
                    }
                }
                ctx.progress.advance(1);
            }
            Ok(JobReport::new(format!(
                "{checked} checked, {new} new versions, {failed} failed"
            )))
        })
    }
}
