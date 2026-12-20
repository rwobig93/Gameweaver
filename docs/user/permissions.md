# Roles and permissions

Audience: people who install and run Gameweaver.

Every request is checked against the caller's permissions. Anything not explicitly allowed is refused. This page explains roles, sharing a single host, server or profile, and the limits on what someone can hand out.

## Permissions

A permission is a verb such as `server.start` or `user.manage`. `GET /api/v1/permissions/catalog` lists every verb with a description and the levels that include it. Some verbs are global only (`user.manage`, `role.manage`, `audit.read`, `settings.manage`, `jobs.manage`, `system.update`, `host.enroll`, `game.view`, `game.manage`); the rest can also be granted on one entity.

<!-- sync:permissions -->

| Permission | Allows | Granted on |
| --- | --- | --- |
| `user.manage` | Create, disable and reset accounts and service accounts; assign roles | Everywhere only |
| `role.manage` | Create, edit and delete roles and global grants | Everywhere only |
| `audit.read` | Read the audit log | Everywhere only |
| `settings.manage` | Change runtime settings; shows Admin in the navigation | Everywhere only |
| `jobs.manage` | Run, enable and disable background jobs | Everywhere only |
| `system.update` | Apply server and Woven updates | Everywhere only |
| `host.view`, `host.manage`, `host.permissions` | See a host; change its settings or remove it; share it | Everywhere or on a host |
| `host.enroll` | Enroll new hosts | Everywhere only |
| `game.view`, `game.manage` | See the catalogue; add, edit and remove games | Everywhere only |
| `profile.view`, `profile.edit`, `profile.permissions` | See a profile; edit it; share it | Everywhere or on a profile |
| `server.view`, `server.edit`, `server.start`, `server.stop`, `server.delete`, `server.permissions` | See a server; change its settings; start; stop; delete; share it | Everywhere, on a host or on a server |
| `server.create` | Create servers | Everywhere or on a host |
| `server.console.read`, `server.console.write` | Read the console; send console commands | Everywhere, on a host or on a server |
| `server.files.read`, `server.files.write` | Read and change the server's files; also install mods | Everywhere, on a host or on a server |
| `server.backup` | Back up and restore a server | Everywhere, on a host or on a server |

<!-- /sync:permissions -->

You receive permissions in three ways:

- **Roles** - each account holds any number of roles; a role's verbs apply everywhere
- **Global grants** - a verb given to one account or role, everywhere
- **Entity grants** - a verb or a level given to one account or role on one host, server or profile

A grant on a host also covers the game servers on that host.

## Built-in roles

| Role | Holds | Can be changed |
| --- | --- | --- |
| Admin | Every permission, including ones added by later versions | No; it cannot be renamed, edited or deleted |
| Operator | View hosts, games and profiles; edit profiles; create, edit, start and stop servers; console, files and backups | Its verbs, not its name |
| User | View games and profiles; everything else comes from entity grants | Its verbs, not its name |
| Viewer | View hosts, games, profiles and servers | Its verbs, not its name |

Built-in roles cannot be deleted. Accounts with the `role.manage` permission can create custom roles.

Each role has a "require second factor" setting. It is off for every built-in role, including Admin. Only an Admin can change it, and each change is audited.

The account created during first-run setup holds the Admin role. Gameweaver refuses to remove the Admin role from, or disable, the last enabled account that holds it (`409 last_admin`). See [accounts](accounts.md) for recovery when no Admin can sign in.

## Share a host, server or profile

The person who creates an entity owns it. The owner, an Admin, and anyone holding the Permission level on it can share it by granting a level:

| Level | Host | Server | Profile |
| --- | --- | --- | --- |
| View | See the host | See the server | See the profile |
| Start | Start servers on the host | Start the server, read the console | - |
| Stop | Stop servers on the host | Stop the server, read the console | - |
| Configure | Change host and server settings | Change settings, read the console and files | Edit the profile |
| Edit | Everything above, plus console input, file changes and backups | Same as for a host | Edit the profile |
| Permission | See it and manage who it is shared with | Same | Same |
| Admin | Everything on it, including delete | Same | Same |

Each level includes View. Grant several levels to combine them, for example Start and Stop.

In the web interface the Permissions tab of a host or server has an **Add a grant** form: choose a role or search a person by display name (2 or more characters), pick a level and add it; the trash button on a row removes it with a confirmation. The same person search is used when you transfer ownership of a server.

To share, send `POST /api/v1/grants` with the grantee (`principal_type` `user` or `role`, `principal_id`), the `permission` (a level such as `level:start` or a single verb such as `server.backup`), `scope_type` (`host`, `server` or `profile`) and `scope_id`. `GET /api/v1/grants?scope_type=server&scope_id=<id>` lists who has access; `DELETE /api/v1/grants/<id>` removes a grant.

Someone without access to an entity gets `404 Not Found` for it, as if it did not exist. Someone who can see it but lacks the permission for an action gets `403 Forbidden`.

## Manage roles in the web interface

**Admin > Roles** (needs `role.manage`) creates, edits and deletes custom roles with a checklist of the permission catalogue, grouped by area; **Admin > Users** assigns roles to an account. The pages offer only what your own permissions allow: Admin is not offered to non-Admins, permissions you do not hold cannot be ticked, and an account holding more than you is read-only. If the server still refuses, the message names the rule. See [administer the server](admin.md#users).

## Limits on what you can hand out

Nobody can give away more than they hold. A refused request returns `403` with the code `grant_exceeds_actor`.

- Assigning a role, granting a verb, or adding or removing a role verb needs every verb involved, held globally
- Only an Admin can assign or remove the Admin role
- Someone with the Permission level shares up to the verbs they hold on that entity; they cannot grant the Admin level
- Only the owner or an Admin can grant the Admin level on an entity or transfer ownership
- The owner's own grant cannot be deleted; transfer ownership instead

Acting on another account - issuing a password reset, resetting the second factor or sessions, disabling it, changing its email, changing its roles or global grants, or creating or revoking its API tokens - also needs every permission that account holds, globally and on every entity. An account with `user.manage` can therefore manage accounts with the same or fewer permissions, but not an Admin or anyone with more access. An Admin can act on any account.

## When changes take effect

- Changes to roles, role assignments and grants apply live: the next request uses the new permissions and nobody is signed out, including when you change your own. API tokens follow the same rule: a token holds its scopes only as far as its account still holds them
- Within one server process every change applies at once. Other server processes sharing the database pick it up within 30 seconds
- A request already in progress finishes with the permissions it started with
- Disabling an account is not a permission change; it still ends the account's sessions at once
