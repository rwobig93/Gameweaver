//! Typed placeholders, templates and per-format escaping.
//!
//! Templates use `{{gw.<name>}}`. Placeholder values are never trusted: each rendering
//! context ([`Escape`]) either escapes a value for its format or rejects characters that
//! would change the structure around it (a new INI line, a JSON key, an extra argv element).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::model::{ContentType, ItemId, PortRole, Resource};
use crate::variables::{is_name, is_value};

/// Maximum template length in bytes.
pub const MAX_TEMPLATE_BYTES: usize = 64 * 1024;

const OPEN: &str = "{{gw.";
const CLOSE: &str = "}}";
/// What comes before the name of a variable.
const VARIABLE: &str = "var.";
const LEGACY_DELIM: &str = "%%%";

/// A value the server or Woven substitutes at render time.
///
/// Append new placeholders at the end and add them to [`Placeholder::ALL`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Placeholder {
    /// Server display name.
    ServerName,
    /// Join password.
    Password,
    /// Admin password.
    AdminPassword,
    /// RCON password.
    RconPassword,
    /// Game port.
    GamePort,
    /// Peer port.
    PeerPort,
    /// Query port.
    QueryPort,
    /// RCON port.
    RconPort,
    /// Player limit.
    MaxPlayers,
    /// Absolute install directory on the host.
    InstallDir,
    /// Minimum JVM heap, such as `1024M`.
    MemoryMin,
    /// Maximum JVM heap, such as `2048M`.
    MemoryMax,
    /// `true` once a user accepted the game's end user license agreement, otherwise `false`.
    EulaAccepted,
    /// Token a user gets from the company behind the game.
    GameToken,
}

/// What kind of value a placeholder holds; decides where it may appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// Free text chosen by a user.
    Text,
    /// A secret; never shown in previews or logs.
    Secret,
    /// An unsigned integer.
    Number,
    /// An absolute host path.
    Path,
}

impl Placeholder {
    /// Every placeholder.
    pub const ALL: [Self; 14] = [
        Self::ServerName,
        Self::Password,
        Self::AdminPassword,
        Self::RconPassword,
        Self::GamePort,
        Self::PeerPort,
        Self::QueryPort,
        Self::RconPort,
        Self::MaxPlayers,
        Self::InstallDir,
        Self::MemoryMin,
        Self::MemoryMax,
        Self::EulaAccepted,
        Self::GameToken,
    ];

    /// The name used in `{{gw.<name>}}`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ServerName => "server_name",
            Self::Password => "password",
            Self::AdminPassword => "admin_password",
            Self::RconPassword => "rcon_password",
            Self::GamePort => "game_port",
            Self::PeerPort => "peer_port",
            Self::QueryPort => "query_port",
            Self::RconPort => "rcon_port",
            Self::MaxPlayers => "max_players",
            Self::InstallDir => "install_dir",
            Self::MemoryMin => "memory_min",
            Self::MemoryMax => "memory_max",
            Self::EulaAccepted => "eula_accepted",
            Self::GameToken => "game_token",
        }
    }

    /// Looks up a placeholder by its template name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    /// Looks up a legacy `%%%TOKEN%%%` token from the original release.
    pub fn from_legacy(token: &str) -> Option<Self> {
        match token {
            "PASSWORD_ADMIN" => Some(Self::AdminPassword),
            "PASSWORD_RCON" => Some(Self::RconPassword),
            "GAME_PORT_PEER" => Some(Self::PeerPort),
            _ if token.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') => {
                Self::from_name(&token.to_ascii_lowercase())
            }
            _ => None,
        }
    }

    /// The kind of value.
    pub const fn kind(self) -> ValueKind {
        match self {
            Self::ServerName | Self::MemoryMin | Self::MemoryMax | Self::EulaAccepted => {
                ValueKind::Text
            }
            Self::Password | Self::AdminPassword | Self::RconPassword | Self::GameToken => {
                ValueKind::Secret
            }
            Self::GamePort
            | Self::PeerPort
            | Self::QueryPort
            | Self::RconPort
            | Self::MaxPlayers => ValueKind::Number,
            Self::InstallDir => ValueKind::Path,
        }
    }

    /// Whether the value is a secret that previews and logs must mask.
    pub const fn is_secret(self) -> bool {
        matches!(self.kind(), ValueKind::Secret)
    }

    /// Whether the server can write the value into a config file; the install directory is known
    /// only to the host.
    pub const fn fills_files(self) -> bool {
        !matches!(self, Self::InstallDir)
    }

    /// The template token, for example `{{gw.server_name}}`.
    pub fn token(self) -> String {
        format!("{OPEN}{}{CLOSE}", self.name())
    }
}

