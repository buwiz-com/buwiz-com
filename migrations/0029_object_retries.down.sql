SET LOCAL lock_timeout = '10s';

DROP TRIGGER claim_documents_object_retry ON claim_documents;
DROP FUNCTION claim_document_object_retry();
DROP TABLE document_object_retries;
