-- Migration 50: a certificate of registration that another account suggests, or
-- on a managed share adds (docs/relay-protocol.md, section 10). One that waits
-- for the owner's answer is not kept yet. A suggestion or a change of it has
-- the field 'cor' and its year.
SET LOCAL lock_timeout = '10s';

ALTER TABLE cor_certificates ADD COLUMN kept boolean NOT NULL DEFAULT true;

ALTER TABLE profile_suggestions
    ADD COLUMN certificate_id uuid REFERENCES cor_certificates (id) ON DELETE SET NULL,
    DROP CONSTRAINT profile_suggestions_check1,
    ADD CONSTRAINT profile_suggestions_check1
        CHECK ((form_family IS NOT NULL OR coalesce(field = 'cor', false)) = (year IS NOT NULL));
CREATE INDEX profile_suggestions_certificate ON profile_suggestions (certificate_id) WHERE certificate_id IS NOT NULL;

ALTER TABLE profile_changes
    DROP CONSTRAINT profile_changes_check1,
    ADD CONSTRAINT profile_changes_check1
        CHECK ((form_family IS NOT NULL OR coalesce(field = 'cor', false)) = (year IS NOT NULL));
