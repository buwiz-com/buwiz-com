-- Back to migration 49. It refuses, changing nothing, while a suggestion or a
-- change of a certificate is there, or one that waits for an answer: the release
-- before cannot read them. Run every newer migration's down file first, in
-- reverse number order.
--
-- psql runs this file in one transaction (`psql -1`), so SET LOCAL holds
-- for it.
SET LOCAL lock_timeout = '10s';

LOCK TABLE cor_certificates, profile_suggestions, profile_changes IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM cor_certificates WHERE NOT kept)
       OR EXISTS (SELECT 1 FROM profile_suggestions WHERE field = 'cor')
       OR EXISTS (SELECT 1 FROM profile_changes WHERE field = 'cor') THEN
        RAISE EXCEPTION 'refusing to roll back: certificates were suggested or added on a share. Go forward instead.';
    END IF;
END
$$;

ALTER TABLE profile_changes
    DROP CONSTRAINT profile_changes_check1,
    ADD CONSTRAINT profile_changes_check1 CHECK ((form_family IS NULL) = (year IS NULL));
ALTER TABLE profile_suggestions
    DROP COLUMN certificate_id,
    DROP CONSTRAINT profile_suggestions_check1,
    ADD CONSTRAINT profile_suggestions_check1 CHECK ((form_family IS NULL) = (year IS NULL));
ALTER TABLE cor_certificates DROP COLUMN kept;

DELETE FROM _sqlx_migrations WHERE version = 50;
