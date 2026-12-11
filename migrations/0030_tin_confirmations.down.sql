-- Back to the migration before this one: the stored BIR confirmations go,
-- but never while a row exists — one is a return's confirmation the
-- release before has nowhere to keep. Read them first and decide
-- (docs/deploy.md, Migration 30). Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

-- Writers wait until this file commits, so the count below sees every row.
LOCK TABLE tin_confirmations IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    pending bigint := (SELECT count(*) FROM tin_confirmations);
BEGIN
    IF pending > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % confirmation(s) stored. docs/deploy.md (Migration 30) says what to do.', pending;
    END IF;
END $$;

DROP TABLE tin_confirmations;

-- sqlx records a reversible migration's down file as its own row too.
DELETE FROM _sqlx_migrations WHERE version = 30;
