-- Migration 34: the details of the person behind a personal TIN (name in
-- parts, suffix, gender, birth date), typed for the review of a claim.
--
-- One sealed JSON object a claim (`crypto::seal` with the document key, the
-- claim's id as associated data). They go when the claim's papers go, and
-- with the claim. Staff can send a claim back for them.
SET LOCAL lock_timeout = '10s';

CREATE TABLE claim_people (
    claim_id   uuid PRIMARY KEY REFERENCES tin_claims (id) ON DELETE CASCADE,
    nonce      bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext bytea NOT NULL,
    typed_at   timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE tin_claims ADD CONSTRAINT tin_claims_fix_reasons_person_check
    CHECK (fix_reasons <@ ARRAY['blurry', 'name_mismatch', 'wrong_document', 'tin_mismatch', 'authority_missing',
                                'person_details_missing']) NOT VALID;
ALTER TABLE tin_claims VALIDATE CONSTRAINT tin_claims_fix_reasons_person_check;
ALTER TABLE tin_claims DROP CONSTRAINT tin_claims_fix_reasons_check;
ALTER TABLE tin_claims RENAME CONSTRAINT tin_claims_fix_reasons_person_check TO tin_claims_fix_reasons_check;
