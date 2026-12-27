-- Staff correct the name on a claim (docs/accounts.md, "Staff review").
--
-- - `accounts.may_edit_names`: an Admin lets a Support member correct names.
--   It counts only while the account's stored role is Support; Admins always
--   may.
-- - `account_audit.tin_masked`: the TIN whose name was corrected, masked.
--   Empty on every other line.
-- - `account_audit.action` also takes 'name_edited' (the names before and
--   after are `old_value` and `new_value`), 'edit_names_on' and
--   'edit_names_off'.
--
-- The wider check is added NOT VALID and validated before the old one is
-- dropped, so the column is never without one, as in migration 25.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts ADD COLUMN may_edit_names boolean NOT NULL DEFAULT false;
ALTER TABLE account_audit ADD COLUMN tin_masked text;

ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_edit_names_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified', 'name_edited', 'edit_names_on', 'edit_names_off')) NOT VALID;
ALTER TABLE account_audit VALIDATE CONSTRAINT account_audit_action_edit_names_check;
ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit RENAME CONSTRAINT account_audit_action_edit_names_check TO account_audit_action_check;
