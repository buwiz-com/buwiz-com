-- Back to migration 57. It refuses, changing nothing, once a client was mailed: the
-- mail's link would lead nowhere, and a client who said that a firm is not theirs
-- would be filed for again. Run every newer migration's down file first, in reverse
-- number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE client_letters, managed_tins, account_audit IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM client_letters)
       OR EXISTS (SELECT 1 FROM managed_tins WHERE letter_at IS NOT NULL)
       OR EXISTS (SELECT 1 FROM account_audit WHERE action LIKE 'client\_%') THEN
        RAISE EXCEPTION 'refusing to roll back: clients of firms were mailed. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified',
                      'firm_opened', 'firm_refused', 'firm_frozen', 'firm_lifted'));
ALTER TABLE managed_tins
    DROP COLUMN letter_at,
    DROP COLUMN letter_try_at,
    DROP COLUMN letter_tries;
DROP TABLE client_letters;

DELETE FROM _sqlx_migrations WHERE version = 58;
