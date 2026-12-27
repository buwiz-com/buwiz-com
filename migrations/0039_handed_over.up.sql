-- Migration 39: an account that filed a return for a TIN shared with it hands
-- the whole return over to the owner (`filing::hand_over`). It becomes a
-- saved return of the owner's (migration 37), marked `handed_over`, with the
-- filing's id as its own; the filing keeps when, so that a return the owner
-- deleted since does not come back.
SET LOCAL lock_timeout = '10s';

ALTER TABLE saved_returns ADD COLUMN handed_over boolean NOT NULL DEFAULT false;
ALTER TABLE filed_returns ADD COLUMN handed_over_at timestamptz;
