-- Made-up rows of every kind that the schema at 33 can hold.
\set ON_ERROR_STOP 1
INSERT INTO accounts (id, email, role, test_account) SELECT ('00000000-0000-0000-0000-00000000000'||n)::uuid, 'seed'||n||'@example.test',
  CASE n WHEN 1 THEN 'admin' WHEN 2 THEN 'support' END, n = 3 FROM generate_series(1,8) n;
UPDATE accounts SET fixed_code_hash = decode(repeat('ab',32),'hex'), fixed_code_set_by = '00000000-0000-0000-0000-000000000001', fixed_code_set_at = now(), test_account = true WHERE email = 'seed4@example.test';
UPDATE accounts SET banned_at = now(), banned_by = '00000000-0000-0000-0000-000000000001', ban_reason = 'Abuse' WHERE email = 'seed5@example.test';
-- every status, for each account
INSERT INTO tin_claims (account_id, tin_root, branch_code, registered_name, status, kind, verified_by, decided_at, removed_at, submitted_at)
SELECT a.id, lpad((300000000 + row_number() over ())::text, 9, '0'), CASE WHEN row_number() over () % 3 = 0 THEN '00001' ELSE '00000' END, 'SEED NAME', s, CASE WHEN row_number() over () % 2 = 0 THEN 'personal' ELSE 'business' END,
  CASE WHEN s IN ('approved','removed','revoked') THEN (ARRAY['staff','auto','admin','seed','unknown'])[1 + (row_number() over ())::int % 5] END,
  CASE WHEN s NOT IN ('unverified','pending') THEN now() END, CASE WHEN s IN ('removed','revoked') THEN now() END, CASE WHEN s <> 'unverified' THEN now() - interval '1 day' END
