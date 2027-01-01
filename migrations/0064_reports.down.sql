-- Back to migration 63. It refuses, changing nothing, while a report waits for staff.
-- Run every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE account_reports IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM account_reports WHERE done_at IS NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: reports of accounts wait for staff. Go forward instead.';
    END IF;
END
$$;

DROP TABLE account_reports;

DELETE FROM _sqlx_migrations WHERE version = 64;