impl fmt::Display for Placeholder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A template parse failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// The template exceeds [`MAX_TEMPLATE_BYTES`].
    #[error("template is longer than {MAX_TEMPLATE_BYTES} bytes")]
    TooLong,
    /// `{{gw.` without a closing `}}`.
    #[error("unterminated placeholder at byte {0}")]
    Unterminated(usize),
    /// `{{gw.<name>}}` with an unknown name.
    #[error("unknown placeholder `{0}`")]
    UnknownPlaceholder(String),
    /// `%%%TOKEN%%%` with an unknown token.
    #[error("unknown legacy placeholder `%%%{0}%%%`")]
    UnknownLegacyToken(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Seg {
    Literal(std::ops::Range<usize>),
    Placeholder(Placeholder),
    Variable(std::ops::Range<usize>),
}

/// One piece of a parsed template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment<'a> {
    /// Literal text from the definition author.
    Literal(&'a str),
    /// A placeholder.
    Placeholder(Placeholder),
    /// A value the definition lets the user choose, by its name.
    Variable(&'a str),
}

/// A validated string template with `{{gw.<name>}}` placeholders.
///
/// Serializes as a plain string. Deserialization parses it and rejects unknown placeholders.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Template {
    raw: String,
    segs: Vec<Seg>,
}

impl Template {
    /// Parses a template.
    pub fn parse(raw: impl Into<String>) -> Result<Self, TemplateError> {
        let raw = raw.into();
        if raw.len() > MAX_TEMPLATE_BYTES {
            return Err(TemplateError::TooLong);
        }
        let mut segs = Vec::new();
        let mut pos = 0;
        while let Some(found) = raw[pos..].find(OPEN) {
            let start = pos + found;
            let name_start = start + OPEN.len();
            let Some(len) = raw[name_start..].find(CLOSE) else {
                return Err(TemplateError::Unterminated(start));
            };
            let name = &raw[name_start..name_start + len];
            let variable = name.strip_prefix(VARIABLE).filter(|n| is_name(n));
            let seg = match (Placeholder::from_name(name), variable) {
                (Some(placeholder), _) => Seg::Placeholder(placeholder),
                (None, Some(variable)) => {
                    let end = name_start + len;
                    Seg::Variable(end - variable.len()..end)
                }
                (None, None) => return Err(TemplateError::UnknownPlaceholder(name.to_owned())),
            };
            if start > pos {
                segs.push(Seg::Literal(pos..start));
            }
            segs.push(seg);
            pos = name_start + len + CLOSE.len();
        }
        if pos < raw.len() {
            segs.push(Seg::Literal(pos..raw.len()));
        }
        Ok(Self { raw, segs })
    }

    /// Converts a legacy template with `%%%TOKEN%%%` placeholders.
    ///
    /// Text between `%%%` delimiters that is not an upper-case token stays literal; an
    /// upper-case token that is not known is an error so nothing is silently dropped.
    pub fn from_legacy(legacy: &str) -> Result<Self, TemplateError> {
        if legacy.len() > MAX_TEMPLATE_BYTES {
            return Err(TemplateError::TooLong);
        }
        let mut out = String::with_capacity(legacy.len());
        let mut rest = legacy;
        while let Some(start) = rest.find(LEGACY_DELIM) {
            let after = &rest[start + LEGACY_DELIM.len()..];
            let Some(end) = after.find(LEGACY_DELIM) else {
                break;
            };
            let token = &after[..end];
            let is_token = !token.is_empty()
                && token
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if !is_token {
                out.push_str(&rest[..start + LEGACY_DELIM.len()]);
                rest = after;
                continue;
            }
            let placeholder = Placeholder::from_legacy(token)
                .ok_or_else(|| TemplateError::UnknownLegacyToken(token.to_owned()))?;
            out.push_str(&rest[..start]);
            out.push_str(&placeholder.token());
            rest = &after[end + LEGACY_DELIM.len()..];
        }
        out.push_str(rest);
        Self::parse(out)
    }

    /// The template text.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The parsed segments in order.
    pub fn segments(&self) -> impl Iterator<Item = Segment<'_>> {
        self.segs.iter().map(|s| match s {
            Seg::Literal(r) => Segment::Literal(&self.raw[r.clone()]),
            Seg::Placeholder(p) => Segment::Placeholder(*p),
            Seg::Variable(r) => Segment::Variable(&self.raw[r.clone()]),
        })
    }

    /// The placeholders used, in order of appearance.
    pub fn placeholders(&self) -> impl Iterator<Item = Placeholder> + '_ {
        self.segs.iter().filter_map(|s| match s {
            Seg::Placeholder(p) => Some(*p),
            Seg::Literal(_) | Seg::Variable(_) => None,
        })
    }

    /// The names of the variables used, in order of appearance.
    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.segments().filter_map(|s| match s {
            Segment::Variable(name) => Some(name),
            Segment::Literal(_) | Segment::Placeholder(_) => None,
        })
    }

    /// Writes `values` in place of the variables they name; the others stay. A value that
    /// [`crate::variables::is_value`] refuses counts as none.
    pub fn fill(&mut self, values: &BTreeMap<String, String>) {
        let value_of = |name: &str| values.get(name).filter(|v| is_value(v));
        if !self.variables().any(|name| value_of(name).is_some()) {
            return;
        }
        let mut raw = String::with_capacity(self.raw.len());
        for seg in self.segments() {
            match seg {
                Segment::Literal(text) => raw.push_str(text),
                Segment::Placeholder(p) => raw.push_str(&p.token()),
                Segment::Variable(name) => match value_of(name) {
                    Some(value) => raw.push_str(value),
                    None => {
                        let _ = write!(raw, "{OPEN}{VARIABLE}{name}{CLOSE}");
                    }
                },
            }
        }
        // Only a template that grows past the limit fails here; validation refuses what stays.
        if let Ok(filled) = Self::parse(raw) {
            *self = filled;
        }
    }

    /// Whether the template is a single literal without placeholders.
    pub fn is_literal(&self) -> bool {
        self.segs.iter().all(|s| matches!(s, Seg::Literal(_)))
    }

    /// Checks that the template's structure is safe for `escape` without any values: the
    /// literal text is well formed and every placeholder sits where its kind is allowed.
    pub fn check(&self, escape: Escape) -> Result<(), RenderError> {
        self.render_inner(None, escape).map(|_| ())
    }

    /// Renders the template, escaping or rejecting each value for `escape`.
    pub fn render(
        &self,
        values: &PlaceholderValues,
        escape: Escape,
    ) -> Result<String, RenderError> {
        self.render_inner(Some(values), escape)
    }

    fn render_inner(
        &self,
        values: Option<&PlaceholderValues>,
        escape: Escape,
    ) -> Result<String, RenderError> {
        let mut out = String::with_capacity(self.raw.len());
        let mut state = Context::new(escape, self);
        for seg in self.segments() {
            match seg {
                Segment::Literal(text) => {
                    state.check_literal(text)?;
                    state.feed(text);
                    out.push_str(text);
                }
                Segment::Placeholder(p) => {
                    state.check_position(p)?;
                    let Some(values) = values else { continue };
                    let value = values.get(p).ok_or(RenderError::MissingValue(p))?;
                    // An earlier empty value leaves the element empty, so the check is on
                    // the output, not on the segment index.
                    let at_start = out.is_empty();
                    state.push_value(p, value, at_start, &mut out)?;
                }
                Segment::Variable(name) => {
                    if values.is_some() {
                        return Err(RenderError::Variable(name.to_owned()));
                    }
                    if escape == Escape::Json && state.json != JsonState::InString {
                        return Err(RenderError::UnquotedVariable(name.to_owned()));
                    }
                }
            }
        }
        state.finish()?;
        Ok(out)
    }
}

