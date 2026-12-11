-- Retrying object-storage deletes that failed (D21: a failed object delete
-- is recorded and retried hourly until the store confirms it).
-- `document_object_retries` holds the object key of every claim document
-- whose ciphertext object may still be in the store: the trigger on
-- `claim_documents` writes it in the same transaction as the purge
-- (`AFTER UPDATE OF purged_at`, on the transition only) or the row delete
-- (`AFTER DELETE` of a row never purged — a purged row's purge already
-- recorded it), so every path and cascade is covered and a crash after
-- commit loses nothing. The immediate delete after a purge stays the fast
-- path and clears the record itself; the hourly upkeep retries what is
-- left — oldest first, failures to the back (`tried_at`, `attempts`) — and
-- drops a record only once the store confirms the object is gone (a
-- missing object counts as gone). The five rollback cleanups, whose rows
-- never land, write their failed keys here by hand.

SET LOCAL lock_timeout = '10s';

CREATE TABLE document_object_retries (
    object_key text PRIMARY KEY,
    created_at timestamptz NOT NULL DEFAULT now(),
    tried_at timestamptz,
    attempts integer NOT NULL DEFAULT 0
);

CREATE FUNCTION claim_document_object_retry() RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.object_key IS NOT NULL AND OLD.purged_at IS NULL THEN
            INSERT INTO document_object_retries (object_key) VALUES (OLD.object_key) ON CONFLICT DO NOTHING;
        END IF;
        RETURN OLD;
    END IF;
    IF NEW.purged_at IS NOT NULL AND OLD.purged_at IS NULL AND NEW.object_key IS NOT NULL THEN
        INSERT INTO document_object_retries (object_key) VALUES (NEW.object_key) ON CONFLICT DO NOTHING;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER claim_documents_object_retry
    AFTER DELETE OR UPDATE OF purged_at ON claim_documents
    FOR EACH ROW EXECUTE FUNCTION claim_document_object_retry();
