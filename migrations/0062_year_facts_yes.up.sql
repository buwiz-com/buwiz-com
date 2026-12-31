-- Migration 62: a person's yes to keeping the tax facts of each year online: of the
-- account, given with returns kept online, and of a share, given where the owner shares
-- the tax profile. An invite carries it to the share it makes. Nobody said it yet.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts ADD COLUMN year_facts_online boolean NOT NULL DEFAULT false;
ALTER TABLE claim_grants ADD COLUMN year_facts boolean NOT NULL DEFAULT false;
ALTER TABLE claim_invites ADD COLUMN year_facts boolean NOT NULL DEFAULT false;
-- No share has the yes, so none has a suggestion about them.
DELETE FROM profile_suggestions WHERE field IS NOT NULL AND field <> 'cor' AND year IS NOT NULL;
-- Facts whose yes was taken back leave their version, so that a device that was away
-- never writes its old ones over newer.
ALTER TABLE claim_year_facts
    ALTER COLUMN nonce DROP NOT NULL,
    ALTER COLUMN ciphertext DROP NOT NULL,
    ADD CONSTRAINT claim_year_facts_content_check CHECK ((nonce IS NULL) = (ciphertext IS NULL));
-- And so does a list of forms that went with them.
ALTER TABLE claim_forms ALTER COLUMN years DROP NOT NULL;
-- The version of the last time that happened stays with later writes.
ALTER TABLE claim_year_facts ADD COLUMN began int NOT NULL DEFAULT 0;
ALTER TABLE claim_forms ADD COLUMN began int NOT NULL DEFAULT 0;