FROM accounts a, unnest(ARRAY['unverified','pending','needs_fix','approved','approved','rejected','withdrawn','removed','revoked']) s WHERE a.email LIKE 'seed%';
UPDATE tin_claims SET fix_reasons = '{blurry,tin_mismatch}', fix_note = 'Again please', sent_back_at = now() WHERE status = 'needs_fix';
UPDATE tin_claims SET paused_at = now(), pause_reason = 'Check', paused_by = '00000000-0000-0000-0000-000000000001' WHERE id = (SELECT id FROM tin_claims WHERE status = 'approved' ORDER BY id LIMIT 1);
INSERT INTO tin_claims (account_id, tin_root, branch_code, registered_name, status, kind, verified_by, decided_at) VALUES ('00000000-0000-0000-0000-000000000004','000000000','00000','TEST','approved','personal','seed',now());
-- shares: the grantee's own unverified row of an owner's TIN
INSERT INTO tin_claims (id, account_id, tin_root, branch_code, registered_name, status, kind)
SELECT gen_random_uuid(), '00000000-0000-0000-0000-000000000006', c.tin_root, c.branch_code, 'SHARED', 'unverified', c.kind FROM tin_claims c WHERE c.status = 'approved' AND c.account_id <> '00000000-0000-0000-0000-000000000006' AND c.tin_root LIKE '3%';
INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, revoked_at, left_at)
SELECT o.id, g.id, CASE WHEN row_number() over () % 2 = 0 THEN 'view' ELSE 'file' END, CASE WHEN row_number() over () % 5 = 0 THEN now() END, CASE WHEN row_number() over () % 7 = 0 THEN now() END
FROM tin_claims o JOIN tin_claims g USING (tin_root, branch_code) WHERE o.status = 'approved' AND g.registered_name = 'SHARED';
INSERT INTO claim_access_requests (claim_id, owner_claim_id, state, grant_id) SELECT grantee_claim_id, owner_claim_id, role, id FROM claim_grants;
INSERT INTO claim_access_requests (claim_id, owner_claim_id, state) SELECT DISTINCT ON (grantee_claim_id) grantee_claim_id, owner_claim_id, s FROM claim_grants, unnest(ARRAY['open']) s WHERE revoked_at IS NOT NULL;
INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role, state) SELECT owner_claim_id, decode(repeat('cd',32),'hex'), 's***@example.test', role, 'open' FROM claim_grants;
INSERT INTO grant_audit (action, owner_claim_id, grantee_claim_id, grant_id) SELECT a, owner_claim_id, grantee_claim_id, id FROM claim_grants, unnest(ARRAY['asked','answered','role_changed']) a;
INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by) SELECT account_id, tin_root, branch_code, 1, decode(repeat('01',12),'hex'), '\x00', account_id FROM tin_claims WHERE status = 'approved';
INSERT INTO claim_documents (claim_id, kind, filename, content_type, size_bytes, sha256, purged_at, object_key) SELECT id, k, 'f.png', 'image/png', 5, decode(repeat('02',32),'hex'), CASE WHEN status = 'approved' THEN now() END, 'seed/'||id||k FROM tin_claims, unnest(ARRAY['tin_id','selfie']) k WHERE status IN ('pending','approved','needs_fix');
INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, source) SELECT id, account_id, '***-***-001-00000', a, status, account_id, 'seed1@example.test', 'web' FROM tin_claims, unnest(ARRAY['paused','resumed','removed','activated']) a WHERE status = 'approved';
INSERT INTO account_audit (account_id, action, actor_id, actor_email, source, reason) SELECT id, a, id, email, 'web', 'Reason' FROM accounts, unnest(ARRAY['banned','unbanned','role_changed','test_marked','signed_out','created','fixed_code_set','deleted']) a;
-- devices, tickets, sends in every state, and confirmations
INSERT INTO oauth_clients (client_id, client_name, redirect_uris) VALUES ('seed', 'Seed', '{http://127.0.0.1/cb}');
INSERT INTO oauth_grants (id, account_id, client_id) SELECT id, id, 'seed' FROM accounts WHERE email LIKE 'seed%';
INSERT INTO devices (id, account_id, grant_id, public_key, name, platform) SELECT id, id, id, sha256(id::text::bytea), 'Seed', 'macos' FROM accounts WHERE email LIKE 'seed%';
INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email, idempotency_key, jws, expires_at)
SELECT gen_random_uuid(), c.account_id, c.account_id, c.id, '1701Qv2018', p, decode(repeat('03',32),'hex'), 'seed@example.test', gen_random_uuid()::text, 'jws', now()
FROM tin_claims c, unnest(ARRAY['2026Q1','2026Q2','2026Q3','012026','022026','2025','032026']) p WHERE c.status IN ('approved','removed') AND c.tin_root LIKE '3%';
INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, ticket_jti, device_id, sent_at, mode)
SELECT account_id, claim_id, form_type, period, 'f-'||jti||'.xml', payload_sha256, (ARRAY['ready','sending','sent','dry_run','failed','unknown','expired'])[1 + (row_number() over ())::int % 7], jti, device_id, now(), 'live' FROM tickets WHERE period <> '032026';
UPDATE tickets t SET submission_id = s.id, used_at = now() FROM submissions s WHERE s.ticket_jti = t.jti;
INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period, bir_received_at, received_at, signing_domain, size_bytes, ticket_jti)
SELECT gen_random_uuid(), claim_id, 'seed-'||jti, sha256(jti::text::bytea), '\x00', '\x00', 'c.xml', '1701Qv2018', period, now(), now(), 'bir.gov.ph', 10, jti FROM tickets WHERE period = '2026Q1';
-- the confirmation copy, letters read, a PIN reset and a phone link
INSERT INTO tin_copy_settings (claim_id, address_nonce, address_ciphertext) SELECT id, decode(repeat('01',12),'hex'), '\x00' FROM tin_claims WHERE status = 'approved' AND tin_root LIKE '3%';
INSERT INTO tin_copy_audit (claim_id, account_id, action) SELECT id, account_id, a FROM tin_claims, unnest(ARRAY['on','changed']) a WHERE status = 'approved' AND tin_root LIKE '3%';
INSERT INTO tin_mail_reads (confirmation_id, account_id) SELECT f.id, c.account_id FROM tin_confirmations f JOIN tin_claims c ON c.id = f.claim_id;
INSERT INTO tin_confirmation_signatures (signature, confirmation_id) SELECT sha256(id::text::bytea), id FROM tin_confirmations;
INSERT INTO pin_resets (account_id, device_id, grant_id, device_name, expires_at) SELECT account_id, id, grant_id, name, now() + interval '30 days' FROM devices;
INSERT INTO claim_handoffs (claim_id, account_id, grant_id, token_hash, kinds, expires_at) SELECT c.id, c.account_id, g.id, sha256(c.id::text::bytea), '{selfie}', now() + interval '30 days' FROM tin_claims c JOIN oauth_grants g ON g.account_id = c.account_id WHERE c.status = 'pending';
