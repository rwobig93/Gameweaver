# Release public keys

Audience: maintainers and anyone verifying a release by hand.

These are the minisign 2 (SLH-DSA-SHA2-128s) public keys that every Gameweaver binary trusts. Only the public halves live here; the secret halves are kept offline

| File | Slot | Key ID |
| --- | --- | --- |
| `release-signing.pub` | Current: signs releases | `072DE7A6B20128EC` |
| `release-signing-next.pub` | Next: replaces the current key after a rotation or compromise; never in CI | `3C662A97DF500F03` |

The key ID is the fingerprint minisign prints and the one in each file's `untrusted comment` line

## Where they are embedded

- `crates/gw-update/src/keys.rs` - server, Woven and the update helper
- `crates/gw-verify/src/lib.rs` - the install-time checker `gw-verify`

Both use `include_str!`, so removing either file breaks the build. Changing a key here changes what every new build trusts

Custody, rotation and compromise response are in [docs/dev/release.md](../docs/dev/release.md#release-keys)
