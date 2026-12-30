-- Migration 52: clients of a firm (docs/relay-protocol.md, section 10): a TIN
-- that no account has proven, for which a firm files with its own row of it.
--
-- The firm's row stays 'unverified'; a line here stands beside it as a share
-- does, so nothing of an owner's own claim changes. Whether a line sends is
-- worked out when it is asked, from these dates; nothing here has to run on
-- time.
SET LOCAL lock_timeout = '10s';

CREATE TABLE managed_tins (
    id            uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The firm's own row of the client's TIN, and its own business TIN that
    -- it stands on.
    claim_id      uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    firm_claim_id uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    taxpayer      text NOT NULL CHECK (taxpayer IN ('person', 'company')),
    started_at    timestamptz NOT NULL DEFAULT now(),
    -- When it may be filed for: NULL while it waits for the look at the firm.
    opened_at     timestamptz,
    -- By when its certificate of registration is due: NULL once it is there.
    cor_due_at    timestamptz,
    -- By when the TIN's owner, once there is one, answers the firm: NULL is 30
    -- days after the owner's TIN was approved.
    answer_due_at timestamptz,
    ended_at      timestamptz,
    ended_as      text CHECK (ended_as IN ('managed', 'forms', 'ended', 'not_hired', 'by_firm', 'by_staff')),
    CHECK ((ended_at IS NULL) = (ended_as IS NULL))
);
CREATE UNIQUE INDEX managed_tins_one_live ON managed_tins (claim_id) WHERE ended_at IS NULL;
CREATE INDEX managed_tins_claim ON managed_tins (claim_id);
CREATE INDEX managed_tins_firm ON managed_tins (firm_claim_id);

-- What staff decided about a firm. While `frozen_at` is set, nothing is sent
-- for any of its clients.
CREATE TABLE managing_firms (
    account_id uuid PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    frozen_at  timestamptz
);
