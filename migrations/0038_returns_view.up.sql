-- Migration 38: what the owner of a TIN lets another account of a share view
-- of the returns kept online (migration 37): none (every share there is,
-- and the default), chosen forms by their code without the version, or all.
-- Viewing is apart from `role`: an account that files may view nothing.
--
-- `grant_audit.action` also takes 'returns_view', with the choice as its
-- detail. The wider check is added NOT VALID and validated before the old
-- one is dropped, so the column is never without one.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_grants
    ADD COLUMN returns_view text NOT NULL DEFAULT 'none' CHECK (returns_view IN ('none', 'forms', 'all')),
    ADD COLUMN returns_forms text[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT claim_grants_returns_check CHECK ((returns_view = 'forms') = (cardinality(returns_forms) > 0));

ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_returns_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed',
                      'mail_on', 'mail_off', 'returns_view')) NOT VALID;
ALTER TABLE grant_audit VALIDATE CONSTRAINT grant_audit_action_returns_check;
ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit RENAME CONSTRAINT grant_audit_action_returns_check TO grant_audit_action_check;
