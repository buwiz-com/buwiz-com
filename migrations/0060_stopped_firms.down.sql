-- Back to migration 59. It refuses, changing nothing, while a stopped firm is
-- remembered: it would start afresh. Run every newer migration's down file first, in
-- reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE stopped_firms IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM stopped_firms) THEN
        RAISE EXCEPTION 'refusing to roll back: a stopped firm is remembered. Go forward instead.';
    END IF;
END
$$;

DROP TABLE stopped_firms;

DELETE FROM _sqlx_migrations WHERE version = 60;
