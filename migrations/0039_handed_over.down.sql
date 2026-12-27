-- Back to migration 38. It refuses, changing nothing, once a filed return was
-- handed over to its owner: the release before this one cannot hold that it
-- was, and would let one the owner deleted come back later. Run every newer
-- migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE filed_returns, saved_returns, grant_audit IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM filed_returns WHERE handed_over_at IS NOT NULL)
       OR EXISTS (SELECT 1 FROM saved_returns WHERE handed_over)
       OR EXISTS (SELECT 1 FROM grant_audit WHERE action = 'return_given') THEN
        RAISE EXCEPTION 'refusing to roll back: filed returns were handed over to their owners. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE filed_returns DROP COLUMN handed_over_at;
ALTER TABLE saved_returns DROP COLUMN handed_over;

ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed',
                      'mail_on', 'mail_off', 'returns_view'));

DELETE FROM _sqlx_migrations WHERE version = 39;
