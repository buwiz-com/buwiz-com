-- Migration 54: the paper of a firm's client (docs/relay-protocol.md, section
-- 10): its certificate of registration or, for a person without one, the TIN ID.
-- It is kept under the firm's own row of the TIN.
SET LOCAL lock_timeout = '10s';

ALTER TABLE cor_certificates
    ADD COLUMN paper text NOT NULL DEFAULT 'cor' CHECK (paper IN ('cor', 'tin_id'));
