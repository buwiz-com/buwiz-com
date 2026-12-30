-- Back to migration 47. It refuses, changing nothing, while an owner has not
-- read a change of the tax profile: this table is the only word of it. Run
-- every newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE profile_changes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM profile_changes WHERE read_at IS NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: an owner has not read a change of the tax profile yet. Go forward instead.';
    END IF;
END
$$;

DROP TABLE profile_changes;

DELETE FROM _sqlx_migrations WHERE version = 48;
