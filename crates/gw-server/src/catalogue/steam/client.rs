//! The Steam HTTP client: the app list, store details, store images and the build id of an app.
//!
//! Every request goes through the SSRF-guarded [`NetClient`] with a body cap, a 20 second
//! timeout and a shared pacer of two requests per second. An HTTP 429 pauses the client in
//! steps of 60 seconds up to 300 seconds and retries a few times. Responses are parsed into
//! small typed structures; text from Steam is cleaned and clipped before it is used.

use std::collections::HashMap;
use std::time::Duration;

use gw_common::net::{
    HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist, StatusCode, Url,
};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Time one request may take.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Time between two requests.
pub const REQUEST_INTERVAL: Duration = Duration::from_millis(500);
/// Pause after the first 429; each further 429 adds this much.
pub const BACKOFF_STEP: Duration = Duration::from_secs(60);
/// Longest pause after a 429.
pub const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Times a request is sent again after a 429 before the client gives up.
pub const MAX_RETRIES: u32 = 4;
/// Largest app list response.
pub const APP_LIST_CAP: usize = 32 * 1024 * 1024;
/// Largest store details response.
pub const DETAILS_CAP: usize = 2 * 1024 * 1024;
/// Largest app info response.
pub const INFO_CAP: usize = 4 * 1024 * 1024;

/// Apps per page of the store list (Steam allows 50,000).
const LIST_PAGE_SIZE: u32 = 50_000;
/// Most pages read from the store list.
const MAX_LIST_PAGES: usize = 64;
const MAX_APP_NAME: usize = 256;
const MAX_DESCRIPTION: usize = 4000;
const MAX_LIST_ENTRIES: usize = 16;
const MAX_LIST_ENTRY: usize = 100;
const MAX_URL: usize = 512;
const MAX_BUILD_ID: usize = 20;
/// Most apps [`SteamClient::store_images`] asks for in one request.
pub const IMAGE_BATCH: usize = 50;
/// Where the store image paths of an app live.
const STORE_ITEM_ASSETS: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";
const FILENAME_TOKEN: &str = "${FILENAME}";

/// Failure of a Steam request.
#[derive(Debug, thiserror::Error)]
pub enum SteamError {
    /// The request failed before an answer arrived, or the answer was too large.
    #[error(transparent)]
    Net(#[from] NetError),
    /// Steam answered with an unexpected status.
    #[error("Steam answered HTTP {0}")]
    Status(u16),
    /// Steam kept answering 429 after every pause.
    #[error("Steam kept rate limiting the requests")]
    RateLimited,
    /// The answer is not what the endpoint documents.
    #[error("unexpected Steam response: {0}")]
    Unexpected(String),
}

/// Where the three Steam endpoints live; the base URLs carry no trailing slash.
#[derive(Debug, Clone)]
pub struct SteamEndpoints {
    /// Base of `ISteamApps/GetAppList/v2/`.
    pub app_list: String,
    /// Base of the third-party `SteamCMD` mirror's `v1/info/{appId}`.
    pub app_info: String,
    /// Base of the store's `api/appdetails`.
    pub store: String,
}

impl Default for SteamEndpoints {
    fn default() -> Self {
        Self {
            app_list: "https://api.steampowered.com".to_owned(),
            app_info: "https://api.steamcmd.net".to_owned(),
            store: "https://store.steampowered.com".to_owned(),
        }
    }
}

/// Which apps [`SteamClient::store_app_list`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreListScope {
    /// Games only: no DLC, software, videos or hardware.
    Games,
    /// Games, DLC, software, videos and hardware.
    Everything,
}

/// An entry of the Steam app list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamApp {
    /// Steam app id.
    pub app_id: i64,
    /// Name Steam lists the app under.
    pub name: String,
}

/// What the store says about an app.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreDetails {
    /// Steam app id.
    pub app_id: i64,
    /// Store type such as `game`, `dlc`, `demo`, `music` or `advertising`.
    pub kind: String,
    /// Name.
    pub name: String,
    /// Short description as plain text.
    pub description: String,
    /// Developers.
    pub developers: Vec<String>,
    /// Publishers.
    pub publishers: Vec<String>,
    /// Genres.
    pub genres: Vec<String>,
    /// The game has a Windows build.
    pub windows: bool,
    /// The game has a Linux build.
    pub linux: bool,
}

