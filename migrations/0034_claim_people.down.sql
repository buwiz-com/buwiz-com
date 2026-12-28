-- Back to the migration before this one: the details of the people behind
-- personal TINs go, but never while one is kept or a claim was sent back
-- for them (docs/deploy.md, Migration 34). Run every newer migration's down
-- file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it. A refusal changes nothing.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_people, tin_claims IN ACCESS EXCLUSIVE MODE;

DO $$
DECLARE
    kept bigint := (SELECT count(*) FROM claim_people);
    asked bigint := (SELECT count(*) FROM tin_claims WHERE 'person_details_missing' = ANY(fix_reasons));
BEGIN
    IF kept + asked > 0 THEN
        RAISE EXCEPTION 'refusing to roll back: % claim_people row(s) and % claim(s) sent back for them. docs/deploy.md (Migration 34) says what to do.',
            kept, asked;
    END IF;
END $$;

DROP TABLE claim_people;

ALTER TABLE tin_claims ADD CONSTRAINT tin_claims_fix_reasons_old_check
    CHECK (fix_reasons <@ ARRAY['blurry', 'name_mismatch', 'wrong_document', 'tin_mismatch', 'authority_missing']);
ALTER TABLE tin_claims DROP CONSTRAINT tin_claims_fix_reasons_check;
ALTER TABLE tin_claims RENAME CONSTRAINT tin_claims_fix_reasons_old_check TO tin_claims_fix_reasons_check;

DELETE FROM _sqlx_migrations WHERE version = 34;
