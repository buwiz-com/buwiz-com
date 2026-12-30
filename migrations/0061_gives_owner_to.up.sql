-- Migration 61: the owner of a TIN, by account, whom the person who files for it agreed
-- to give those returns whole (docs/relay-protocol.md, section 5.6). On the filing
-- account's own row of the TIN; none agreed yet. Another owner is another question.
SET LOCAL lock_timeout = '10s';

ALTER TABLE tin_claims ADD COLUMN gives_owner_to uuid;
