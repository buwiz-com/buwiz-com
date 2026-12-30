-- Migration 45: since when, and by what, an account's returns are kept online
-- (docs/relay-protocol.md, section 5.6). `why` = 'start': from its sign-up, or
-- from the day returns online began for an account that was there before.
-- `ends_at` empty: without an end. An account may have several, one after or
-- beside the other. An account without a row is one the upkeep has not
-- recorded yet.
SET LOCAL lock_timeout = '10s';

CREATE TABLE covers (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    why        text NOT NULL CHECK (why IN ('start')),
    started_at timestamptz NOT NULL,
    ends_at    timestamptz CHECK (ends_at > started_at),
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX covers_account ON covers (account_id);
CREATE UNIQUE INDEX covers_one_start ON covers (account_id) WHERE why = 'start';
