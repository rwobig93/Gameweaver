//! Interface preferences of an account: validation, defaults and partial updates.
//!
//! The stored document is always a complete [`Preferences`]; the browser keeps a local copy
//! as a cache and the account copy wins after sign-in. Colours are only ever stored as
//! `#RRGGBB`, so a value can never carry anything the browser would read as CSS.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use crate::error::ApiError;

/// Custom theme slots every account has.
pub const CUSTOM_SLOTS: usize = 3;
const MAX_NAME_CHARS: usize = 40;
const MAX_TIMEZONE_CHARS: usize = 64;
const BUILTIN_THEMES: [&str; 4] = ["dark", "darker", "hackerman", "bright"];
const MOTIONS: [&str; 3] = ["system", "reduced", "full"];
const DENSITIES: [&str; 2] = ["comfortable", "compact"];

/// One custom theme; every colour is `#RRGGBB`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomTheme {
    /// Label shown in the theme list, 1 to 40 characters.
    pub name: String,
    /// Main accent colour.
    pub primary: String,
    /// Second accent colour.
    pub secondary: String,
    /// Third accent colour.
    pub tertiary: String,
    /// Card and panel background.
    pub surface: String,
    /// Page background.
    pub background: String,
    /// Top bar background.
    pub title_bar: String,
    /// Navigation drawer background.
    pub nav_bar: String,
    /// Success status colour.
    pub success: String,
    /// Error status colour.
    pub error: String,
    /// Information status colour.
    pub info: String,
    /// Warning status colour.
    pub warning: String,
}

impl CustomTheme {
    /// Check every field and return the theme with lowercase colours.
    pub fn validated(mut self) -> Result<Self, ApiError> {
        let name = self.name.trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
        {
            return Err(ApiError::Validation(format!(
                "a theme name is 1 to {MAX_NAME_CHARS} characters without control characters"
            )));
        }
        self.name = name.to_owned();
        for (field, value) in [
            ("primary", &mut self.primary),
            ("secondary", &mut self.secondary),
            ("tertiary", &mut self.tertiary),
            ("surface", &mut self.surface),
            ("background", &mut self.background),
            ("title_bar", &mut self.title_bar),
            ("nav_bar", &mut self.nav_bar),
            ("success", &mut self.success),
            ("error", &mut self.error),
            ("info", &mut self.info),
            ("warning", &mut self.warning),
        ] {
            if !is_hex_colour(value) {
                return Err(ApiError::Validation(format!(
                    "{field} must be a colour like #1a2b3c"
                )));
            }
            value.make_ascii_lowercase();
        }
        Ok(self)
    }
}

fn is_hex_colour(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// The preferences of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Preferences {
    /// `dark`, `darker`, `hackerman`, `bright` or `custom-1` to `custom-3`; absent follows
    /// the operating system.
    #[schema(required = true)]
    pub theme: Option<String>,
    /// Extra visual effects of the dark themes.
    pub gamer_mode: bool,
    /// `system`, `reduced` or `full`.
    pub motion: String,
    /// The navigation drawer is open.
    pub drawer_open: bool,
    /// `comfortable` or `compact`.
    pub density: String,
    /// IANA time zone name used to show times; absent uses the browser's.
    #[schema(required = true)]
    pub timezone: Option<String>,
    /// The three custom theme slots; an empty slot is `null`.
    pub custom_themes: Vec<Option<CustomTheme>>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: None,
            gamer_mode: false,
            motion: "system".into(),
            drawer_open: false,
            density: "comfortable".into(),
            timezone: None,
            custom_themes: vec![None; CUSTOM_SLOTS],
        }
    }
}

/// Tells an absent field (leave as is) from an explicit `null` (clear it).
#[allow(clippy::option_option)]
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[allow(clippy::option_option)]
/// Body of `PATCH /api/v1/me/preferences`: only the fields present change.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreferencesPatch {
    /// A theme id, or `null` to follow the operating system.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub theme: Option<Option<String>>,
    /// Extra visual effects of the dark themes.
    pub gamer_mode: Option<bool>,
    /// `system`, `reduced` or `full`.
    pub motion: Option<String>,
    /// The navigation drawer is open.
    pub drawer_open: Option<bool>,
    /// `comfortable` or `compact`.
    pub density: Option<String>,
    /// An IANA time zone name, or `null` to use the browser's.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub timezone: Option<Option<String>>,
    /// All three custom slots, replacing the stored ones.
    pub custom_themes: Option<Vec<Option<CustomTheme>>>,
}

impl Preferences {
    /// The stored document, or the defaults when it is missing or no longer parses.
    pub fn from_stored(stored: Option<&str>) -> Self {
        stored
            .and_then(|text| serde_json::from_str::<Self>(text).ok())
            .map_or_else(Self::default, Self::repaired)
    }

    fn repaired(mut self) -> Self {
        self.custom_themes.resize(CUSTOM_SLOTS, None);
        self
    }

