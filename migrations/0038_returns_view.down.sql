-- Back to migration 37. It refuses, changing nothing, once an owner has let
-- anybody view returns: `grant_audit` is the record of who could, it is kept
-- for good, and the release before this one cannot hold it. Run every newer
-- migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_grants, grant_audit IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM grant_audit WHERE action = 'returns_view')
       OR EXISTS (SELECT 1 FROM claim_grants WHERE returns_view <> 'none') THEN
        RAISE EXCEPTION 'refusing to roll back: rows say who may view returns, which the release before this one cannot hold. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE claim_grants DROP CONSTRAINT claim_grants_returns_check;
ALTER TABLE claim_grants DROP COLUMN returns_forms, DROP COLUMN returns_view;

ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed',
                      'mail_on', 'mail_off'));

DELETE FROM _sqlx_migrations WHERE version = 38;
