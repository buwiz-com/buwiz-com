-- Migration 39: an account that filed a return for a TIN shared with it hands
-- the whole return over to the owner (`filing::hand_over`). It becomes a
-- saved return of the owner's (migration 37), marked `handed_over`, with the
-- filing's id as its own; the filing keeps when, so that a return the owner
-- deleted since does not come back.
--
-- `grant_audit.action` also takes 'return_given', added as in migration 38.
SET LOCAL lock_timeout = '10s';

ALTER TABLE saved_returns ADD COLUMN handed_over boolean NOT NULL DEFAULT false;
ALTER TABLE filed_returns ADD COLUMN handed_over_at timestamptz;

ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_given_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed',
                      'mail_on', 'mail_off', 'returns_view', 'return_given')) NOT VALID;
ALTER TABLE grant_audit VALIDATE CONSTRAINT grant_audit_action_given_check;
ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit RENAME CONSTRAINT grant_audit_action_given_check TO grant_audit_action_check;