    /// Apply `patch` and return the result, or the first validation failure.
    pub fn patched(mut self, patch: PreferencesPatch) -> Result<Self, ApiError> {
        if let Some(theme) = patch.theme {
            self.theme = theme.map(|id| check_theme(&id)).transpose()?;
        }
        if let Some(value) = patch.gamer_mode {
            self.gamer_mode = value;
        }
        if let Some(value) = patch.motion {
            self.motion = one_of("motion", value, &MOTIONS)?;
        }
        if let Some(value) = patch.drawer_open {
            self.drawer_open = value;
        }
        if let Some(value) = patch.density {
            self.density = one_of("density", value, &DENSITIES)?;
        }
        if let Some(zone) = patch.timezone {
            self.timezone = zone.map(|name| check_timezone(&name)).transpose()?;
        }
        if let Some(themes) = patch.custom_themes {
            if themes.len() != CUSTOM_SLOTS {
                return Err(ApiError::Validation(format!(
                    "custom_themes holds exactly {CUSTOM_SLOTS} slots"
                )));
            }
            self.custom_themes = themes
                .into_iter()
                .map(|slot| slot.map(CustomTheme::validated).transpose())
                .collect::<Result<_, _>>()?;
        }
        Ok(self)
    }
}

fn check_theme(id: &str) -> Result<String, ApiError> {
    let custom = (1..=CUSTOM_SLOTS).any(|n| id == format!("custom-{n}"));
    if custom || BUILTIN_THEMES.contains(&id) {
        Ok(id.to_owned())
    } else {
        Err(ApiError::Validation("unknown theme".into()))
    }
}

fn one_of(field: &str, value: String, allowed: &[&str]) -> Result<String, ApiError> {
    if allowed.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(ApiError::Validation(format!(
            "{field} must be one of {}",
            allowed.join(", ")
        )))
    }
}

fn check_timezone(name: &str) -> Result<String, ApiError> {
    if name.is_empty()
        || name.len() > MAX_TIMEZONE_CHARS
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
        || jiff::tz::TimeZone::get(name).is_err()
    {
        return Err(ApiError::Validation(
            "timezone must be an IANA name such as Europe/Berlin".into(),
        ));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> CustomTheme {
        CustomTheme {
            name: " Mine ".into(),
            primary: "#AABBCC".into(),
            secondary: "#000000".into(),
            tertiary: "#000000".into(),
            surface: "#000000".into(),
            background: "#000000".into(),
            title_bar: "#000000".into(),
            nav_bar: "#000000".into(),
            success: "#000000".into(),
            error: "#000000".into(),
            info: "#000000".into(),
            warning: "#000000".into(),
        }
    }

    #[test]
    fn colours_are_lowercased_and_names_trimmed() {
        let theme = theme().validated().unwrap();
        assert_eq!(theme.primary, "#aabbcc");
        assert_eq!(theme.name, "Mine");
    }

    #[test]
    fn css_injection_in_a_colour_is_rejected() {
        for bad in [
            "red;}", "#12345", "#12345g", "#1234567", "red", "#fff", "url(x)",
        ] {
            let mut candidate = theme();
            candidate.primary = bad.into();
            assert!(candidate.validated().is_err(), "{bad}");
        }
    }

    #[test]
    fn patch_changes_only_what_is_sent() {
        let patch: PreferencesPatch =
            serde_json::from_str(r#"{"motion":"reduced","theme":"custom-2"}"#).unwrap();
        let prefs = Preferences::default().patched(patch).unwrap();
        assert_eq!(prefs.motion, "reduced");
        assert_eq!(prefs.theme.as_deref(), Some("custom-2"));
        assert!(!prefs.drawer_open);

        let clear: PreferencesPatch = serde_json::from_str(r#"{"theme":null}"#).unwrap();
        assert_eq!(prefs.patched(clear).unwrap().theme, None);
    }

    #[test]
    fn unknown_values_are_rejected() {
        for body in [
            r#"{"theme":"neon"}"#,
            r#"{"motion":"wild"}"#,
            r#"{"density":"tiny"}"#,
            r#"{"timezone":"Mars/Base"}"#,
            r#"{"timezone":"../etc"}"#,
            r#"{"custom_themes":[null]}"#,
        ] {
            let patch: PreferencesPatch = serde_json::from_str(body).unwrap();
            assert!(Preferences::default().patched(patch).is_err(), "{body}");
        }
        assert!(serde_json::from_str::<PreferencesPatch>(r#"{"nope":1}"#).is_err());
    }

    #[test]
    fn valid_timezone_is_kept() {
        let patch: PreferencesPatch =
            serde_json::from_str(r#"{"timezone":"Europe/Berlin"}"#).unwrap();
        let prefs = Preferences::default().patched(patch).unwrap();
        assert_eq!(prefs.timezone.as_deref(), Some("Europe/Berlin"));
    }

    #[test]
    fn broken_stored_document_falls_back_to_defaults() {
        assert_eq!(Preferences::from_stored(Some("{")), Preferences::default());
        let short = Preferences::from_stored(Some(r#"{"custom_themes":[]}"#));
        assert_eq!(short.custom_themes.len(), CUSTOM_SLOTS);
    }
}
