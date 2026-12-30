-- Back to migration 51. It refuses, changing nothing, while a firm has or had a
-- client: the release before does not know what it was allowed to file. Run
-- every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE managed_tins, managing_firms IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM managed_tins) OR EXISTS (SELECT 1 FROM managing_firms) THEN
        RAISE EXCEPTION 'refusing to roll back: firms have clients. Go forward instead.';
    END IF;
END
$$;

DROP TABLE managing_firms;
DROP TABLE managed_tins;

DELETE FROM _sqlx_migrations WHERE version = 52;
