-- Migration 51: the tax facts of a tax profile, year by year
-- (docs/relay-protocol.md, section 9), and suggestions and changes of them.
--
-- Keyed as the profile's details are (migration 27), sealed as they are, and
-- gone with them. A suggestion or a change of a fact has the fact's name as
-- `field` and its year; a detail has no year. `reason` is why the owner
-- declined, where the app says it: 'locked' is a fact that a filed return
-- fixes.
SET LOCAL lock_timeout = '10s';

CREATE TABLE claim_year_facts (
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    tin_root    text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    version     int NOT NULL CHECK (version > 0),
    nonce       bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext  bytea NOT NULL,
    updated_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, tin_root, branch_code)
);

ALTER TABLE profile_suggestions
    ADD COLUMN reason text,
    ADD CONSTRAINT profile_suggestions_reason_check
        CHECK (reason IS NULL OR (reason = 'locked' AND state = 'declined')),
    DROP CONSTRAINT profile_suggestions_check1,
    ADD CONSTRAINT profile_suggestions_check1
        CHECK (year IS NOT NULL OR (form_family IS NULL AND field IS DISTINCT FROM 'cor'));
ALTER TABLE profile_changes
    DROP CONSTRAINT profile_changes_check1,
    ADD CONSTRAINT profile_changes_check1
        CHECK (year IS NOT NULL OR (form_family IS NULL AND field IS DISTINCT FROM 'cor'));