impl TryFrom<String> for Template {
    type Error = TemplateError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<Template> for String {
    fn from(value: Template) -> Self {
        value.raw
    }
}

impl fmt::Debug for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.raw, f)
    }
}

impl fmt::Display for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl JsonSchema for Template {
    fn schema_name() -> Cow<'static, str> {
        "Template".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        let names: Vec<&str> = Placeholder::ALL.iter().map(|p| p.name()).collect();
        json_schema!({
            "type": "string",
            "maxLength": MAX_TEMPLATE_BYTES,
            "description": format!(
                "Text with placeholders `{{{{gw.<name>}}}}`, and `{{{{gw.var.<name>}}}}` for a \
                 variable of the definition; names: {}",
                names.join(", ")
            ),
        })
    }
}

/// Placeholder values for one server. `Debug` masks secrets.
#[derive(Clone, Default)]
pub struct PlaceholderValues {
    values: BTreeMap<Placeholder, String>,
}

impl PlaceholderValues {
    /// Gives the limits that are not set the defaults of the definition. A default for the
    /// memory gives way to the bound that is set: a minimum above the maximum starts no game.
    #[must_use]
    pub fn with_defaults(
        mut self,
        specs: &BTreeMap<Placeholder, crate::values::ValueSpec>,
    ) -> Self {
        let set = |values: &Self, bound| {
            let megabytes = values.get(bound).and_then(|text| text.strip_suffix('M'));
            megabytes.and_then(|text| text.parse::<u32>().ok())
        };
        let (min, max) = (
            set(&self, Placeholder::MemoryMin),
            set(&self, Placeholder::MemoryMax),
        );
        for (value, default) in specs.iter().filter_map(|(v, s)| Some((*v, s.default?))) {
            let text = match value {
                Placeholder::MemoryMin => format!("{}M", max.map_or(default, |m| m.min(default))),
                Placeholder::MemoryMax => format!("{}M", min.map_or(default, |m| m.max(default))),
                _ => default.to_string(),
            };
            self.values.entry(value).or_insert(text);
        }
        self
    }

