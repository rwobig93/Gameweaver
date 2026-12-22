# Profiles

Audience: people who tune how game servers are configured and started.

A profile is a named set of configuration values for one game. A server's effective configuration is built from up to three layers, and each later layer changes only what it names.

| Layer | Kind | Scope | Who changes it |
| --- | --- | --- | --- |
| 1. Game default | `default` | One per game; the full definition of files, launch steps, stop, readiness and ports | `game.manage` |
| 2. Shared profile | `shared` | Optional; many servers can inherit from it | `profile.edit` on the profile |
| 3. Server override | `server` | One per server | The server's editors |

Layers 2 and 3 are overlays: they patch config items, toggle launch options the game default declares, and override the stall timeout. They cannot change executables, arguments, environment, stop, query or ports. See the [definition reference](../dev/game-definitions.md) for the full list.

## Example

The game default sets three INI items:

```text
[Server]
Name     = {{gw.server_name}}
Password = {{gw.password}}
Motd     = Welcome
```

A shared profile called "Friendly" changes the message of the day:

```json
{
  "schema_version": 1,
  "resources": [
    {
      "key": "game-ini",
      "items": [{ "category": "Server", "key": "Motd", "value": "Shared hello" }]
    }
  ]
}
```

One server overrides the name and turns off the `log` launch option:

```json
{
  "schema_version": 1,
  "resources": [
    {
      "key": "game-ini",
      "items": [{ "category": "Server", "key": "Name", "value": "Mine {{gw.server_name}}" }]
    }
  ],
  "launch": [{ "step": "server", "options": { "log": false } }]
}
```

The effective configuration is:

| Item | Value | Comes from |
| --- | --- | --- |
| `Name` | `Mine {{gw.server_name}}` | server override |
| `Password` | `{{gw.password}}` | game default |
| `Motd` | `Shared hello` | shared profile |
| launch option `log` | off | server override |

## How edits reach the files

When a server's configuration is applied, Gameweaver changes only the settings your profiles name and leaves the rest of each file alone. Comments, blank lines, the order of the file and settings you or the game wrote yourself are kept, and applying the same configuration twice changes nothing.

| File type | What happens |
| --- | --- |
| INI | The value of an existing key is replaced in place. A missing key is added to the end of its section and a missing section to the end of the file. Section and key names are matched without regard to case. A setting marked as repeatable owns the whole list of that key in its section. Unreal-style values such as `(A=1,B=2)` are merged entry by entry, so entries you did not set stay |
| XML | Element text and attributes are set where the path points; missing elements are created. Comments and the rest of the document stay as written. A document that declares a DTD is refused |
| JSON | Values are set at their path (a JSON Pointer such as `/server/name`); other members keep their order and numbers |
| Raw text | A setting replaces a numbered line, adds a line that is not there yet, or removes every line whose text matches. Line numbers skip the lines that settings add or remove, so applying again changes nothing |

If a resource has `load_existing` turned off, the file is written from the profile alone and everything else in it is lost. A file that cannot be merged (invalid JSON or XML, a setting that would overwrite a nested element) is left untouched and the apply fails with the reason. Changes to a running server are written immediately; settings marked `restart_required` take effect after the next restart.

## Preview the result

`POST /api/v1/profiles/preview` resolves the layers without storing anything:

```json
{
  "game_id": "<game id>",
  "shared_profile_id": "<profile id>",
  "override": { "schema_version": 1 }
}
```

`shared_profile_id` and `override` are optional. The response lists every resource, item and launch option with its `provenance` (`game_default`, `shared_profile` or `server_override`), what a layer removed, patches that were skipped because a lower layer no longer has their target (`warnings`), and `issues` found in the result. Values are templates: passwords stay as `{{gw.password}}` and never appear as values.

## Manage profiles

- `GET /api/v1/profiles` lists the profiles you can see. Filter with `filter[game_id]` and `filter[kind]`, search names with `q`.
- `POST /api/v1/profiles` creates a `shared` profile (default) or the game's `default` profile. A shared profile needs the game's default profile to exist and starts with you as its owner. A game has one default profile; a second one is refused with 409.
- `GET /api/v1/profiles/<id>` returns the profile with its version as the `ETag` header.
- `PATCH /api/v1/profiles/<id>` changes the name, the `allow_auto_delete` flag or the whole `definition`. Send the version you read as `If-Match` (the `ETag` value) or as `expected_version` in the body. If someone changed the profile in between, the answer is 412 `version_conflict` and carries the current profile so you can merge and retry. A request without a version gets 428.
- `POST /api/v1/profiles/<id>/clone` copies a shared profile into a new shared profile that you own.
- `DELETE /api/v1/profiles/<id>` removes a profile; servers that use it block the removal with 409 `profile_in_use`.

