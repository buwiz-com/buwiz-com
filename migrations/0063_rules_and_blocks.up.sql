-- Migration 63: a person's yes to the rules for sharing, by their version, and the
-- accounts an account blocked. Nobody said it and nobody blocked anybody yet.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts
    ADD COLUMN rules_version int CHECK (rules_version > 0),
    ADD COLUMN rules_accepted_at timestamptz,
    ADD CONSTRAINT accounts_rules_check CHECK ((rules_version IS NULL) = (rules_accepted_at IS NULL));

CREATE TABLE account_blocks (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    blocked_id uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- Whether who blocked it was shown its address: not of an account known by a return
    -- it filed alone.
    named      boolean NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (account_id, blocked_id, named),
    CHECK (account_id <> blocked_id)
);
CREATE INDEX account_blocks_blocked ON account_blocks (blocked_id);
