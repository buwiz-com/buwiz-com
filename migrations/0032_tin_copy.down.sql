-- Back to the migration before this one: the copy settings, sends and
-- audit go, but never while a row exists in any of them — a copy sent is
-- mail a person received, and the release before has nowhere to keep the
-- record. Read them first and decide (docs/deploy.md, Migration 32). Run
-- every newer migration's down file first, in reverse number order.
SET LOCAL lock_timeout = '10s';

LOCK TABLE tin_copy_settings, tin_copy_sends, tin_copy_audit IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    pending bigint := (SELECT count(*) FROM tin_copy_settings)
                    + (SELECT count(*) FROM tin_copy_sends)
                    + (SELECT count(*) FROM tin_copy_audit);
BEGIN
    IF pending > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % copy row(s) present. docs/deploy.md (Migration 32) says what to do.', pending;
    END IF;
END $$;

DROP TABLE tin_copy_audit;
DROP TABLE tin_copy_sends;
DROP TABLE tin_copy_settings;
-- The copy codes are transient, and deleting them removes their clear
-- addresses with them; the restored CHECK does not know their purpose.
DELETE FROM email_codes WHERE purpose = 'copy_address';
ALTER TABLE email_codes DROP CONSTRAINT email_codes_purpose_check;
ALTER TABLE email_codes ADD CONSTRAINT email_codes_purpose_check
    CHECK (purpose IN ('sign_in', 'delete', 'app_sign_in', 'pin_reset'));
ALTER TABLE email_codes DROP COLUMN web_session_id;
ALTER TABLE email_codes DROP COLUMN copy_claim_id;

DELETE FROM _sqlx_migrations WHERE version = 32;
