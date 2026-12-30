-- Back to migration 39. It refuses, changing nothing, while a share is by
-- form or managed, also an ended one: the release before this one would read
-- its `role` as the whole TIN. Run every newer migration's down file first,
-- in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_grants, grant_forms IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM claim_grants WHERE access <> 'legacy') OR EXISTS (SELECT 1 FROM grant_forms) THEN
        RAISE EXCEPTION 'refusing to roll back: shares by form exist, which the release before this one would read as the whole TIN. Go forward instead.';
    END IF;
END
$$;

DROP TABLE grant_forms;
ALTER TABLE claim_grants DROP CONSTRAINT claim_grants_managed_check, DROP CONSTRAINT claim_grants_profile_check;
ALTER TABLE claim_grants DROP COLUMN profile, DROP COLUMN access;

DELETE FROM _sqlx_migrations WHERE version = 40;