/// Addresses of the images the store shows for an app.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreImages {
    /// Tall library capsule (2:3).
    pub capsule: Option<String>,
    /// Store header (460:215).
    pub header: Option<String>,
    /// Wide library hero (about 3:1).
    pub hero: Option<String>,
}

/// What the app info mirror says about an app.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppInfo {
    /// Name.
    pub name: String,
    /// App type such as `Game` or `Tool`.
    pub kind: String,
    /// The app has a Windows build.
    pub windows: bool,
    /// The app has a Linux build.
    pub linux: bool,
    /// Build id of the public branch; empty when none is listed.
    pub build_id: String,
    /// App id of the base game named in `common.parent`, when the app info has one; whether
    /// dedicated server apps carry it is unverified.
    pub parent: Option<i64>,
}

/// A store lookup that Steam answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreLookup {
    /// The store knows the app.
    Found(Box<StoreDetails>),
    /// The store has no such app, or hides it in this region.
    Missing,
}

/// The backoff after the `attempt`th 429 (counting from zero).
pub fn backoff_after(attempt: u32) -> Duration {
    BACKOFF_STEP
        .saturating_mul(attempt.saturating_add(1))
        .min(BACKOFF_MAX)
}

/// Text without control characters (line breaks and tabs stay when `multiline`), trimmed and
/// cut to `max` characters.
pub fn clean_text(raw: &str, max: usize, multiline: bool) -> String {
    let kept: String = raw
        .chars()
        .filter(|c| !c.is_control() || (multiline && matches!(c, '\n' | '\t')))
        .collect();
    kept.trim().chars().take(max).collect()
}

/// Paces requests: at most one per interval, across every caller of the client.
#[derive(Debug)]
struct Pacer {
    interval: Duration,
    next: Mutex<Instant>,
}

impl Pacer {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: Mutex::new(Instant::now()),
        }
    }

    async fn wait(&self) {
        let mut next = self.next.lock().await;
        let now = Instant::now();
        if *next > now {
            tokio::time::sleep_until(*next).await;
        }
        *next = Instant::now().max(*next) + self.interval;
    }
}

/// The Steam client. One instance is shared so the pacing holds for every caller.
#[derive(Debug)]
pub struct SteamClient {
    net: NetClient,
    endpoints: SteamEndpoints,
    pacer: Pacer,
}

