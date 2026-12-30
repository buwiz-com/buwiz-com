-- Back to migration 43. It refuses, changing nothing, once a draft of another
-- account is kept: the release before this one cannot hold it. Run every
-- newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE firm_drafts IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM firm_drafts) THEN
        RAISE EXCEPTION 'refusing to roll back: firm_drafts holds drafts kept in their owners'' accounts, which the release before this one cannot hold. Go forward instead.';
    END IF;
END
$$;

DROP TABLE firm_drafts;

DELETE FROM _sqlx_migrations WHERE version = 44;
