-- Migration 62: a person's yes to keeping the tax facts of each year online: of the
-- account, given with returns kept online, and of a share, given where the owner shares
-- the tax profile. An invite carries it to the share it makes. Nobody said it yet.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts ADD COLUMN year_facts_online boolean NOT NULL DEFAULT false;
ALTER TABLE claim_grants ADD COLUMN year_facts boolean NOT NULL DEFAULT false;
ALTER TABLE claim_invites ADD COLUMN year_facts boolean NOT NULL DEFAULT false;
