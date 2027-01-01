-- Back to migration 62. It refuses, changing nothing, while somebody blocked an account:
-- the release before would let that account ask again. Run every newer migration's down
-- file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE accounts, account_blocks IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM account_blocks) THEN
        RAISE EXCEPTION 'refusing to roll back: people blocked accounts. Go forward instead.';
    END IF;
END
$$;

DROP TABLE account_blocks;
ALTER TABLE accounts
    DROP CONSTRAINT accounts_rules_check,
    DROP COLUMN rules_accepted_at,
    DROP COLUMN rules_version;

DELETE FROM _sqlx_migrations WHERE version = 63;
