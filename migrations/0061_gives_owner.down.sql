-- Back to migration 60. It refuses, changing nothing, while somebody agreed: the
-- release before would hand returns over without asking. Run every newer migration's
-- down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE tin_claims IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM tin_claims WHERE gives_owner_since IS NOT NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: people answered whether an owner gets their returns. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE tin_claims DROP COLUMN gives_owner_since;

DELETE FROM _sqlx_migrations WHERE version = 61;
