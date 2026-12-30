-- Migration 46: the name an account shows to the owners it shares a TIN with,
-- beside its email (docs/relay-protocol.md, section 10). The person's own word:
-- nobody checks it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE accounts ADD COLUMN firm_name text CHECK (char_length(firm_name) BETWEEN 2 AND 80);
