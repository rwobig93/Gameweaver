//! Email templates: a plain text body and a minimal HTML body per template id.
//!
//! Every variable is escaped for the format it lands in, and every link is built from
//! `http.public_url`, never from request data. A template's variables are declared once, so
//! the queue rejects a message with a missing or unexpected variable, and a one-time token
//! can only be given as a secret variable, which the queue keeps sealed until the message is
//! sent.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Product name used in subjects and signatures.
const PRODUCT: &str = "Gameweaver";
/// Longest value of one variable.
pub const MAX_VAR_LEN: usize = 1000;
/// Longest subject line.
const MAX_SUBJECT: usize = 120;

/// The messages the server can send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Template {
    /// The message behind the "Send test email" button.
    Test,
    /// Confirms an email address; carries a one-time link.
    VerifyEmail,
    /// Resets a password; carries a one-time link.
    PasswordReset,
    /// Invites someone to create an account; carries a one-time link.
    Invitation,
    /// Tells the previous address of an account that its address changed.
    EmailChangedNotice,
    /// An in-app notification delivered by email.
    Notification,
}

/// One variable of a template.
#[derive(Debug, Clone, Copy)]
struct Var {
    name: &'static str,
    required: bool,
}

const fn required(name: &'static str) -> Var {
    Var {
        name,
        required: true,
    }
}

const fn optional(name: &'static str) -> Var {
    Var {
        name,
        required: false,
    }
}

const SENT_BY: Var = optional("sent_by");
const NAME: Var = required("name");
const INVITED_BY: Var = optional("invited_by");
const NEW_ADDRESS: Var = required("new_address");
const TITLE: Var = required("title");
const BODY: Var = required("body");
const PATH: Var = optional("path");

/// What a template takes.
#[derive(Debug, Clone, Copy)]
struct Spec {
    /// Variables that are kept as given.
    public: &'static [Var],
    /// Variables kept sealed until the message is sent, such as a one-time token.
    secret: &'static [&'static str],
    /// Path of the link built from the token on the public URL, as `<path>#token=<token>`.
    token_path: Option<&'static str>,
}

impl Template {
    /// Every template.
    pub const ALL: [Self; 6] = [
        Self::Test,
        Self::VerifyEmail,
        Self::PasswordReset,
        Self::Invitation,
        Self::EmailChangedNotice,
        Self::Notification,
    ];

    /// The id stored in the queue.
    pub fn id(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::VerifyEmail => "verify_email",
            Self::PasswordReset => "password_reset",
            Self::Invitation => "invitation",
            Self::EmailChangedNotice => "email_changed_notice",
            Self::Notification => "notification",
        }
    }

    /// The template with `id`.
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }

    fn spec(self) -> Spec {
        match self {
            Self::Test => Spec {
                public: &[SENT_BY],
                secret: &[],
                token_path: None,
            },
            Self::VerifyEmail => Spec {
                public: &[NAME],
                secret: &["token"],
                token_path: Some("/verify-email"),
            },
            Self::PasswordReset => Spec {
                public: &[NAME],
                secret: &["token"],
                token_path: Some(crate::auth::accounts::RESET_PAGE),
            },
            Self::Invitation => Spec {
                public: &[INVITED_BY],
                secret: &["token"],
                token_path: Some("/accept-invitation"),
            },
            Self::EmailChangedNotice => Spec {
                public: &[NAME, NEW_ADDRESS],
                secret: &[],
                token_path: None,
            },
            Self::Notification => Spec {
                public: &[TITLE, BODY, PATH],
                secret: &[],
                token_path: None,
            },
        }
    }

    /// Whether the message holds a link that needs `http.public_url`.
    pub fn needs_public_url(self) -> bool {
        let spec = self.spec();
        spec.token_path.is_some()
    }

    /// Check that `public` and `secret` hold exactly the variables of the template, and
    /// return them cleaned of control characters.
    pub fn check(
        self,
        public: &BTreeMap<String, String>,
        secret: &BTreeMap<String, String>,
    ) -> Result<CheckedVars, TemplateError> {
        let spec = self.spec();
        for name in public.keys() {
            if !spec.public.iter().any(|v| v.name == name) {
                return Err(TemplateError::UnexpectedVar(name.clone()));
            }
        }
        for name in secret.keys() {
            if !spec.secret.contains(&name.as_str()) {
                return Err(TemplateError::UnexpectedVar(name.clone()));
            }
        }
        for var in spec.public.iter().filter(|v| v.required) {
            if !public.contains_key(var.name) {
                return Err(TemplateError::MissingVar(var.name));
            }
        }
        for name in spec.secret {
            if !secret.contains_key(*name) {
                return Err(TemplateError::MissingVar(name));
            }
        }
        let clean = |map: &BTreeMap<String, String>, multiline: &[&str]| {
            map.iter()
                .map(|(name, value)| {
                    if value.chars().count() > MAX_VAR_LEN {
                        return Err(TemplateError::TooLong(name.clone()));
                    }
                    let keep_newlines = multiline.contains(&name.as_str());
                    let value: String = value
                        .chars()
                        .map(|c| {
                            if c.is_control() && !(keep_newlines && c == '\n') {
                                ' '
                            } else {
                                c
                            }
                        })
                        .collect();
                    Ok((name.clone(), value))
                })
                .collect::<Result<BTreeMap<_, _>, _>>()
        };
        let (public, secret) = (clean(public, &["body"])?, clean(secret, &[])?);
        if let Some(token) = secret.get("token")
            && !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
        {
            return Err(TemplateError::InvalidToken);
        }
        if let Some(path) = public.get("path")
            && !(path.starts_with('/')
                && !path.starts_with("//")
                && path.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(TemplateError::InvalidPath);
        }
        Ok((public, secret))
    }
}

