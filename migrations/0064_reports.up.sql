-- Migration 64: an account that a person reported to Buwiz's staff, and what about.
SET LOCAL lock_timeout = '10s';

CREATE TABLE account_reports (
    id          uuid PRIMARY KEY,
    -- Who reported it; none once that account is gone.
    account_id  uuid REFERENCES accounts (id) ON DELETE SET NULL,
    reported_id uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- What the app reported it from, and its id. No foreign key: it may go first.
    kind        text NOT NULL CHECK (kind IN ('access_request', 'invite', 'grant', 'firm_question', 'filing',
                                              'suggestion', 'change', 'certificate', 'draft')),
    thing_id    uuid NOT NULL,
    why         text NOT NULL CHECK (why IN ('unknown', 'pretends', 'no_consent', 'false_data', 'abuse', 'spam', 'other')),
    -- The person's own words, sealed.
    nonce       bytea CHECK (length(nonce) = 12),
    ciphertext  bytea,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Staff looked, who, and what they noted.
    done_at     timestamptz,
    done_by     uuid REFERENCES accounts (id) ON DELETE SET NULL,
    done_note   text,
    CHECK ((nonce IS NULL) = (ciphertext IS NULL)),
    CHECK ((done_at IS NULL) = (done_note IS NULL)),
    CHECK (account_id <> reported_id)
);
CREATE INDEX account_reports_reported ON account_reports (reported_id, created_at);
CREATE INDEX account_reports_account ON account_reports (account_id, created_at);
CREATE INDEX account_reports_done_by ON account_reports (done_by);
