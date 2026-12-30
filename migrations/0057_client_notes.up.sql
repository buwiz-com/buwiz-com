-- Migration 57: what is told about a firm's clients (docs/relay-protocol.md, section
-- 10): the firm's news, and what it and the TIN's owner are mailed, each once.
SET LOCAL lock_timeout = '10s';

CREATE TABLE client_notes (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- Who is told: the firm or the TIN's owner.
    account_id uuid NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- The client's line, NULL for what is about the firm.
    managed_id uuid REFERENCES managed_tins (id) ON DELETE CASCADE,
    what       text NOT NULL CONSTRAINT client_notes_what_check
        CHECK (what IN ('claimed', 'answer_due', 'answer_late', 'cor_due', 'cor_late', 'allowed_all', 'allowed_forms',
                        'ended', 'frozen', 'lifted', 'firm_asks', 'firm_asks_due')),
    -- What the note is told once for: the client's line, the line and one activation
    -- of the TIN together, or the line of the account's history. It refers to
    -- nothing.
    about      uuid NOT NULL,
    until      timestamptz,
    at         timestamptz NOT NULL DEFAULT clock_timestamp(),
    -- NULL: a mail waits. Set too for a note that no longer holds.
    mailed_at  timestamptz,
    tries      integer NOT NULL DEFAULT 0,
    try_at     timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT client_notes_once UNIQUE (account_id, what, about)
);
CREATE INDEX client_notes_at ON client_notes (account_id, at, id);
CREATE INDEX client_notes_managed ON client_notes (managed_id);
CREATE INDEX client_notes_unmailed ON client_notes (try_at) WHERE mailed_at IS NULL;
