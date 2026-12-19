//! Steam Workshop items: parsing what users paste and reading item details from the Steam Web
//! API (`ISteamRemoteStorage/GetPublishedFileDetails/v1/`, no key needed).
//!
//! A pasted link is only parsed, never fetched. The API is reached through the SSRF-guarded
//! client; the response is capped and every field is checked before use.

use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use gw_common::net::{HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist};
use serde::Deserialize;

/// The Steam Web API.
pub const STEAM_API: &str = "https://api.steampowered.com";
/// Ids sent in one request.
const BATCH: usize = 100;
/// Largest response read.
const MAX_BODY: usize = 4 * 1024 * 1024;
/// Time limit of one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest title kept.
const MAX_TITLE: usize = 200;

/// Why a lookup failed.
#[derive(Debug, thiserror::Error)]
pub enum WorkshopError {
    /// The request failed or was refused by the outbound guard.
    #[error("the Steam Web API cannot be reached: {0}")]
    Net(#[from] NetError),
    /// The API answered with an error status.
    #[error("the Steam Web API answered {0}")]
    Status(u16),
    /// The answer is not the expected document.
    #[error("the Steam Web API answer is malformed: {0}")]
    Malformed(String),
}

/// A public workshop item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkshopItem {
    /// Published file id.
    pub item_id: u64,
    /// Title, cleaned of control characters.
    pub title: String,
    /// Last update, Unix seconds.
    pub time_updated: u64,
    /// The app the item belongs to.
    pub app_id: Option<u32>,
}

/// The workshop item id in `input`: a bare id or a `steamcommunity.com` item link with an
/// `id` query parameter. Nothing is fetched.
pub fn parse_item(input: &str) -> Option<u64> {
    let input = input.trim();
    let id = |text: &str| {
        (!text.is_empty() && text.len() <= 20 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
            .filter(|id| *id > 0)
    };
    if let Some(found) = id(input) {
        return Some(found);
    }
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    if host != "steamcommunity.com" && host != "www.steamcommunity.com" {
        return None;
    }
    let (path, query) = path.split_once('?')?;
    let path = path.trim_end_matches('/');
    if path != "sharedfiles/filedetails" && path != "workshop/filedetails" {
        return None;
    }
    let query = query.split('#').next().unwrap_or_default();
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("id="))
        .and_then(id)
}

#[derive(Deserialize)]
struct Envelope {
    response: Body,
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    publishedfiledetails: Vec<Detail>,
}

#[derive(Deserialize)]
struct Detail {
    publishedfileid: String,
    result: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    time_updated: Option<u64>,
    #[serde(default)]
    consumer_app_id: Option<u32>,
}

/// Reads workshop item details.
#[derive(Debug, Clone)]
pub struct WorkshopClient {
    net: NetClient,
    base: String,
}

static SHARED: OnceLock<Arc<WorkshopClient>> = OnceLock::new();
static OVERRIDE: RwLock<Option<Arc<WorkshopClient>>> = RwLock::new(None);

