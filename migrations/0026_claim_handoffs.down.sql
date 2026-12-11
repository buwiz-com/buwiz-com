-- Back to migration 25. docs/deploy.md has the whole rollback; run this
-- file before 0025's (and the older ones, to go further). It commits on
-- its own.
--
--   psql -v ON_ERROR_STOP=1 -1 -c "SET lock_timeout = '10s'" -f 0026_claim_handoffs.down.sql
--
-- It puts back migration 11's check on `claim_audit.action` and migration
-- 24's on `claim_audit.source`, exactly, and drops `claim_handoffs`.
--
-- It refuses, deleting and changing nothing, while any audit line is one
-- only this release writes: action 'handoff_created' or 'file_added', or
-- source 'handoff'. Those lines are the only record of the links an app
-- made and the files that arrived by them, so once one exists the way is
-- forward only. Do not delete or rewrite them to get past it
-- (docs/deploy.md, "Migration 26"). The `claim_handoffs` rows themselves
-- do not block: a link lives ten minutes at most, so a live one dies with
-- the rollback and the app simply makes another on the way back up.

DO $$
DECLARE
    lines bigint := (SELECT count(*) FROM claim_audit WHERE action IN ('handoff_created', 'file_added') OR source = 'handoff');
BEGIN
    IF lines > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % claim_audit line(s) are of a phone handoff (action handoff_created or file_added, or source handoff), which the release before this one cannot hold. Stop the rollback. Do not delete or change these lines: they are the record of handoff links and the files that arrived by them. Go forward instead. docs/deploy.md (Migration 26) says what to do.',
            lines;
    END IF;
END $$;

DROP TABLE claim_handoffs;

ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_action_check;
ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_action_check
    CHECK (action IN ('deleted', 'removed', 'revoked', 'file_replaced', 'file_removed',
                      'activated', 'auto_activated', 'auto_confirmed', 'paused', 'resumed',
                      'approved', 'rejected', 'sent_back', 'created'));

ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_source_check;
ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_source_check CHECK (source IN ('web', 'auto', 'seed', 'app'));

-- See 0011_tin_states.down.sql.
DELETE FROM _sqlx_migrations WHERE version = 26;
