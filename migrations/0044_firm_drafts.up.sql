-- Migration 44: drafts that an account of a share keeps in the owner's
-- account (docs/relay-protocol.md, section 5.6).
--
-- A table of its own beside `saved_returns`: the owner's returns, their
-- versions and their space stay the owner's. `id` is the other account's own
-- id of the return. The row stays with the owner when the share ends, and
-- without the other account's name once that account is gone.
SET LOCAL lock_timeout = '10s';

CREATE TABLE firm_drafts (
    -- The owner.
    account_id    uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    id            uuid NOT NULL,
    -- Who made it.
    firm_id       uuid REFERENCES accounts (id) ON DELETE SET NULL,
    tin_root      text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code   text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    form_type     text NOT NULL,
    period        text NOT NULL,
    -- The same without the form's version, as in filed_returns.
    form_family   text NOT NULL,
    period_key    text NOT NULL,
    version       int NOT NULL CHECK (version > 0),
    size_bytes    int NOT NULL CHECK (size_bytes >= 0),
    nonce         bytea CHECK (length(nonce) = 12),
    ciphertext    bytea,
    -- The mark of one that is gone: taken back, filed, or deleted by the
    -- owner, who then gets it no more.
    removed_at    timestamptz,
    owner_removed boolean NOT NULL DEFAULT false,
    -- Since when the owner has no live row of the TIN (the upkeep's).
    tin_gone_at   timestamptz,
    created_at    timestamptz NOT NULL DEFAULT now(),
    changed_at    timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (account_id, id),
    CHECK ((removed_at IS NULL) = (ciphertext IS NOT NULL)),
    CHECK ((nonce IS NULL) = (ciphertext IS NULL)),
    CHECK (NOT owner_removed OR removed_at IS NOT NULL)
);
CREATE INDEX firm_drafts_changed ON firm_drafts (account_id, changed_at, id);
CREATE INDEX firm_drafts_firm ON firm_drafts (firm_id);
