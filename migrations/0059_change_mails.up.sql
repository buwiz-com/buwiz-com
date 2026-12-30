-- Migration 59: the daily mail about changes on a managed share
-- (docs/relay-protocol.md, section 10).
SET LOCAL lock_timeout = '10s';

-- When the owner was mailed of a change, NULL while it was not.
ALTER TABLE profile_changes ADD COLUMN mailed_at timestamptz;

CREATE TABLE change_mails (
    account_id uuid PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    -- The day an owner's mail was last begun, in Manila: one a day.
    day        date NOT NULL
);
