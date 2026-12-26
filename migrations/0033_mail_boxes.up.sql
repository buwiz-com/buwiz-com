-- Mail boxes of the TINs (docs/design/1.0.1-account-profiles.md, D52 to D57;
-- docs/relay-protocol.md, section 14). The letters themselves stay where
-- migration 30 put them.
--
-- - `claim_grants.mail_since`: since when the owner lets the other account
--   of a share read the TIN's letters. NULL, the default: it reads none. A
--   time and not a yes: letters from before it are readable but not new.
-- - `tin_confirmations.test`: a letter to a test TIN, or one the server
--   made for a practice account. It never confirms a return.
-- - `tin_mail_reads`: which account has opened which letter. No time: that
--   a person read a letter is all anybody needs to know. It goes with the
--   letter and with the account.
-- - `grant_audit.action` also takes 'mail_on' and 'mail_off' (migration
--   28's list).
--
-- The three tables changed here are small: no confirmation is stored
-- before the push has its secret. The wider check is added NOT VALID and
-- validated before the old one is dropped, so the column is never without
-- one, and then takes the old one's name.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_grants ADD COLUMN mail_since timestamptz;

ALTER TABLE tin_confirmations ADD COLUMN test boolean NOT NULL DEFAULT false;
ALTER TABLE tin_confirmations ADD CONSTRAINT tin_confirmations_test_check CHECK (NOT test OR ticket_jti IS NULL);
-- The feed reads a box's letters newest stored first.
CREATE INDEX tin_confirmations_stored ON tin_confirmations (claim_id, created_at DESC, id DESC);

CREATE TABLE tin_mail_reads (
    confirmation_id uuid NOT NULL REFERENCES tin_confirmations (id) ON DELETE CASCADE,
    account_id      uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    PRIMARY KEY (confirmation_id, account_id)
);
-- Deleting an account finds its marks.
CREATE INDEX tin_mail_reads_account ON tin_mail_reads (account_id);

ALTER TABLE grant_audit ADD CONSTRAINT grant_audit_action_mail_check
    CHECK (action IN ('asked', 'answered', 'taken_back', 'invited',
                      'invite_accepted', 'invite_declined', 'invite_revoked', 'invite_expired', 'ask_expired',
                      'role_changed', 'grant_revoked', 'left', 'ended', 'filed',
                      'mail_on', 'mail_off')) NOT VALID;
ALTER TABLE grant_audit VALIDATE CONSTRAINT grant_audit_action_mail_check;
ALTER TABLE grant_audit DROP CONSTRAINT grant_audit_action_check;
ALTER TABLE grant_audit RENAME CONSTRAINT grant_audit_action_mail_check TO grant_audit_action_check;
