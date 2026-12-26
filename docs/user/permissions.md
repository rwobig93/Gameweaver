# Roles and permissions

Audience: people who install and run Gameweaver

Anything not allowed is refused. Give access with roles (everywhere) or by sharing one host, server or profile

## Share a host, server or profile

1. Open the host or server and its **Permissions** tab
2. Under **Add a grant**, choose **A role** or **A user** (search by display name)
3. Pick a **Level** and choose **Add grant**

The list shows who holds each grant, by user or role name. Choose **Remove** on a row to take it back. Profiles are shared through the [API](#api)

The creator of something owns it. The owner, an admin and anyone with the Permission level can share it

| Level | Host | Server | Profile |
| --- | --- | --- | --- |
| View | See the host | See the server | See the profile |
| Start | Start servers on the host | Start, read the console | - |
| Stop | Stop servers on the host | Stop, read the console | - |
| Configure | Change host and server settings | Change settings, read console and files | Edit the profile |
| Edit | All of the above, console input, file changes, backups | Same | Edit the profile |
| Permission | See it and manage sharing | Same | Same |
| Admin | Everything, including delete | Same | Same |

Each level includes View. Add several grants to combine levels. A grant on a host also covers its servers

## Manage roles

1. Open **Admin > Roles** (needs `role.manage`)
2. Choose **New role** and enter a name
3. Tick the permissions and choose **Save**

![Roles page with the built-in roles and a custom one](../images/screenshots/admin-roles.png)

Assign roles to people under [**Admin > Users**](accounts.md#manage-a-user). To delete a custom role, use **Delete role** under **Danger zone**

## Built-in roles

| Role | Holds | Can be changed |
| --- | --- | --- |
| Admin | Every permission, including ones added later | No |
| Operator | View hosts, games and profiles; edit profiles; create, edit, start and stop servers; console, files and backups | Permissions only |
| User | View games and profiles; everything else through sharing | Permissions only |
| Viewer | View hosts, games, profiles and servers | Permissions only |

Built-in roles cannot be renamed or deleted. An admin can [require a second factor](security.md#require-it-for-a-role) for any role. Gameweaver keeps at least one enabled admin

## Limits on what you can give

Nobody can give more than they hold (`grant_exceeds_actor`):

- Changing roles or global grants needs every permission involved
- Only an admin can give the Admin role
- With the Permission level you can share up to what you hold, but not the Admin level
- Only the owner or an admin can give the Admin level or transfer ownership
- The owner's grant cannot be removed; transfer ownership instead

To change another account you must hold every permission it has

Changes apply at once without signing anyone out. API tokens follow their account

## Permissions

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
| `game.view`, `game.manage` | See the catalog; add, edit and remove games | Everywhere only |
| `profile.view`, `profile.edit`, `profile.permissions` | See a profile; edit it; share it | Everywhere or on a profile |
| `server.view`, `server.edit`, `server.start`, `server.stop`, `server.delete`, `server.permissions` | See a server; change its settings; start; stop; delete; share it | Everywhere, on a host or on a server |
| `server.create` | Create servers | Everywhere or on a host |
| `server.console.read`, `server.console.write` | Read the console; send console commands | Everywhere, on a host or on a server |
| `server.files.read`, `server.files.write` | Read and change the server's files; also install mods | Everywhere, on a host or on a server |
| `server.backup` | Back up and restore a server | Everywhere, on a host or on a server |

<!-- /sync:permissions -->

"Everywhere only" permissions cannot be given on a single host, server or profile. Without access to something you get `404`; with access but no permission for an action, `403`

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/permissions/catalog` | Every permission and the levels that include it |
| `POST /api/v1/grants` | Share: `principal_type` (`user` or `role`), `principal_id`, `permission` (such as `level:start` or `server.backup`), `scope_type` (`host`, `server`, `profile`), `scope_id` |
| `GET /api/v1/grants?scope_type=server&scope_id=<id>` | List who has access |
| `DELETE /api/v1/grants/<id>` | Remove a grant |

Back to the [user guide](README.md)
