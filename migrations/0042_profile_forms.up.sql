-- Migration 42: the forms of a tax profile, year by year
-- (docs/relay-protocol.md, section 9).
--
-- Keyed as the profile's details are (migration 27): account, TIN root and
-- branch code, so ending and adding the same branch again loses nothing,
-- and the hourly upkeep deletes the row once no live row for the branch is
-- left. No row says that the account's apps never sent a list, which is not
-- the same as an empty one. `years` is the whole list as it is answered:
-- [{"year": 2026, "forms": ["1701Q"]}], a form by its code without the
-- version.
SET LOCAL lock_timeout = '10s';

CREATE TABLE claim_forms (
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    tin_root    text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    version     int NOT NULL CHECK (version > 0),
    years       jsonb NOT NULL CHECK (jsonb_typeof(years) = 'array'),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, tin_root, branch_code)
);
