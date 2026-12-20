//! Interface settings: the banners shown above and below every signed-in page.
//!
//! A banner holds markdown that the client sanitises before it renders; the server only
//! bounds and shapes it.

use serde::Serialize;
use serde_json::{Value, json};

use super::types::FromSetting;
use super::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// The banner above the page content.
pub const BANNER_TOP: &str = "ui.banner_top";
/// The banner below the page content.
pub const BANNER_BOTTOM: &str = "ui.banner_bottom";
/// Longest banner markdown in bytes.
pub const MAX_MARKDOWN_BYTES: usize = 2048;
/// Longest stored banner value in bytes: the markdown plus its JSON framing and escapes.
const MAX_VALUE_BYTES: usize = 6 * MAX_MARKDOWN_BYTES + 128;
const LEVELS: [&str; 3] = ["info", "warning", "error"];

/// A configured banner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Banner {
    /// The banner is shown.
    pub enabled: bool,
    /// How prominent it is: `info`, `warning` or `error`.
    pub level: String,
    /// Markdown for the client to sanitise and render.
    pub markdown: String,
}

impl FromSetting for Banner {
    fn from_setting(value: &Value) -> Option<Self> {
        Some(Self {
            enabled: value.get("enabled")?.as_bool()?,
            level: value.get("level")?.as_str()?.to_owned(),
            markdown: value.get("markdown")?.as_str()?.to_owned(),
        })
    }
}

/// Both banners as shown to a signed-in account; a banner that is off or empty is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Banners {
    /// Above the page content.
    pub top: Option<Banner>,
    /// Below the page content.
    pub bottom: Option<Banner>,
}

impl Banners {
    /// The banners the settings currently hold.
    pub fn current(settings: Option<&Settings>) -> Self {
        let read = |key: &str| {
            settings
                .and_then(|s| s.get::<Banner>(key).ok())
                .filter(|banner| banner.enabled && !banner.markdown.trim().is_empty())
        };
        Self {
            top: read(BANNER_TOP),
            bottom: read(BANNER_BOTTOM),
        }
    }
}

/// Accept exactly `enabled`, `level` and `markdown`, with a bounded markdown text.
fn check_banner(value: &Value) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "must be an object with enabled, level and markdown".to_owned())?;
    if let Some(extra) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "enabled" | "level" | "markdown"))
    {
        return Err(format!("has an unknown field {extra:?}"));
    }
    let banner = Banner::from_setting(value)
        .ok_or_else(|| "needs enabled (true or false), level and markdown (text)".to_owned())?;
    if !LEVELS.contains(&banner.level.as_str()) {
        return Err(format!("level must be one of: {}", LEVELS.join(", ")));
    }
    if banner.markdown.len() > MAX_MARKDOWN_BYTES {
        return Err(format!(
            "markdown must be at most {MAX_MARKDOWN_BYTES} bytes"
        ));
    }
    if banner
        .markdown
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("markdown must not contain control characters".to_owned());
    }
    Ok(json!({
        "enabled": banner.enabled,
        "level": banner.level,
        "markdown": banner.markdown,
    }))
}

fn banner_def(key: &'static str, description: &'static str) -> SettingDef {
    SettingDef::new(
        key,
        SettingKind::Json {
            max_len: MAX_VALUE_BYTES,
            check: check_banner,
        },
        json!({ "enabled": false, "level": "info", "markdown": "" }),
        description,
    )
    .admin_only()
}

/// Add the interface settings.
pub fn register(registry: &mut SettingsRegistry) {
    registry
        .add(banner_def(
            BANNER_TOP,
            "Banner above the page content for every signed-in account, written in markdown",
        ))
        .add(banner_def(
            BANNER_BOTTOM,
            "Banner below the page content for every signed-in account, written in markdown",
        ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(markdown: &str) -> Value {
        json!({ "enabled": true, "level": "warning", "markdown": markdown })
    }

    #[test]
    fn a_well_formed_banner_is_accepted_unchanged() {
        let value = valid("Maintenance **tonight**\nback soon");
        assert_eq!(check_banner(&value), Ok(value));
    }

    #[test]
    fn unknown_fields_levels_and_shapes_are_refused() {
        let mut with_extra = valid("x");
        with_extra["html"] = json!("<b>x</b>");
        let mut bad_level = valid("x");
        bad_level["level"] = json!("critical");
        for value in [
            with_extra,
            bad_level,
            json!("text"),
            json!({ "enabled": true }),
            json!({ "enabled": "yes", "level": "info", "markdown": "" }),
        ] {
            assert!(check_banner(&value).is_err(), "{value}");
        }
    }

    #[test]
    fn markdown_is_bounded_and_free_of_control_characters() {
        assert!(check_banner(&valid(&"a".repeat(MAX_MARKDOWN_BYTES))).is_ok());
        assert!(check_banner(&valid(&"a".repeat(MAX_MARKDOWN_BYTES + 1))).is_err());
        assert!(check_banner(&valid("bell\u{7}")).is_err());
    }

    #[test]
    fn the_default_passes_its_own_check() {
        let kind = SettingKind::Json {
            max_len: MAX_VALUE_BYTES,
            check: check_banner,
        };
        let default = json!({ "enabled": false, "level": "info", "markdown": "" });
        assert_eq!(kind.validate(&default), Ok(default));
    }
}
