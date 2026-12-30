-- Migration 58: the one mail to a client whom a firm added, and the client's word
-- that the firm is not theirs (docs/relay-protocol.md, section 10).
SET LOCAL lock_timeout = '10s';

-- One line for each address and TIN, whichever firm added it.
CREATE TABLE client_letters (
    id           uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The firm that the mail named.
    account_id   uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    tin_root     text NOT NULL,
    branch_code  text NOT NULL,
    -- The firm's name in the mail, as Buwiz checked it.
    firm         text NOT NULL,
    -- Keyed, of the address and the TIN. The address itself is not kept.
    address_hash bytea NOT NULL CONSTRAINT client_letters_address UNIQUE,
    token_hash   bytea NOT NULL CONSTRAINT client_letters_token UNIQUE,
    -- A round mails it until then; another one leaves it alone.
    taken_until  timestamptz,
    sent_at      timestamptz,
    -- The reader said that the firm is not theirs: nothing is sent for this
    -- client until staff lift it. `kept_at`: staff looked, and it stays held.
    reported_at  timestamptz,
    kept_at      timestamptz,
    lifted_at    timestamptz,
    CONSTRAINT client_letters_lifted_check CHECK (reported_at IS NOT NULL OR (lifted_at IS NULL AND kept_at IS NULL))
);
CREATE INDEX client_letters_client ON client_letters (account_id, tin_root, branch_code);

ALTER TABLE managed_tins
    ADD COLUMN letter_tries  integer NOT NULL DEFAULT 0,
    ADD COLUMN letter_try_at timestamptz NOT NULL DEFAULT now(),
    -- Mailed, told at this address before, or given up. The address is gone then.
    ADD COLUMN letter_at     timestamptz;

ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_client_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified',
                      'firm_opened', 'firm_refused', 'firm_frozen', 'firm_lifted',
                      'client_reported', 'client_kept', 'client_lifted')) NOT VALID;
ALTER TABLE account_audit VALIDATE CONSTRAINT account_audit_action_client_check;
ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit RENAME CONSTRAINT account_audit_action_client_check TO account_audit_action_check;
