# Release public keys

Audience: maintainers and anyone verifying a release by hand.

These are the minisign 2 (SLH-DSA-SHA2-128s) public keys that Gameweaver binaries trust. Only the public halves live here; the secret halves are kept offline

| File | Slot | Key ID |
| --- | --- | --- |
| `release-signing.pub` | Current: signs releases | `072DE7A6B20128EC` |
| `release-signing-next.pub` | Next: replaces the current key after a rotation or compromise; never in CI | `3C662A97DF500F03` |

The game catalog has minisign keys of its own. They sign the `index.json` of the catalog repository and nothing else: a release key signs no catalog, and a catalog key signs no release

| File | Slot | Key ID |
| --- | --- | --- |
| `catalog-signing.pub` | Current: signs the game catalog | `C214C934C3FEDC6F` |
| `catalog-signing-next.pub` | Next: once a server accepted a catalog signed with it, that server refuses the current key | `E780EB4187C6DF6E` |

The key ID is the fingerprint minisign prints and the one in each file's `untrusted comment` line

## Where they are embedded

- `crates/gw-update/src/keys.rs` - server, Woven and the update helper
- `crates/gw-verify/src/lib.rs` - the install-time checker `gw-verify`

- `crates/gw-server/src/catalog/repo_sync/keys.rs` - the two catalog keys, in the server only

All use `include_str!`, so removing either file breaks the build. Changing a key here changes what every new build trusts

Custody, rotation and compromise response are in [docs/dev/release-keys.md](../docs/dev/release-keys.md)