    /// No values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the server name.
    #[must_use]
    pub fn with_server_name(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::ServerName, value.into())
    }

    /// Sets the join password.
    #[must_use]
    pub fn with_password(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::Password, value.into())
    }

    /// Sets the admin password.
    #[must_use]
    pub fn with_admin_password(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::AdminPassword, value.into())
    }

    /// Sets the RCON password.
    #[must_use]
    pub fn with_rcon_password(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::RconPassword, value.into())
    }

    /// Sets the port for `role`.
    #[must_use]
    pub fn with_port(self, role: PortRole, port: u16) -> Self {
        self.with(role.placeholder(), port.to_string())
    }

    /// Sets the player limit.
    #[must_use]
    pub fn with_max_players(self, value: u32) -> Self {
        self.with(Placeholder::MaxPlayers, value.to_string())
    }

    /// Sets the absolute install directory.
    #[must_use]
    pub fn with_install_dir(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::InstallDir, value.into())
    }

    /// Sets the minimum JVM heap, for example `1024M`.
    #[must_use]
    pub fn with_memory_min(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::MemoryMin, value.into())
    }

    /// Sets the maximum JVM heap, for example `2048M`.
    #[must_use]
    pub fn with_memory_max(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::MemoryMax, value.into())
    }

    /// Sets whether the game's license agreement was accepted (`true` or `false`).
    #[must_use]
    pub fn with_eula_accepted(self, accepted: bool) -> Self {
        self.with(Placeholder::EulaAccepted, accepted.to_string())
    }

    /// Sets the token of the company behind the game.
    #[must_use]
    pub fn with_game_token(self, value: impl Into<String>) -> Self {
        self.with(Placeholder::GameToken, value.into())
    }

    /// The value for `placeholder`, if set.
    pub fn get(&self, placeholder: Placeholder) -> Option<&str> {
        self.values.get(&placeholder).map(String::as_str)
    }

    fn with(mut self, placeholder: Placeholder, value: String) -> Self {
        self.values.insert(placeholder, value);
        self
    }
}

impl fmt::Debug for PlaceholderValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for (p, v) in &self.values {
            if p.is_secret() {
                map.entry(&p.name(), &"<redacted>");
            } else {
                map.entry(&p.name(), v);
            }
        }
        map.finish()
    }
}

