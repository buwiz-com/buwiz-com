-- Back to migration 54. It refuses, changing nothing, once staff decided about a
-- firm: the history keeps what they did. Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE managing_firms, account_audit IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM managing_firms WHERE opened_at IS NOT NULL OR refused_at IS NOT NULL)
       OR EXISTS (SELECT 1 FROM account_audit WHERE action LIKE 'firm\_%') THEN
        RAISE EXCEPTION 'refusing to roll back: staff decided about firms. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE account_audit DROP CONSTRAINT account_audit_action_check;
ALTER TABLE account_audit ADD CONSTRAINT account_audit_action_check
    CHECK (action IN ('banned', 'unbanned', 'role_changed', 'test_marked', 'test_unmarked', 'signed_out',
                      'app_signed_out', 'created', 'fixed_code_set', 'fixed_code_changed', 'fixed_code_cleared',
                      'deleted', 'pin_reset_verified'));
ALTER TABLE managing_firms
    DROP CONSTRAINT managing_firms_look_check,
    DROP COLUMN refused_at,
    DROP COLUMN opened_at;

DELETE FROM _sqlx_migrations WHERE version = 55;
