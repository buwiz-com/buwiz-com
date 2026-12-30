-- Back to migration 40. It refuses, changing nothing, once an ask or an
-- invite named forms: the release before this one would answer or accept it
-- as the whole TIN. Run every newer migration's down file first, in reverse
-- number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_access_requests, claim_invites IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM claim_access_requests WHERE asked IS NOT NULL OR allowed IS NOT NULL)
       OR EXISTS (SELECT 1 FROM claim_invites WHERE offered IS NOT NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: asks or invites name forms, which the release before this one would read as the whole TIN. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE claim_access_requests DROP COLUMN allowed, DROP COLUMN asked;
ALTER TABLE claim_invites DROP COLUMN offered;

DELETE FROM _sqlx_migrations WHERE version = 41;