impl SteamClient {
    /// The client for the real Steam hosts.
    pub fn production() -> Result<Self, SteamError> {
        let net = NetClientBuilder::new(SharedAllowlist::default())
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self::with_net(net, SteamEndpoints::default()))
    }

    /// A client over `net` talking to `endpoints`.
    pub fn with_net(net: NetClient, endpoints: SteamEndpoints) -> Self {
        Self {
            net,
            endpoints,
            pacer: Pacer::new(REQUEST_INTERVAL),
        }
    }

    /// The same client pacing requests `interval` apart.
    #[must_use]
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.pacer = Pacer::new(interval);
        self
    }

    /// A client for plain-HTTP loopback endpoints, for tests; `timeout` bounds each request.
    pub fn for_loopback(endpoints: SteamEndpoints, timeout: Duration) -> Result<Self, SteamError> {
        let (allow, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
        let net = NetClientBuilder::new(SharedAllowlist::new(allow))
            .timeout(timeout)
            .build()?;
        Ok(Self::with_net(net, endpoints))
    }

    /// GET `url` through the pacer; a 429 pauses and retries.
    async fn fetch(&self, url: &str, cap: usize) -> Result<Vec<u8>, SteamError> {
        let mut attempt = 0;
        loop {
            self.pacer.wait().await;
            let response = self.net.get(url)?.send(cap).await?;
            match response.status {
                StatusCode::OK => return Ok(response.body),
                StatusCode::TOO_MANY_REQUESTS => {
                    if attempt >= MAX_RETRIES {
                        return Err(SteamError::RateLimited);
                    }
                    tracing::warn!(attempt, "Steam rate limited the request; pausing");
                    tokio::time::sleep(backoff_after(attempt)).await;
                    attempt += 1;
                }
                other => return Err(SteamError::Status(other.as_u16())),
            }
        }
    }

    /// Every app Steam lists. Entries without a positive id or a usable name are dropped.
    pub async fn app_list(&self) -> Result<Vec<SteamApp>, SteamError> {
        #[derive(Deserialize)]
        struct Raw {
            applist: RawList,
        }
        #[derive(Deserialize)]
        struct RawList {
            apps: Vec<RawApp>,
        }
        #[derive(Deserialize)]
        struct RawApp {
            appid: i64,
            #[serde(default)]
            name: String,
        }
        let url = format!("{}/ISteamApps/GetAppList/v2/", self.endpoints.app_list);
        let body = self.fetch(&url, APP_LIST_CAP).await?;
        let raw: Raw = serde_json::from_slice(&body)
            .map_err(|e| SteamError::Unexpected(format!("app list: {e}")))?;
        Ok(raw
            .applist
            .apps
            .into_iter()
            .filter_map(|app| {
                let name = clean_text(&app.name, MAX_APP_NAME, false);
                (app.appid > 0 && !name.is_empty()).then_some(SteamApp {
                    app_id: app.appid,
                    name,
                })
            })
            .collect())
    }

    /// The apps `IStoreService/GetAppList` returns for `scope`, read page by page. The key is
    /// sent as a query parameter, so no URL of this request may be logged.
    pub async fn store_app_list(
        &self,
        key: &SecretString,
        scope: StoreListScope,
    ) -> Result<Vec<SteamApp>, SteamError> {
        #[derive(Deserialize)]
        struct Raw {
            response: RawPage,
        }
        #[derive(Deserialize)]
        struct RawPage {
            #[serde(default)]
            apps: Vec<RawApp>,
            #[serde(default)]
            have_more_results: bool,
            #[serde(default)]
            last_appid: i64,
        }
        #[derive(Deserialize)]
        struct RawApp {
            appid: i64,
            #[serde(default)]
            name: String,
        }
        let everything = scope == StoreListScope::Everything;
        let flag = |on: bool| if on { "true" } else { "false" };
        let mut out = Vec::new();
        let mut last = 0_i64;
        for _ in 0..MAX_LIST_PAGES {
            let mut url = Url::parse(&format!(
                "{}/IStoreService/GetAppList/v1/",
                self.endpoints.app_list
            ))
            .map_err(|_| SteamError::Unexpected("invalid store list endpoint".to_owned()))?;
            url.query_pairs_mut()
                .append_pair("key", key.expose_secret())
                .append_pair("max_results", &LIST_PAGE_SIZE.to_string())
                .append_pair("include_games", "true")
                .append_pair("include_dlc", flag(everything))
                .append_pair("include_software", flag(everything))
                .append_pair("include_videos", flag(everything))
                .append_pair("include_hardware", flag(everything))
                .append_pair("last_appid", &last.to_string());
            let body = self.fetch(url.as_str(), APP_LIST_CAP).await?;
            let raw: Raw = serde_json::from_slice(&body)
                .map_err(|e| SteamError::Unexpected(format!("store app list: {e}")))?;
            let page = raw.response;
            let page_last = page.apps.iter().map(|a| a.appid).max().unwrap_or(0);
            out.extend(page.apps.into_iter().filter_map(|app| {
                let name = clean_text(&app.name, MAX_APP_NAME, false);
                (app.appid > 0 && !name.is_empty()).then_some(SteamApp {
                    app_id: app.appid,
                    name,
                })
            }));
            let next = if page.last_appid > 0 {
                page.last_appid
            } else {
                page_last
            };
            if !page.have_more_results {
                return Ok(out);
            }
            if next <= last {
                return Err(SteamError::Unexpected(
                    "store app list does not advance".to_owned(),
                ));
            }
            last = next;
        }
        Err(SteamError::Unexpected(
            "store app list has too many pages".to_owned(),
        ))
    }

    /// Every app Steam lists: the keyless list, or with a key the store list of every kind
    /// of app when the keyless list is not available.
    pub async fn full_app_list(
        &self,
        key: Option<&SecretString>,
    ) -> Result<Vec<SteamApp>, SteamError> {
        match (self.app_list().await, key) {
            (Err(SteamError::Status(_) | SteamError::Unexpected(_)), Some(key)) => {
                tracing::warn!("the keyless Steam app list failed; using the keyed store list");
                self.store_app_list(key, StoreListScope::Everything).await
            }
            (other, _) => other,
        }
    }

    /// What the store says about `app_id`.
    pub async fn store_details(&self, app_id: i64) -> Result<StoreLookup, SteamError> {
        let url = format!(
            "{}/api/appdetails?appids={app_id}&l=english",
            self.endpoints.store
        );
        let body = self.fetch(&url, DETAILS_CAP).await?;
        parse_store_details(&body, app_id)
    }

    /// The store images of `app_ids`, at most [`IMAGE_BATCH`] of them. Apps the store does not
    /// know, such as dedicated servers, are missing from the answer.
    pub async fn store_images(
        &self,
        app_ids: &[i64],
    ) -> Result<HashMap<i64, StoreImages>, SteamError> {
        let ids: Vec<Value> = app_ids
            .iter()
            .take(IMAGE_BATCH)
            .map(|id| json!({ "appid": id }))
            .collect();
        let input = json!({
            "ids": ids,
            "context": { "language": "english", "country_code": "US" },
            "data_request": { "include_assets": true },
        });
        let mut url = Url::parse(&format!(
            "{}/IStoreBrowseService/GetItems/v1/",
            self.endpoints.app_list
        ))
        .map_err(|_| SteamError::Unexpected("invalid store items endpoint".to_owned()))?;
        url.query_pairs_mut()
            .append_pair("input_json", &input.to_string());
        let body = self.fetch(url.as_str(), INFO_CAP).await?;
        parse_store_images(&body, app_ids)
    }

    /// What the app info mirror says about `app_id`; `None` when it has nothing on the app.
    pub async fn app_info(&self, app_id: i64) -> Result<Option<AppInfo>, SteamError> {
        let url = format!("{}/v1/info/{app_id}", self.endpoints.app_info);
        let body = self.fetch(&url, INFO_CAP).await?;
        parse_app_info(&body, app_id)
    }
}

