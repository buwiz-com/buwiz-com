-- Back to migration 44. It refuses, changing nothing, once a cover has an end:
-- the release before this one keeps returns online for every account. The days
-- on which covers began are lost with the table. Run every newer migration's
-- down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE covers IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM covers WHERE ends_at IS NOT NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: a cover has an end, which the release before this one cannot hold. Go forward instead.';
    END IF;
END
$$;

DROP TABLE covers;

DELETE FROM _sqlx_migrations WHERE version = 45;
