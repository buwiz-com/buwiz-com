-- Back to migration 27. docs/deploy.md has the whole rollback; run this
-- file before 0027's (and the older ones, to go further). It commits on
-- its own.
--
--   psql -v ON_ERROR_STOP=1 -1 -c "SET lock_timeout = '10s'" -f 0028_sharing.down.sql
--
-- It drops the sharing tables (claim_grants, claim_access_requests,
-- claim_invites, grant_audit) and this migration's own row.
--
-- It refuses, deleting and changing nothing, while any row in them
-- exists: the tables are this migration's own, and the release before
-- this one cannot hold a share, an ask, an invite or the audit of them.
-- grant_audit is kept forever, so once one sharing step happens the
-- refusal is for good: it is the only record of who could see or file
-- for a TIN. Do not delete or rewrite rows to get past it
-- (docs/deploy.md, "Migration 28").

DO $$
DECLARE
    rows bigint := (SELECT count(*) FROM claim_grants)
                 + (SELECT count(*) FROM claim_access_requests)
                 + (SELECT count(*) FROM claim_invites)
                 + (SELECT count(*) FROM grant_audit);
BEGIN
    IF rows > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % sharing row(s) exist (grants, asks, invites, audit), which the release before this one cannot hold. Stop the rollback. Do not delete or change these rows: the audit is the record of who could see or file for a TIN. Go forward instead. docs/deploy.md (Migration 28) says what to do.', rows;
    END IF;
END $$;

DROP TABLE grant_audit;
DROP TABLE claim_invites;
DROP TABLE claim_access_requests;
DROP TABLE claim_grants;

DELETE FROM _sqlx_migrations WHERE version = 28;