#[derive(Deserialize)]
struct RawStoreEntry {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize, Default)]
struct RawStoreData {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    steam_appid: i64,
    #[serde(default)]
    short_description: String,
    #[serde(default)]
    developers: Vec<String>,
    #[serde(default)]
    publishers: Vec<String>,
    #[serde(default)]
    genres: Vec<RawGenre>,
    #[serde(default)]
    platforms: RawPlatforms,
}

#[derive(Deserialize)]
struct RawGenre {
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, Default)]
struct RawPlatforms {
    #[serde(default)]
    windows: bool,
    #[serde(default)]
    linux: bool,
}

fn clean_list<I: IntoIterator<Item = String>>(items: I) -> Vec<String> {
    items
        .into_iter()
        .map(|item| clean_text(&item, MAX_LIST_ENTRY, false))
        .filter(|item| !item.is_empty())
        .take(MAX_LIST_ENTRIES)
        .collect()
}

fn parse_store_details(body: &[u8], app_id: i64) -> Result<StoreLookup, SteamError> {
    let unexpected = |what: &str| SteamError::Unexpected(format!("store details: {what}"));
    let mut entries: HashMap<String, RawStoreEntry> =
        serde_json::from_slice(body).map_err(|e| unexpected(&e.to_string()))?;
    let Some(entry) = entries.remove(&app_id.to_string()) else {
        return Err(unexpected("the answer does not hold the requested app"));
    };
    if !entry.success {
        return Ok(StoreLookup::Missing);
    }
    let data: RawStoreData =
        serde_json::from_value(entry.data).map_err(|e| unexpected(&e.to_string()))?;
    if data.steam_appid != app_id {
        return Err(unexpected("the answer is about another app"));
    }
    Ok(StoreLookup::Found(Box::new(StoreDetails {
        app_id,
        kind: clean_text(&data.kind, 32, false).to_lowercase(),
        name: clean_text(&data.name, MAX_APP_NAME, false),
        description: clean_text(&data.short_description, MAX_DESCRIPTION, true),
        developers: clean_list(data.developers),
        publishers: clean_list(data.publishers),
        genres: clean_list(data.genres.into_iter().map(|g| g.description)),
        windows: data.platforms.windows,
        linux: data.platforms.linux,
    })))
}

#[derive(Deserialize)]
struct RawItems {
    response: RawItemList,
}

#[derive(Deserialize)]
struct RawItemList {
    #[serde(default)]
    store_items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    success: i64,
    #[serde(default)]
    assets: Option<RawAssets>,
}

