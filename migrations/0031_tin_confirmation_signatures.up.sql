-- Every signature D44 accepts on a stored confirmation (D45): one row per
-- decoded `b=`, unique, pointing at its confirmation, so a mail signed
-- twice is known again by either signature, even when it comes back with
-- only the one it was not stored under. A confirmation's own `signature`
-- is one of its rows; the rows go with the confirmation.
SET LOCAL lock_timeout = '10s';

CREATE TABLE tin_confirmation_signatures (
    signature       bytea PRIMARY KEY,  -- a decoded b= D44 accepted
    confirmation_id uuid NOT NULL REFERENCES tin_confirmations (id) ON DELETE CASCADE
);
CREATE INDEX tin_confirmation_signatures_confirmation ON tin_confirmation_signatures (confirmation_id);

-- The confirmations stored before this migration, each by its signature.
INSERT INTO tin_confirmation_signatures (signature, confirmation_id)
SELECT signature, id FROM tin_confirmations;
