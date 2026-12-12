-- The copy of each BIR confirmation to an email address of the owner's
-- choice (D49 to D51, relay-protocol §13): the per-row settings, one row
-- per copy sent or queued, and the audit. The addresses are sealed with
-- the document key (D26); only their hints show.
SET LOCAL lock_timeout = '10s';

CREATE TABLE tin_copy_settings (
    claim_id              uuid PRIMARY KEY REFERENCES tin_claims (id) ON DELETE CASCADE,
    address_nonce         bytea,                -- the address in force, sealed
    address_ciphertext    bytea,
    pending_nonce         bytea,                -- the waiting change, sealed
    pending_ciphertext    bytea,
    pending_effective_at  timestamptz,          -- 24 hours after it was confirmed
    created_at            timestamptz NOT NULL DEFAULT now(),
    CHECK ((address_nonce IS NULL) = (address_ciphertext IS NULL)),
    CHECK ((pending_nonce IS NULL) = (pending_ciphertext IS NULL)),
    CHECK ((pending_nonce IS NULL) = (pending_effective_at IS NULL)),
    -- A row with neither address is no setting and is never written.
    CHECK (address_nonce IS NOT NULL OR pending_nonce IS NOT NULL)
);

CREATE TABLE tin_copy_sends (
    confirmation_id    uuid PRIMARY KEY REFERENCES tin_confirmations (id) ON DELETE CASCADE,
    claim_id           uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    recipient_nonce    bytea,                   -- the recipient pinned at the first attempt, sealed
    recipient_ciphertext bytea,
    queued_at          timestamptz NOT NULL DEFAULT now(),
    first_attempted_at timestamptz,
    attempts           integer NOT NULL DEFAULT 0,
    sent_at            timestamptz,
    gave_up_at         timestamptz,             -- past the key's window; staff were told
    claimed_until      timestamptz,             -- the worker's lease on the send
    CHECK ((recipient_nonce IS NULL) = (recipient_ciphertext IS NULL)),
    CHECK ((recipient_nonce IS NULL) = (first_attempted_at IS NULL))
);
-- What the worker claims: unsent, not given up on, oldest first.
CREATE INDEX tin_copy_sends_open ON tin_copy_sends (queued_at) WHERE sent_at IS NULL AND gave_up_at IS NULL;
-- Ending a row deletes its unsent sends by claim.
CREATE INDEX tin_copy_sends_claim ON tin_copy_sends (claim_id);
-- The upkeep's lazy promotion walks only rows with a change waiting.
CREATE INDEX tin_copy_settings_pending ON tin_copy_settings (pending_effective_at) WHERE pending_effective_at IS NOT NULL;

-- D34-style: ids only, no foreign keys, so the lines outlive what they name.
CREATE TABLE tin_copy_audit (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    claim_id    uuid NOT NULL,
    account_id  uuid NOT NULL,
    action      text NOT NULL CHECK (action IN ('on', 'changed', 'waiting', 'off', 'ended', 'dropped', 'gave_up')),
    created_at  timestamptz NOT NULL DEFAULT now()
);

-- A copy code is bound to the web session and the row it was asked for
-- (§13.2): only that session confirms it, and only on that row.
ALTER TABLE email_codes ADD COLUMN web_session_id uuid;
ALTER TABLE email_codes ADD COLUMN copy_claim_id uuid;
ALTER TABLE email_codes DROP CONSTRAINT email_codes_purpose_check;
ALTER TABLE email_codes ADD CONSTRAINT email_codes_purpose_check
    CHECK (purpose IN ('sign_in', 'delete', 'app_sign_in', 'pin_reset', 'copy_address'));
