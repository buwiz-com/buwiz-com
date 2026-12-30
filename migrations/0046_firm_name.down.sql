-- Back to migration 45: the names go, and every owner reads the email as
-- before. Run every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts DROP COLUMN firm_name;

DELETE FROM _sqlx_migrations WHERE version = 46;
