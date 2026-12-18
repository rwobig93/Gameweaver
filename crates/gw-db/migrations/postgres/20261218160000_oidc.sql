-- External sign-in providers: generic OIDC, Google, Discord and Spotify. The client secret
-- is sealed in `secrets`. Only ID-token providers can vouch for a second factor.
-- required_amr is a space-separated list; admin_verified_at records the first sign-in by
-- an Admin, which SSO-only mode requires as a lockout guard.
CREATE TABLE identity_providers (
    id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('oidc', 'google', 'discord', 'spotify')),
    display_name TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    issuer TEXT,
    authorization_url TEXT,
    token_url TEXT,
    userinfo_url TEXT,
    client_id TEXT NOT NULL,
    client_secret_id TEXT UNIQUE REFERENCES secrets (id) ON DELETE RESTRICT,
    scopes TEXT NOT NULL,
    username_claim TEXT NOT NULL,
    groups_claim TEXT,
    allow_auto_provision BOOLEAN NOT NULL DEFAULT FALSE,
    satisfies_mfa BOOLEAN NOT NULL DEFAULT FALSE,
    required_amr TEXT NOT NULL DEFAULT '',
    required_acr TEXT,
    admin_verified_at TEXT,
    version BIGINT NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (satisfies_mfa = FALSE OR kind IN ('oidc', 'google'))
);

-- The sealed client secret leaves with its provider.
CREATE FUNCTION identity_providers_drop_secret() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.client_secret_id IS NOT NULL THEN
        DELETE FROM secrets WHERE id = OLD.client_secret_id;
    END IF;
    RETURN OLD;
END;
$$;

CREATE TRIGGER identity_providers_drop_secret AFTER DELETE ON identity_providers
    FOR EACH ROW EXECUTE FUNCTION identity_providers_drop_secret();

-- Provider group to role mapping, applied at each sign-in through that provider.
CREATE TABLE identity_provider_roles (
    provider_id TEXT NOT NULL REFERENCES identity_providers (id) ON DELETE CASCADE,
    group_name TEXT NOT NULL,
    role_id TEXT NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    PRIMARY KEY (provider_id, group_name, role_id)
);

-- Accounts linked to a provider identity, keyed by issuer and subject.
CREATE TABLE identity_links (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    provider_id TEXT NOT NULL REFERENCES identity_providers (id) ON DELETE CASCADE,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    email_at_link TEXT,
    created_at TEXT NOT NULL,
    last_used_at TEXT,
    UNIQUE (provider_id, issuer, subject),
    UNIQUE (user_id, provider_id)
);

CREATE INDEX identity_links_user_id ON identity_links (user_id);

-- Sign-ins in progress: single use, short-lived, keyed by the SHA-256 of the state and bound
-- to the SHA-256 of a browser cookie. The PKCE verifier and nonce are derived from that
-- cookie, so they are not stored.
CREATE TABLE oidc_preauth (
    state_hash BYTEA PRIMARY KEY NOT NULL CHECK (length(state_hash) = 32),
    binding_hash BYTEA NOT NULL CHECK (length(binding_hash) = 32),
    provider_id TEXT NOT NULL REFERENCES identity_providers (id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK (purpose IN ('login', 'link', 'reauth')),
    user_id TEXT REFERENCES users (id) ON DELETE CASCADE,
    session_hash BYTEA,
    return_to TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX oidc_preauth_expires_at ON oidc_preauth (expires_at);