#[derive(Deserialize)]
struct RawAssets {
    #[serde(default)]
    asset_url_format: String,
    library_capsule: Option<String>,
    header: Option<String>,
    library_hero: Option<String>,
}

impl RawAssets {
    /// The address of `file`, which may carry a folder. Both parts come from Steam's answer, so
    /// only plain paths below the app's own folder are accepted.
    fn address(&self, app_id: i64, file: Option<&String>) -> Option<String> {
        let file = file?;
        let (before, after) = self.asset_url_format.split_once(FILENAME_TOKEN)?;
        let plain = |text: &str, extra: &[u8]| {
            text.bytes()
                .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
        };
        let path = format!("{before}{file}");
        let confined = path.starts_with(&format!("steam/apps/{app_id}/"))
            && plain(&path, b"/._-")
            && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
        let query = after.is_empty() || (after.starts_with('?') && plain(&after[1..], b"=&._-"));
        let url = format!("{STORE_ITEM_ASSETS}{path}{after}");
        (confined && query && url.len() <= MAX_URL).then_some(url)
    }
}

fn parse_store_images(
    body: &[u8],
    app_ids: &[i64],
) -> Result<HashMap<i64, StoreImages>, SteamError> {
    let raw: RawItems = serde_json::from_slice(body)
        .map_err(|e| SteamError::Unexpected(format!("store items: {e}")))?;
    Ok(raw
        .response
        .store_items
        .into_iter()
        .filter(|item| item.success == 1 && app_ids.contains(&item.id))
        .filter_map(|item| {
            let assets = item.assets?;
            let images = StoreImages {
                capsule: assets.address(item.id, assets.library_capsule.as_ref()),
                header: assets.address(item.id, assets.header.as_ref()),
                hero: assets.address(item.id, assets.library_hero.as_ref()),
            };
            Some((item.id, images))
        })
        .collect())
}

