-- Back to the migration before this one: the encrypted details store
-- goes, but never with taxpayer registration details still in it. Run
-- every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

DO $$
DECLARE
    kept bigint := (SELECT count(*) FROM claim_details);
BEGIN
    IF kept > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % claim_details row(s) exist, which the release before this one cannot hold. Stop the rollback. Do not delete them: they are taxpayer registration details. Go forward instead.',
            kept;
    END IF;
END $$;

DROP TABLE claim_details;

-- sqlx records a reversible migration's down file as its own row too. It
-- goes as the up row does, exactly as in 0025_pin_resets.down.sql.
DELETE FROM _sqlx_migrations WHERE version = 27;
