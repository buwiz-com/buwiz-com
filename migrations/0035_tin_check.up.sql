-- Migration 35: the TIN check helper. The history of a claim takes the line
-- of each time a waiting claim was given to the staff's helper.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_audit ADD CONSTRAINT claim_audit_action_tin_check
    CHECK (action IN ('deleted', 'removed', 'revoked', 'file_replaced', 'file_removed',
                      'activated', 'auto_activated', 'auto_confirmed', 'paused', 'resumed',
                      'approved', 'rejected', 'sent_back', 'created', 'handoff_created', 'file_added',
                      'tin_check_read')) NOT VALID;
ALTER TABLE claim_audit VALIDATE CONSTRAINT claim_audit_action_tin_check;
ALTER TABLE claim_audit DROP CONSTRAINT claim_audit_action_check;
ALTER TABLE claim_audit RENAME CONSTRAINT claim_audit_action_tin_check TO claim_audit_action_check;
