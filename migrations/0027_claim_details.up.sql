-- Migration 27: encrypted details of one tax profile.
--
-- Details are keyed as a profile is: account, TIN root and branch code.
-- They are not keyed by the claim row's id, so ending and later adding the
-- same branch does not copy or lose the ciphertext by accident. There is
-- deliberately no foreign key to `tin_claims`: rows for one branch can end
-- and be added again, while the hourly upkeep deletes details once no live
-- row for the branch remains. The values are one sealed JSON object
-- (`crypto::seal` with the document key); `nonce` and `ciphertext` are not
-- readable without it. The key tuple is the associated data. `written_by`
-- is the sign-in (the OAuth grant) that wrote this version; it is not a
-- foreign key because a sign-in may be deleted while the details stay.
--
-- The details go with the account. Nothing here touches an existing table
-- or check (migration 26 belongs to the papers line of work).
SET LOCAL lock_timeout = '10s';

CREATE TABLE claim_details (
    account_id  uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    tin_root    text NOT NULL CHECK (tin_root ~ '^[0-9]{9}$'),
    branch_code text NOT NULL CHECK (branch_code ~ '^[0-9]{5}$'),
    version     int NOT NULL CHECK (version > 0),
    nonce       bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext  bytea NOT NULL,
    written_by  uuid NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, tin_root, branch_code)
);
