-- Back to migration 50. It refuses, changing nothing, while a fact of a year is
-- kept, suggested or changed: the release before cannot read them. Run every
-- newer migration's down file first, in reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE claim_year_facts, profile_suggestions, profile_changes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM claim_year_facts)
       OR EXISTS (SELECT 1 FROM profile_suggestions WHERE field <> 'cor' AND year IS NOT NULL)
       OR EXISTS (SELECT 1 FROM profile_changes WHERE field <> 'cor' AND year IS NOT NULL) THEN
        RAISE EXCEPTION 'refusing to roll back: facts of a year are kept, suggested or changed. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE profile_changes
    DROP CONSTRAINT profile_changes_check1,
    ADD CONSTRAINT profile_changes_check1
        CHECK ((form_family IS NOT NULL OR coalesce(field = 'cor', false)) = (year IS NOT NULL));
ALTER TABLE profile_suggestions
    DROP COLUMN reason,
    DROP CONSTRAINT profile_suggestions_check1,
    ADD CONSTRAINT profile_suggestions_check1
        CHECK ((form_family IS NOT NULL OR coalesce(field = 'cor', false)) = (year IS NOT NULL));
DROP TABLE claim_year_facts;

DELETE FROM _sqlx_migrations WHERE version = 51;
