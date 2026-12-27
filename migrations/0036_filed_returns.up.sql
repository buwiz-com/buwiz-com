-- Migration 36: the filing record. One row for each send of a real TIN:
-- which return (form without its version, period, original or amended), of
-- which verified TIN, and how it stands. No amount, file name or email.
--
-- The state follows the send by itself: a trigger on `submissions` and one
-- on `tin_confirmations` change it in the transaction that changes the send
-- or stores the BIR's letter, whichever part of the server writes it.
--
-- The row belongs to the owner's TIN (`owner_claim_id`) and goes with it.
-- It does not go with the account, device, ticket or send it came from: a
-- firm that deletes its account leaves the owner's record as it is.
SET LOCAL lock_timeout = '10s';

CREATE TABLE filed_returns (
    id               uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    owner_claim_id   uuid NOT NULL REFERENCES tin_claims (id) ON DELETE CASCADE,
    -- Who sent it: the owner, or an account the owner shares the TIN with.
    filer_account_id uuid REFERENCES accounts (id) ON DELETE SET NULL,
    device_id        uuid REFERENCES devices (id) ON DELETE SET NULL,
    form_family      text NOT NULL,
    period           text NOT NULL,
    -- NULL: nobody said, and the send has not.
    amended          boolean,
    -- The yearly forms that replace one another, and the year.
    instead          text,
    instead_year     text,
    -- held: a ticket was given and nothing was sent yet; it counts until
    -- held_until. maybe: the send broke off, the BIR may have the return.
    state            text NOT NULL CHECK (state IN ('held', 'sending', 'filed', 'confirmed', 'maybe', 'not_filed')),
    held_until       timestamptz,
    -- No foreign keys: both may go before the record does.
    ticket_jti       uuid UNIQUE,
    submission_id    uuid UNIQUE,
    filed_at         timestamptz,
    created_at       timestamptz NOT NULL DEFAULT now(),
    changed_at       timestamptz NOT NULL DEFAULT now(),
    CHECK ((instead IS NULL) = (instead_year IS NULL)),
    CHECK (state <> 'held' OR held_until IS NOT NULL)
);
CREATE INDEX filed_returns_return ON filed_returns (owner_claim_id, form_family, period);
CREATE INDEX filed_returns_changed ON filed_returns (owner_claim_id, changed_at, id);

CREATE FUNCTION filed_returns_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.changed_at := clock_timestamp();
    RETURN NEW;
END
$$;
CREATE TRIGGER filed_returns_changed BEFORE UPDATE ON filed_returns
    FOR EACH ROW EXECUTE FUNCTION filed_returns_changed();

-- A send that reached no real BIR server (a dry run, a lab) leaves no record.
-- A letter is stronger than how the connection ended, so `confirmed` stays.
CREATE FUNCTION filed_returns_follow_send() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        -- A sealed return waits up to 10 minutes for its relay.
        UPDATE filed_returns SET submission_id = NEW.id,
               held_until = greatest(held_until, now() + interval '10 minutes')
        WHERE ticket_jti = NEW.ticket_jti;
    ELSIF NEW.status = 'dry_run' OR NEW.mode IN ('dry_run', 'lab') THEN
        DELETE FROM filed_returns WHERE submission_id = NEW.id;
    ELSE
        UPDATE filed_returns
        SET state = CASE NEW.status WHEN 'sending' THEN 'sending' WHEN 'sent' THEN 'filed'
                                    WHEN 'unknown' THEN 'maybe' WHEN 'ready' THEN 'held' ELSE 'not_filed' END,
            filed_at = NEW.sent_at
        WHERE submission_id = NEW.id AND state <> 'confirmed';
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER submissions_filing_record_new AFTER INSERT ON submissions
    FOR EACH ROW WHEN (NEW.ticket_jti IS NOT NULL) EXECUTE FUNCTION filed_returns_follow_send();
CREATE TRIGGER submissions_filing_record AFTER UPDATE OF status ON submissions
    FOR EACH ROW WHEN (OLD.status IS DISTINCT FROM NEW.status) EXECUTE FUNCTION filed_returns_follow_send();

CREATE FUNCTION filed_returns_follow_letter() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE filed_returns SET state = 'confirmed', filed_at = coalesce(filed_at, NEW.bir_received_at)
    WHERE ticket_jti = NEW.ticket_jti;
    RETURN NULL;
END
$$;
CREATE TRIGGER tin_confirmations_filing_record AFTER INSERT OR UPDATE OF ticket_jti ON tin_confirmations
    FOR EACH ROW WHEN (NEW.ticket_jti IS NOT NULL) EXECUTE FUNCTION filed_returns_follow_letter();
