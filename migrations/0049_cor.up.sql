-- Migration 49: the certificates of registration of a TIN
-- (docs/relay-protocol.md, section 10): the papers, which year uses which, and
-- the objects of the store that are left to delete.
SET LOCAL lock_timeout = '10s';

CREATE TABLE cor_certificates (
    id        uuid PRIMARY KEY,
    -- The row of the TIN's owner. Its papers go with it.
    claim_id  uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    -- Of the pages in order: the same paper sent again is the same one.
    digest    bytea NOT NULL CHECK (length(digest) = 32),
    added_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (claim_id, digest),
    UNIQUE (claim_id, id)
);

-- The papers are AES-256-GCM ciphertext, in the store (`object_key`) or, on a
-- server without one, here.
CREATE TABLE cor_pages (
    certificate_id uuid NOT NULL REFERENCES cor_certificates (id) ON DELETE CASCADE,
    page           int NOT NULL CHECK (page BETWEEN 1 AND 10),
    content_type   text NOT NULL,
    size_bytes     int NOT NULL,
    nonce          bytea NOT NULL CHECK (length(nonce) = 12),
    ciphertext     bytea,
    object_key     text UNIQUE,
    PRIMARY KEY (certificate_id, page),
    CHECK ((ciphertext IS NULL) = (object_key IS NOT NULL))
);

CREATE TABLE cor_years (
    claim_id       uuid NOT NULL,
    year           int NOT NULL,
    certificate_id uuid NOT NULL,
    PRIMARY KEY (claim_id, year),
    FOREIGN KEY (claim_id, certificate_id) REFERENCES cor_certificates (claim_id, id) ON DELETE CASCADE
);
CREATE INDEX cor_years_certificate ON cor_years (claim_id, certificate_id);

-- Objects to delete from `due_at` on: those of a page that is gone, written in
-- the transaction that removed it, and those of an upload that may not end,
-- written before it starts.
CREATE TABLE cor_object_deletes (
    object_key text PRIMARY KEY,
    due_at     timestamptz NOT NULL DEFAULT now(),
    attempts   int NOT NULL DEFAULT 0
);
CREATE INDEX cor_object_deletes_due ON cor_object_deletes (due_at);

CREATE FUNCTION cor_page_object_delete() RETURNS trigger AS $$
BEGIN
    INSERT INTO cor_object_deletes (object_key) VALUES (OLD.object_key)
        ON CONFLICT (object_key) DO UPDATE SET due_at = now();
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER cor_pages_object_delete
    AFTER DELETE ON cor_pages
    FOR EACH ROW WHEN (OLD.object_key IS NOT NULL) EXECUTE FUNCTION cor_page_object_delete();
