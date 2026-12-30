-- Back to migration 58. It never refuses: it forgets only up to which change each
-- owner was mailed. Run every newer migration's down file first, in reverse
-- number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

DROP TABLE change_mails;

DELETE FROM _sqlx_migrations WHERE version = 59;
