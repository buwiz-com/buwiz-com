-- Migration 41: what an ask to file asks for, and what the owner allowed of
-- it, form by form; and what an invite offers. Each is what the API shows as
-- `access` (migration 40): {"kind": "forms", "profile": …, "forms": […]} or
-- {"kind": "managed", "profile": true}. NULL is an ask or an invite of an app
-- that does not know forms: the whole TIN, at the role.
SET LOCAL lock_timeout = '10s';

ALTER TABLE claim_access_requests
    ADD COLUMN asked jsonb CHECK (jsonb_typeof(asked) = 'object'),
    ADD COLUMN allowed jsonb CHECK (jsonb_typeof(allowed) = 'object');
ALTER TABLE claim_invites
    ADD COLUMN offered jsonb CHECK (jsonb_typeof(offered) = 'object');
