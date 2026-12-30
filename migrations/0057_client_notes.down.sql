-- Back to migration 56. The notes go: what they told is in the clients' lines and in
-- the history. Run every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

DROP TABLE client_notes;

DELETE FROM _sqlx_migrations WHERE version = 57;
