-- Migration 55: staff look at a firm that has clients, and stop and lift its
-- sending (docs/accounts.md). What they did is in `account_audit`, which also
-- takes their four actions.
SET LOCAL lock_timeout = '10s';

ALTER TABLE managing_firms
    -- Staff opened the firm for more than its first clients.
    ADD COLUMN opened_at  timestamptz,
    -- Staff looked and said not now.
    ADD COLUMN refused_at timestamptz,
    ADD CONSTRAINT managing_firms_look_check CHECK (opened_at IS NULL OR refused_at IS NULL);

ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_firm_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified',
                      'firm_opened', 'firm_refused', 'firm_frozen', 'firm_lifted')) NOT VALID;
ALTER TABLE account_audit VALIDATE CONSTRAINT account_audit_action_firm_check;
ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit RENAME CONSTRAINT account_audit_action_firm_check TO account_audit_action_check;
