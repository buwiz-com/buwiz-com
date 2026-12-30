-- Migration 48: what an account with a managed share changed in the owner's
-- tax profile (docs/relay-protocol.md, section 10), one row for each detail or
-- form of a year, for the owner to read. Keyed as the profile is (migration
-- 27). The old and the new value are sealed as the details are.
SET LOCAL lock_timeout = '10s';

CREATE TABLE profile_changes (
    id          uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The order of the changes; those of one profile are written in turn.
    seq         bigint GENERATED ALWAYS AS IDENTITY,
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    tin_root    text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    -- Who changed it, none once that account is gone, and by which share.
    firm_id     uuid REFERENCES accounts (id) ON DELETE SET NULL,
    grant_id    uuid REFERENCES claim_grants (id) ON DELETE SET NULL,
    field       text,
    -- Empty for a year that is listed without a form.
    form_family text,
    year        int,
    nonce       bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext  bytea NOT NULL,
    changed_at  timestamptz NOT NULL DEFAULT now(),
    read_at     timestamptz,
    CHECK ((field IS NULL) = (form_family IS NOT NULL)),
    CHECK ((form_family IS NULL) = (year IS NULL))
);
CREATE UNIQUE INDEX profile_changes_order ON profile_changes (account_id, tin_root, branch_code, seq);
CREATE INDEX profile_changes_grant ON profile_changes (grant_id);
CREATE INDEX profile_changes_firm ON profile_changes (firm_id);
