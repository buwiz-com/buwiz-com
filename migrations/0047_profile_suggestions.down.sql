-- Back to migration 46: suggestions that wait for an answer go with their
-- table. What an owner approved is in the owner's profile and stays. Run every
-- newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

DROP TABLE profile_suggestions;

DELETE FROM _sqlx_migrations WHERE version = 47;
