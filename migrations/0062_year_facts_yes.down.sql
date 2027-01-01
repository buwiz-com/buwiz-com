-- Back to migration 61. It refuses, changing nothing, while somebody said yes: the
-- release before keeps the facts without asking. Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE accounts, claim_grants, claim_invites, claim_year_facts, claim_forms IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM accounts WHERE year_facts_online)
        OR EXISTS (SELECT 1 FROM claim_grants WHERE year_facts)
        OR EXISTS (SELECT 1 FROM claim_invites WHERE year_facts) THEN
        RAISE EXCEPTION 'refusing to roll back: people answered whether tax facts are kept online. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE claim_forms DROP COLUMN began;
ALTER TABLE claim_year_facts DROP COLUMN began;
DELETE FROM claim_forms WHERE years IS NULL;
ALTER TABLE claim_forms ALTER COLUMN years SET NOT NULL;
DELETE FROM claim_year_facts WHERE ciphertext IS NULL;
ALTER TABLE claim_year_facts
    DROP CONSTRAINT claim_year_facts_content_check,
    ALTER COLUMN nonce SET NOT NULL,
    ALTER COLUMN ciphertext SET NOT NULL;
ALTER TABLE claim_invites DROP COLUMN year_facts;
ALTER TABLE claim_grants DROP COLUMN year_facts;
ALTER TABLE accounts DROP COLUMN year_facts_online;

DELETE FROM _sqlx_migrations WHERE version = 62;
