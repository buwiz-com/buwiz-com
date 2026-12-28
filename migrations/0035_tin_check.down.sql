-- Back to migration 34: the check on `claim_audit.action` as it was, but
-- never while a line says a claim was given to the TIN check helper or
-- checked with the BIR (docs/deploy.md, Migration 35). Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_audit IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    lines bigint := (SELECT count(*) FROM claim_audit WHERE action IN ('tin_check_read', 'bir_matched', 'bir_differs'));
BEGIN
    IF lines > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % claim_audit line(s) say who read a claim with the TIN check helper or checked it with the BIR. Do not delete or change them. docs/deploy.md (Migration 35) says what to do.',
            lines;
    END IF;
END $$;

ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_action_old_check
    CHECK (action IN ('deleted', 'removed', 'revoked', 'file_replaced', 'file_removed',
                      'activated', 'auto_activated', 'auto_confirmed', 'paused', 'resumed',
                      'approved', 'rejected', 'sent_back', 'created', 'handoff_created', 'file_added'));
ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_action_check;
ALTER TABLE claim_audit RENAME CONSTRAINT claim_audit_action_old_check TO claim_audit_action_check;

DELETE FROM _sqlx_migrations WHERE version = 35;