/// Rendering context. Each context escapes or rejects values for its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escape {
    /// INI value: no line breaks; inside `(k=v,...)` tuples or quotes no delimiters, and inside
    /// quotes no backslash at the end.
    Ini,
    /// JSON fragment: values are string-escaped and must sit inside a string literal,
    /// except numbers.
    Json,
    /// XML text or attribute: entity-escaped.
    Xml,
    /// Raw text line: no line breaks; inside quotes no such quotes and no backslash at the end.
    Raw,
    /// One argv element: never split, no control characters, no leading `-` or `@` from a value.
    Arg,
    /// One argument to a Windows batch file: as [`Escape::Arg`], plus no `cmd` metacharacters.
    BatchArg,
    /// Environment variable value: no control characters.
    Env,
}

impl Escape {
    /// The item context for a content type, or `None` if it takes no config items.
    pub const fn for_content(content: ContentType) -> Option<Self> {
        match content {
            ContentType::Ini => Some(Self::Ini),
            ContentType::Json => Some(Self::Json),
            ContentType::Xml => Some(Self::Xml),
            ContentType::Raw => Some(Self::Raw),
            _ => None,
        }
    }
}

/// A rendering failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    /// A variable that nothing gave a value: the definition does not declare it.
    #[error("unknown variable `{0}`")]
    Variable(String),
    /// A variable outside a string of a JSON value.
    #[error("variable `{0}` needs to be inside a JSON string")]
    UnquotedVariable(String),
    /// No value was supplied for a placeholder in the template.
    #[error("no value for placeholder `{0}`")]
    MissingValue(Placeholder),
    /// A value contains a character that is not allowed in this context.
    #[error("value of `{placeholder}` contains {ch:?}, which is not allowed in {escape:?} context")]
    ForbiddenValueChar {
        /// Placeholder whose value was rejected.
        placeholder: Placeholder,
        /// The rejected character.
        ch: char,
        /// Rendering context.
        escape: Escape,
    },
    /// The template's own text contains a character that is not allowed in this context.
    #[error("template text contains {ch:?}, which is not allowed in {escape:?} context")]
    ForbiddenLiteralChar {
        /// The rejected character.
        ch: char,
        /// Rendering context.
        escape: Escape,
    },
    /// A non-numeric placeholder outside a JSON string literal.
    #[error("placeholder `{0}` must be inside a JSON string literal")]
    UnquotedJsonPlaceholder(Placeholder),
    /// A placeholder directly after an unfinished backslash escape.
    #[error("placeholder `{0}` follows an unfinished escape sequence")]
    DanglingEscape(Placeholder),
    /// A JSON string literal is left open at the end of the template.
    #[error("unterminated JSON string literal")]
    UnterminatedString,
    /// A value at the start of an argument begins with `-` or `@` and would act as an option.
    #[error("value of `{0}` starts an argument with `-` or `@`; put a literal prefix before it")]
    OptionInjection(Placeholder),
    /// A placeholder is not allowed in this position.
    #[error("placeholder `{0}` is not allowed here")]
    PlaceholderNotAllowed(Placeholder),
    /// A resource with items has a content type that takes none.
    #[error("resource `{0}` has content that takes no config items")]
    NoItemsAllowed(String),
    /// An item failed to render.
    #[error("resource `{resource}` item `{item}`: {source}")]
    Item {
        /// Resource key.
        resource: String,
        /// Item identity.
        item: String,
        /// Cause.
        #[source]
        source: Box<RenderError>,
    },
}

/// Characters `cmd.exe` interprets even inside a quoted batch argument.
const BATCH_META: &[char] = &['%', '!', '^', '&', '|', '<', '>', '"', '(', ')'];

/// Per-template context tracker.
struct Context {
    escape: Escape,
    json: JsonState,
    ini_structured: bool,
    /// Every way a game may read the quotes of the text. A value has to be safe in all of them:
    /// games differ in whether a backslash protects a quote and whether `'` is one.
    quotes: Vec<QuoteReader>,
}

/// Follows the quotes of the literal text in one way of reading them.
struct QuoteReader {
    /// A backslash takes the meaning from the character after it.
    escapes: bool,
    /// `'` opens quotes too, unless it follows a letter or digit as in `don't`.
    singles: bool,
    open: Option<char>,
    last: LastChar,
}

/// What the character before says about the next one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LastChar {
    /// A letter or digit.
    Word,
    /// A backslash that takes the meaning from the next character.
    Escape,
    Other,
}

impl LastChar {
    fn plain(ch: char) -> Self {
        if ch.is_alphanumeric() {
            Self::Word
        } else {
            Self::Other
        }
    }
}

