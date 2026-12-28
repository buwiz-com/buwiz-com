-- Back to migration 35: the filing record and what keeps it in step go. The
-- sends and the BIR's letters it was made from stay as they are, so the next
-- way up makes the record again (docs/deploy.md, Migration 36), except for
-- what the app said of a return and for sends of accounts deleted since. Run
-- every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

DROP TRIGGER tin_confirmations_filing_record ON tin_confirmations;
DROP TRIGGER submissions_filing_record ON submissions;
DROP TRIGGER submissions_filing_record_new ON submissions;
DROP FUNCTION filed_returns_follow_letter();
DROP FUNCTION filed_returns_follow_send();
DROP TABLE filed_returns;
DROP FUNCTION filed_returns_changed();

DELETE FROM _sqlx_migrations WHERE version = 36;
