-- The phone handoff: a desktop app asks for a one-time link so the owner
-- can photograph a claim's papers with their phone, signed in nowhere
-- (docs/relay-protocol.md, "The phone handoff"). `claim_handoffs` holds
-- each link: the claim it is for, the account and the app's sign-in it
-- was made with, the token's hash (the token itself is never stored),
-- when it stops working, and when it was used up. A link works once, for
-- ten minutes, for its one claim.
--
-- `claim_audit` learns its two actions and one source: `handoff_created`
-- when the app asks for the link, `file_added` when a paper first lands
-- on a claim through the app or the phone (`file_replaced` stays the
-- action for a swap), and source `handoff` for the lines a phone writes
-- without a sign-in. Each wider check is added NOT VALID and validated
-- before the old one is dropped, as migration 25's are: the scan is
-- short, every row passes (each new list holds the old one).

SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_action_handoff_check
    CHECK (action IN ('deleted', 'removed', 'revoked', 'file_replaced', 'file_removed',
                      'activated', 'auto_activated', 'auto_confirmed', 'paused', 'resumed',
                      'approved', 'rejected', 'sent_back', 'created', 'handoff_created', 'file_added')) NOT VALID;
ALTER TABLE claim_audit VALIDATE CONSTRAINT claim_audit_action_handoff_check;
ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_action_check;
ALTER TABLE claim_audit RENAME CONSTRAINT claim_audit_action_handoff_check TO claim_audit_action_check;

ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_source_handoff_check
    CHECK (source IN ('web', 'auto', 'seed', 'app', 'handoff')) NOT VALID;
ALTER TABLE claim_audit VALIDATE CONSTRAINT claim_audit_source_handoff_check;
ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_source_check;
ALTER TABLE claim_audit RENAME CONSTRAINT claim_audit_source_handoff_check TO claim_audit_source_check;

CREATE TABLE claim_handoffs (
    id          uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    claim_id    uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- The app's sign-in the link was asked for with.
    grant_id    uuid NOT NULL REFERENCES oauth_grants (id) ON DELETE CASCADE,
    -- sha-256 of the token in the link. The token itself is never stored.
    token_hash  bytea NOT NULL UNIQUE,
    -- The kinds the phone may add or retake, fixed when the link is made:
    -- by default the row's missing required kinds.
    kinds       text[] NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Ten minutes after creation; the link is dead from then on.
    expires_at  timestamptz NOT NULL,
    -- When the first open bound the link to its one phone, and the hash of
    -- the second secret that browser's cookie carries.
    opened_at   timestamptz,
    binder_hash bytea,
    -- The kinds the phone has added through this link, and how many
    -- uploads it has taken (at most 20).
    received    text[] NOT NULL DEFAULT '{}',
    uploads     smallint NOT NULL DEFAULT 0,
    -- When Done was tapped, or a newer link ended this one: dead from then on.
    used_at     timestamptz
);
CREATE INDEX claim_handoffs_claim ON claim_handoffs (claim_id, created_at);
-- The binder cookie's hash admits every phone request.
CREATE INDEX claim_handoffs_binder ON claim_handoffs (binder_hash) WHERE binder_hash IS NOT NULL;
