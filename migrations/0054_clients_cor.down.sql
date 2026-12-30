-- Back to migration 53. It refuses, changing nothing, while a client's paper is
-- kept: the release before takes any paper under a row that is not active for
-- one that is left over, and deletes it. Run every newer migration's down file
-- first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE cor_certificates IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM cor_certificates c JOIN tin_claims t ON t.id = c.claim_id
               WHERE c.paper <> 'cor' OR t.status <> 'approved') THEN
        RAISE EXCEPTION 'refusing to roll back: papers of clients are kept. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE cor_certificates DROP COLUMN paper;

DELETE FROM _sqlx_migrations WHERE version = 54;
