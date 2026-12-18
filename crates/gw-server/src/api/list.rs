//! Shared query parameters and response envelope of list endpoints.
//!
//! An endpoint describes what it accepts with a [`ListSpec`] and takes [`ListQuery<Spec>`] as an
//! extractor. Sort fields and filter keys are allowlisted per endpoint, so a request value never
//! reaches SQL as an identifier; the endpoint maps each allowlisted field to a fixed column.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use axum::extract::{FromRequestParts, Query};
use axum::http::request::Parts;
use serde::Serialize;
use utoipa::{IntoParams, ToSchema};

use crate::error::ApiError;

/// Largest accepted `per_page`; larger values are capped.
pub const MAX_PER_PAGE: u32 = 200;
/// `per_page` used when the request has none.
pub const DEFAULT_PER_PAGE: u32 = 50;
/// Largest accepted `q` and filter value, in characters.
pub const MAX_TERM_CHARS: usize = 200;
/// Largest accepted `page`; keeps `offset` far from overflow.
pub const MAX_PAGE: u32 = 1_000_000;

/// What one list endpoint accepts.
pub trait ListSpec {
    /// Sort fields a client may ask for.
    const SORT_FIELDS: &'static [&'static str];
    /// Sort field used when the request has none; must be in `SORT_FIELDS`.
    const DEFAULT_SORT: &'static str;
    /// Direction used when the request has none.
    const DEFAULT_DIR: SortDir = SortDir::Asc;
    /// Keys accepted as `filter[key]=value`.
    const FILTER_KEYS: &'static [&'static str] = &[];
}

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    /// Ascending.
    Asc,
    /// Descending.
    Desc,
}

impl SortDir {
    /// The SQL keyword; a fixed string, never request text.
    pub fn sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

/// Validated list parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListParams {
    /// Free-text search term, trimmed; `None` when absent or empty. Bind it as a parameter.
    pub q: Option<String>,
    /// An entry of the spec's `SORT_FIELDS`.
    pub sort: &'static str,
    /// Sort direction.
    pub dir: SortDir,
    /// One-based page number.
    pub page: u32,
    /// Items per page, at most [`MAX_PER_PAGE`].
    pub per_page: u32,
    /// Filters by allowlisted key. Bind the values as parameters.
    pub filters: BTreeMap<&'static str, String>,
}

impl ListParams {
    /// Rows to skip.
    pub fn offset(&self) -> u64 {
        u64::from(self.page - 1) * u64::from(self.per_page)
    }

    /// Rows to fetch.
    pub fn limit(&self) -> u64 {
        u64::from(self.per_page)
    }

    /// Wraps one page of items in the response envelope.
    pub fn page_of<T>(&self, items: Vec<T>, total: u64) -> ListPage<T> {
        ListPage {
            items,
            total,
            page: self.page,
            per_page: self.per_page,
        }
    }

    /// Validates raw `(name, value)` query pairs against `S`.
    pub fn parse<S: ListSpec>(pairs: &[(String, String)]) -> Result<Self, ApiError> {
        let mut params = Self {
            q: None,
            sort: S::DEFAULT_SORT,
            dir: S::DEFAULT_DIR,
            page: 1,
            per_page: DEFAULT_PER_PAGE,
            filters: BTreeMap::new(),
        };
        for (name, value) in pairs {
            match name.as_str() {
                "q" => {
                    let term = value.trim();
                    check_len("q", term)?;
                    params.q = (!term.is_empty()).then(|| term.to_owned());
                }
                "sort" => {
                    params.sort = S::SORT_FIELDS
                        .iter()
                        .copied()
                        .find(|field| field == value)
                        .ok_or_else(|| {
                            ApiError::Validation(format!(
                                "sort: must be one of {}",
                                S::SORT_FIELDS.join(", ")
                            ))
                        })?;
                }
                "dir" => {
                    params.dir = match value.as_str() {
                        "asc" => SortDir::Asc,
                        "desc" => SortDir::Desc,
                        _ => return Err(ApiError::Validation("dir: must be asc or desc".into())),
                    };
                }
                "page" => {
                    params.page = parse_count("page", value, MAX_PAGE)?;
                }
                "per_page" => {
                    params.per_page = parse_count("per_page", value, u32::MAX)?.min(MAX_PER_PAGE);
                }
                other => {
                    let key = other
                        .strip_prefix("filter[")
                        .and_then(|rest| rest.strip_suffix(']'))
                        .and_then(|key| {
                            S::FILTER_KEYS
                                .iter()
                                .copied()
                                .find(|allowed| *allowed == key)
                        })
                        .ok_or_else(|| {
                            ApiError::Validation(format!("{other}: unknown parameter"))
                        })?;
                    check_len(other, value)?;
                    if !value.is_empty() {
                        params.filters.insert(key, value.clone());
                    }
                }
            }
        }
        Ok(params)
    }
}

fn check_len(name: &str, value: &str) -> Result<(), ApiError> {
    if value.chars().count() > MAX_TERM_CHARS {
        return Err(ApiError::Validation(format!(
            "{name}: at most {MAX_TERM_CHARS} characters"
        )));
    }
    Ok(())
}