/// The public and the secret variables of a message after [`Template::check`].
pub type CheckedVars = (BTreeMap<String, String>, BTreeMap<String, String>);

/// Why a message cannot be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// A required variable is missing.
    #[error("the template needs the variable {0}")]
    MissingVar(&'static str),
    /// The template has no variable of that name.
    #[error("the template has no variable {0}")]
    UnexpectedVar(String),
    /// A value is too long.
    #[error("the variable {0} is too long")]
    TooLong(String),
    /// A token has characters a link cannot carry safely.
    #[error("the token has unsupported characters")]
    InvalidToken,
    /// A link path is not an absolute in-app path.
    #[error("the link path must start with a single slash and hold no spaces")]
    InvalidPath,
    /// The message holds a link but no public URL is configured.
    #[error("the server has no public URL, so the message cannot hold a link")]
    NoPublicUrl,
}

/// A message ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// Subject line.
    pub subject: String,
    /// Plain text body.
    pub text: String,
    /// HTML body.
    pub html: String,
}

/// Escape `text` for HTML content and attribute values.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// The parts of a message before they are laid out as text and HTML.
struct Content {
    subject: String,
    /// Paragraphs of plain text.
    paragraphs: Vec<String>,
    /// A link to show after the paragraphs, with the label of the button.
    link: Option<(String, String)>,
}

impl Content {
    fn render(self) -> Rendered {
        let mut text = String::new();
        let mut html = String::from(
            "<!doctype html><html><body style=\"font-family:sans-serif;line-height:1.5\">",
        );
        for paragraph in &self.paragraphs {
            text.push_str(paragraph);
            text.push_str("\n\n");
            html.push_str("<p>");
            html.push_str(&escape_html(paragraph).replace('\n', "<br>"));
            html.push_str("</p>");
        }
        if let Some((label, url)) = &self.link {
            text.push_str(label);
            text.push_str(":\n");
            text.push_str(url);
            text.push_str("\n\n");
            let _ = write!(
                html,
                "<p><a href=\"{0}\">{1}</a></p><p>If the link does not open, copy this address into your browser:<br>{0}</p>",
                escape_html(url),
                escape_html(label)
            );
        }
        let _ = writeln!(text, "-- \n{PRODUCT}");
        let _ = write!(html, "<p>{PRODUCT}</p></body></html>");
        let subject: String = self
            .subject
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_SUBJECT)
            .collect();
        Rendered {
            subject,
            text,
            html,
        }
    }
}

