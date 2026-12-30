-- Migration 47: what an account of a share suggests for the owner's tax
-- profile (docs/relay-protocol.md, section 10): one detail, or one form of one
-- year. The owner answers each. The value, what it was made against and the
-- note are sealed as the details are; nothing here is in effect until the owner
-- approves it.
SET LOCAL lock_timeout = '10s';

CREATE TABLE profile_suggestions (
    id          uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    grant_id    uuid NOT NULL REFERENCES claim_grants (id) ON DELETE CASCADE,
    -- One of the details, or a form without its version and its year.
    field       text,
    form_family text,
    year        int,
    nonce       bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext  bytea NOT NULL,
    state       text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'approved', 'declined')),
    -- The clock's, so that those of one post keep their order.
    created_at  timestamptz NOT NULL DEFAULT clock_timestamp(),
    answered_at timestamptz,
    CHECK ((field IS NULL) = (form_family IS NOT NULL)),
    CHECK ((form_family IS NULL) = (year IS NULL)),
    CHECK ((state = 'open') = (answered_at IS NULL))
);
-- One open suggestion of a share for one thing.
CREATE UNIQUE INDEX profile_suggestions_open ON profile_suggestions
    (grant_id, coalesce(field, ''), coalesce(form_family, ''), coalesce(year, 0)) WHERE state = 'open';
CREATE INDEX profile_suggestions_grant ON profile_suggestions (grant_id, created_at);