fn parse_app_info(body: &[u8], app_id: i64) -> Result<Option<AppInfo>, SteamError> {
    let unexpected = |what: &str| SteamError::Unexpected(format!("app info: {what}"));
    let root: Value = serde_json::from_slice(body).map_err(|e| unexpected(&e.to_string()))?;
    if root.get("status").and_then(Value::as_str) != Some("success") {
        return Ok(None);
    }
    let Some(app) = root.get("data").and_then(|d| d.get(app_id.to_string())) else {
        return Ok(None);
    };
    let text = |path: &[&str]| {
        path.iter()
            .try_fold(app, |value, key| value.get(*key))
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let build_id = text(&["depots", "branches", "public", "buildid"]);
    if !build_id.is_empty()
        && (build_id.len() > MAX_BUILD_ID || !build_id.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(unexpected("the build id is not a number"));
    }
    let os: Vec<String> = text(&["common", "oslist"])
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    Ok(Some(AppInfo {
        name: clean_text(text(&["common", "name"]), MAX_APP_NAME, false),
        kind: clean_text(text(&["common", "type"]), 32, false),
        windows: os.iter().any(|o| o == "windows"),
        linux: os.iter().any(|o| o == "linux"),
        build_id: build_id.to_owned(),
        parent: text(&["common", "parent"])
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_in_steps_and_stops_at_the_cap() {
        let secs: Vec<u64> = (0..7).map(|i| backoff_after(i).as_secs()).collect();
        assert_eq!(secs, [60, 120, 180, 240, 300, 300, 300]);
        assert_eq!(backoff_after(u32::MAX).as_secs(), 300);
    }

    #[test]
    fn store_details_are_validated_and_cleaned() {
        let body = br#"{"10":{"success":true,"data":{"type":"Game","name":"A\u0007 Game",
            "steam_appid":10,"short_description":"Line\nTwo <b>x</b>",
            "developers":["Dev"," "],"publishers":[],"genres":[{"description":"RPG"}],
            "platforms":{"windows":true,"mac":false,"linux":false}}}}"#;
        let Ok(StoreLookup::Found(found)) = parse_store_details(body, 10) else {
            panic!("expected details");
        };
        assert_eq!(found.kind, "game");
        assert_eq!(found.name, "A Game");
        assert_eq!(found.description, "Line\nTwo <b>x</b>");
        assert_eq!(found.developers, ["Dev"]);
        assert_eq!(found.genres, ["RPG"]);
        assert!(found.windows && !found.linux);
        assert!(parse_store_details(body, 11).is_err());
        let wrong = br#"{"10":{"success":true,"data":{"steam_appid":99}}}"#;
        assert!(parse_store_details(wrong, 10).is_err());
        let missing = br#"{"10":{"success":false}}"#;
        assert_eq!(
            parse_store_details(missing, 10).ok(),
            Some(StoreLookup::Missing)
        );
        assert!(parse_store_details(b"[1]", 10).is_err());
    }

    #[test]
    fn store_images_accept_plain_and_hashed_names() {
        let body = json!({ "response": { "store_items": [
            { "id": 10, "success": 1, "assets": {
                "asset_url_format": "steam/apps/10/${FILENAME}?t=17",
                "library_capsule": "0ab1/library_600x900.jpg",
                "header": "header.jpg" } },
            { "id": 11, "success": 15, "appid": 0 },
            { "id": 12, "success": 1 },
            { "id": 99, "success": 1, "assets": {
                "asset_url_format": "steam/apps/99/${FILENAME}", "header": "header.jpg" } },
        ] } })
        .to_string();
        let found = parse_store_images(body.as_bytes(), &[10, 11, 12]).unwrap();
        assert_eq!(
            found.len(),
            1,
            "unknown, artless and unasked apps are left out"
        );
        let base = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/10";
        assert_eq!(
            found[&10],
            StoreImages {
                capsule: Some(format!("{base}/0ab1/library_600x900.jpg?t=17")),
                header: Some(format!("{base}/header.jpg?t=17")),
                hero: None,
            }
        );
        assert!(parse_store_images(b"{}", &[10]).is_err());
        assert!(
            parse_store_images(br#"{"response":{}}"#, &[10])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn store_image_names_cannot_leave_the_apps_folder() {
        let address = |format: &str, file: &str| {
            let raw = RawAssets {
                asset_url_format: format.to_owned(),
                library_capsule: None,
                header: Some(file.to_owned()),
                library_hero: None,
            };
            raw.address(10, raw.header.as_ref())
        };
        let good = "steam/apps/10/${FILENAME}?t=1";
        assert!(address(good, "a/b.jpg").is_some());
        for file in [
            "../11/header.jpg",
            "a/../../b.jpg",
            "/etc/passwd",
            "a//b.jpg",
            "a%2e%2e/b.jpg",
            "a.jpg#x",
            "a.jpg?x",
            "a\\b.jpg",
            "a b.jpg",
            "",
        ] {
            assert_eq!(address(good, file), None, "{file}");
        }
        for format in [
            "steam/apps/11/${FILENAME}",
            "//evil.example.test/${FILENAME}",
            "@evil.example.test/steam/apps/10/${FILENAME}",
            "steam/apps/10/fixed.jpg",
            "steam/apps/10/${FILENAME}/../../x",
            "steam/apps/10/${FILENAME}?t=1#x",
        ] {
            assert_eq!(address(format, "a.jpg"), None, "{format}");
        }
    }

    #[test]
    fn app_info_reads_the_public_build() {
        let body = br#"{"status":"success","data":{"7":{"common":{"name":"S Dedicated Server",
            "type":"Tool","oslist":"windows, Linux"},
            "depots":{"branches":{"public":{"buildid":"4711","timeupdated":"1"}}}}}}"#;
        let info = parse_app_info(body, 7).ok().flatten().unwrap_or_default();
        assert_eq!(info.build_id, "4711");
        assert_eq!(info.kind, "Tool");
        assert!(info.windows && info.linux);
        assert_eq!(info.parent, None);
        let child =
            br#"{"status":"success","data":{"7":{"common":{"type":"Tool","parent":"42"}}}}"#;
        let child = parse_app_info(child, 7).ok().flatten().unwrap_or_default();
        assert_eq!(child.parent, Some(42));
        assert_eq!(parse_app_info(body, 8).ok(), Some(None));
        assert_eq!(
            parse_app_info(br#"{"status":"failed"}"#, 7).ok(),
            Some(None)
        );
        let odd = br#"{"status":"success","data":{"7":{"depots":{"branches":{"public":{"buildid":"12ab"}}}}}}"#;
        assert!(parse_app_info(odd, 7).is_err());
    }
}
