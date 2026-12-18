-- Roles are named sets of global permission verbs. Built-in roles cannot be deleted; their
-- verbs are editable except Admin, whose verbs are every verb in the catalogue and are not
-- stored. require_mfa starts false for every role, Admin included.
CREATE TABLE roles (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    builtin BOOLEAN NOT NULL DEFAULT FALSE,
    require_mfa BOOLEAN NOT NULL DEFAULT FALSE,
    version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE role_permissions (
    role_id TEXT NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    verb TEXT NOT NULL,
    PRIMARY KEY (role_id, verb)
);

CREATE TABLE user_roles (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role_id TEXT NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY (user_id, role_id)
);

CREATE INDEX user_roles_role_id ON user_roles (role_id);

-- A grant gives one principal (a user or a role) a verb or an entity level ('level:<name>')
-- at a scope. Global grants have an empty scope_id; levels exist only on entities. The owner
-- row of an entity is its single Admin-level grant flagged owner.
CREATE TABLE grants (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT REFERENCES users (id) ON DELETE CASCADE,
    role_id TEXT REFERENCES roles (id) ON DELETE CASCADE,
    permission TEXT NOT NULL CHECK (length(permission) BETWEEN 1 AND 128),
    scope_type TEXT NOT NULL CHECK (length(scope_type) BETWEEN 1 AND 32),
    scope_id TEXT NOT NULL DEFAULT '' CHECK (length(scope_id) <= 128),
    owner BOOLEAN NOT NULL DEFAULT FALSE,
    created_by TEXT,
    created_at TEXT NOT NULL,
    CHECK ((user_id IS NULL) <> (role_id IS NULL)),
    CHECK ((scope_type = 'global') = (scope_id = '')),
    CHECK (permission NOT LIKE 'level:%' OR scope_type <> 'global'),
    CHECK (NOT owner OR (user_id IS NOT NULL AND permission = 'level:admin'))
);

CREATE UNIQUE INDEX grants_user_unique ON grants (user_id, permission, scope_type, scope_id)
    WHERE user_id IS NOT NULL;
CREATE UNIQUE INDEX grants_role_unique ON grants (role_id, permission, scope_type, scope_id)
    WHERE role_id IS NOT NULL;
CREATE UNIQUE INDEX grants_owner_unique ON grants (scope_type, scope_id) WHERE owner;
CREATE INDEX grants_scope ON grants (scope_type, scope_id);

INSERT INTO roles (id, name, description, builtin, require_mfa, created_at, updated_at) VALUES
    ('00000000-0000-7000-8000-000000000001', 'Admin', 'Every permission, everywhere', TRUE, FALSE, '2026-12-17T14:00:00.000Z', '2026-12-17T14:00:00.000Z'),
    ('00000000-0000-7000-8000-000000000002', 'Operator', 'Runs and maintains every game server', TRUE, FALSE, '2026-12-17T14:00:00.000Z', '2026-12-17T14:00:00.000Z'),
    ('00000000-0000-7000-8000-000000000003', 'User', 'Uses servers shared with them', TRUE, FALSE, '2026-12-17T14:00:00.000Z', '2026-12-17T14:00:00.000Z'),
    ('00000000-0000-7000-8000-000000000004', 'Viewer', 'Sees every host, game, profile and server', TRUE, FALSE, '2026-12-17T14:00:00.000Z', '2026-12-17T14:00:00.000Z');

INSERT INTO role_permissions (role_id, verb) VALUES
    ('00000000-0000-7000-8000-000000000002', 'host.view'),
    ('00000000-0000-7000-8000-000000000002', 'game.view'),
    ('00000000-0000-7000-8000-000000000002', 'profile.view'),
    ('00000000-0000-7000-8000-000000000002', 'profile.edit'),
    ('00000000-0000-7000-8000-000000000002', 'server.view'),
    ('00000000-0000-7000-8000-000000000002', 'server.create'),
    ('00000000-0000-7000-8000-000000000002', 'server.edit'),
    ('00000000-0000-7000-8000-000000000002', 'server.start'),
    ('00000000-0000-7000-8000-000000000002', 'server.stop'),
    ('00000000-0000-7000-8000-000000000002', 'server.console.read'),
    ('00000000-0000-7000-8000-000000000002', 'server.console.write'),
    ('00000000-0000-7000-8000-000000000002', 'server.files.read'),
    ('00000000-0000-7000-8000-000000000002', 'server.files.write'),
    ('00000000-0000-7000-8000-000000000002', 'server.backup'),
    ('00000000-0000-7000-8000-000000000003', 'game.view'),
    ('00000000-0000-7000-8000-000000000003', 'profile.view'),
    ('00000000-0000-7000-8000-000000000004', 'host.view'),
    ('00000000-0000-7000-8000-000000000004', 'game.view'),
    ('00000000-0000-7000-8000-000000000004', 'profile.view'),
    ('00000000-0000-7000-8000-000000000004', 'server.view');

-- Admin status moves from the users.is_admin flag to the Admin role.
INSERT INTO user_roles (user_id, role_id, created_at)
    SELECT id, '00000000-0000-7000-8000-000000000001', updated_at FROM users WHERE is_admin;

ALTER TABLE users DROP COLUMN is_admin;
