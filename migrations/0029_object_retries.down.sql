-- Back to the migration before this one: the object-delete retry records
-- go, but never while a record exists — one is the only trace of an
-- object still in the store, and the release before has nowhere to keep
-- it. Let the hourly upkeep clear them first (docs/deploy.md, Migration
-- 29). Run every newer migration's down file first, in reverse number
-- order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

-- Writers wait until this file commits, so the count below sees every
-- record: claim_documents first, because a purge takes it before its
-- trigger writes the record table.
LOCK TABLE claim_documents, document_object_retries IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    pending bigint := (SELECT count(*) FROM document_object_retries);
BEGIN
    IF pending > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % object delete(s) still pending. Let the hourly upkeep clear them, then run this again. docs/deploy.md (Migration 29) says what to do.', pending;
    END IF;
END $$;

DROP TRIGGER claim_documents_object_retry ON claim_documents;
DROP FUNCTION claim_document_object_retry();
DROP TABLE document_object_retries;

-- sqlx records a reversible migration's down file as its own row too. It
-- goes as the up row does, exactly as in 0025_pin_resets.down.sql.
DELETE FROM _sqlx_migrations WHERE version = 29;