Share a profile with the grants API like a host or server: `profile.view` shows it, `profile.edit` changes it, and the levels View, Configure and Edit combine them. See [permissions](permissions.md). The User and Viewer roles hold `profile.view` globally, so they see every profile; narrower access means an account without that role and a grant on single profiles.

### Rules

- Every write is validated. Errors name the place in the document, for example `resources[0].items[2].value`.
- Free-form extra launch arguments and new resources in a shared profile need `settings.manage`. Changing a game's default profile needs `game.manage` instead.
- A profile document, and the text of a raw file resource in it, may not exceed `profiles.max_file_bytes` (10 MiB by default, set by an admin). A larger one gets 413 `payload_too_large` naming the limit. The create, update and preview requests accept a body up to that setting (never less than `http.body_limit_bytes`), so raising `profiles.max_file_bytes` is enough to store larger documents.

## Profiles in the web interface

**Profiles** lists the profiles you can see. Search by name, filter by kind, then open one. **Create profile** makes a shared profile for a game; **Import** reads an exported profile (see [import and export](#import-and-export)).

![Profile editor](../images/screenshots/profile-editor.png)

A profile page has four tabs, and the tab is kept in the address:

- **Config** shows the settings grouped by file and section, with friendly names and a search box. A badge says where each value comes from: Default (the game), Shared (this profile) or Override (a server). On a shared profile, editing a value records a patch; **Reset** removes it so the inherited value applies again.
- **Expert** adds, edits and removes the files a default profile manages, and holds a JSON editor for the whole document. The editor has syntax highlighting and does not trap the Tab key. Binary files are never opened for text editing.
- **Startup** lists the launch steps in start order. Drag the handle, press Arrow Up or Arrow Down on the focused handle, or use **Move up** and **Move down**; the new order is saved as the steps' priorities. A game can have up to 4 steps for the same operating system; each starts as its own process, about 2 seconds after the one before it is up, and they stop in reverse order. One step is the game (`"primary": true` in the JSON, otherwise the last step); the others are helpers whose console you pick separately. On a shared profile this tab only switches the options each step offers.
- **Import and export** downloads the profile, imports a document, clones the profile or deletes it.

Changes stay a draft until you choose **Save**; leaving the page with unsaved changes asks first. When the server refuses a document, the message appears at the top and, where it names a setting, next to that setting. If someone else saved the profile in the meantime, you are offered to discard your draft and reload.

## Install discovery

A game that has no start-up step in its default profile cannot start yet. This is common for a Steam game added from the catalogue. Gameweaver still creates and installs servers of such a game. After the install finishes, the host scans the server's directory without running anything and reports what it found. The suggestions appear on the game's **default profile** page, in an **Install discovery** panel, for anyone who may change the catalogue (`game.manage`).

- **Start-up executable**: programs in the top level of the server directory (`.exe` on Windows; `.sh` scripts and executable files on Linux), best first. A name that contains `server` or `dedicated`, or the game's name, ranks higher; installers, redistributables, crash reporters and anti-cheat helpers are left out. The panel offers executables only for an operating system the default profile has no start-up step for
- **Configuration files**: `.ini`, `.cfg`, `.json`, `.xml` and `.properties` files up to 1 MiB, in the top level, one folder down, or below a folder called `Config`, `Settings`, `Saved` and similar. Files that are not text are skipped
- Each suggestion shows how likely it is. Nothing is added by itself: pick what you want, edit the step key, its arguments and each file's resource key and content type, then choose **Review changes**. The preview lists exactly what would be added; **Add to default profile** saves it as a normal edit of the default profile, with the same checks
- **Dismiss** drops a report without changing anything. A report you accepted or dismissed is kept for reference (the latest 10 per game)
- **Scan for suggestions** scans a server that is already installed. The scan reads names, sizes and the first bytes of small configuration files; files that belong to an account other than the game account, the SteamCMD account or Woven's own are never read
- Accepting is refused when the default profile changed since you opened the page (reload and review again), when it already has a start-up step for that operating system, or when a key or file is already used by a resource

The accepted step starts with the arguments you gave; check the game's documentation for the arguments a dedicated server needs. The panel is hidden from accounts that may not manage the catalogue.

Through the API: `GET /api/v1/games/{id}/discovery`, `POST .../discovery/scan` (body `server_id`), `POST .../discovery/{report_id}/preview`, `.../accept` (send the default profile's `expected_version`) and `.../dismiss`. All need `game.manage`; a scan also needs `server.view` on the server. See [API](api.md).

## Automatic cleanup

Set `allow_auto_delete` on a shared profile to let the `profiles.cleanup` job remove it once no server uses it and 30 days passed since its last change. The job runs daily and can be switched off with the `profiles.auto_cleanup` setting. Default and server profiles are never removed this way.

## Import and export

Profiles and games travel as versioned JSON documents, so you can back up a profile, move it to another instance or share it. Documents hold placeholders such as `{{gw.password}}`, never values, and nothing about servers or hosts. Check free text you typed into a value yourself: a literal value is exported as written.

| Route | Needs | Does |
| --- | --- | --- |
| `GET /api/v1/profiles/<id>/export` | `profile.view` on the profile | A `gameweaver-profile` document: the game (slug and Steam ids), the profile kind and name, and the definition or overlay. Server profiles are not exported |
| `GET /api/v1/games/<id>/export` | `game.view` | A `gameweaver-game` document: the game with its metadata and default profile |
| `GET /api/v1/games/export.csv` | `game.view` | The game list as CSV (name, slug, source, Steam ids, platforms, latest version, genres, developers, publishers, store link, last change) |
| `POST /api/v1/portable/import` | see below | Imports a profile, game or catalogue bundle (JSON or gzip); add `?dry_run=true` to only see what would happen |

CSV cells that start with `=`, `+`, `-`, `@`, a tab or a carriage return get a leading `'`, so a spreadsheet shows them as text instead of running them as a formula.

### Import rules

- The document kind decides what you need. Games, default profiles, catalogue bundles and original GameWeaver exports need `game.manage`. A shared profile needs `profile.edit`, adds a new profile owned by you every time, and needs `settings.manage` when it holds free-form extra launch arguments or new resources.
- A profile finds its game by slug, then by the dedicated server app id. A profile for a game this instance does not have is refused with 404; import the game first.
- Everything is validated with the rules of the games and profiles APIs. A game or default profile that fails is listed under `report.rejected` with its reasons; an invalid shared profile is refused with the same error the profiles API gives.
- The report lists `report.new`, `updated`, `unchanged` and `rejected`, and `diff` shows what changes in the default profile: resources and launch steps by key, items by `path[category]key`, and the other sections. A dry run writes nothing and shows the same report.
- Free-form extra launch arguments in an imported default profile are removed unless you also hold `settings.manage`, as for catalogue bundles. See [sharing catalogues](games.md#sharing-catalogues).
- The upload is limited by `catalogue.max_import_bytes` after decompression, and a profile document by `profiles.max_file_bytes`; larger ones get 413 `payload_too_large`. `http.body_limit_bytes` does not apply to the import request, only the setting does

### Move from the original GameWeaver

Upload a game export of the original GameWeaver (the JSON file of the games page) to `POST /api/v1/portable/import`. It is recognised by its property names and converted on a best-effort basis; the report says `origin: legacy` and `review_required: true`, and `issues` lists everything that was dropped or changed. Run it with `dry_run=true` first. The mark is kept on the stored default profile: `GET /api/v1/profiles/<id>` shows `origin` and `review_required`, and a `PATCH` with `{"review_required": false}` by someone who may edit the profile marks it as reviewed (only `false` is accepted).

| Original | Becomes |
| --- | --- |
| `FriendlyName`, `SteamGameId`, `SteamToolId`, `SourceType` | Game name and slug, Steam app id, dedicated server app id, source |
| Resource types and content types | The same names; `Lua`, `Python` and `VisualBasic` become `raw`, and are dropped on script resources because no interpreter is allowed for them |
| `%%%SERVER_NAME%%%` and the other tokens | `{{gw.server_name}}` and the matching placeholders; an item with an unknown token is dropped and reported |
| `Startup`, `StartupPriority`, `Args` of a resource | Launch steps (one per operating system path), arguments split on spaces and double quotes |
| Items marked `Ignore`, the macOS path, `AllowAutoDelete` | Dropped |
| Manual version check and download URLs | Not imported; set them up under the game's version check |

The original has no ports, stop, readiness or query settings, so those keep their defaults: review them before you create servers. Image links that are not on an allowed image host are dropped. Items whose key looks like a password and whose value is a literal are reported so you can replace them with a placeholder. The converter was written from the original's export model, not from sample files, so treat the result as a starting point.