/// Render `template` with the variables `vars`, where sealed variables are merged in, and
/// `public_url` as the base of links.
pub fn render(
    template: Template,
    public_url: Option<&str>,
    vars: &BTreeMap<String, String>,
) -> Result<Rendered, TemplateError> {
    let var = |name: &str| vars.get(name).map_or("", String::as_str);
    let link = match template.spec().token_path {
        Some(path) => {
            let base = public_url
                .map(|url| url.trim_end_matches('/'))
                .filter(|url| !url.is_empty())
                .ok_or(TemplateError::NoPublicUrl)?;
            Some(format!("{base}{path}#token={}", var("token")))
        }
        None => None,
    };
    let content = match template {
        Template::Test => Content {
            subject: format!("{PRODUCT} test email"),
            paragraphs: vec![
                format!(
                    "This is a test message from {PRODUCT}{}.",
                    match var("sent_by") {
                        "" => String::new(),
                        who => format!(", requested by {who}"),
                    }
                ),
                "If you can read it, the email settings work.".to_owned(),
            ],
            link: None,
        },
        Template::VerifyEmail => Content {
            subject: format!("Confirm your email address for {PRODUCT}"),
            paragraphs: vec![
                format!("Hello {},", var("name")),
                format!("Confirm this email address to finish setting up your {PRODUCT} account. The link works once and expires soon."),
                "If you did not expect this message you can ignore it.".to_owned(),
            ],
            link: link.map(|url| ("Confirm email address".to_owned(), url)),
        },
        Template::PasswordReset => Content {
            subject: format!("Reset your {PRODUCT} password"),
            paragraphs: vec![
                format!("Hello {},", var("name")),
                "Someone asked to reset the password of your account. Use the link to choose a new one. It works once and expires soon.".to_owned(),
                "If you did not ask for this, ignore the message; your password has not changed.".to_owned(),
            ],
            link: link.map(|url| ("Choose a new password".to_owned(), url)),
        },
        Template::Invitation => Content {
            subject: format!("You are invited to {PRODUCT}"),
            paragraphs: vec![
                match var("invited_by") {
                    "" => format!("You are invited to create an account on {PRODUCT}."),
                    who => format!("{who} invited you to create an account on {PRODUCT}."),
                },
                "The link works once and expires soon.".to_owned(),
            ],
            link: link.map(|url| ("Create your account".to_owned(), url)),
        },
        Template::EmailChangedNotice => Content {
            subject: format!("The email address of your {PRODUCT} account changed"),
            paragraphs: vec![
                format!("Hello {},", var("name")),
                format!(
                    "The email address of your {PRODUCT} account was changed to {}.",
                    var("new_address")
                ),
                "If you did not make this change, contact an administrator at once.".to_owned(),
            ],
            link: None,
        },
        Template::Notification => {
            let link = match (var("path"), public_url) {
                ("", _) => None,
                (path, Some(base)) if !base.is_empty() => Some((
                    format!("Open {PRODUCT}"),
                    format!("{}{path}", base.trim_end_matches('/')),
                )),
                _ => None,
            };
            Content {
                subject: var("title").to_owned(),
                paragraphs: vec![var("body").to_owned()],
                link,
            }
        }
    };
    Ok(content.render())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn ids_round_trip() {
        for template in Template::ALL {
            assert_eq!(Template::parse(template.id()), Some(template));
        }
        assert_eq!(Template::parse("other"), None);
    }

    #[test]
    fn variables_are_escaped_in_html_and_links_use_the_public_url() {
        let vars = map(&[("name", "<b>\"Eve\"</b> & co"), ("token", "abc123")]);
        let out = render(
            Template::PasswordReset,
            Some("https://gw.example.com/"),
            &vars,
        )
        .unwrap();
        assert!(
            out.html
                .contains("&lt;b&gt;&quot;Eve&quot;&lt;/b&gt; &amp; co")
        );
        assert!(!out.html.contains("<b>"));
        assert!(
            out.text
                .contains("https://gw.example.com/reset-password#token=abc123")
        );
        assert!(
            out.html
                .contains("href=\"https://gw.example.com/reset-password#token=abc123\"")
        );
    }

    #[test]
    fn a_link_template_needs_a_public_url() {
        let vars = map(&[("name", "Eve"), ("token", "abc")]);
        assert_eq!(
            render(Template::VerifyEmail, None, &vars).unwrap_err(),
            TemplateError::NoPublicUrl
        );
        assert!(Template::VerifyEmail.needs_public_url());
        assert!(!Template::Test.needs_public_url());
    }

    #[test]
    fn variables_must_match_the_template() {
        let ok = |t: Template, p: &[(&str, &str)], s: &[(&str, &str)]| t.check(&map(p), &map(s));
        assert!(ok(Template::PasswordReset, &[("name", "A")], &[("token", "t")]).is_ok());
        assert_eq!(
            ok(Template::PasswordReset, &[("name", "A")], &[]).unwrap_err(),
            TemplateError::MissingVar("token")
        );
        // A token is never a public variable.
        assert!(matches!(
            ok(
                Template::PasswordReset,
                &[("name", "A"), ("token", "t")],
                &[("token", "t")]
            ),
            Err(TemplateError::UnexpectedVar(_))
        ));
        assert_eq!(
            ok(Template::VerifyEmail, &[("name", "A")], &[("token", "a b")]).unwrap_err(),
            TemplateError::InvalidToken
        );
        assert_eq!(
            ok(
                Template::Notification,
                &[("title", "t"), ("body", "b"), ("path", "//evil.example")],
                &[]
            )
            .unwrap_err(),
            TemplateError::InvalidPath
        );
        let long = "x".repeat(MAX_VAR_LEN + 1);
        assert!(matches!(
            ok(
                Template::EmailChangedNotice,
                &[("name", &long), ("new_address", "a@b.c")],
                &[]
            ),
            Err(TemplateError::TooLong(_))
        ));
    }

    #[test]
    fn control_characters_cannot_reach_the_subject() {
        let vars = map(&[("title", "Hi\r\nBcc: evil@example.com"), ("body", "x")]);
        let (public, _) = Template::Notification
            .check(&vars, &BTreeMap::new())
            .unwrap();
        let out = render(Template::Notification, None, &public).unwrap();
        assert!(!out.subject.contains('\n') && !out.subject.contains('\r'));
    }
}
