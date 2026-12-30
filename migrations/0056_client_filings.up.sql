-- Migration 56: what a firm filed for a client (docs/relay-protocol.md, sections
-- 5.5 and 5.6) belongs to the TIN's owner, once there is one.
SET LOCAL lock_timeout = '10s';

-- The client's line it was filed for. It refers to nothing: the record stays
-- when the line goes with the firm's account.
ALTER TABLE filed_returns ADD COLUMN managed_id uuid;

-- The account that had the TIN active when the line ended: whose answer it was.
ALTER TABLE managed_tins ADD COLUMN ended_by uuid;
