-- Migration 59: the daily mail about changes on a managed share
-- (docs/relay-protocol.md, section 10), one line for each owner it went to.
SET LOCAL lock_timeout = '10s';

CREATE TABLE change_mails (
    account_id uuid PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    -- The newest change (`profile_changes.seq`) an owner was mailed of, and the
    -- one before that mail, which holds again when it could not be sent.
    seq        bigint NOT NULL,
    seq_before bigint NOT NULL DEFAULT 0,
    -- The day of the last try, in Manila: one a day.
    day        date NOT NULL
);
