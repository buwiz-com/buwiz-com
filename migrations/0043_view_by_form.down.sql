-- Back to migration 42: the choice of migration 38 is there again, and every
-- share shows no returns by it. Run every newer migration's down file first, in
-- reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_grants
    ADD COLUMN returns_view text NOT NULL DEFAULT 'none' CHECK (returns_view IN ('none', 'forms', 'all')),
    ADD COLUMN returns_forms text[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT claim_grants_returns_check CHECK ((returns_view = 'forms') = (cardinality(returns_forms) > 0));

DELETE FROM _sqlx_migrations WHERE version = 43;
