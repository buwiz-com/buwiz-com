-- Migration 60: what stays of a stopped firm whose account an Admin deleted
-- (docs/accounts.md), so that it does not start afresh.
SET LOCAL lock_timeout = '10s';

CREATE TABLE stopped_firms (
    -- Keyed, of the account's address. The address itself is not kept.
    address_hash bytea PRIMARY KEY,
    -- The row goes 12 months later.
    deleted_at   timestamptz NOT NULL DEFAULT now()
);
