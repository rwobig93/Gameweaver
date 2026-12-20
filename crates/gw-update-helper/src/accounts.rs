//! Linux account lookup from `/etc/passwd`. The service accounts are local system accounts
//! created by the installers, so the local file is the only source consulted.

/// A local account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Account {
    /// User ID.
    pub uid: u32,
    /// Primary group ID.
    pub gid: u32,
}

/// Finds `name` in `passwd`-format text.
pub fn parse_passwd(text: &str, name: &str) -> Option<Account> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        let _password = fields.next()?;
        let uid = fields.next()?.parse().ok()?;
        let gid = fields.next()?.parse().ok()?;
        Some(Account { uid, gid })
    })
}

/// Looks `name` up in `/etc/passwd`.
#[cfg(unix)]
pub fn lookup_user(name: &str) -> Result<Account, String> {
    let text = std::fs::read_to_string("/etc/passwd")
        .map_err(|e| format!("reading /etc/passwd failed: {e}"))?;
    parse_passwd(&text, name).ok_or_else(|| format!("the account {name} does not exist"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_exact_names_only() {
        let text = "root:x:0:0:root:/root:/bin/sh\n\
                    gameweaver-woven:x:998:997::/var/lib/gameweaver-woven:/usr/sbin/nologin\n\
                    gameweaver:x:999:996::/var/lib/gameweaver:/usr/sbin/nologin\n\
                    broken:x:abc:1::/:/bin/false\n";
        assert_eq!(
            parse_passwd(text, "gameweaver"),
            Some(Account { uid: 999, gid: 996 })
        );
        assert_eq!(
            parse_passwd(text, "gameweaver-woven"),
            Some(Account { uid: 998, gid: 997 })
        );
        assert_eq!(parse_passwd(text, "gameweave"), None);
        assert_eq!(parse_passwd(text, "broken"), None);
    }
}
