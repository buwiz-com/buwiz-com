-- The BIR's confirmations, pushed by the mail server (D45, relay-protocol
-- §11): one row per accepted mail, the raw mail sealed with the document
-- key (D26), the file name, form, period and receipt minute in clear, the
-- push's delivery_id and the accepted signature's bytes each unique so
-- the same signed mail is never stored twice.
SET LOCAL lock_timeout = '10s';

CREATE TABLE tin_confirmations (
    id              uuid PRIMARY KEY,
    claim_id        uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    delivery_id     text NOT NULL UNIQUE CHECK (delivery_id ~ '^[A-Za-z0-9._:-]{1,128}$'),
    signature       bytea NOT NULL UNIQUE,  -- the accepted DKIM signature's b=, decoded (D45)
    raw_nonce       bytea NOT NULL,
    raw_ciphertext  bytea NOT NULL,         -- the mail as pushed, sealed (D26)
    file_name       text NOT NULL,          -- the first File name: line, trimmed
    form_type       text,
    period          text,
    bir_received_at timestamptz,            -- the BIR's receipt minute (D44)
    received_at     timestamptz NOT NULL,   -- when the mail server accepted it
    signing_domain  text NOT NULL,
    size_bytes      integer NOT NULL CHECK (size_bytes > 0),
    ticket_jti      uuid UNIQUE REFERENCES tickets (jti) ON DELETE SET NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    CHECK ((form_type IS NULL) = (period IS NULL)),
    CHECK (ticket_jti IS NULL OR (form_type IS NOT NULL AND bir_received_at IS NOT NULL))
);
CREATE INDEX tin_confirmations_claim ON tin_confirmations (claim_id, received_at DESC);
