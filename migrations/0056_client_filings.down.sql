-- Back to migration 55. It refuses, changing nothing, once a return was filed for a
-- client: the release before does not show it to the TIN's owner. Run every newer
-- migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE filed_returns, managed_tins IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM filed_returns WHERE managed_id IS NOT NULL)
       OR EXISTS (SELECT 1 FROM managed_tins WHERE ended_by IS NOT NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: returns were filed for clients. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE managed_tins DROP COLUMN ended_by;
ALTER TABLE filed_returns DROP COLUMN managed_id;

DELETE FROM _sqlx_migrations WHERE version = 56;