impl QuoteReader {
    const fn new(escapes: bool, singles: bool) -> Self {
        Self {
            escapes,
            singles,
            open: None,
            last: LastChar::Other,
        }
    }

    fn feed(&mut self, ch: char) {
        let before = std::mem::replace(&mut self.last, LastChar::plain(ch));
        if before == LastChar::Escape {
            return;
        }
        match (self.open, ch) {
            (_, '\\') if self.escapes => self.last = LastChar::Escape,
            (Some(open), _) if ch == open => self.open = None,
            (None, '"') => self.open = Some(ch),
            (None, '\'') if self.singles && before != LastChar::Word => self.open = Some(ch),
            _ => {}
        }
    }

    /// A value stands here in the text.
    fn skip(&mut self, value: &str) {
        if let Some(last) = value.chars().next_back() {
            self.last = LastChar::plain(last);
        }
    }
}

/// Position inside JSON text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonState {
    Outside,
    InString,
    AfterBackslash,
}

impl Context {
    fn new(escape: Escape, template: &Template) -> Self {
        let ini_structured = escape == Escape::Ini
            && template
                .segments()
                .any(|s| matches!(s, Segment::Literal(t) if t.contains(['(', '"'])));
        Self {
            escape,
            json: JsonState::Outside,
            ini_structured,
            quotes: match escape {
                // Unreal Engine writes `'` around the path of an asset, as plain text.
                Escape::Ini if ini_structured => {
                    [false, true].map(|e| QuoteReader::new(e, false)).into()
                }
                Escape::Raw => [(false, false), (true, false), (false, true), (true, true)]
                    .map(|(escapes, singles)| QuoteReader::new(escapes, singles))
                    .into(),
                _ => Vec::new(),
            },
        }
    }

    fn check_literal(&self, text: &str) -> Result<(), RenderError> {
        let bad = |ch: char| {
            Err(RenderError::ForbiddenLiteralChar {
                ch,
                escape: self.escape,
            })
        };
        for ch in text.chars() {
            match self.escape {
                Escape::Ini | Escape::Raw | Escape::Arg | Escape::Env
                    if is_forbidden_control(ch) =>
                {
                    return bad(ch);
                }
                Escape::BatchArg if is_forbidden_control(ch) || BATCH_META.contains(&ch) => {
                    return bad(ch);
                }
                Escape::Xml if !is_xml_char(ch) => return bad(ch),
                _ => {}
            }
        }
        Ok(())
    }

    fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            match self.escape {
                Escape::Json => self.feed_json(ch),
                _ => self.quotes.iter_mut().for_each(|q| q.feed(ch)),
            }
        }
    }

    fn feed_json(&mut self, ch: char) {
        self.json = match (self.json, ch) {
            (JsonState::Outside, '"') | (JsonState::AfterBackslash, _) => JsonState::InString,
            (JsonState::InString, '\\') => JsonState::AfterBackslash,
            (JsonState::InString, '"') => JsonState::Outside,
            (state, _) => state,
        };
    }

    /// The character of `value` that would end the quotes around it: the quote itself, or a
    /// backslash at the end, which takes the meaning from the quote after the value.
    fn ends_quotes(&self, value: &str) -> Option<char> {
        let open = || self.quotes.iter().filter_map(|q| q.open);
        let quote = value.chars().find(|ch| open().any(|quote| quote == *ch));
        quote.or_else(|| (value.ends_with('\\') && open().next().is_some()).then_some('\\'))
    }

    fn check_position(&self, p: Placeholder) -> Result<(), RenderError> {
        if self.escape == Escape::Json {
            if self.json == JsonState::AfterBackslash {
                return Err(RenderError::DanglingEscape(p));
            }
            if self.json == JsonState::Outside && p.kind() != ValueKind::Number {
                return Err(RenderError::UnquotedJsonPlaceholder(p));
            }
        }
        Ok(())
    }

    fn push_value(
        &mut self,
        p: Placeholder,
        value: &str,
        at_start: bool,
        out: &mut String,
    ) -> Result<(), RenderError> {
        let escape = self.escape;
        let reject = |ch: char| {
            Err(RenderError::ForbiddenValueChar {
                placeholder: p,
                ch,
                escape,
            })
        };
        match self.escape {
            Escape::Json => {
                if self.json == JsonState::Outside {
                    // Only numeric placeholders reach here; enforce digits so a misbehaving
                    // caller cannot inject structure through a number slot.
                    if let Some(ch) = value.chars().find(|c| !c.is_ascii_digit()) {
                        return reject(ch);
                    }
                    out.push_str(value);
                    return Ok(());
                }
                escape_json_into(value, out);
            }
            Escape::Xml => {
                if let Some(ch) = value.chars().find(|c| !is_xml_char(*c)) {
                    return reject(ch);
                }
                escape_xml_into(value, out);
            }
            Escape::Ini | Escape::Raw | Escape::Env => {
                // Between the quotes of a tuple a value must not add a part to it.
                let unquoted = self.ini_structured && self.quotes.iter().any(|q| q.open.is_none());
                let adds_part = |ch| unquoted && matches!(ch, '"' | '(' | ')' | ',' | '=');
                let mut chars = value.chars();
                let refused = chars.find(|c| is_forbidden_control(*c) || adds_part(*c));
                if let Some(ch) = refused.or_else(|| self.ends_quotes(value)) {
                    return reject(ch);
                }
                self.quotes.iter_mut().for_each(|q| q.skip(value));
                out.push_str(value);
            }
            Escape::Arg | Escape::BatchArg => {
                let batch = self.escape == Escape::BatchArg;
                if let Some(ch) = value
                    .chars()
                    .find(|c| is_forbidden_control(*c) || (batch && BATCH_META.contains(c)))
                {
                    return reject(ch);
                }
                if at_start && value.starts_with(['-', '@']) {
                    return Err(RenderError::OptionInjection(p));
                }
                out.push_str(value);
            }
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), RenderError> {
        if self.escape == Escape::Json && self.json != JsonState::Outside {
            return Err(RenderError::UnterminatedString);
        }
        Ok(())
    }
}

/// Control characters other than tab, Unicode line breaks and invisible format characters
/// (bidi controls, zero width characters).
fn is_forbidden_control(ch: char) -> bool {
    (ch.is_control() && ch != '\t')
        || gw_common::text::is_unicode_line_break(ch)
        || gw_common::text::is_format_char(ch)
}

/// Characters allowed in XML 1.0 documents.
fn is_xml_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

fn escape_json_into(value: &str, out: &mut String) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
}

fn escape_xml_into(value: &str, out: &mut String) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

/// A config item with its value rendered for the resource format.
///
/// The value is a format-native fragment: INI and raw text as is, a JSON value (parse it as
/// JSON), or XML character data that is already entity-escaped (write it without escaping).
#[derive(Clone, PartialEq, Eq)]
pub struct RenderedItem {
    /// Item identity.
    pub id: ItemId,
    /// Rendered value.
    pub value: String,
    /// The key may repeat.
    pub duplicate_key: bool,
    /// Take the item out of the file; `value` is empty.
    pub remove: bool,
}

impl fmt::Debug for RenderedItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Rendered values may contain secrets.
        f.debug_struct("RenderedItem")
            .field("id", &self.id)
            .field("value", &"<redacted>")
            .field("duplicate_key", &self.duplicate_key)
            .field("remove", &self.remove)
            .finish()
    }
}

/// Renders every item of a resource with the escaping for its content type. An item that is left
/// out while its value is empty comes back as one to remove.
pub fn render_resource(
    resource: &Resource,
    values: &PlaceholderValues,
) -> Result<Vec<RenderedItem>, RenderError> {
    let Some(escape) = Escape::for_content(resource.content) else {
        if resource.items.is_empty() {
            return Ok(Vec::new());
        }
        return Err(RenderError::NoItemsAllowed(resource.key.clone()));
    };
    resource
        .items
        .iter()
        .map(|item| {
            let id = item.id();
            let remove = item.omit_when_empty && item.value.lacks_user_value(values);
            let value = if remove {
                String::new()
            } else {
                item.value
                    .render(values, escape)
                    .map_err(|e| RenderError::Item {
                        resource: resource.key.clone(),
                        item: id.to_string(),
                        source: Box::new(e),
                    })?
            };
            Ok(RenderedItem {
                id,
                value,
                duplicate_key: item.duplicate_key,
                remove,
            })
        })
        .collect()
}
