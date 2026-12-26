-- Back to migration 32. docs/deploy.md (Migration 33) has the whole way.
-- Run every newer migration's down file first, in reverse number order.
--
--   psql -v ON_ERROR_STOP=1 -1 -c "SET lock_timeout = '10s'" -f 0033_mail_boxes.down.sql
--
-- Set TIN_MAIL to off before the release before this one starts: it does
-- not know `test` and stops at it.
--
-- It refuses, changing nothing, once an owner has let anybody read a TIN's
-- letters: `grant_audit` is the record of who could read them, it is kept
-- for good, and the release before this one cannot hold it.
--
-- Test letters go: the release before would show them as the BIR's. The
-- marks of read letters go with their table. The BIR's letters stay.
SET LOCAL lock_timeout = '10s';

-- Writers wait until this file commits, so the count below sees every row.
LOCK TABLE claim_grants, tin_confirmations, tin_mail_reads, grant_audit IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    lent bigint := (SELECT count(*) FROM grant_audit WHERE action IN ('mail_on', 'mail_off'))
                 + (SELECT count(*) FROM claim_grants WHERE mail_since IS NOT NULL);
BEGIN
    IF lent > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % row(s) say who may read a TIN''s letters, which the release before this one cannot hold. Stop the rollback. Do not delete or change these rows. Go forward instead. docs/deploy.md (Migration 33) says what to do.', lent;
    END IF;
END $$;

DELETE FROM tin_confirmations WHERE test;
DROP TABLE tin_mail_reads;
DROP INDEX tin_confirmations_stored;
ALTER TABLE tin_confirmations DROP COLUMN test;
ALTER TABLE claim_grants DROP COLUMN mail_since;

ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed'));

-- sqlx records a reversible migration's down file as its own row too.
DELETE FROM _sqlx_migrations WHERE version = 33;