fn parse_count(name: &str, value: &str, max: u32) -> Result<u32, ApiError> {
    match value.parse::<u32>() {
        Ok(n) if n >= 1 && n <= max => Ok(n),
        Ok(n) if n > max => Ok(max),
        _ => Err(ApiError::Validation(format!(
            "{name}: must be a positive whole number"
        ))),
    }
}

/// Extractor for the list parameters of endpoint spec `S`.
#[derive(Debug)]
pub struct ListQuery<S>(pub ListParams, PhantomData<fn() -> S>);

impl<S> ListQuery<S> {
    /// The validated parameters.
    pub fn into_params(self) -> ListParams {
        self.0
    }
}

impl<S: ListSpec, St: Send + Sync> FromRequestParts<St> for ListQuery<S> {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &St,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> {
        let result = Query::<Vec<(String, String)>>::try_from_uri(&parts.uri)
            .map_err(|e| ApiError::Validation(e.body_text()))
            .and_then(|Query(pairs)| ListParams::parse::<S>(&pairs))
            .map(|params| Self(params, PhantomData));
        std::future::ready(result)
    }
}

/// One page of a list endpoint.
#[derive(Debug, Serialize, ToSchema)]
pub struct ListPage<T> {
    /// The items of this page.
    pub items: Vec<T>,
    /// Matching items over all pages.
    pub total: u64,
    /// One-based page number.
    pub page: u32,
    /// Items per page as applied.
    pub per_page: u32,
}

/// Documented query parameters of list endpoints; endpoints add `params(ListDoc)` and name
/// their `filter[key]` parameters in the operation description.
#[derive(Debug, IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub struct ListDoc {
    /// Search term, at most 200 characters.
    q: Option<String>,
    /// Sort field; the allowed values are listed per endpoint.
    sort: Option<String>,
    /// `asc` or `desc`.
    dir: Option<String>,
    /// One-based page number, default 1.
    page: Option<u32>,
    /// Items per page, default 50, capped at 200.
    per_page: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Spec;

    impl ListSpec for Spec {
        const SORT_FIELDS: &'static [&'static str] = &["name", "created_at"];
        const DEFAULT_SORT: &'static str = "name";
        const FILTER_KEYS: &'static [&'static str] = &["status"];
    }

    fn parse(query: &str) -> Result<ListParams, ApiError> {
        let pairs: Vec<(String, String)> = query_pairs(query);
        ListParams::parse::<Spec>(&pairs)
    }

    fn query_pairs(query: &str) -> Vec<(String, String)> {
        let uri: axum::http::Uri = format!("/x?{query}").parse().unwrap();
        Query::<Vec<(String, String)>>::try_from_uri(&uri)
            .unwrap()
            .0
    }

    #[test]
    fn defaults() {
        let p = parse("").unwrap();
        assert_eq!(
            (p.page, p.per_page, p.sort, p.dir),
            (1, 50, "name", SortDir::Asc)
        );
        assert_eq!(p.q, None);
        assert_eq!(p.offset(), 0);
    }

    #[test]
    fn parses_every_parameter() {
        let p = parse(
            "q=%20conan%20&sort=created_at&dir=desc&page=3&per_page=20&filter%5Bstatus%5D=running",
        )
        .unwrap();
        assert_eq!(p.q.as_deref(), Some("conan"));
        assert_eq!(
            (p.sort, p.dir, p.page, p.per_page),
            ("created_at", SortDir::Desc, 3, 20)
        );
        assert_eq!(p.filters.get("status").map(String::as_str), Some("running"));
        assert_eq!(p.offset(), 40);
        assert_eq!(p.dir.sql(), "DESC");
    }

    #[test]
    fn caps_per_page() {
        assert_eq!(parse("per_page=5000").unwrap().per_page, MAX_PER_PAGE);
        assert_eq!(parse("per_page=4294967295").unwrap().per_page, MAX_PER_PAGE);
        assert_eq!(parse("page=99999999").unwrap().page, MAX_PAGE);
    }

    #[test]
    fn rejects_invalid_values() {
        for query in [
            "page=0",
            "page=abc",
            "page=-1",
            "per_page=0",
            "per_page=x",
            "dir=up",
            "sort=password_hash",
            "sort=name%3Bdrop",
            "filter%5Bowner%5D=x",
            "filter%5Bstatus=x",
            "unknown=1",
        ] {
            assert!(
                matches!(parse(query), Err(ApiError::Validation(_))),
                "{query}"
            );
        }
    }

    #[test]
    fn rejects_long_terms() {
        let long = "a".repeat(MAX_TERM_CHARS + 1);
        assert!(parse(&format!("q={long}")).is_err());
        assert!(parse(&format!("filter%5Bstatus%5D={long}")).is_err());
        assert!(parse(&format!("q={}", "a".repeat(MAX_TERM_CHARS))).is_ok());
    }

    #[test]
    fn empty_values_mean_absent() {
        let p = parse("q=&filter%5Bstatus%5D=").unwrap();
        assert_eq!(p.q, None);
        assert!(p.filters.is_empty());
    }

    #[test]
    fn envelope_carries_paging() {
        let p = parse("page=2&per_page=10").unwrap();
        let page = p.page_of(vec![1, 2], 12);
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            serde_json::json!({"items": [1, 2], "total": 12, "page": 2, "per_page": 10})
        );
    }
}