impl WorkshopClient {
    /// The client for the public Steam Web API.
    pub fn production() -> Result<Self, WorkshopError> {
        let net = NetClientBuilder::new(SharedAllowlist::default())
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self::with_net(net, STEAM_API))
    }

    /// A client for a fake API on the loopback interface at `base`.
    pub fn for_loopback(base: &str) -> Result<Self, WorkshopError> {
        let (allow, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
        let net = NetClientBuilder::new(SharedAllowlist::new(allow))
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self::with_net(net, base))
    }

    /// A client over `net` talking to `base`.
    pub fn with_net(net: NetClient, base: &str) -> Self {
        Self {
            net,
            base: base.trim_end_matches('/').to_owned(),
        }
    }

    /// The client lookups use: the one set with [`Self::use_instead`], else the public API.
    pub fn shared() -> Result<Arc<Self>, WorkshopError> {
        if let Some(client) = OVERRIDE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Ok(client);
        }
        if let Some(client) = SHARED.get() {
            return Ok(Arc::clone(client));
        }
        let client = Arc::new(Self::production()?);
        Ok(Arc::clone(SHARED.get_or_init(|| client)))
    }

    /// Use `client` for every later lookup of this process (tests).
    pub fn use_instead(client: Arc<Self>) {
        *OVERRIDE.write().unwrap_or_else(PoisonError::into_inner) = Some(client);
    }

    /// Details of the public items among `ids`; items that do not exist or are not public
    /// are left out.
    pub async fn details(&self, ids: &[u64]) -> Result<Vec<WorkshopItem>, WorkshopError> {
        let mut items = Vec::new();
        for chunk in ids.chunks(BATCH) {
            items.extend(self.batch(chunk).await?);
        }
        Ok(items)
    }

    async fn batch(&self, ids: &[u64]) -> Result<Vec<WorkshopItem>, WorkshopError> {
        let count = ids.len().to_string();
        let keys: Vec<String> = (0..ids.len())
            .map(|i| format!("publishedfileids[{i}]"))
            .collect();
        let values: Vec<String> = ids.iter().map(u64::to_string).collect();
        let mut form: Vec<(&str, &str)> = vec![("itemcount", count.as_str())];
        form.extend(
            keys.iter()
                .map(String::as_str)
                .zip(values.iter().map(String::as_str)),
        );
        let url = format!(
            "{}/ISteamRemoteStorage/GetPublishedFileDetails/v1/",
            self.base
        );
        let response = self.net.post(&url)?.form(&form).send(MAX_BODY).await?;
        if !response.status.is_success() {
            return Err(WorkshopError::Status(response.status.as_u16()));
        }
        parse_details(&response.body, ids)
    }
}

/// The public items of a `GetPublishedFileDetails` answer that were asked for.
pub fn parse_details(body: &[u8], asked: &[u64]) -> Result<Vec<WorkshopItem>, WorkshopError> {
    let envelope: Envelope =
        serde_json::from_slice(body).map_err(|e| WorkshopError::Malformed(e.to_string()))?;
    let mut items = Vec::new();
    for detail in envelope.response.publishedfiledetails {
        let Some(item_id) = parse_item(&detail.publishedfileid) else {
            continue;
        };
        if detail.result != 1 || !asked.contains(&item_id) {
            continue;
        }
        let Some(time_updated) = detail.time_updated.filter(|t| *t > 0) else {
            continue;
        };
        let title: String = detail
            .title
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_TITLE)
            .collect();
        let title = title.trim();
        items.push(WorkshopItem {
            item_id,
            title: if title.is_empty() {
                format!("Workshop item {item_id}")
            } else {
                title.to_owned()
            },
            time_updated,
            app_id: detail.consumer_app_id.filter(|id| *id > 0),
        });
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_parsed_from_ids_and_links_only() {
        assert_eq!(parse_item(" 450814997 "), Some(450_814_997));
        assert_eq!(
            parse_item("https://steamcommunity.com/sharedfiles/filedetails/?id=450814997"),
            Some(450_814_997)
        );
        assert_eq!(
            parse_item("https://steamcommunity.com/workshop/filedetails/?l=en&id=12#x"),
            Some(12)
        );
        assert_eq!(parse_item("0"), None);
        assert_eq!(parse_item("-1"), None);
        assert_eq!(parse_item("99999999999999999999999"), None);
        assert_eq!(
            parse_item("https://evil.example/sharedfiles/filedetails/?id=1"),
            None
        );
        assert_eq!(
            parse_item("https://steamcommunity.com.evil.example/sharedfiles/filedetails/?id=1"),
            None
        );
        assert_eq!(parse_item("https://steamcommunity.com/id/someone"), None);
    }

    #[test]
    fn only_public_asked_items_with_a_time_are_kept() {
        let body = br#"{"response":{"result":1,"resultcount":4,"publishedfiledetails":[
            {"publishedfileid":"1","result":1,"title":"A\u0007 mod","time_updated":1700000000,"consumer_app_id":107410},
            {"publishedfileid":"2","result":9},
            {"publishedfileid":"3","result":1,"title":"No time"},
            {"publishedfileid":"4","result":1,"title":"","time_updated":5}
        ]}}"#;
        let items = parse_details(body, &[1, 2, 3]).unwrap();
        assert_eq!(
            items,
            [WorkshopItem {
                item_id: 1,
                title: "A mod".into(),
                time_updated: 1_700_000_000,
                app_id: Some(107_410),
            }]
        );
        assert!(parse_details(b"<html>", &[1]).is_err());
    }
}
