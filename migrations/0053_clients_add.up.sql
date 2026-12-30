-- Migration 53: adding clients of a firm (docs/relay-protocol.md, section 10).
SET LOCAL lock_timeout = '10s';

ALTER TABLE managed_tins
    -- The app's own name for the row it asked with: the same one again adds
    -- nobody twice.
    ADD COLUMN asked_ref        text CHECK (length(asked_ref) <= 64),
    -- The client's email, sealed for this line.
    ADD COLUMN email_nonce      bytea,
    ADD COLUMN email_ciphertext bytea,
    ADD CONSTRAINT managed_tins_email_check CHECK ((email_nonce IS NULL) = (email_ciphertext IS NULL));

-- The firm's word that the taxpayer authorized it, a line for each client.
-- Only ever added to: it refers to nothing, so nothing takes it along.
CREATE TABLE managed_words (
    id            uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    managed_id    uuid NOT NULL,
    account_id    uuid NOT NULL,
    -- Taken out when the account is deleted.
    account_email text,
    tin_root      text NOT NULL,
    branch_code   text NOT NULL,
    version       integer NOT NULL,
    given_at      timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX managed_words_managed ON managed_words (managed_id);

-- The TINs a firm looked at on a day, and whether an account here has the TIN:
-- what the limit counts and staff read.
CREATE TABLE client_looks (
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    day         date NOT NULL,
    tin_root    text NOT NULL,
    branch_code text NOT NULL,
    owned       boolean NOT NULL,
    PRIMARY KEY (account_id, day, tin_root, branch_code)
);
