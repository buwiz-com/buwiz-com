-- Sharing a TIN (docs/relay-protocol.md, section 10; the 1.0.1 design's
-- D27-D34). Adds tables only: nothing on `claim_audit`, `tin_claims`,
-- `tickets` or `submissions` (D37).
--
-- - `claim_grants` joins the owner's approved row to the grantee's own
--   row (the same TIN root and branch), with `role` 'view' or 'file'. A
--   grant is per row, as ownership is. It ends when the owner revokes it
--   (`revoked_at`), the grantee leaves (`left_at`), or either row ends —
--   the rows are joined at read time, so an ended row ends the grant
--   with it. One live grant per pair of rows.
-- - `claim_access_requests` is an ask to file on the asker's own row
--   (`claim_id`), made against the owner's approved row of the same TIN
--   (`owner_claim_id`). `state` is 'open', then 'declined' or the granted
--   role ('view', 'file'); 'taken_back' when the asker withdraws it.
--   An open ask older than 30 days is lazily set 'expired' by the next
--   write: the one-open index must release it for the row to ask again.
--   One open ask per row.
-- - `claim_invites` is the owner's invite of an email address. The
--   address itself is never stored: `email_hash` is HMAC-SHA-256 of the
--   normalised address with a key derived from the document key, and
--   `email_hint` is the `r***@example.com` the owner's list shows.
--   `state` as the request's; 'expired' is set lazily after 14 days,
--   audited `invite_expired`. One open invite per row and address.
-- - `grant_audit` is S3's audit (D34): no foreign keys, so it outlives
--   rows and accounts, and account and row ids only, never an email, so
--   account deletion has nothing to blank. One line per asked, answered,
--   invited, invite accepted, declined, revoked or expired, role changed,
--   grant revoked, left, ended, and per ticket or v1 return made under a
--   grant.

SET LOCAL lock_timeout = '10s';

CREATE TABLE claim_grants (
    id              uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_claim_id  uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    grantee_claim_id uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    role            text NOT NULL CHECK (role IN ('view', 'file')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    revoked_at      timestamptz,
    left_at         timestamptz
);
-- One live grant per pair of rows.
CREATE UNIQUE INDEX claim_grants_one_live ON claim_grants (owner_claim_id, grantee_claim_id)
    WHERE revoked_at IS NULL AND left_at IS NULL;
CREATE INDEX claim_grants_grantee ON claim_grants (grantee_claim_id) WHERE revoked_at IS NULL AND left_at IS NULL;

CREATE TABLE claim_access_requests (
    id             uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The asker's own row, not approved when it asks.
    claim_id       uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    -- The owner's approved row of the same TIN it was asked against.
    owner_claim_id uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    state          text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'declined', 'view', 'file', 'taken_back', 'expired')),
    grant_id       uuid REFERENCES claim_grants (id) ON DELETE SET NULL,
    asked_at       timestamptz NOT NULL DEFAULT now(),
    answered_at    timestamptz
);
-- One open ask per row.
CREATE UNIQUE INDEX claim_access_requests_one_open ON claim_access_requests (claim_id) WHERE state = 'open';
CREATE INDEX claim_access_requests_owner ON claim_access_requests (owner_claim_id, asked_at DESC);

CREATE TABLE claim_invites (
    id             uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_claim_id uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    -- HMAC-SHA-256 of the normalised address, keyed from the document key.
    email_hash     bytea NOT NULL,
    -- The `r***@example.com` the owner's list shows.
    email_hint     text NOT NULL,
    role           text NOT NULL CHECK (role IN ('view', 'file')),
    state          text NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'accepted', 'declined', 'revoked', 'expired')),
    grant_id       uuid REFERENCES claim_grants (id) ON DELETE SET NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    answered_at    timestamptz
);
-- One open invite per row and address.
CREATE UNIQUE INDEX claim_invites_one_open ON claim_invites (owner_claim_id, email_hash) WHERE state = 'open';

CREATE TABLE grant_audit (
    id                uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    action            text NOT NULL CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                                                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                                                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed')),
    owner_account_id  uuid,
    grantee_account_id uuid,
    owner_claim_id    uuid,
    grantee_claim_id  uuid,
    grant_id          uuid,
    request_id        uuid,
    invite_id         uuid,
    -- The v1 return or v2 submission made under the grant, and the
    -- ticket the v2 one spent.
    submission_id     uuid,
    ticket_jti        uuid,
    detail            text NOT NULL DEFAULT '',
    created_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX grant_audit_owner ON grant_audit (owner_account_id, created_at DESC);
CREATE INDEX grant_audit_grantee ON grant_audit (grantee_account_id, created_at DESC);
