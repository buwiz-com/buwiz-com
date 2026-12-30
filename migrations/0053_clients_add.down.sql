-- Back to migration 52. It refuses, changing nothing, while a firm gave its word
-- for a client: that record is kept. Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE managed_tins, managed_words IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM managed_words) THEN
        RAISE EXCEPTION 'refusing to roll back: firms gave their word for clients. Go forward instead.';
    END IF;
END
$$;

DROP TABLE client_looks;
DROP TABLE managed_words;
ALTER TABLE managed_tins
    DROP CONSTRAINT managed_tins_email_check,
    DROP COLUMN email_ciphertext,
    DROP COLUMN email_nonce,
    DROP COLUMN asked_ref;

DELETE FROM _sqlx_migrations WHERE version = 53;
