-- Migration 61: when the person who files for the owner of a TIN agreed that the owner
-- also gets those returns whole (docs/relay-protocol.md, section 5.6). On the filing
-- account's own row of the TIN; none agreed yet.
SET LOCAL lock_timeout = '10s';

ALTER TABLE tin_claims ADD COLUMN gives_owner_since timestamptz;
