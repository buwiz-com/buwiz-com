-- Back to migration 56. It refuses, changing nothing, once there are notes: without
-- them the release after would mail everybody a second time. Run every newer
-- migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE client_notes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM client_notes) THEN
        RAISE EXCEPTION 'refusing to roll back: firms and owners were told of their clients. Go forward instead.';
    END IF;
END
$$;

DROP TABLE client_notes;

DELETE FROM _sqlx_migrations WHERE version = 57;
