-- Back to migration 36: the table for whole returns goes. It refuses while a
-- return is kept, because for a device that was lost it may be the only copy.
-- Marks of deleted returns do not count. Run every newer migration's down
-- file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE saved_returns IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM saved_returns WHERE deleted_at IS NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: returns are kept in saved_returns';
    END IF;
END
$$;
DROP TABLE saved_returns;
ALTER TABLE accounts DROP COLUMN returns_online_at;

DELETE FROM _sqlx_migrations WHERE version = 37;
