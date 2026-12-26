//! The accounts of the demo, their roles and preferences.

use anyhow::{Context, bail};
use gw_db::repo::preferences::{PreferenceRepo, SqlPreferenceRepo};
use gw_db::repo::roles::{
    ADMIN_ROLE_ID, OPERATOR_ROLE_ID, RoleRepo, RoleRow, SqlRoleRepo, USER_ROLE_ID, VIEWER_ROLE_ID,
};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, new_id};
use secrecy::SecretString;
use serde::Serialize;

use super::clock::DemoClock;
use crate::auth::password::{MIN_ITERATIONS, MIN_MEMORY_KIB, PasswordParams, Passwords};
use crate::rbac::catalog::Verb;
use crate::users::preferences::{CustomTheme, Preferences};

const DAY: i64 = 24 * 60;

#[derive(Debug, Serialize)]
pub(super) struct Account {
    username: String,
    password: String,
}

/// The accounts a script signs in with.
#[derive(Debug, Serialize)]
pub(super) struct SignIns {
    pub admin: Account,
    /// A player who runs servers without being an admin.
    pub member: Account,
}

/// An account that is about to be stored.
struct NewAccount {
    username: &'static str,
    display_name: &'static str,
    /// `None` for the custom role of the demo.
    role_id: Option<&'static str>,
    disabled: bool,
}

const fn person(
    username: &'static str,
    display_name: &'static str,
    role_id: Option<&'static str>,
) -> NewAccount {
    NewAccount {
        username,
        display_name,
        role_id,
        disabled: false,
    }
}

/// The first two are the sign-ins of the credentials file; the first claims the setup.
const ACCOUNTS: [NewAccount; 7] = [
    person("casey.quinn", "Casey Quinn", Some(ADMIN_ROLE_ID)),
    person("jamie.lee", "Jamie Lee", Some(USER_ROLE_ID)),
    person("alex.morgan", "Alex Morgan", Some(ADMIN_ROLE_ID)),
    person("noor.haddad", "Noor Haddad", Some(OPERATOR_ROLE_ID)),
    person("riley.chen", "Riley Chen", Some(VIEWER_ROLE_ID)),
    person("sam.rivera", "Sam Rivera", None),
    NewAccount {
        username: "taylor.brooks",
        display_name: "Taylor Brooks",
        role_id: Some(VIEWER_ROLE_ID),
        disabled: true,
    },
];

/// The stored accounts, in the order of [`ACCOUNTS`].
#[derive(Debug, Clone)]
pub(super) struct People {
    pub ids: Vec<(String, &'static str)>,
}

impl People {
    pub(super) fn admin(&self) -> &str {
        self.id("casey.quinn")
    }

    pub(super) fn member(&self) -> &str {
        self.id("jamie.lee")
    }

    /// The id of the account called `username`.
    pub(super) fn id(&self, username: &str) -> &str {
        self.ids
            .iter()
            .find(|(_, name)| *name == username)
            .map_or("", |(id, _)| id)
    }
}

/// Store every account with a generated password; only the two sign-ins are returned.
pub(super) async fn create(db: &Db, clock: DemoClock) -> anyhow::Result<(SignIns, People)> {
    let hasher = Passwords::new(
        PasswordParams {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: 1,
        },
        1,
    );
    let (users, roles) = (SqlUserRepo::new(db.clone()), SqlRoleRepo::new(db.clone()));
    let event_host = create_role(db, clock).await?;
    let mut ids = Vec::new();
    let mut sign_ins = Vec::new();
    for (index, account) in (0_i64..).zip(&ACCOUNTS) {
        let password = format!("{}-{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let hash = hasher
            .hash(&SecretString::from(password.clone()))
            .await
            .map_err(|e| anyhow::anyhow!("cannot hash a password: {e}"))?;
        let at = clock.ago(DAY * (60 - 7 * index));
        let row = UserRow {
            id: new_id(),
            username: account.username.to_owned(),
            email: Some(format!("{}@example.com", account.username)),
            email_verified_at: Some(at.clone()),
            display_name: account.display_name.to_owned(),
            kind: UserKind::User,
            disabled: account.disabled,
            password_hash: Some(hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let role = account
            .role_id
            .map_or_else(|| event_host.clone(), str::to_owned);
        let (users, roles, stored) = (users.clone(), roles.clone(), row.clone());
        let first = index == 0;
        db.tx(move |tx| {
            Box::pin(async move {
                users.create_in(tx, &stored).await?;
                roles.assign_in(tx, &stored.id, &role, &at).await?;
                if first {
                    users.claim_setup_in(tx, &stored.id, &at).await?;
                }
                Ok(())
            })
        })
        .await
        .context("cannot store an account")?;
        if sign_ins.len() < 2 {
            sign_ins.push(Account {
                username: account.username.to_owned(),
                password,
            });
        }
        ids.push((row.id, account.username));
    }
    let people = People { ids };
    for user in [people.admin(), people.member()] {
        save_preferences(db, clock, user).await?;
    }
    let mut sign_ins = sign_ins.into_iter();
    let (Some(admin), Some(member)) = (sign_ins.next(), sign_ins.next()) else {
        bail!("the demo accounts were not created");
    };
    Ok((SignIns { admin, member }, people))
}

async fn create_role(db: &Db, clock: DemoClock) -> anyhow::Result<String> {
    let roles = SqlRoleRepo::new(db.clone());
    let at = clock.ago(DAY * 45);
    let role = RoleRow {
        id: new_id(),
        name: "Event Host".to_owned(),
        description: "Starts, stops and watches the servers used for community events".to_owned(),
        builtin: false,
        require_mfa: false,
        version: 1,
        created_at: at.clone(),
        updated_at: at,
    };
    let verbs = [
        Verb::ServerView,
        Verb::ServerStart,
        Verb::ServerStop,
        Verb::ServerConsoleRead,
        Verb::ServerConsoleWrite,
        Verb::ServerBackup,
    ]
    .map(|verb| verb.as_str().to_owned());
    let id = role.id.clone();
    db.tx(move |tx| {
        Box::pin(async move {
            roles.create_in(tx, &role).await?;
            roles.set_verbs_in(tx, &role.id, &verbs).await
        })
    })
    .await
    .context("cannot store the demo role")?;
    Ok(id)
}

/// One filled custom theme; the chosen theme stays unset.
fn preferences() -> anyhow::Result<Preferences> {
    let theme = CustomTheme {
        name: "Harbor Night".into(),
        primary: "#4fd1c5".into(),
        secondary: "#f6ad55".into(),
        tertiary: "#b794f4".into(),
        surface: "#16263a".into(),
        background: "#0d1826".into(),
        title_bar: "#12324a".into(),
        nav_bar: "#10202f".into(),
        success: "#68d391".into(),
        error: "#fc8181".into(),
        info: "#63b3ed".into(),
        warning: "#f6e05e".into(),
    }
    .validated()
    .map_err(|e| anyhow::anyhow!("the demo theme is invalid: {e:?}"))?;
    let mut preferences = Preferences::default();
    if let Some(slot) = preferences.custom_themes.first_mut() {
        *slot = Some(theme);
    }
    Ok(preferences)
}

async fn save_preferences(db: &Db, clock: DemoClock, user_id: &str) -> anyhow::Result<()> {
    SqlPreferenceRepo::new(db.clone())
        .put(
            user_id,
            &serde_json::to_string(&preferences()?)?,
            &clock.ago(DAY),
        )
        .await
        .context("cannot store preferences")
}
