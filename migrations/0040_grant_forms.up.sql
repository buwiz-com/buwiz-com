-- Migration 40: what a share allows, form by form. `access` says how the
-- share is read:
--   legacy   made before this, or by an app that does not know forms: the
--            whole TIN at `role`. Every share there is, and the default.
--   forms    the forms in `grant_forms` alone, each at its level.
--   managed  every form at the level `file`, and the tax profile.
-- `profile` is the owner's yes to reading the tax profile. `role` stays
-- what older apps read: 'file' with a form at the level `file`, or managed.
--
-- A form is its code without the version. A level includes the ones before
-- it: view, prepare, file. The lines go with the share's row.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_grants
    ADD COLUMN access text NOT NULL DEFAULT 'legacy' CHECK (access IN ('legacy', 'forms', 'managed')),
    ADD COLUMN profile boolean NOT NULL DEFAULT true,
    ADD CONSTRAINT claim_grants_profile_check CHECK (access = 'forms' OR profile),
    ADD CONSTRAINT claim_grants_managed_check CHECK (access <> 'managed' OR role = 'file');

CREATE TABLE grant_forms (
    grant_id    uuid NOT NULL REFERENCES claim_grants (id) ON DELETE CASCADE,
    form_family text NOT NULL CHECK (char_length(form_family) BETWEEN 1 AND 20),
    level       text NOT NULL CHECK (level IN ('view', 'prepare', 'file')),
    PRIMARY KEY (grant_id, form_family)
);
