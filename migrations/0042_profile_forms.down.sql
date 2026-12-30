-- Back to migration 41. It refuses, changing nothing, once a tax profile's
-- forms are kept: the release before this one cannot hold them. Run every
-- newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_forms IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM claim_forms) THEN
        RAISE EXCEPTION 'refusing to roll back: claim_forms holds the forms of tax profiles, which the release before this one cannot hold. Go forward instead.';
    END IF;
END
$$;

DROP TABLE claim_forms;

DELETE FROM _sqlx_migrations WHERE version = 42;
