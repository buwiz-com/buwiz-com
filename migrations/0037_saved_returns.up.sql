-- Migration 37: whole returns kept online, so every device of an account has
-- them. One row a return, drafts and filed ones: the app's own saved return
-- as one sealed JSON object (`filing::returns`), and beside it, readable,
-- only what a list needs. No amount, name or email is readable here.
--
-- Keyed as a profile's details are (migration 27): account, TIN root and
-- branch, with no foreign key to `tin_claims`. The id is the app's, unique
-- in its account alone. A deleted return leaves a mark without content, so
-- that the other devices learn of it.
SET LOCAL lock_timeout = '10s';

-- Whether the person keeps returns online. NULL until they choose: then the
-- setting RETURNS_ONLINE_START says it.
ALTER TABLE accounts ADD COLUMN returns_online boolean;

CREATE TABLE saved_returns (
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    id          uuid NOT NULL,
    tin_root    text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    -- As the app names them, and as the filing record compares them.
    form_type   text NOT NULL,
    period      text NOT NULL,
    form_family text NOT NULL,
    period_key  text NOT NULL,
    state       text NOT NULL CHECK (state IN ('draft', 'queued', 'filed')),
    version     int NOT NULL CHECK (version > 0),
    size_bytes  int NOT NULL CHECK (size_bytes >= 0),
    nonce       bytea CHECK (length(nonce) = 12),
    ciphertext  bytea,
    deleted_at  timestamptz,
    -- The content went because the person stopped keeping returns online: the
    -- devices keep their copies.
    stopped     boolean NOT NULL DEFAULT false,
    -- Since when the account has no live row of the TIN (the upkeep's).
    tin_gone_at timestamptz,
    -- The sign-in that wrote this version; no foreign key, as in migration 27.
    written_by  uuid NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    changed_at  timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (account_id, id),
    CHECK ((deleted_at IS NULL) = (ciphertext IS NOT NULL)),
    CHECK (NOT stopped OR deleted_at IS NOT NULL),
    CHECK ((nonce IS NULL) = (ciphertext IS NULL))
);
CREATE INDEX saved_returns_changed ON saved_returns (account_id, changed_at, id);
CREATE INDEX saved_returns_return ON saved_returns (account_id, tin_root, branch_code, form_family, period_key);
