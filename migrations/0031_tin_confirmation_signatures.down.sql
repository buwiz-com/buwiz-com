-- Back to the migration before this one: the signature rows go, but never
-- while one holds bytes other than its confirmation's own `signature` —
-- the release before knows a mail only by that one, so it would store the
-- same mail again when it comes back under the other. Read them first and
-- decide (docs/deploy.md, Migration 31). Run every newer migration's down
-- file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

-- Writers wait until this file commits, so the count below sees every row:
-- tin_confirmations first, because a push inserts there before here.
LOCK TABLE tin_confirmations, tin_confirmation_signatures IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    extra bigint := (
        SELECT count(*) FROM tin_confirmation_signatures s
        JOIN tin_confirmations c ON c.id = s.confirmation_id
        WHERE s.signature <> c.signature
    );
BEGIN
    IF extra > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % extra signature(s) stored. docs/deploy.md (Migration 31) says what to do.', extra;
    END IF;
END $$;

DROP TABLE tin_confirmation_signatures;

-- sqlx records a reversible migration's down file as its own row too.
DELETE FROM _sqlx_migrations WHERE version = 31;
