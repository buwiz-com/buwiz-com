//! Migrations 11 to 23 on a database at migration 10 with a row in every
//! claim status, files, readings, audit lines, tickets and returns: the
//! rows survive and read as before, and going back down to 10 leaves a
//! database the release before this one starts on, every return kept.
//! Migration 13 (test TINs) goes back to 12 on its own, 14 (BIR uptime) to
//! 13, keeping its history in the archive for the way up, 15 (fixed
//! sign-in codes) to 14, 16 (account deletion) to 15, 17 (in-app
//! sign-in) to 16, and 18 (one device row per install) to 17. Migration
//! 20 (an index on devices' sign-ins) and the server's migration
//! connection ([`buwiz_cloud::migrate`]) fail, rather than wait, behind a
//! long transaction, and recover as docs/deploy.md says. Migration 21
//! (Sign in with Buwiz) goes back to 20, and fails behind a long
//! transaction and recovers too; 22 (validating 21's checks) goes back to
//! 21, runs beside open writes, and fails behind a SHARE lock and
//! recovers. Migration 23 (reserved test roots) goes back to 22, 24
//! (audit lines from the app) to 23, refusing while one exists, and 25
//! (PIN resets) to 24, refusing while any reset is recorded.
//! Each test gets its own empty database (`migrations = false`).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use buwiz_cloud::MIGRATOR;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use uuid::Uuid;

/// The migrations the release before this one embeds: 1 to 10.
fn release_10() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 10).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// The rows written at migration 10.
#[derive(Debug)]
struct Seeded {
    ana: Uuid,
    bob: Uuid,
    pending: Uuid,
    needs_fix: Uuid,
    approved: Uuid,
    rejected: Uuid,
    withdrawn: Uuid,
    removed: Uuid,
    revoked: Uuid,
    device: Uuid,
}

async fn exec(db: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(db).await.unwrap_or_else(|error| panic!("{error}: {sql}"));
}

async fn id(db: &PgPool, sql: &str) -> Uuid {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap_or_else(|error| panic!("{error}: {sql}"))
}

/// Accounts, a claim in each of the seven statuses migration 10 knows, the
/// files and readings of the open ones, audit lines, an app sign-in with a
/// device, a ticket and a sent return on the active TIN, and a v1 return
/// waiting to be sent.
async fn seed_at_10(db: &PgPool) -> Seeded {
    let ana = id(db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let bob = id(db, "INSERT INTO accounts (email) VALUES ('bob@example.test') RETURNING id").await;
    let staff = id(db, "INSERT INTO accounts (email) VALUES ('staff@example.test') RETURNING id").await;
    let claim = |root: &str, status: &str, extra_columns: &str, extra_values: &str, account: Uuid| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status{extra_columns})
             VALUES ('{account}', 'personal', '{root}', '00000', 'SYNTHETIC TAXPAYER', '{status}'{extra_values})
             RETURNING id"
        )
    };
    let pending = id(db, &claim("000123451", "pending", "", "", ana)).await;
    let needs_fix = id(
        db,
        &claim(
            "000123452",
            "needs_fix",
            ", fix_reasons, fix_note, sent_back_at, sent_back_by",
            &format!(", ARRAY['blurry'], 'Retake it in daylight.', now(), '{staff}'"),
            ana,
        ),
    )
    .await;
    let approved = id(
        db,
        &claim(
            "000123453",
            "approved",
            ", decided_at, decided_by",
            &format!(", now() - interval '3 days', '{staff}'"),
            ana,
        ),
    )
    .await;
    let rejected = id(
        db,
        &claim(
            "000123454",
            "rejected",
            ", decided_at, decided_by, decision_note",
            &format!(", now(), '{staff}', 'Another account owns it.'"),
            bob,
        ),
    )
    .await;
    let withdrawn = id(db, &claim("000123455", "withdrawn", ", decided_at", ", now()", bob)).await;
    let removed = id(
        db,
        &claim(
            "000123456",
            "removed",
            ", decided_at, decided_by, removed_at, removed_by",
            &format!(", now() - interval '9 days', '{staff}', now(), '{bob}'"),
            bob,
        ),
    )
    .await;
    let revoked = id(
        db,
        &claim(
            "000123457",
            "revoked",
            ", decided_at, decided_by, removed_at, removed_by, removal_note",
            &format!(", now() - interval '9 days', '{staff}', now(), '{staff}', 'Ended by staff.'"),
            bob,
        ),
    )
    .await;

    // Files of the open claims, one of them read; a purged file of the
    // decided one.
    for (claim, kind) in [(pending, "tin_id"), (pending, "selfie"), (needs_fix, "tin_id")] {
        exec(
            db,
            &format!(
                "INSERT INTO claim_documents (claim_id, kind, filename, content_type, size_bytes, sha256, nonce, ciphertext)
                 VALUES ('{claim}', '{kind}', '{kind}.png', 'image/png', 5, decode('00', 'hex'), decode('01', 'hex'), decode('02', 'hex'))"
            ),
        )
        .await;
    }
    exec(
        db,
        &format!(
            "INSERT INTO claim_documents (claim_id, kind, filename, content_type, size_bytes, sha256, purged_at)
             VALUES ('{approved}', 'tin_id', 'card.png', 'image/png', 5, decode('00', 'hex'), now())"
        ),
    )
    .await;
    exec(
        db,
        &format!(
            "INSERT INTO document_readings (id, document_id, status, engine, fields, confidence, tin_match, name_match, read_at)
             SELECT gen_random_uuid(), id, 'read', 'paddle', '{{\"tin\":\"000123451\"}}', '{{\"tin\":0.97}}', 'match', 'partial', now()
             FROM claim_documents WHERE claim_id = '{pending}' AND kind = 'tin_id'"
        ),
    )
    .await;
    exec(
        db,
        &format!(
            "INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, document_kind, actor_id, actor_email, reason)
             VALUES ('{pending}', '{ana}', '***-***-451-00000', 'file_replaced', 'pending', 'tin_id', '{ana}', 'ana@example.test', NULL),
                    ('{revoked}', '{bob}', '***-***-457-00000', 'revoked', 'approved', NULL, '{staff}', 'staff@example.test', 'Ended by staff.'),
                    ('{}', '{bob}', '***-***-458-00000', 'deleted', 'pending', NULL, '{bob}', 'bob@example.test', NULL)",
            Uuid::new_v4()
        ),
    )
    .await;

    // The active TIN's sign-in, device, ticket, sent return and a v1 return
    // still waiting.
    let grant = id(
        db,
        &format!("INSERT INTO oauth_grants (account_id, client_id) VALUES ('{ana}', 'buwiz-desktop') RETURNING id"),
    )
    .await;
    let device = id(
        db,
        &format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name)
             VALUES ('{ana}', '{grant}', decode(repeat('ab', 32), 'hex'), 'Ana''s Mac') RETURNING id"
        ),
    )
    .await;
    let jti = Uuid::new_v4();
    let sent = id(
        db,
        &format!(
            "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, mode,
                 receipt_jws, sent_at, purged_at, ticket_jti, device_id)
             VALUES ('{ana}', '{approved}', '1701Qv2018', '2026Q1', '00012345300000-1701Qv2018-2026Q1#ana@example.test#.xml',
                 decode('aa', 'hex'), 'sent', 'live', 'head.body.sig', now(), now(), '{jti}', '{device}')
             RETURNING id"
        ),
    )
    .await;
    exec(
        db,
        &format!(
            "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
                 idempotency_key, jws, expires_at, submission_id, used_at)
             VALUES ('{jti}', '{ana}', '{device}', '{approved}', '1701Qv2018', '2026Q1', decode('aa', 'hex'),
                 'ana@example.test', 'k1', 'h.c.s', now() + interval '5 minutes', '{sent}', now())"
        ),
    )
    .await;
    exec(
        db,
        &format!(
            "INSERT INTO submissions (account_id, claim_id, idempotency_key, form_type, period, filename, xml_sha256,
                 xml_nonce, xml_ciphertext, status)
             VALUES ('{ana}', '{approved}', 'v1-k', '1601Cv2018', '062026', '00012345300000-1601Cv2018-062026#ana@example.test#.xml',
                 decode('bb', 'hex'), decode('01', 'hex'), decode('02', 'hex'), 'ready')"
        ),
    )
    .await;
    // A return sent before the TIN was removed stays with that claim.
    exec(
        db,
        &format!(
            "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, sent_at)
             VALUES ('{bob}', '{removed}', '1701Qv2018', '2025Q4', '00012345600000-1701Qv2018-2025Q4#bob@example.test#.xml',
                 decode('cc', 'hex'), 'sent', now())"
        ),
    )
    .await;
    Seeded { ana, bob, pending, needs_fix, approved, rejected, withdrawn, removed, revoked, device }
}

/// Every table, column, constraint, index, trigger and function of the
/// public schema, one line each.
async fn schema(db: &PgPool) -> BTreeSet<String> {
    let mut lines: Vec<String> = sqlx::query_scalar(
        "SELECT format('column %s.%s %s null=%s default=%s', table_name, column_name, data_type, is_nullable,
                       coalesce(column_default, '-'))
         FROM information_schema.columns WHERE table_schema = 'public'",
    )
    .fetch_all(db)
    .await
    .unwrap();
    for sql in [
        "SELECT format('constraint %s %s %s', c.conrelid::regclass, c.conname, pg_get_constraintdef(c.oid))
         FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace WHERE n.nspname = 'public'",
        "SELECT format('index %s', indexdef) FROM pg_indexes WHERE schemaname = 'public'",
        "SELECT format('trigger %s', pg_get_triggerdef(t.oid)) FROM pg_trigger t
         JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND NOT t.tgisinternal",
        "SELECT format('function %s %s', p.proname, md5(p.prosrc)) FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'public'",
    ] {
        lines.extend(sqlx::query_scalar::<_, String>(sql).fetch_all(db).await.unwrap());
    }
    lines.into_iter().collect()
}

/// The tables whose rows must outlive both directions.
const TABLES: &[&str] = &[
    "accounts",
    "tin_claims",
    "claim_documents",
    "document_readings",
    "claim_audit",
    "oauth_grants",
    "devices",
    "tickets",
    "submissions",
];

/// Each table's rows by id (the primary key's text), as JSON objects.
async fn rows(db: &PgPool) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut all = BTreeMap::new();
    for table in TABLES {
        let key = if *table == "tickets" { "jti" } else { "id" };
        let rows: Vec<(String, Value)> =
            sqlx::query_as(&format!("SELECT {key}::text, to_jsonb(t) FROM {table} t")).fetch_all(db).await.unwrap();
        all.insert((*table).to_owned(), rows.into_iter().collect());
    }
    all
}

/// `rows` with only the columns migration 10 had.
fn only_columns_at_10(
    rows: &BTreeMap<String, BTreeMap<String, Value>>,
    at_10: &BTreeMap<String, BTreeMap<String, Value>>,
) -> BTreeMap<String, BTreeMap<String, Value>> {
    rows.iter()
        .map(|(table, rows)| {
            let columns: BTreeSet<&String> =
                at_10[table].values().next().map(|row| row.as_object().unwrap().keys().collect()).unwrap_or_default();
            let rows = rows
                .iter()
                .map(|(id, row)| {
                    let mut row = row.as_object().unwrap().clone();
                    row.retain(|column, _| columns.contains(column));
                    (id.clone(), Value::Object(row))
                })
                .collect();
            (table.clone(), rows)
        })
        .collect()
}

async fn versions(db: &PgPool) -> Vec<i64> {
    sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version").fetch_all(db).await.unwrap()
}

/// Every migration this build embeds, oldest first. A branch may carry a
/// newer migration without the ones numbered before it.
fn embedded() -> Vec<i64> {
    let mut versions: Vec<i64> = MIGRATOR
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .map(|migration| migration.version)
        .collect();
    versions.sort_unstable();
    versions
}

/// The migrations this build embeds, up to `version`.
fn embedded_through(version: i64) -> Vec<i64> {
    embedded().into_iter().filter(|embedded| *embedded <= version).collect()
}

/// Migrations land in number order: this build embeds 1 with no gap and
/// no duplicate.
#[test]
fn migrations_are_numbered_without_a_gap() {
    let versions = embedded();
    let newest = versions.last().copied().unwrap_or(0);
    assert_eq!(versions, (1..=newest).collect::<Vec<_>>());
}

/// Takes back, as sqlx does, every migration this build embeds above 25,
/// so that down files run by hand can start at 25.
async fn back_to_25(db: &PgPool) {
    MIGRATOR.undo(db, 25).await.unwrap();
}

/// `sql` breaks a NOT NULL column: a writer must name the value itself.
async fn fails_not_null(db: &PgPool, sql: &str) {
    match sqlx::raw_sql(sql).execute(db).await {
        Err(sqlx::Error::Database(error)) => assert_eq!(error.code().as_deref(), Some("23502"), "{sql}: {error}"),
        other => panic!("{sql} should break a NOT NULL column: {other:?}"),
    }
}

async fn fails_with(db: &PgPool, sql: &str, constraint: &str) {
    match sqlx::raw_sql(sql).execute(db).await {
        Err(sqlx::Error::Database(error)) => assert_eq!(error.constraint(), Some(constraint), "{sql}"),
        other => panic!("{sql} should break {constraint}: {other:?}"),
    }
}

#[sqlx::test(migrations = false)]
async fn rows_from_migration_10_survive(db: PgPool) {
    release_10().run(&db).await.unwrap();
    let seeded = seed_at_10(&db).await;
    let before = rows(&db).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let after = rows(&db).await;
    assert_eq!(only_columns_at_10(&after, &before), before, "no row or old column changed");

    // Every claim came with papers, and every TIN that was ever active was
    // made active by staff.
    let claims: Vec<(Uuid, String, Option<String>, bool, bool)> = sqlx::query_as(
        "SELECT id, status, verified_by, submitted_at = created_at, paused_at IS NULL AND auto_check IS NULL
         FROM tin_claims",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(claims.len(), 7);
    for (claim, status, verified_by, submitted_then, untouched) in &claims {
        let expected = matches!(status.as_str(), "approved" | "removed" | "revoked").then(|| "staff".to_owned());
        assert_eq!(verified_by, &expected, "{status} {claim}");
        assert!(*submitted_then && *untouched, "{status}");
    }
    let statuses: BTreeSet<&str> = claims.iter().map(|claim| claim.1.as_str()).collect();
    assert_eq!(
        statuses,
        BTreeSet::from(["pending", "needs_fix", "approved", "rejected", "withdrawn", "removed", "revoked"])
    );
    let accounts: Vec<(Option<String>, bool, Option<String>)> =
        sqlx::query_as("SELECT role, test_account, ban_reason FROM accounts").fetch_all(&db).await.unwrap();
    assert!(accounts.iter().all(|account| *account == (None, false, None)), "{accounts:?}");
    let sources: Vec<String> = sqlx::query_scalar("SELECT source FROM claim_audit").fetch_all(&db).await.unwrap();
    assert_eq!(sources, ["web", "web", "web"]);
    // Lines from before name no claim kind; new ones name a known one.
    let kinds: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_audit WHERE claim_kind IS NOT NULL")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kinds, 0);
    fails_with(
        &db,
        &format!("UPDATE claim_audit SET claim_kind = 'shop' WHERE account_id = '{}'", seeded.ana),
        "claim_audit_claim_kind_check",
    )
    .await;

    let indexes: BTreeSet<String> =
        sqlx::query_scalar("SELECT indexname::text FROM pg_indexes WHERE tablename = 'tin_claims'")
            .fetch_all(&db)
            .await
            .unwrap()
            .into_iter()
            .collect();
    for index in ["tin_claims_one_owner", "tin_claims_one_live", "tin_claims_tin"] {
        assert!(indexes.contains(index), "{index}: {indexes:?}");
    }
    assert!(!indexes.contains("tin_claims_one_open"));

    // What the new checks hold from now on.
    let (ana, bob) = (seeded.ana, seeded.bob);
    let insert = |account: Uuid, root: &str, status: &str, extra_columns: &str, extra_values: &str| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status{extra_columns})
             VALUES ('{account}', 'personal', '{root}', '00000', 'SYNTHETIC TAXPAYER', '{status}'{extra_values})"
        )
    };
    fails_with(&db, &insert(bob, "000123460", "approved", "", ""), "tin_claims_decided_check").await;
    fails_with(&db, &insert(bob, "000123460", "approved", ", decided_at", ", now()"), "tin_claims_verified_check")
        .await;
    fails_with(&db, &insert(bob, "000123460", "unverified", ", submitted_at", ", now()"), "tin_claims_submitted_check")
        .await;
    fails_with(
        &db,
        &insert(bob, "000123460", "pending", ", paused_at, pause_reason", ", now(), 'x'"),
        "tin_claims_paused_check",
    )
    .await;
    fails_with(
        &db,
        &format!("UPDATE tin_claims SET paused_at = now() WHERE id = '{}'", seeded.approved),
        "tin_claims_paused_check",
    )
    .await;
    fails_with(
        &db,
        &format!("UPDATE tin_claims SET auto_confirmed_at = now() WHERE id = '{}'", seeded.approved),
        "tin_claims_auto_confirmed_check",
    )
    .await;
    // A pause names who paused it and why: a staff member, or Buwiz itself
    // for an automatic activation nobody confirmed. A blank reason is none.
    fails_with(
        &db,
        &format!(
            "UPDATE tin_claims SET paused_at = now(), pause_reason = 'Checking.' WHERE id = '{}'",
            seeded.approved
        ),
        "tin_claims_paused_check",
    )
    .await;
    fails_with(
        &db,
        &format!(
            "UPDATE tin_claims SET paused_at = now(), paused_by = '{bob}', pause_reason = '  ' WHERE id = '{}'",
            seeded.approved
        ),
        "tin_claims_paused_check",
    )
    .await;
    fails_with(
        &db,
        &format!("UPDATE tin_claims SET pause_reason = 'Checking.' WHERE id = '{}'", seeded.approved),
        "tin_claims_paused_check",
    )
    .await;
    // Tabs, newlines and Unicode spaces are blank too, as the code's `trim`
    // sees them.
    for blank in [r"E'\t\n'", r"E'\r\u00a0\u3000 '"] {
        fails_with(
            &db,
            &format!(
                "UPDATE tin_claims SET paused_at = now(), paused_by = '{bob}', pause_reason = {blank} WHERE id = '{}'",
                seeded.approved
            ),
            "tin_claims_paused_check",
        )
        .await;
        fails_with(
            &db,
            &format!(
                "UPDATE accounts SET banned_at = now(), banned_by = '{ana}', ban_reason = {blank} WHERE id = '{bob}'"
            ),
            "accounts_ban_check",
        )
        .await;
    }
    let auto = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by,
                 paused_at, pause_reason)
             VALUES ('{bob}', 'personal', '000123463', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), 'auto',
                 now(), 'Not confirmed by a person within 30 days.') RETURNING id"
        ),
    )
    .await;
    fails_with(
        &db,
        &format!("UPDATE tin_claims SET auto_confirmed_at = now(), auto_confirmed_by = '{ana}' WHERE id = '{auto}'"),
        "tin_claims_paused_check",
    )
    .await;
    exec(&db, &format!("DELETE FROM tin_claims WHERE id = '{auto}'")).await;
    fails_with(&db, &insert(bob, "000123460", "paused", "", ""), "tin_claims_status_check").await;
    // Ana's open claim on a TIN is her one live row for it, as is her
    // active one.
    fails_with(&db, &insert(ana, "000123451", "unverified", "", ""), "tin_claims_one_live").await;
    fails_with(&db, &insert(ana, "000123453", "unverified", "", ""), "tin_claims_one_live").await;
    // Anyone else may add ana's active TIN without papers; only one owns it.
    exec(&db, &insert(bob, "000123453", "unverified", "", "")).await;
    let carl = id(&db, "INSERT INTO accounts (email) VALUES ('carl@example.test') RETURNING id").await;
    exec(&db, &insert(carl, "000123453", "unverified", "", "")).await;
    let dan = id(&db, "INSERT INTO accounts (email) VALUES ('dan@example.test') RETURNING id").await;
    fails_with(
        &db,
        &insert(dan, "000123453", "approved", ", decided_at, verified_by", ", now(), 'admin'"),
        "tin_claims_one_owner",
    )
    .await;
    fails_with(
        &db,
        &insert(bob, "000123459", "approved", ", decided_at, verified_by", ", now(), 'anyone'"),
        "tin_claims_verified_by_check",
    )
    .await;
    exec(
        &db,
        &format!(
            "UPDATE tin_claims SET paused_at = now(), paused_by = '{bob}', pause_reason = 'Checking a complaint.'
             WHERE id = '{}'",
            seeded.approved
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source)
             VALUES ('{}', '{ana}', '***-***-453-00000', 'paused', 'approved', '{bob}', 'bob@example.test', 'Checking.', 'web')",
            seeded.approved
        ),
    )
    .await;
    fails_with(&db, &format!("UPDATE accounts SET banned_at = now() WHERE id = '{bob}'"), "accounts_ban_check").await;
    fails_with(
        &db,
        &format!("UPDATE accounts SET banned_at = now(), ban_reason = 'Abuse.' WHERE id = '{bob}'"),
        "accounts_ban_check",
    )
    .await;
    fails_with(
        &db,
        &format!("UPDATE accounts SET banned_at = now(), banned_by = '{ana}', ban_reason = ' ' WHERE id = '{bob}'"),
        "accounts_ban_check",
    )
    .await;
    // Every audit writer says where its line came from.
    fails_not_null(
        &db,
        &format!(
            "INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email)
             VALUES ('{}', '{ana}', '***-***-453-00000', 'paused', 'approved', '{bob}', 'bob@example.test')",
            seeded.approved
        ),
    )
    .await;
    fails_not_null(
        &db,
        &format!(
            "INSERT INTO account_audit (account_id, action, actor_id, actor_email)
             VALUES ('{bob}', 'banned', '{ana}', 'ana@example.test')"
        ),
    )
    .await;
    fails_with(&db, &format!("UPDATE accounts SET role = 'owner' WHERE id = '{bob}'"), "accounts_role_check").await;
    exec(
        &db,
        &format!(
            "UPDATE accounts SET role = 'support', test_account = true WHERE id = '{bob}';
             INSERT INTO account_audit (account_id, action, old_value, new_value, actor_id, actor_email, source, reason)
             VALUES ('{bob}', 'role_changed', NULL, 'support', '{ana}', 'ana@example.test', 'web', 'Helps with the queue.');
             INSERT INTO seed_runs (id, actor_id, actor_email, os_user, host_name, target, file_sha256, plan_digest, summary)
             VALUES (gen_random_uuid(), '{ana}', 'ana@example.test', 'ops', 'box', 'db:5432/buwiz', decode('00', 'hex'), 'd', '{{}}')"
        ),
    )
    .await;
}

#[sqlx::test(migrations = false)]
async fn going_back_to_migration_10_keeps_every_return(db: PgPool) {
    let old = release_10();
    old.run(&db).await.unwrap();
    let seeded = seed_at_10(&db).await;
    let schema_10 = schema(&db).await;
    let rows_10 = rows(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_ne!(schema(&db).await, schema_10);

    // What happens on the new release before someone rolls it back: a TIN
    // added without papers by ana, and by bob on ana's active TIN; ana's
    // TIN paused and its line in the audit; an admin activating one of
    // bob's TINs without papers; a return sent meanwhile; a role, a ban, an
    // account audit line and a seed run.
    let (ana, bob) = (seeded.ana, seeded.bob);
    exec(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ('{ana}', 'personal', '000123461', '00000', 'SYNTHETIC TAXPAYER', 'unverified'),
                    ('{bob}', 'personal', '000123453', '00000', 'SYNTHETIC TAXPAYER', 'unverified');
             UPDATE tin_claims SET paused_at = now(), paused_by = '{bob}', pause_reason = 'Checking.' WHERE id = '{approved}';
             INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source)
             VALUES ('{approved}', '{ana}', '***-***-453-00000', 'paused', 'approved', '{bob}', 'bob@example.test', 'Checking.', 'web');
             UPDATE accounts SET role = 'admin', test_account = true WHERE id = '{bob}';
             UPDATE accounts SET banned_at = now(), banned_by = '{bob}', ban_reason = 'Abuse.' WHERE id = '{ana}';
             INSERT INTO account_audit (account_id, action, actor_id, actor_email, source, reason)
             VALUES ('{ana}', 'banned', '{bob}', 'bob@example.test', 'web', 'Abuse.');
             INSERT INTO seed_runs (id, actor_id, actor_email, os_user, host_name, target, file_sha256, plan_digest, summary)
             VALUES (gen_random_uuid(), '{bob}', 'bob@example.test', 'ops', 'box', 'db:5432/buwiz', decode('00', 'hex'), 'd', '{{}}')",
            approved = seeded.approved
        ),
    )
    .await;
    let activated = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, decided_by,
                 verified_by)
             VALUES ('{bob}', 'personal', '000123462', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), '{bob}', 'admin')
             RETURNING id"
        ),
    )
    .await;
    // An automatic activation a person confirmed: no reviewer named.
    let confirmed_auto = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by,
                 auto_confirmed_at, auto_confirmed_by)
             VALUES ('{bob}', 'personal', '000123466', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), 'auto', now(), '{ana}')
             RETURNING id"
        ),
    )
    .await;
    // The seed tool names who ran it as the reviewer.
    let seeded_tin = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, decided_by,
                 verified_by)
             VALUES ('{bob}', 'personal', '000123464', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), '{bob}', 'seed')
             RETURNING id"
        ),
    )
    .await;
    let sent_meanwhile = id(
        &db,
        &format!(
            "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, sent_at)
             VALUES ('{bob}', '{activated}', '1701Qv2018', '2026Q2', '00012346200000-1701Qv2018-2026Q2#bob@example.test#.xml',
                 decode('dd', 'hex'), 'sent', now()) RETURNING id"
        ),
    )
    .await;

    // Review decisions and an activation without papers have audit lines
    // of their own.
    exec(
        &db,
        &format!(
            "INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source)
             VALUES ('{activated}', '{bob}', '***-***-462-00000', 'activated', 'unverified', '{bob}', 'bob@example.test', 'Known to us.', 'web'),
                    ('{pending}', '{ana}', '***-***-451-00000', 'approved', 'pending', '{bob}', 'bob@example.test', NULL, 'web'),
                    ('{pending}', '{ana}', '***-***-451-00000', 'rejected', 'pending', '{bob}', 'bob@example.test', 'No.', 'web'),
                    ('{pending}', '{ana}', '***-***-451-00000', 'sent_back', 'pending', '{bob}', 'bob@example.test', NULL, 'web'),
                    ('{seeded_tin}', '{bob}', '***-***-464-00000', 'created', 'new', '{bob}', 'bob@example.test', 'seed run', 'seed')",
            pending = seeded.pending
        ),
    )
    .await;

    // 13 goes back on its own, and stays back: from 13 the rollback is step
    // by step. Each refusal below leaves the database at 12, which the
    // release before test TINs runs on.
    MIGRATOR.undo(&db, 12).await.unwrap();
    assert_eq!(versions(&db).await, (1..=12).collect::<Vec<_>>());

    // From 12, a rollback goes all the way to 10 or changes nothing. 0012's
    // down file refuses first for every reason 0011's would, so each
    // refusal leaves the database at 12 with nothing dropped.
    let untouched = at_12(&db).await;
    let refuses = |words: &'static str| {
        let db = db.clone();
        let untouched = untouched.clone();
        async move {
            let refused = MIGRATOR.undo(&db, 10).await.unwrap_err().to_string();
            assert!(refused.contains(words), "{refused}");
            assert_eq!(at_12(&db).await, untouched, "{words}");
        }
    };
    refuses("account(s) are banned").await;
    exec(&db, "UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL").await;
    refuses("TIN(s) are paused").await;
    let paused: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE paused_at IS NOT NULL").fetch_one(&db).await.unwrap();
    assert_eq!(paused, 1);
    exec(&db, "UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL").await;
    let unverified = id(&db, "SELECT id FROM tin_claims WHERE status = 'unverified' LIMIT 1").await;
    exec(
        &db,
        &format!(
            "INSERT INTO claim_documents (claim_id, kind, filename, content_type, size_bytes, sha256, nonce, ciphertext)
             VALUES ('{unverified}', 'tin_id', 'tin.png', 'image/png', 5, decode('00', 'hex'), decode('01', 'hex'), decode('02', 'hex'))"
        ),
    )
    .await;
    refuses("TINs saved without papers have files").await;
    exec(&db, &format!("DELETE FROM claim_documents WHERE claim_id = '{unverified}'")).await;
    let auto = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{bob}', 'personal', '000123465', '00000', 'SYNTHETIC TAXPAYER', 'removed', now(), 'auto') RETURNING id"
        ),
    )
    .await;
    refuses("Confirm each on the \"Activated automatically\" tab first, revoked and removed ones too").await;
    exec(&db, &format!("DELETE FROM tin_claims WHERE id = '{auto}'")).await;
    // Bob is an Admin by stored role: the release before this one would
    // not know him.
    refuses("have a stored staff role").await;
    // Run by hand, each down file refuses a pause on its own too.
    for (down, words) in [
        (include_str!("../migrations/0012_staff_roles.down.sql"), "TIN(s) are paused"),
        (include_str!("../migrations/0011_tin_states.down.sql"), "TIN(s) are paused"),
    ] {
        exec(&db, "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'Again.' WHERE id = (SELECT id FROM tin_claims WHERE status = 'approved' AND paused_at IS NULL LIMIT 1)").await;
        let mut tx = db.begin().await.unwrap();
        let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err().to_string();
        assert!(refused.contains(words), "{refused}");
        drop(tx);
        exec(&db, "UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL").await;
    }
    assert_eq!(at_12(&db).await, untouched);
    exec(&db, "UPDATE accounts SET role = NULL").await;

    // Back to 10 the way sqlx reverts, then the release before this one
    // starts on it. The audit lines 10 cannot hold, the account history
    // and the seed runs are kept in `rollback_archive`.
    MIGRATOR.undo(&db, 10).await.unwrap();
    assert_rolled_back(
        &db,
        &old,
        &schema_10,
        &rows_10,
        &[activated, seeded_tin, confirmed_auto],
        sent_meanwhile,
        &seeded,
    )
    .await;
    assert_eq!(
        archived(&db, "claim_audit", "action").await,
        ["activated", "approved", "created", "paused", "rejected", "sent_back"]
    );
    assert_eq!(archived(&db, "account_audit", "action").await, ["banned"]);
    assert_eq!(archived(&db, "seed_runs", "actor_email").await, ["bob@example.test"]);
    let reason: Option<String> =
        sqlx::query_scalar("SELECT reason FROM rollback_archive.claim_audit WHERE action = 'activated'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("Known to us."));

    // The new release can come back on it, and the down files also work run
    // by hand (as psql runs them), newest first.
    MIGRATOR.run(&db).await.unwrap();
    let verified_by = |claim: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>("SELECT verified_by FROM tin_claims WHERE id = $1")
                .bind(claim)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    // How each became active was lost with the rollback. A TIN that names
    // a reviewer (the admin who activated it, the seed's `--as`) counts as
    // staff's; one that does not (a confirmed automatic one) is not on
    // record.
    assert_eq!(verified_by(activated).await.as_deref(), Some("staff"));
    assert_eq!(verified_by(confirmed_auto).await.as_deref(), Some("unknown"));
    assert_eq!(verified_by(seeded_tin).await.as_deref(), Some("staff"));
    assert_eq!(verified_by(seeded.approved).await.as_deref(), Some("staff"));
    assert_eq!(verified_by(seeded.revoked).await.as_deref(), Some("staff"));
    // A stored role again: by hand, the operator drops it on purpose.
    exec(
        &db,
        &format!(
            "UPDATE accounts SET role = 'admin' WHERE id = '{bob}';
             INSERT INTO seed_runs (id, actor_id, actor_email, os_user, host_name, target, file_sha256, plan_digest, summary)
             VALUES (gen_random_uuid(), '{bob}', 'bob@example.test', 'ops', 'box', 'db:5432/buwiz', decode('01', 'hex'), 'd', '{{}}')"
        ),
    )
    .await;
    back_to_25(&db).await;
    for (down, set) in [
        (include_str!("../migrations/0025_pin_resets.down.sql"), ""),
        (include_str!("../migrations/0024_app_audit_source.down.sql"), ""),
        (include_str!("../migrations/0023_test_roots.down.sql"), ""),
        (include_str!("../migrations/0022_app_authorize_validate.down.sql"), ""),
        (include_str!("../migrations/0021_app_authorize.down.sql"), ""),
        (include_str!("../migrations/0020_devices_grant_index.down.sql"), ""),
        (include_str!("../migrations/0019_device_install_index.down.sql"), ""),
        (include_str!("../migrations/0018_device_installs.down.sql"), ""),
        (include_str!("../migrations/0017_app_sign_ins.down.sql"), ""),
        (include_str!("../migrations/0016_account_deletion.down.sql"), ""),
        (include_str!("../migrations/0015_fixed_codes.down.sql"), ""),
        (include_str!("../migrations/0014_bir_uptime.down.sql"), ""),
        (include_str!("../migrations/0013_test_tins.down.sql"), ""),
        (include_str!("../migrations/0012_staff_roles.down.sql"), "SET LOCAL buwiz.rollback_drop_roles = 'yes'"),
        (include_str!("../migrations/0011_tin_states.down.sql"), ""),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(set).execute(&mut *tx).await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_rolled_back(
        &db,
        &old,
        &schema_10,
        &rows_10,
        &[activated, seeded_tin, confirmed_auto],
        sent_meanwhile,
        &seeded,
    )
    .await;
    // A second rollback adds to the archive.
    assert_eq!(archived(&db, "seed_runs", "actor_email").await, ["bob@example.test", "bob@example.test"]);
}

/// What a refused rollback must leave as it was: the versions, the roles,
/// the test labels, the account history, the seed runs and the audit
/// lines.
async fn at_12(db: &PgPool) -> (Vec<i64>, i64, i64, i64, i64, i64) {
    let count = |sql: &'static str| {
        let db = db.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&db).await.unwrap() }
    };
    (
        versions(db).await,
        count("SELECT count(*) FROM accounts WHERE role IS NOT NULL").await,
        count("SELECT count(*) FROM accounts WHERE test_account").await,
        count("SELECT count(*) FROM account_audit").await,
        count("SELECT count(*) FROM seed_runs").await,
        count("SELECT count(*) FROM claim_audit").await,
    )
}

/// One column of a `rollback_archive` table, sorted.
async fn archived(db: &PgPool, table: &str, column: &str) -> Vec<String> {
    sqlx::query_scalar(&format!("SELECT {column}::text FROM rollback_archive.{table} ORDER BY 1"))
        .fetch_all(db)
        .await
        .unwrap()
}

/// 0012's down file makes 0011's checks word for word, so a rollback never
/// stops between the two.
#[test]
fn the_newer_down_file_makes_every_check_of_the_older_one() {
    let older = include_str!("../migrations/0011_tin_states.down.sql");
    let start = older.find("-- BEGIN checks of 0011").unwrap();
    let end = older.find("-- END checks of 0011").unwrap();
    let checks = &older[start..end];
    assert!(checks.contains("RAISE EXCEPTION"));
    assert!(include_str!("../migrations/0012_staff_roles.down.sql").contains(checks));
}

/// The database reads as at migration 10 plus what the new release added
/// that the old one can hold, and the old release's migrator accepts it.
async fn assert_rolled_back(
    db: &PgPool,
    old: &Migrator,
    schema_10: &BTreeSet<String>,
    rows_10: &BTreeMap<String, BTreeMap<String, Value>>,
    activated: &[Uuid],
    sent_meanwhile: Uuid,
    seeded: &Seeded,
) {
    assert_eq!(versions(db).await, (1..=10).collect::<Vec<_>>());
    let schema = schema(db).await;
    assert_eq!(
        schema.symmetric_difference(schema_10).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "the schema is migration 10's"
    );
    // What the release before this one does when it starts.
    old.run(db).await.unwrap();

    let mut rows = rows(db).await;
    // The TIN an admin activated and the return sent for it stay; nothing
    // the new release added can be told apart from what the old one writes.
    for claim in activated {
        let claim = *claim;
        let activated_row = rows.get_mut("tin_claims").unwrap().remove(&claim.to_string()).unwrap();
        assert_eq!(activated_row["status"], "approved");
    }
    let sent = rows.get_mut("submissions").unwrap().remove(&sent_meanwhile.to_string()).unwrap();
    assert_eq!((sent["status"].as_str(), sent["claim_id"].as_str()), (Some("sent"), Some(&*activated[0].to_string())));
    // Everything from migration 10 is there as it was: the TIN that was
    // paused (and resumed before the rollback) is active, the unverified
    // rows and the pause's audit line are gone, the role with its column.
    assert_eq!(&rows, rows_10);
    let approved = &rows["tin_claims"][&seeded.approved.to_string()];
    assert_eq!(approved["status"], "approved");
    for claim in [
        seeded.pending,
        seeded.needs_fix,
        seeded.approved,
        seeded.rejected,
        seeded.withdrawn,
        seeded.removed,
        seeded.revoked,
    ] {
        assert!(rows["tin_claims"].contains_key(&claim.to_string()));
    }
    assert!(rows["devices"].contains_key(&seeded.device.to_string()));
}

/// A transaction left open on the claims (a pre-flight `BEGIN` in a psql
/// session) makes start-up fail within seconds, saying why, instead of
/// hanging with the site down; once it ends, the migrations go in.
#[sqlx::test(migrations = false)]
async fn a_stray_open_transaction_fails_the_migration_instead_of_hanging(db: PgPool) {
    release_10().run(&db).await.unwrap();
    seed_at_10(&db).await;
    let mut stray = db.begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM tin_claims").execute(&mut *stray).await.unwrap();
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), MIGRATOR.run(&db))
        .await
        .expect("the migration waited for the lock without end");
    let error = outcome.expect_err("the migration ran past an open transaction").to_string();
    assert!(error.contains("lock timeout"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(versions(&db).await, (1..=10).collect::<Vec<_>>());
    stray.rollback().await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 13: a test TIN (root 000-000-000) is only ever one an Admin or
/// the seed tool made active, active or ended (removed, revoked), and going
/// back to 12 refuses while any row
/// holds one, then drops the check.
#[sqlx::test(migrations = false)]
async fn test_tins_are_admin_rows_and_block_a_rollback(db: PgPool) {
    MIGRATOR.run(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let insert = |status: &str, extra: &str, values: &str| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status{extra})
             VALUES ('{ana}', 'personal', '000000000', '00000', 'TEST TAXPAYER', '{status}'{values}) RETURNING id"
        )
    };
    for (status, extra, values) in [
        ("unverified", "", ""),
        ("pending", "", ""),
        ("approved", ", decided_at, verified_by", ", now(), 'staff'"),
        ("approved", ", decided_at, verified_by", ", now(), 'auto'"),
        // An Admin's or the seed's, but not active or ended from active.
        ("unverified", ", verified_by", ", 'admin'"),
        ("pending", ", verified_by", ", 'admin'"),
        ("needs_fix", ", verified_by", ", 'seed'"),
        ("rejected", ", verified_by", ", 'admin'"),
        ("withdrawn", ", verified_by", ", 'seed'"),
    ] {
        fails_with(&db, &insert(status, extra, values), "tin_claims_test_tin_check").await;
    }
    // Active or ended from active, an Admin's or the seed's.
    let mut branch = 0;
    for (status, by) in [("approved", "seed"), ("removed", "admin"), ("revoked", "seed")] {
        branch += 1;
        let row = insert(status, ", decided_at, verified_by", &format!(", now(), '{by}'"))
            .replace("'00000'", &format!("'{branch:05}'"));
        id(&db, &row).await;
    }
    exec(&db, "DELETE FROM tin_claims WHERE tin_root = '000000000'").await;
    let test_tin = id(&db, &insert("approved", ", decided_at, verified_by", ", now(), 'admin'")).await;
    // Nor can a test TIN's row be moved to another status.
    for status in ["pending", "unverified", "needs_fix", "rejected", "withdrawn"] {
        fails_with(
            &db,
            &format!("UPDATE tin_claims SET status = '{status}' WHERE id = '{test_tin}'"),
            "tin_claims_test_tin_check",
        )
        .await;
    }
    // A real TIN is as before.
    exec(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ('{ana}', 'personal', '000123453', '00000', 'SYNTHETIC TAXPAYER', 'unverified')"
        ),
    )
    .await;

    let refused = MIGRATOR.undo(&db, 12).await.unwrap_err().to_string();
    assert!(refused.contains("1 row(s) hold a test TIN (000-000-000)"), "{refused}");
    // 15 and 14 went back on their own first: they never refuse.
    assert_eq!(versions(&db).await, (1..=13).collect::<Vec<_>>());
    // Ended, it still blocks: the old release reads ended rows too.
    exec(&db, &format!("UPDATE tin_claims SET status = 'revoked', removed_at = now() WHERE id = '{test_tin}'")).await;
    assert!(MIGRATOR.undo(&db, 12).await.is_err());
    exec(&db, "DELETE FROM tin_claims WHERE tin_root = '000000000'").await;
    MIGRATOR.undo(&db, 12).await.unwrap();
    assert_eq!(versions(&db).await, (1..=12).collect::<Vec<_>>());
    let checks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_constraint WHERE conname = 'tin_claims_test_tin_check'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(checks, 0);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// The migrations of the release before BIR uptime: 1 to 13.
fn release_13() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 13).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Counts of what migration 14's down file keeps: days, events, notes,
/// proofs, and the sign's `seq`.
async fn uptime_kept(db: &PgPool) -> (i64, i64, i64, i64, Option<i64>) {
    let count = |sql: &'static str| {
        let db = db.clone();
        async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&db).await.unwrap() }
    };
    (
        count("SELECT count(*) FROM bir_days").await,
        count("SELECT count(*) FROM bir_events").await,
        count("SELECT count(*) FROM bir_notes").await,
        count("SELECT count(*) FROM bir_proofs").await,
        sqlx::query_scalar("SELECT seq FROM bir_sign").fetch_optional(db).await.unwrap(),
    )
}

/// One `bir_tries` row: `values` are mode, outcome, stage, dispatcher,
/// upload, class, kind, touched_bir and counted.
fn try_row(values: &str) -> String {
    format!(
        "INSERT INTO bir_tries (started_at, ended_at, source, mode, outcome, stage, dispatcher, upload, failure_class,
             failure_kind, touched_bir, counted, admission, key_epoch, account_key)
         VALUES ('2026-11-11T07:12:00Z', '2026-11-11T07:13:00Z', 'relay', {values}, 'open', 1,
             decode('0102030405060708', 'hex'))"
    )
}

/// Migration 14: new tables only, whose checks keep a try's row to what the
/// record may hold. Going back to 13 never refuses, leaves 13's schema, and
/// keeps the day history, events, notes, proofs and the sign in
/// `rollback_archive`; the way up brings them back (a proof whose claim is
/// gone without it), a proof whose account is gone excepted, which stays in
/// the archive.
#[sqlx::test(migrations = false)]
async fn bir_uptime_goes_back_to_13_and_its_history_comes_back(db: PgPool) {
    release_13().run(&db).await.unwrap();
    let schema_13 = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());

    // What a try may hold: a live failure has a class and a kind, a lab
    // try neither and is never counted, times are to the minute, keys are
    // 8 bytes.
    exec(&db, &try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', 'timeout', true, true")).await;
    exec(&db, &try_row("'live', 'sent', 'uploaded', 'ok', 'ok', NULL, NULL, true, true")).await;
    exec(&db, &try_row("'lab', 'failed', 'upload', 'none', 'fail', NULL, NULL, false, false")).await;
    exec(&db, &try_row("'unknown', 'failed', 'none', 'none', 'none', 'ours', 'sender_down', false, false")).await;
    for bad in [
        try_row("'live', 'failed', 'upload', 'ok', 'fail', NULL, NULL, true, true"),
        try_row("'live', 'sent', 'uploaded', 'ok', 'ok', 'bir', 'cut', true, true"),
        try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', NULL, true, true"),
        try_row("'lab', 'failed', 'upload', 'none', 'fail', 'bir', 'timeout', false, false"),
        try_row("'lab', 'sent', 'uploaded', 'none', 'ok', NULL, NULL, false, true"),
        try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', 'Timeout', true, true"),
        try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', 'timeout', true, true")
            .replace("07:12:00Z", "07:12:31Z"),
        try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', 'timeout', true, true")
            .replace("0102030405060708", "010203040506070809"),
        try_row("'live', 'failed', 'upload', 'ok', 'fail', 'bir', 'timeout', true, true")
            .replace("'relay'", "'direct'"),
    ] {
        match sqlx::raw_sql(&bad).execute(&db).await {
            Err(sqlx::Error::Database(error)) => assert_eq!(error.code().as_deref(), Some("23514"), "{bad}"),
            other => panic!("{bad} should break a check: {other:?}"),
        }
    }

    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let bea = id(&db, "INSERT INTO accounts (email) VALUES ('bea@example.test') RETURNING id").await;
    let claim = |root: &str| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'personal', '{root}', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), 'staff') RETURNING id"
        )
    };
    let kept_claim = id(&db, &claim("000123453")).await;
    let gone_claim = id(&db, &claim("000123461")).await;
    exec(
        &db,
        &format!(
            "INSERT INTO bir_days (day, tries, got_in, failed, maybe, ours, user_network, held, accounts, networks,
                 online_minutes, busy_minutes, offline_minutes, quiet_minutes, note_minutes, unwatched_minutes, worst,
                 hours, outages, windows, final)
             VALUES ('2026-11-11', 4, 1, 3, 1, 2, 5, 6, 3, 3, 880, 5, 530, 10, 15, 20, 'offline', '{hours}',
                 '[{{\"from\": \"2026-11-11T07:10:00Z\", \"to\": \"2026-11-11T16:00:00Z\", \"window\": \"upload\", \"source\": \"tries\"}}]',
                 '{{\"upload\": {{\"worst\": \"offline\", \"online_minutes\": 880}}}}', true);
             INSERT INTO bir_events (scope, from_state, to_state, cause, reason, sign_seq, ord, mailed_at)
             VALUES ('upload', 'online', 'offline', 'rule', '3 accounts on 3 networks didn''t get in within 15 min',
                     1794381000, 0, NULL),
                    ('overall', 'online', 'offline', 'rule', '3 accounts on 3 networks didn''t get in within 15 min',
                     1794381000, 1, '2026-11-11T07:15:00Z');
             INSERT INTO bir_events (scope, from_state, to_state, cause, reason, actor_id, actor_email, sign_seq, ord)
             VALUES ('overall', 'offline', 'offline', 'note_cleared', 'An Admin cleared the note: made-up', '{ana}',
                     'ana@example.test', 1794381300, 0);
             INSERT INTO bir_notes (kind, text, until, set_by, set_by_email)
             VALUES ('outage', 'The upload server is down.', now() + interval '2 hours', '{ana}', 'ana@example.test');
             INSERT INTO bir_notes (kind, text, starts_at, until, set_by, set_by_email, cleared_at, cleared_by,
                                    cleared_by_email, cleared_how, cleared_reason)
             VALUES ('maintenance', 'Planned work.', '2026-11-10T01:00:00Z', '2026-11-10T03:00:00Z', '{ana}',
                     'ana@example.test', '2026-11-10T02:00:00Z', '{ana}', 'ana@example.test', 'staff', 'Made-up: done');
             INSERT INTO bir_sign (id, seq, state, updated_at) VALUES (1, 41, '{{\"made_up\": true}}', now());
             INSERT INTO bir_proofs (id, account_id, claim_id, day, form, period, kid, jws)
             VALUES ('p_kept', '{ana}', '{kept_claim}', '2026-11-11', '1601C', '102026', 'k1', 'a.b.c'),
                    ('p_gone', '{ana}', '{gone_claim}', '2026-11-11', '1601C', '102026', 'k1', 'a.b.c'),
                    ('p_orphan', '{bea}', '{kept_claim}', '2026-11-11', '1601C', '102026', 'k1', 'a.b.c');
             INSERT INTO bir_host_keys (fingerprint, first_seen, last_seen, seen)
             VALUES ('SHA256:{fingerprint}', now(), now(), '[]');
             INSERT INTO bir_held (account_id, claim_id, form, period, code)
             VALUES ('{ana}', '{kept_claim}', '1601C', '102026', 'bir_offline')",
            hours = "-".repeat(2) + "obxmn" + &"w".repeat(8) + &"x".repeat(9),
            fingerprint = "A".repeat(43),
        ),
    )
    .await;
    let kept = uptime_kept(&db).await;
    assert_eq!(kept, (1, 3, 2, 3, Some(41)));
    let events: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, scope FROM bir_events ORDER BY id").fetch_all(&db).await.unwrap();
    let whole = whole_rows(&db).await;

    // An archive table an earlier rollback left, its columns in another
    // order: the down file names every column, so it fills it right.
    exec(
        &db,
        "CREATE SCHEMA rollback_archive;
         CREATE TABLE rollback_archive.bir_sign (updated_at timestamptz, state jsonb, archived_at timestamptz,
                                                 seq bigint, id smallint);
         CREATE TABLE rollback_archive.bir_notes AS
             SELECT cleared_reason, cleared_how, id, now() AS archived_at, kind, text, starts_at, until, set_by,
                    set_by_email, cleared_at, cleared_by, cleared_by_email
               FROM bir_notes WITH NO DATA",
    )
    .await;

    // Back to 13 the way sqlx reverts: 13's schema exactly, the archive
    // filled.
    MIGRATOR.undo(&db, 13).await.unwrap();
    assert_eq!(versions(&db).await, (1..=13).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_13, "the schema is migration 13's");
    assert_eq!(archived(&db, "bir_days", "day").await, ["2026-11-11"]);
    assert_eq!(archived(&db, "bir_events", "scope").await, ["overall", "overall", "upload"]);
    assert_eq!(archived(&db, "bir_proofs", "id").await, ["p_gone", "p_kept", "p_orphan"]);
    assert_eq!(archived(&db, "bir_sign", "seq").await, ["41"]);
    release_13().run(&db).await.unwrap();

    // Meanwhile one claim and one account go away; the way up brings back
    // everything but the gone account's proof (the gone claim's without its
    // claim), and the events' ids go on from where they were.
    exec(&db, &format!("DELETE FROM tin_claims WHERE id = '{gone_claim}'")).await;
    exec(&db, &format!("DELETE FROM accounts WHERE id = '{bea}'")).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(uptime_kept(&db).await, (1, 3, 2, 2, Some(41)));
    let back: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, scope FROM bir_events ORDER BY id").fetch_all(&db).await.unwrap();
    assert_eq!(back, events);
    // Every column of every row, as it was (the proofs aside whose account
    // or claim went).
    let mut expected = whole.clone();
    let proofs = expected.get_mut("bir_proofs").unwrap();
    proofs.retain(|row| !row.contains("p_orphan"));
    for row in proofs.iter_mut().filter(|row| row.contains("p_gone")) {
        *row = row.replace(&format!(r#""claim_id":"{gone_claim}""#), r#""claim_id":null"#);
    }
    proofs.sort();
    let mut back_rows = whole_rows(&db).await;
    back_rows.get_mut("bir_proofs").unwrap().sort();
    assert_eq!(back_rows, expected);
    let next: i64 = sqlx::query_scalar(
        "INSERT INTO bir_events (scope, from_state, to_state, cause, reason)
         VALUES ('overall', 'offline', 'online', 'scout', 'A scout got in') RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(next > events.last().unwrap().0);
    let archive_tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'rollback_archive' AND table_name LIKE 'bir_%' ORDER BY 1",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(archive_tables, ["bir_proofs"]);
    assert_eq!(archived(&db, "bir_proofs", "id").await, ["p_orphan"]);
    // What is not kept: tries, held requests, host keys.
    for table in ["bir_tries", "bir_held", "bir_host_keys"] {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}")).fetch_one(&db).await.unwrap();
        assert_eq!(rows, 0, "{table}");
    }

    // By hand, as psql runs it, the down file does the same (after 24's
    // to 15's, newest first).
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
        include_str!("../migrations/0020_devices_grant_index.down.sql"),
        include_str!("../migrations/0019_device_install_index.down.sql"),
        include_str!("../migrations/0018_device_installs.down.sql"),
        include_str!("../migrations/0017_app_sign_ins.down.sql"),
        include_str!("../migrations/0016_account_deletion.down.sql"),
        include_str!("../migrations/0015_fixed_codes.down.sql"),
        include_str!("../migrations/0014_bir_uptime.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=13).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_13);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(uptime_kept(&db).await, (1, 4, 2, 2, Some(41)));
    let again = whole_rows(&db).await;
    assert_eq!(again["bir_days"], expected["bir_days"]);
    assert_eq!(again["bir_notes"], expected["bir_notes"]);
    assert_eq!(again["bir_sign"], expected["bir_sign"]);
}

/// At 14 a claim can be deleted whatever was held or proved for it: its
/// held requests and proofs stay, without it, each found by an index.
#[sqlx::test(migrations = false)]
async fn a_claim_goes_and_its_holds_and_proofs_stay(db: PgPool) {
    MIGRATOR.run(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'personal', '000123453', '00000', 'SYNTHETIC TAXPAYER', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO bir_held (account_id, claim_id, form, period, code)
             VALUES ('{ana}', '{claim}', '1601C', '102026', 'bir_offline');
             INSERT INTO bir_proofs (id, account_id, claim_id, day, form, period, kid, jws)
             VALUES ('p_made_up', '{ana}', '{claim}', '2026-11-11', '1601C', '102026', 'k1', 'a.b.c')"
        ),
    )
    .await;
    exec(&db, &format!("DELETE FROM tin_claims WHERE id = '{claim}'")).await;
    let held: Vec<Option<Uuid>> = sqlx::query_scalar("SELECT claim_id FROM bir_held").fetch_all(&db).await.unwrap();
    assert_eq!(held, [None]);
    let proofs: Vec<(String, Option<Uuid>, String)> =
        sqlx::query_as("SELECT id, claim_id, jws FROM bir_proofs").fetch_all(&db).await.unwrap();
    assert_eq!(proofs, [("p_made_up".to_owned(), None, "a.b.c".to_owned())]);
    let indexed: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE indexname IN ('bir_held_claim', 'bir_proofs_claim') ORDER BY 1",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(indexed, ["bir_held_claim", "bir_proofs_claim"]);
}

/// Every row of the tables migration 14's down file keeps, each whole as
/// JSON, by table.
async fn whole_rows(db: &PgPool) -> BTreeMap<String, Vec<String>> {
    let mut tables = BTreeMap::new();
    for table in ["bir_days", "bir_events", "bir_notes", "bir_proofs", "bir_sign"] {
        let rows: Vec<String> =
            sqlx::query_scalar(&format!("SELECT row_to_json(t)::text FROM {table} t ORDER BY row_to_json(t)::text"))
                .fetch_all(db)
                .await
                .unwrap();
        tables.insert(table.to_owned(), rows);
    }
    tables
}

/// Migration 14 changes two existing tables, `tickets` and `devices`: a
/// transaction left open on either makes start-up fail within seconds
/// instead of hanging, and once it ends the migration goes in. The new
/// check on `tickets` is added without scanning the table (every existing
/// row is NULL), so it holds no lock longer than adding the column does.
async fn a_stray_open_transaction_fails_migration_14(db: PgPool, table: &str) {
    release_13().run(&db).await.unwrap();
    let mut stray = db.begin().await.unwrap();
    sqlx::query(&format!("SELECT count(*) FROM {table}")).execute(&mut *stray).await.unwrap();
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), MIGRATOR.run(&db))
        .await
        .expect("the migration waited for the lock without end");
    let error = outcome.expect_err("the migration ran past an open transaction").to_string();
    assert!(error.contains("lock timeout"), "{table}: {error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30), "{table}");
    assert_eq!(versions(&db).await, (1..=13).collect::<Vec<_>>(), "{table}");
    stray.rollback().await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let validated: bool =
        sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conname = 'tickets_bir_admission_check'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(!validated, "the check was added without a scan");
}

#[sqlx::test(migrations = false)]
async fn a_stray_open_transaction_on_tickets_fails_migration_14(db: PgPool) {
    a_stray_open_transaction_fails_migration_14(db, "tickets").await;
}

#[sqlx::test(migrations = false)]
async fn a_stray_open_transaction_on_devices_fails_migration_14(db: PgPool) {
    a_stray_open_transaction_fails_migration_14(db, "devices").await;
}

/// The migrations of the release before fixed sign-in codes: 1 to 14.
fn release_14() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 14).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 15: a fixed sign-in code's hash lives on a test account only,
/// always with who set it and when, and the history knows its three
/// actions. Going back to 14 never refuses, leaves 14's schema exactly and
/// moves those history lines to the archive; the way up works again, by
/// sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn fixed_codes_live_on_test_accounts_and_go_back_to_14(db: PgPool) {
    release_14().run(&db).await.unwrap();
    let schema_14 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let boss = id(&db, "INSERT INTO accounts (email, role) VALUES ('boss@example.test', 'admin') RETURNING id").await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());

    let hash = "decode(repeat('ab', 32), 'hex')";
    let set = |columns: &str| format!("UPDATE accounts SET {columns} WHERE id = '{ana}'");
    let whole = format!("fixed_code_hash = {hash}, fixed_code_set_by = '{boss}', fixed_code_set_at = now()");
    // Not without the test label.
    fails_with(&db, &set(&whole), "accounts_fixed_code_check").await;
    exec(&db, &set("test_account = true")).await;
    // Never without who and when, and only a SHA-256 hash.
    for columns in [
        format!("fixed_code_hash = {hash}"),
        format!("fixed_code_hash = {hash}, fixed_code_set_by = '{boss}'"),
        format!("fixed_code_hash = decode('ab', 'hex'), fixed_code_set_by = '{boss}', fixed_code_set_at = now()"),
        format!("fixed_code_set_by = '{boss}', fixed_code_set_at = now()"),
    ] {
        fails_with(&db, &set(&columns), "accounts_fixed_code_check").await;
    }
    exec(&db, &set(&whole)).await;
    // The label cannot come off while it is set.
    fails_with(&db, &set("test_account = false"), "accounts_fixed_code_check").await;
    let line = |action: &str| {
        format!(
            "INSERT INTO account_audit (account_id, action, actor_id, actor_email, source, reason)
             VALUES ('{ana}', '{action}', '{boss}', 'boss@example.test', 'web', 'Store review')"
        )
    };
    for action in ["fixed_code_set", "fixed_code_changed", "fixed_code_cleared", "banned"] {
        exec(&db, &line(action)).await;
    }
    fails_with(&db, &line("fixed_code_shown"), "account_audit_action_check").await;

    // Back to 14 the way sqlx reverts: 14's schema exactly, the code gone,
    // its history in the archive, every other line kept.
    MIGRATOR.undo(&db, 14).await.unwrap();
    assert_eq!(versions(&db).await, (1..=14).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_14, "the schema is migration 14's");
    assert_eq!(
        archived(&db, "account_audit", "action").await,
        ["fixed_code_changed", "fixed_code_cleared", "fixed_code_set"]
    );
    let kept: Vec<String> = sqlx::query_scalar("SELECT action FROM account_audit").fetch_all(&db).await.unwrap();
    assert_eq!(kept, ["banned"]);
    release_14().run(&db).await.unwrap();

    // Up again: no code came back. Set one, then go back by hand.
    MIGRATOR.run(&db).await.unwrap();
    let none: bool = sqlx::query_scalar("SELECT fixed_code_hash IS NULL FROM accounts WHERE id = $1")
        .bind(ana)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(none);
    exec(&db, &set(&whole)).await;
    exec(&db, &line("fixed_code_set")).await;
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
        include_str!("../migrations/0020_devices_grant_index.down.sql"),
        include_str!("../migrations/0019_device_install_index.down.sql"),
        include_str!("../migrations/0018_device_installs.down.sql"),
        include_str!("../migrations/0017_app_sign_ins.down.sql"),
        include_str!("../migrations/0016_account_deletion.down.sql"),
        include_str!("../migrations/0015_fixed_codes.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=14).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_14);
    // A second rollback adds to the archive.
    assert_eq!(archived(&db, "account_audit", "action").await.len(), 4);
    release_14().run(&db).await.unwrap();
}

/// The migrations of the release before account deletion: 1 to 15.
fn release_15() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 15).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 16: every code so far is a sign-in code, a code has one of two
/// purposes, and the history knows `deleted`. Going back to 15 never
/// refuses, leaves 15's schema exactly, deletes the deletion codes (15
/// would take them for sign-in codes) and moves the `deleted` lines to the
/// archive; the way up works again, by sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn account_deletion_goes_back_to_15(db: PgPool) {
    release_15().run(&db).await.unwrap();
    let schema_15 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let code = "INSERT INTO email_codes (email, code_hash, expires_at) VALUES ('ana@example.test', decode('01', 'hex'), now())";
    exec(&db, code).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM email_codes").fetch_all(&db).await.unwrap();
    assert_eq!(purposes, ["sign_in"]);

    let with_purpose = |purpose: &str| {
        format!(
            "INSERT INTO email_codes (email, code_hash, expires_at, purpose)
             VALUES ('ana@example.test', decode('02', 'hex'), now(), '{purpose}')"
        )
    };
    exec(&db, &with_purpose("delete")).await;
    fails_with(&db, &with_purpose("reset"), "email_codes_purpose_check").await;
    let line = |action: &str| {
        format!(
            "INSERT INTO account_audit (account_id, action, actor_id, actor_email, source)
             VALUES ('{ana}', '{action}', '{ana}', '', 'web')"
        )
    };
    exec(&db, &line("deleted")).await;
    exec(&db, &line("signed_out")).await;
    fails_with(&db, &line("erased"), "account_audit_action_check").await;

    // Back to 15 the way sqlx reverts.
    MIGRATOR.undo(&db, 15).await.unwrap();
    assert_eq!(versions(&db).await, (1..=15).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_15, "the schema is migration 15's");
    assert_eq!(archived(&db, "account_audit", "action").await, ["deleted"]);
    let kept: Vec<String> = sqlx::query_scalar("SELECT action FROM account_audit").fetch_all(&db).await.unwrap();
    assert_eq!(kept, ["signed_out"]);
    let codes: Vec<Vec<u8>> = sqlx::query_scalar("SELECT code_hash FROM email_codes").fetch_all(&db).await.unwrap();
    assert_eq!(codes, [vec![1u8]], "the sign-in code stays, the deletion code goes");
    release_15().run(&db).await.unwrap();

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    exec(&db, &with_purpose("delete")).await;
    exec(&db, &line("deleted")).await;
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
        include_str!("../migrations/0020_devices_grant_index.down.sql"),
        include_str!("../migrations/0019_device_install_index.down.sql"),
        include_str!("../migrations/0018_device_installs.down.sql"),
        include_str!("../migrations/0017_app_sign_ins.down.sql"),
        include_str!("../migrations/0016_account_deletion.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=15).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_15);
    assert_eq!(archived(&db, "account_audit", "action").await.len(), 2);
    release_15().run(&db).await.unwrap();
}

/// The migrations of the release before in-app sign-in: 1 to 16.
fn release_16() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 16).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 17: three new tables, whose checks hold a request to a known
/// intent and platform, a well-formed install id and 32-byte hashes, and
/// the `app_sign_in` purpose. Going back to 16 never refuses, leaves 16's
/// schema exactly and keeps every web code, deleting the in-app ones; the
/// way up works again, by sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn in_app_sign_in_goes_back_to_16(db: PgPool) {
    release_16().run(&db).await.unwrap();
    let schema_16 = schema(&db).await;
    exec(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test')").await;
    let code = "INSERT INTO email_codes (email, code_hash, expires_at) VALUES ('ana@example.test', decode('01', 'hex'), now())";
    exec(&db, code).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());

    let request = |intent: &str, platform: &str, hash_bytes: usize| {
        format!(
            "INSERT INTO app_sign_ins (email, client_id, secret_hash, intent, platform, expires_at)
             VALUES ('ana@example.test', 'buwiz-ebirforms', decode(repeat('ab', {hash_bytes}), 'hex'), '{intent}',
                     {platform}, now() + interval '10 minutes')"
        )
    };
    exec(&db, &request("sign_in", "'ios'", 32)).await;
    exec(&db, &request("create", "NULL", 32)).await;
    fails_with(&db, &request("sign_up", "NULL", 32), "app_sign_ins_intent_check").await;
    fails_with(&db, &request("sign_in", "'symbian'", 32), "app_sign_ins_platform_check").await;
    fails_with(&db, &request("sign_in", "NULL", 31), "app_sign_ins_secret_hash_check").await;
    fails_not_null(
        &db,
        "INSERT INTO app_sign_ins (email, client_id, secret_hash, intent)
         VALUES ('ana@example.test', 'buwiz-ebirforms', decode(repeat('ab', 32), 'hex'), 'sign_in')",
    )
    .await;
    exec(
        &db,
        "INSERT INTO email_codes (email, code_hash, expires_at, purpose)
         VALUES ('ana@example.test', decode('02', 'hex'), now(), 'app_sign_in')",
    )
    .await;
    fails_with(
        &db,
        "INSERT INTO app_sign_ins (email, client_id, secret_hash, intent, install_id, expires_at)
         VALUES ('ana@example.test', 'buwiz-ebirforms', decode(repeat('ab', 32), 'hex'), 'sign_in', 'short', now())",
        "app_sign_ins_install_id_check",
    )
    .await;
    exec(
        &db,
        "INSERT INTO email_codes (email, code_hash, expires_at, purpose, unchecked)
         VALUES ('ana@example.test', decode('03', 'hex'), now(), 'app_sign_in', true)",
    )
    .await;
    exec(&db, "INSERT INTO app_sign_in_alerts (day) VALUES ('2026-11-25')").await;

    // Back to 16 the way sqlx reverts.
    MIGRATOR.undo(&db, 16).await.unwrap();
    assert_eq!(versions(&db).await, (1..=16).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_16, "the schema is migration 16's");
    let codes: i64 = sqlx::query_scalar("SELECT count(*) FROM email_codes").fetch_one(&db).await.unwrap();
    assert_eq!(codes, 1, "sign-in codes stay, in-app codes go");
    release_16().run(&db).await.unwrap();

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    exec(&db, &request("sign_in", "'android'", 32)).await;
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
        include_str!("../migrations/0020_devices_grant_index.down.sql"),
        include_str!("../migrations/0019_device_install_index.down.sql"),
        include_str!("../migrations/0018_device_installs.down.sql"),
        include_str!("../migrations/0017_app_sign_ins.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=16).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_16);
    release_16().run(&db).await.unwrap();
}

/// The migrations of the release before one device row per install: 1 to
/// 17.
fn release_17() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 17).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migrations 18 and 19: devices get the columns an app sends, checked,
/// and `signed_in_at` (NULL for earlier rows: nothing is rewritten); one
/// row per account and install (19, built concurrently); grants and device
/// sign-ins keep the install; ending a grant removes its devices. Going
/// back to 17 never refuses,
/// keeps every device and grant, and leaves 17's schema exactly; the way
/// up works again, by sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn one_device_row_per_install_goes_back_to_17(db: PgPool) {
    release_17().run(&db).await.unwrap();
    let schema_17 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let grant = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id) VALUES ('{ana}', 'buwiz-ebirforms') RETURNING id"),
    )
    .await;
    let device = id(
        &db,
        &format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name, created_at)
             VALUES ('{ana}', '{grant}', decode(repeat('01', 32), 'hex'), 'Old Mac', '2026-11-01T00:00:00Z') RETURNING id"
        ),
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    // No row was rewritten: an earlier device reads its sign-in as its
    // creation.
    let (signed_in, install): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT signed_in_at::text, install_id FROM devices WHERE id = $1")
            .bind(device)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((signed_in, install), (None, None));

    let row = |key: &str, install: &str, extra: &str| {
        format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name, install_id{})
             VALUES ('{ana}', '{grant}', decode(repeat('{key}', 32), 'hex'), 'Phone', '{install}'{})",
            if extra.is_empty() { "" } else { ", model" },
            if extra.is_empty() { String::new() } else { format!(", '{extra}'") }
        )
    };
    exec(&db, &row("02", "install-phone-0001", "")).await;
    fails_with(&db, &row("03", "install-phone-0001", ""), "devices_account_install").await;
    fails_with(&db, &row("04", "short", ""), "devices_install_id_check").await;
    fails_with(&db, &row("05", "install-other-0002", &"x".repeat(81)), "devices_model_check").await;
    fails_with(
        &db,
        &format!("UPDATE oauth_grants SET platform = 'symbian' WHERE id = '{grant}'"),
        "oauth_grants_platform_check",
    )
    .await;
    exec(
        &db,
        &format!("UPDATE oauth_grants SET install_id = 'install-phone-0001', platform = 'ios' WHERE id = '{grant}'"),
    )
    .await;
    // Ending the grant removes its devices, at the grant's time.
    exec(&db, &format!("UPDATE oauth_grants SET revoked_at = '2026-11-20T00:00:00Z' WHERE id = '{grant}'")).await;
    let removed: Vec<String> =
        sqlx::query_scalar("SELECT revoked_at::text FROM devices ORDER BY id").fetch_all(&db).await.unwrap();
    assert!(removed.len() == 2 && removed.iter().all(|at| at.starts_with("2026-11-20")), "{removed:?}");

    // Back to 17 the way sqlx reverts.
    MIGRATOR.undo(&db, 17).await.unwrap();
    assert_eq!(versions(&db).await, (1..=17).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_17, "the schema is migration 17's");
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM devices").fetch_one(&db).await.unwrap();
    assert_eq!(devices, 2, "every device stays");
    release_17().run(&db).await.unwrap();

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
        include_str!("../migrations/0020_devices_grant_index.down.sql"),
        include_str!("../migrations/0019_device_install_index.down.sql"),
        include_str!("../migrations/0018_device_installs.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=17).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_17);
    release_17().run(&db).await.unwrap();
}

/// The migrations up to 19.
fn release_19() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 19).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 20 builds its index CONCURRENTLY, outside a transaction, so
/// it cannot set its own lock_timeout: the server's migrations run on a
/// connection that has one ([`buwiz_cloud::migrate`]). Behind a long
/// transaction that wrote to `devices`, it fails within seconds instead of
/// waiting, leaving an invalid index and no record; as docs/deploy.md says,
/// dropping it and starting again works. The pool's connections never get
/// the setting.
#[sqlx::test(migrations = false)]
async fn migration_20_fails_behind_a_long_transaction_and_recovers(db: PgPool) {
    release_19().run(&db).await.unwrap();
    let mut stray = db.begin().await.unwrap();
    sqlx::query("UPDATE devices SET name = name").execute(&mut *stray).await.unwrap();
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), buwiz_cloud::migrate(&db))
        .await
        .expect("the migration waited for the lock without end");
    let error = outcome.expect_err("the migration ran past an open transaction").to_string();
    assert!(error.contains("lock timeout"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(versions(&db).await, (1..=19).collect::<Vec<_>>());
    let valid: Option<bool> = sqlx::query_scalar(
        "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'devices_grant_id'",
    )
    .fetch_optional(&db)
    .await
    .unwrap();
    assert_eq!(valid, Some(false), "an invalid index is left");
    stray.rollback().await.unwrap();

    // Starting again as it is fails on the leftover index ...
    let error = buwiz_cloud::migrate(&db).await.expect_err("the invalid index is in the way").to_string();
    assert!(error.contains("already exists"), "{error}");
    // ... and works once it is dropped.
    exec(&db, "DROP INDEX CONCURRENTLY IF EXISTS devices_grant_id").await;
    buwiz_cloud::migrate(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let valid: bool = sqlx::query_scalar(
        "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'devices_grant_id'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(valid);
    for _ in 0..db.size() {
        let setting: String = sqlx::query_scalar("SHOW lock_timeout").fetch_one(&db).await.unwrap();
        assert_eq!(setting, "0", "the pool's connections keep the default");
    }
}

/// The migrations of the release before Sign in with Buwiz: 1 to 20.
fn release_20() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 20).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migrations 21 and 22, on a database at 20 with an agent's code, an
/// app's sign-in and its device: a code may belong to a built-in client,
/// which is no row of `oauth_clients`, and keeps the app's install and
/// platform, checked; a device says who removed it (`removed_by`,
/// checked); new-device mails are recorded. The rows there are stay as
/// they were. Going back to 20 drops the apps' codes only, keeps the
/// agents' and every grant and device, and leaves 20's schema exactly; the
/// way up works again, by sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn app_codes_go_back_to_20(db: PgPool) {
    release_20().run(&db).await.unwrap();
    let schema_20 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    exec(
        &db,
        "INSERT INTO oauth_clients (client_id, client_name, redirect_uris)
         VALUES ('agent_test', 'Test agent', ARRAY['https://agent.example.test/cb'])",
    )
    .await;
    let grant = id(
        &db,
        &format!(
            "INSERT INTO oauth_grants (account_id, client_id, install_id, platform)
             VALUES ('{ana}', 'buwiz-ebirforms', 'install-phone-0001', 'ios') RETURNING id"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name, install_id, platform, signed_in_at)
             VALUES ('{ana}', '{grant}', decode(repeat('01', 32), 'hex'), 'Phone', 'install-phone-0001', 'ios', now())"
        ),
    )
    .await;
    let code = |hash: &str, client: &str, extra: &str| {
        format!(
            "INSERT INTO oauth_codes (code_hash, client_id, account_id, redirect_uri, code_challenge, scope, expires_at{})
             VALUES (decode('{hash}', 'hex'), '{client}', '{ana}', 'ebirforms://signin-callback', 'c', 'app',
                     now() + interval '10 minutes'{})",
            if extra.is_empty() { "" } else { ", install_id, platform" },
            if extra.is_empty() { String::new() } else { format!(", {extra}") }
        )
    };
    exec(&db, &code("01", "agent_test", "")).await;
    fails_with(&db, &code("02", "buwiz-desktop", ""), "oauth_codes_client_id_fkey").await;
    let rows = |db: PgPool| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT concat_ws(' ', 'grant', client_id, install_id, platform, revoked_at) FROM oauth_grants
             UNION ALL SELECT concat_ws(' ', 'device', name, install_id, platform, revoked_at) FROM devices
             ORDER BY 1",
        )
        .fetch_all(&db)
        .await
        .unwrap()
    };
    let before = rows(db.clone()).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    assert_eq!(rows(db.clone()).await, before, "no grant or device changed");
    exec(&db, &code("02", "buwiz-desktop", "'install-phone-0001', 'ios'")).await;
    fails_with(&db, &code("03", "buwiz-desktop", "'short', 'ios'"), "oauth_codes_install_id_check").await;
    fails_with(&db, &code("04", "buwiz-desktop", "'install-phone-0001', 'symbian'"), "oauth_codes_platform_check")
        .await;
    // A device says who removed it: the owner or staff, or nobody.
    let removed_by = |db: PgPool| async move {
        sqlx::query_scalar::<_, Option<String>>("SELECT removed_by FROM devices").fetch_one(&db).await.unwrap()
    };
    assert_eq!(removed_by(db.clone()).await, None, "an existing device was removed by nobody");
    fails_with(&db, "UPDATE devices SET removed_by = 'someone'", "devices_removed_by_check").await;
    exec(&db, "UPDATE devices SET removed_by = 'staff'").await;
    assert_eq!(removed_by(db.clone()).await.as_deref(), Some("staff"));
    let codes = |db: PgPool| async move {
        sqlx::query_scalar::<_, String>("SELECT client_id FROM oauth_codes ORDER BY 1").fetch_all(&db).await.unwrap()
    };
    assert_eq!(codes(db.clone()).await, ["agent_test", "buwiz-desktop"]);

    // Back to 20 the way sqlx reverts: the app's code goes, the agent's stays.
    MIGRATOR.undo(&db, 20).await.unwrap();
    assert_eq!(versions(&db).await, (1..=20).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_20, "the schema is migration 20's");
    assert_eq!(codes(db.clone()).await, ["agent_test"]);
    assert_eq!(rows(db.clone()).await, before, "every grant and device stays");
    release_20().run(&db).await.unwrap();

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    exec(&db, &code("05", "buwiz-desktop", "'install-phone-0001', 'android'")).await;
    exec(&db, &format!("INSERT INTO new_device_mails (account_id) VALUES ('{ana}')")).await;
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
        include_str!("../migrations/0021_app_authorize.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=20).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_20);
    assert_eq!(codes(db.clone()).await, ["agent_test"]);
    assert_eq!(rows(db.clone()).await, before);
    release_20().run(&db).await.unwrap();
}

/// The migrations of the release before migration 22: 1 to 21.
fn release_21() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 21).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Whether each of migration 21's checks is validated, by name.
async fn checks_validated(db: &PgPool) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
         WHERE conname IN ('oauth_codes_install_id_check', 'oauth_codes_platform_check', 'devices_removed_by_check')
         ORDER BY 1",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// Migration 21 adds its checks NOT VALID (no row is read under its
/// ACCESS EXCLUSIVE locks); 22 validates them in a transaction of its own.
/// Going back to 21 makes them NOT VALID again, leaving 21's schema
/// exactly, by sqlx and by hand; the way up works again.
#[sqlx::test(migrations = false)]
async fn migration_22_validates_21s_checks_and_goes_back_to_21(db: PgPool) {
    release_21().run(&db).await.unwrap();
    let schema_21 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let grant = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id) VALUES ('{ana}', 'buwiz-desktop') RETURNING id"),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name, removed_by, revoked_at)
             VALUES ('{ana}', '{grant}', decode(repeat('01', 32), 'hex'), 'Old Mac', 'owner', now())"
        ),
    )
    .await;
    let not_valid = vec![
        ("devices_removed_by_check".to_owned(), false),
        ("oauth_codes_install_id_check".to_owned(), false),
        ("oauth_codes_platform_check".to_owned(), false),
    ];
    let valid: Vec<(String, bool)> = not_valid.iter().map(|(name, _)| (name.clone(), true)).collect();
    assert_eq!(checks_validated(&db).await, not_valid);
    // Not valid yet, but every new row is checked already.
    fails_with(&db, "UPDATE devices SET removed_by = 'someone'", "devices_removed_by_check").await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    assert_eq!(checks_validated(&db).await, valid);

    MIGRATOR.undo(&db, 21).await.unwrap();
    assert_eq!(versions(&db).await, (1..=21).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_21, "the schema is migration 21's");
    release_21().run(&db).await.unwrap();

    MIGRATOR.run(&db).await.unwrap();
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
        include_str!("../migrations/0022_app_authorize_validate.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=21).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_21);
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM devices").fetch_one(&db).await.unwrap();
    assert_eq!(devices, 1);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(checks_validated(&db).await, valid);
}

/// Migration 21 runs in a transaction with its own lock_timeout. Behind a
/// long transaction that read either table it changes (`oauth_codes`, or
/// `devices` for `removed_by`), it fails within seconds instead of
/// waiting, records nothing and changes nothing; once that transaction
/// ends, starting again works.
///
/// Migration 22 waits for no one's reads or writes: with a transaction
/// open that updated `devices` and added a code, as signed requests and
/// sign-ins do, it runs. Behind a lock that blocks it (a SHARE lock, as a
/// schema change takes) it fails within seconds, records nothing, and
/// starting again works. The pool's connections never get the setting.
#[sqlx::test(migrations = false)]
async fn migration_21_fails_behind_a_long_transaction_and_recovers(db: PgPool) {
    release_20().run(&db).await.unwrap();
    let schema_20 = schema(&db).await;
    let fails_and_records_nothing = |db: PgPool| async move {
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), buwiz_cloud::migrate(&db))
            .await
            .expect("the migration waited for the lock without end");
        let error = outcome.expect_err("the migration ran past an open transaction").to_string();
        assert!(error.contains("lock timeout"), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    };
    for table in ["oauth_codes", "devices"] {
        let mut stray = db.begin().await.unwrap();
        sqlx::query(&format!("SELECT count(*) FROM {table}")).execute(&mut *stray).await.unwrap();
        fails_and_records_nothing(db.clone()).await;
        assert_eq!(versions(&db).await, (1..=20).collect::<Vec<_>>(), "{table}");
        stray.rollback().await.unwrap();
        assert_eq!(schema(&db).await, schema_20, "{table}: nothing of migration 21 is left");
    }

    // At 21, with writes open on both tables, 22 runs. (Only up to 22:
    // 25's new table references devices, and waits for those writes,
    // as migration_25_fails_behind_a_long_transaction_and_recovers shows.)
    release_21().run(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let mut writing = db.begin().await.unwrap();
    sqlx::query("UPDATE devices SET last_used_at = now()").execute(&mut *writing).await.unwrap();
    sqlx::query(&format!(
        "INSERT INTO oauth_codes (code_hash, client_id, account_id, redirect_uri, code_challenge, scope, expires_at)
         VALUES (decode('01', 'hex'), 'buwiz-desktop', '{ana}', 'ebirforms://signin-callback', 'c', 'app', now())"
    ))
    .execute(&mut *writing)
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), release_22().run(&db))
        .await
        .expect("migration 22 waited for the writes")
        .unwrap();
    assert_eq!(versions(&db).await, (1..=22).collect::<Vec<_>>());
    writing.rollback().await.unwrap();

    // Behind a SHARE lock, 22 fails and records nothing.
    MIGRATOR.undo(&db, 21).await.unwrap();
    for table in ["oauth_codes", "devices"] {
        let mut stray = db.begin().await.unwrap();
        sqlx::query(&format!("LOCK TABLE {table} IN SHARE MODE")).execute(&mut *stray).await.unwrap();
        fails_and_records_nothing(db.clone()).await;
        assert_eq!(versions(&db).await, (1..=21).collect::<Vec<_>>(), "{table}");
        stray.rollback().await.unwrap();
    }

    buwiz_cloud::migrate(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    for _ in 0..db.size() {
        let setting: String = sqlx::query_scalar("SHOW lock_timeout").fetch_one(&db).await.unwrap();
        assert_eq!(setting, "0", "the pool's connections keep the default");
    }
}

/// The migrations of the release before reserved test roots: 1 to 22.
fn release_22() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 22).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// A test TIN's row an Admin made, at `root` and `branch`.
fn admin_test_row(account: Uuid, root: &str, branch: &str, status: &str, by: &str) -> String {
    format!(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ('{account}', 'personal', '{root}', '{branch}', 'TEST TAXPAYER', '{status}', now(), '{by}') RETURNING id"
    )
}

/// Migration 23: migration 13's check holds for every reserved root, and
/// only for those; going back to 22 refuses while a row holds a root 13
/// did not reserve, then puts 13's check back exactly; the way up works
/// again, by sqlx and by hand.
#[sqlx::test(migrations = false)]
async fn reserved_test_roots_go_back_to_22(db: PgPool) {
    release_22().run(&db).await.unwrap();
    let schema_22 = schema(&db).await;
    let check = "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'tin_claims_test_tin_check'";
    let check_22: String = sqlx::query_scalar(check).fetch_one(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    // A zero-root test TIN from 13 stays as it is.
    let zeros = id(&db, &admin_test_row(ana, "000000000", "00000", "approved", "admin")).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let validated: bool =
        sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conname = 'tin_claims_test_tin_check'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(validated);

    let insert = |root: &str, status: &str, extra: &str, values: &str| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status{extra})
             VALUES ('{ana}', 'personal', '{root}', '00009', 'TEST TAXPAYER', '{status}'{values}) RETURNING id"
        )
    };
    for root in buwiz_cloud::tin::TEST_ROOTS {
        for (status, extra, values) in [
            ("unverified", "", ""),
            ("pending", "", ""),
            ("approved", ", decided_at, verified_by", ", now(), 'staff'"),
            ("approved", ", decided_at, verified_by", ", now(), 'auto'"),
            ("pending", ", verified_by", ", 'admin'"),
            ("rejected", ", verified_by", ", 'admin'"),
        ] {
            fails_with(&db, &insert(root, status, extra, values), "tin_claims_test_tin_check").await;
        }
        let mut branch = 0;
        for (status, by) in [("approved", "seed"), ("removed", "admin"), ("revoked", "seed")] {
            branch += 1;
            id(&db, &admin_test_row(ana, root, &format!("{branch:05}"), status, by)).await;
        }
    }
    // A real TIN is as before, and so is a near miss of a reserved root.
    for root in ["000123453", "111111113"] {
        exec(&db, &insert(root, "unverified", "", "")).await;
    }

    // A dry-run return on one of them.
    let test_claim =
        id(&db, "SELECT id FROM tin_claims WHERE tin_root = '111111114' ORDER BY branch_code LIMIT 1").await;
    exec(&db, &stored_return(ana, test_claim)).await;

    // Back to 22: refused while 111-111-114 has a row, ended ones too, and
    // it says to keep the rows and their returns; nothing is deleted.
    let refused = MIGRATOR.undo(&db, 22).await.unwrap_err().to_string();
    assert!(refused.contains("3 row(s) hold the test root 111-111-114"), "{refused}");
    // (25 and 24 went back on their own first: with no PIN reset and no
    // audit line from the app, they never refuse.)
    for words in [
        "Stop the rollback",
        "Do not delete these rows or their submissions and tickets",
        "end each claim on the staff pages with a reason (removed or revoked)",
        "write to the owner, who decides",
    ] {
        assert!(refused.contains(words), "{words}: {refused}");
    }
    assert_eq!(versions(&db).await, (1..=23).collect::<Vec<_>>());
    assert_eq!(returns_of(&db, test_claim).await, 1);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE tin_root = '111111114'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 3);
    // (The test's own clean-up; the runbook never deletes them.)
    exec(&db, &format!("DELETE FROM submissions WHERE claim_id = '{test_claim}'")).await;
    exec(&db, "DELETE FROM tin_claims WHERE tin_root = '111111114'").await;
    MIGRATOR.undo(&db, 22).await.unwrap();
    assert_eq!(versions(&db).await, (1..=22).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_22, "the schema is migration 22's");
    assert_eq!(sqlx::query_scalar::<_, String>(check).fetch_one(&db).await.unwrap(), check_22);
    // At 22, 111-111-114 is an ordinary TIN again, and zeros still checked.
    exec(&db, &insert("111111114", "unverified", "", "")).await;
    fails_with(&db, &insert("000000000", "unverified", "", ""), "tin_claims_test_tin_check").await;
    release_22().run(&db).await.unwrap();
    exec(&db, "DELETE FROM tin_claims WHERE tin_root = '111111114'").await;

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
        include_str!("../migrations/0023_test_roots.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=22).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_22);
    assert_eq!(sqlx::query_scalar::<_, String>(check).fetch_one(&db).await.unwrap(), check_22);
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE id = $1").bind(zeros).fetch_one(&db).await.unwrap();
    assert_eq!(kept, 1);
}

/// Migration 23 refuses to run while a row holds a reserved root and is not
/// a test TIN, and names each such row: at 22 a person's claim on
/// 111-111-114, in any status (even one an Admin made active), is a real
/// TIN. Nothing changes; once the rows are handled it goes in.
#[sqlx::test(migrations = false)]
async fn migration_23_refuses_a_real_claim_on_a_reserved_root(db: PgPool) {
    release_22().run(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let pending = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ('{ana}', 'personal', '111111114', '00000', 'JUAN REAL', 'pending') RETURNING id"
        ),
    )
    .await;
    // Activated by an Admin without papers: still a real person's TIN.
    let activated = id(&db, &admin_test_row(ana, "111111114", "00001", "approved", "admin")).await;
    // A return the release before sent for it as a real TIN.
    exec(&db, &stored_return(ana, activated)).await;
    let refused = MIGRATOR.run(&db).await.unwrap_err().to_string();
    assert!(refused.contains("refusing to reserve the test roots"), "{refused}");
    for words in [
        "Stop the deploy",
        "Do not delete these rows or their submissions and tickets",
        "end each claim on the staff pages with a reason (removed or revoked)",
        "write to the owner, who decides",
    ] {
        assert!(refused.contains(words), "{words}: {refused}");
    }
    assert_eq!(returns_of(&db, activated).await, 1, "the return is kept");
    for (claim, branch, status, by) in
        [(pending, "00000", "pending", "(none)"), (activated, "00001", "approved", "admin")]
    {
        let named =
            format!("id={claim} account_id={ana} root=111111114 branch={branch} status={status} verified_by={by}");
        assert!(refused.contains(&named), "{named}: {refused}");
    }
    assert_eq!(versions(&db).await, (1..=22).collect::<Vec<_>>());
    let check: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'tin_claims_test_tin_check'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(!check.contains("111111114"), "{check}");

    // (The test's own clean-up, to see it go in; the runbook never deletes
    // a claim, a ticket or a return.)
    exec(&db, &format!("DELETE FROM submissions WHERE claim_id = '{activated}'")).await;
    exec(&db, "DELETE FROM tin_claims WHERE tin_root = '111111114'").await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// A sent return on `claim`.
fn stored_return(account: Uuid, claim: Uuid) -> String {
    format!(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, sent_at)
         VALUES ('{account}', '{claim}', '1601Cv2018', '062025', '11111111400000-1601Cv2018-062025#a@example.test#.xml',
             decode('dd', 'hex'), 'sent', now())"
    )
}

async fn returns_of(db: &PgPool, claim: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM submissions WHERE claim_id = $1").bind(claim).fetch_one(db).await.unwrap()
}

/// What in `text` deletes or rewrites a return, a ticket or a claim:
/// any case, any spacing, a schema-qualified name (`public.submissions`,
/// `public . submissions`) or a quoted one (`"submissions"`), `ONLY` and
/// `IF EXISTS`, any `TRUNCATE` at all, `DROP TABLE`, and an `ALTER TABLE`
/// that drops something from `submissions` or `tickets`.
fn rewrites_returns(text: &str) -> Option<String> {
    let flat = text.to_ascii_lowercase().replace('"', "");
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.replace(" .", ".").replace(". ", ".").replace("public.", "");
    let flat = flat.replace(" only ", " ").replace(" if exists ", " ");
    if flat.contains("truncate") {
        return Some("truncate".into());
    }
    for table in ["submissions", "tickets", "tin_claims"] {
        for verb in ["delete from", "update", "drop table"] {
            if table == "tin_claims" && verb == "update" {
                continue;
            }
            let statement = format!("{verb} {table}");
            if flat.contains(&statement) {
                return Some(statement);
            }
        }
    }
    for statement in flat.split(';') {
        for table in ["submissions", "tickets"] {
            if statement.contains(&format!("alter table {table}")) && statement.contains(" drop ") {
                return Some(format!("alter table {table} ... drop"));
            }
        }
    }
    flat.contains("deleted with its tickets").then(|| "deleted with its tickets".into())
}

/// Migration 23's files and runbook never delete or rewrite a return or a
/// ticket: a claim on 111-111-114 from before it may hold real filings.
/// The runbook stops, keeps them, ends the claim with a reason and writes
/// to the owner, and states the reservation's limit.
#[test]
fn migration_23_never_deletes_returns_or_tickets() {
    for caught in [
        "DELETE FROM public.\"submissions\" WHERE true",
        "Update\n  \"Tickets\" SET jws = ''",
        "truncate table tin_claims, submissions",
        "TRUNCATE ONLY tickets",
        "delete from only public.tickets",
        "DELETE FROM Tin_Claims",
        "delete from public . submissions",
        "UPDATE public .\n tickets SET jws = ''",
        "DROP TABLE submissions",
        "drop table if exists public.\"tickets\" cascade",
        "ALTER TABLE submissions DROP COLUMN receipt_jws",
        "alter table only public . tickets\n  drop column jws",
        "ALTER TABLE IF EXISTS \"submissions\" DROP CONSTRAINT submissions_status_check",
    ] {
        assert!(rewrites_returns(caught).is_some(), "{caught}");
    }
    assert_eq!(rewrites_returns("DELETE FROM _sqlx_migrations WHERE version = 23"), None);
    assert_eq!(rewrites_returns("ALTER TABLE tin_claims DROP CONSTRAINT tin_claims_test_tin_check;"), None);
    let deploy = include_str!("../docs/deploy.md");
    let section = deploy.split("## Migration 23 (reserved test roots)").nth(1).expect("the section");
    let section = &section[..section.find("\n## ").unwrap()];
    for (name, text) in [
        ("up", include_str!("../migrations/0023_test_roots.up.sql")),
        ("down", include_str!("../migrations/0023_test_roots.down.sql")),
        ("docs/deploy.md", section),
    ] {
        assert_eq!(rewrites_returns(text), None, "{name}");
    }
    let flat = section.split_whitespace().collect::<Vec<_>>().join(" ");
    for words in [
        "The reservation assumes 111-111-114 is nobody's real TIN; if it is someone's, that person cannot register it and is sent to support, and a claim already holding it stops the deploy.",
        "Stop the deploy.",
        "Keep that account's submissions and tickets exactly as they are",
        "End the claim the normal staff way, with a reason",
        "Write to the owner",
        "No step here deletes or changes a submission or a ticket.",
    ] {
        assert!(flat.contains(words), "{words}");
    }
}

/// The release before reserved test roots never starts on a database at
/// 23: its Gatekeeper runs its migrations first thing (src/lib.rs), and
/// sqlx refuses any applied migration the binary does not embed, whatever
/// the rows hold (a 111-111-114 test TIN is stored here only to show the
/// case that matters). Nothing turns the check off. It covers the
/// Gatekeeper's start only: not the Sender, which has no database, nor the
/// `seed` and `bir` subcommands, which do not run the migrations. The
/// Gatekeeper's guards on a test TIN's job (the reserved route, and the
/// `dry_run` frame) and the runbook's lines in docs/deploy.md cover those.
#[sqlx::test(migrations = false)]
async fn the_release_before_never_starts_on_reserved_roots(db: PgPool) {
    assert!(!MIGRATOR.ignore_missing, "the Gatekeeper must refuse a database newer than itself");
    release_22().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    id(&db, &admin_test_row(ana, "111111114", "00000", "approved", "admin")).await;
    let latest = *versions(&db).await.last().unwrap();

    let refused = release_22().run(&db).await.unwrap_err();
    assert!(
        matches!(refused, sqlx::migrate::MigrateError::VersionMissing(version) if version > 22 && version <= latest),
        "{refused}"
    );
    // The refusal changed nothing.
    assert_eq!(*versions(&db).await.last().unwrap(), latest);
}

/// The migrations of the release before migration 24: 1 to 23.
fn release_23() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 23).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// The check on an audit line's source, as Postgres writes it.
const SOURCE_CHECK: &str =
    "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'claim_audit_source_check'";

/// An audit line of `account` from `source`, as the app's add writes one.
fn audit_line(account: Uuid, source: &str) -> String {
    format!(
        "INSERT INTO claim_audit
             (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source, claim_kind)
         VALUES (gen_random_uuid(), '{account}', '***-***-453-00000', 'created', 'new', '{account}', 'ana@example.test',
             'added from the app', '{source}', 'personal')"
    )
}

async fn audit_lines(db: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT source FROM claim_audit ORDER BY source").fetch_all(db).await.unwrap()
}

/// Migration 24: an audit line may come from the app (`source` 'app'), and
/// from nowhere else new; the lines already there stay. The release before
/// (at 23) never starts on it. Going back to 23 refuses while a line from
/// the app exists, by sqlx and by hand, deleting and changing nothing; with
/// none, it puts migration 11's check back exactly, and the release before
/// starts. The way up works again.
#[sqlx::test(migrations = false)]
async fn audit_lines_from_the_app_block_going_back_to_23(db: PgPool) {
    release_23().run(&db).await.unwrap();
    let schema_23 = schema(&db).await;
    let check_23: String = sqlx::query_scalar(SOURCE_CHECK).fetch_one(&db).await.unwrap();
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    for source in ["web", "auto", "seed"] {
        exec(&db, &audit_line(ana, source)).await;
    }
    fails_with(&db, &audit_line(ana, "app"), "claim_audit_source_check").await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let validated: bool =
        sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conname = 'claim_audit_source_check'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(validated);
    exec(&db, &audit_line(ana, "app")).await;
    fails_with(&db, &audit_line(ana, "phone"), "claim_audit_source_check").await;
    assert_eq!(audit_lines(&db).await, ["app", "auto", "seed", "web"]);
    // The release before refuses to start on 24, whatever the rows hold.
    let refused = release_23().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(24)), "{refused}");

    // Back to 23: refused while a line from the app exists; nothing changes.
    // (25 goes back first, on its own: with no PIN reset it never refuses.
    // A newer migration goes before it, on its own too, so 24's own check
    // is only read once they have.)
    MIGRATOR.undo(&db, 24).await.unwrap();
    let check_24: String = sqlx::query_scalar(SOURCE_CHECK).fetch_one(&db).await.unwrap();
    assert!(check_24.contains("'app'"), "{check_24}");
    let refused = MIGRATOR.undo(&db, 23).await.unwrap_err().to_string();
    assert!(refused.contains("1 claim_audit line(s) came from the app"), "{refused}");
    for words in ["Stop the rollback", "Do not delete or change these lines", "Go forward instead"] {
        assert!(refused.contains(words), "{words}: {refused}");
    }
    let mut tx = db.begin().await.unwrap();
    let by_hand = sqlx::raw_sql(include_str!("../migrations/0024_app_audit_source.down.sql"))
        .execute(&mut *tx)
        .await
        .unwrap_err()
        .to_string();
    assert!(by_hand.contains("came from the app"), "{by_hand}");
    drop(tx);
    assert_eq!(versions(&db).await, (1..=24).collect::<Vec<_>>());
    assert_eq!(audit_lines(&db).await, ["app", "auto", "seed", "web"]);
    assert_eq!(sqlx::query_scalar::<_, String>(SOURCE_CHECK).fetch_one(&db).await.unwrap(), check_24);

    // (The test's own clean-up; the runbook never deletes an audit line.)
    exec(&db, "DELETE FROM claim_audit WHERE source = 'app'").await;
    MIGRATOR.undo(&db, 23).await.unwrap();
    assert_eq!(versions(&db).await, (1..=23).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_23, "the schema is migration 23's");
    assert_eq!(sqlx::query_scalar::<_, String>(SOURCE_CHECK).fetch_one(&db).await.unwrap(), check_23);
    assert_eq!(audit_lines(&db).await, ["auto", "seed", "web"]);
    release_23().run(&db).await.unwrap();
    fails_with(&db, &audit_line(ana, "app"), "claim_audit_source_check").await;

    // Up again, then back by hand (25's down file first).
    MIGRATOR.run(&db).await.unwrap();
    back_to_25(&db).await;
    for down in [
        include_str!("../migrations/0025_pin_resets.down.sql"),
        include_str!("../migrations/0024_app_audit_source.down.sql"),
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions(&db).await, (1..=23).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_23);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 24 runs under its own lock_timeout: behind a transaction open
/// on `claim_audit` it fails within seconds instead of waiting, records
/// nothing and changes nothing; once that transaction ends, it goes in.
#[sqlx::test(migrations = false)]
async fn migration_24_fails_behind_a_long_transaction_and_recovers(db: PgPool) {
    release_23().run(&db).await.unwrap();
    let schema_23 = schema(&db).await;
    let mut stray = db.begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM claim_audit").execute(&mut *stray).await.unwrap();
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), buwiz_cloud::migrate(&db))
        .await
        .expect("the migration waited for the lock without end");
    let error = outcome.expect_err("the migration ran past an open transaction").to_string();
    assert!(error.contains("lock timeout"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(versions(&db).await, (1..=23).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_23, "nothing of migration 24 is left");
    stray.rollback().await.unwrap();
    buwiz_cloud::migrate(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// The migrations of the release before migration 25: 1 to 24.
fn release_24() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 24).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// The three checks migration 25 widens, as Postgres writes them.
async fn pin_reset_checks(db: &PgPool) -> Vec<(String, String, bool)> {
    sqlx::query_as(
        "SELECT conname::text, pg_get_constraintdef(oid), convalidated FROM pg_constraint
         WHERE conname IN ('email_codes_purpose_check', 'account_audit_action_check', 'account_audit_source_check')
         ORDER BY conname",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// An `account_audit` line of `account` with `action` from `source`.
fn account_line(account: Uuid, action: &str, source: &str) -> String {
    format!(
        "INSERT INTO account_audit (account_id, action, actor_id, actor_email, source, reason)
         VALUES ('{account}', '{action}', '{account}', 'ana@example.test', '{source}', 'device Test Mac')"
    )
}

/// An `email_codes` row of `purpose`.
fn code_of(purpose: &str) -> String {
    format!(
        "INSERT INTO email_codes (email, code_hash, expires_at, purpose)
         VALUES ('ana@example.test', decode('01', 'hex'), now() + interval '5 minutes', '{purpose}')"
    )
}

/// Migration 25 refuses to go back by sqlx and by hand, changing nothing,
/// with words that say why.
async fn going_back_to_24_is_refused(db: &PgPool, what: &str) {
    back_to_25(db).await;
    let schema_25 = schema(db).await;
    let refused = MIGRATOR.undo(db, 24).await.unwrap_err().to_string();
    assert!(refused.contains(what), "{what}: {refused}");
    for words in [
        "The way back is forward only once the first reset is verified; unverified starts age out in 30 days.",
        "Stop the rollback",
        "Do not delete or change these rows",
        "Go forward instead",
    ] {
        assert!(refused.contains(words), "{words}: {refused}");
    }
    let mut tx = db.begin().await.unwrap();
    let by_hand =
        sqlx::raw_sql(include_str!("../migrations/0025_pin_resets.down.sql")).execute(&mut *tx).await.unwrap_err();
    assert!(by_hand.to_string().contains(what), "{by_hand}");
    drop(tx);
    assert_eq!(versions(db).await, (1..=25).collect::<Vec<_>>());
    assert_eq!(schema(db).await, schema_25, "the refusal changed nothing");
}

/// Migration 25: a code may be for a PIN reset, an account's history may
/// have a `pin_reset_verified` line from the app, and `pin_resets` holds
/// the requests (with `notified_at`), deleted with their account, device or
/// sign-in. The release before (at 24) never starts on it. Going back to 24
/// refuses once a reset was verified (a verified request, such a line, any
/// line from the app, or a used reset code), by sqlx and by hand, deleting
/// and changing nothing; starts never verified do not block, and go with
/// it. It then puts back 24's checks exactly and drops the table, and the
/// release before starts. The way up works again.
#[sqlx::test(migrations = false)]
async fn pin_resets_block_going_back_to_24(db: PgPool) {
    release_24().run(&db).await.unwrap();
    let schema_24 = schema(&db).await;
    let checks_24 = pin_reset_checks(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    exec(&db, &code_of("app_sign_in")).await;
    exec(&db, &account_line(ana, "deleted", "web")).await;
    fails_with(&db, &code_of("pin_reset"), "email_codes_purpose_check").await;
    fails_with(&db, &account_line(ana, "pin_reset_verified", "web"), "account_audit_action_check").await;
    fails_with(&db, &account_line(ana, "signed_out", "app"), "account_audit_source_check").await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let checks_25 = pin_reset_checks(&db).await;
    assert!(checks_25.iter().all(|(_, _, validated)| *validated), "{checks_25:?}");
    assert!(checks_25[0].1.contains("'pin_reset_verified'") && checks_25[1].1.contains("'app'"), "{checks_25:?}");
    assert!(checks_25[2].1.contains("'pin_reset'"), "{checks_25:?}");
    // Nothing else new.
    fails_with(&db, &code_of("pin"), "email_codes_purpose_check").await;
    fails_with(&db, &account_line(ana, "pin_reset", "app"), "account_audit_action_check").await;
    fails_with(&db, &account_line(ana, "signed_out", "phone"), "account_audit_source_check").await;

    // The release before refuses to start on 25.
    let refused = release_24().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(25)), "{refused}");

    // A request: deleted with its device, its sign-in or its account; its
    // code, when deleted, leaves it.
    let grant = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ('{ana}', 'buwiz-desktop', 'app') RETURNING id"),
    )
    .await;
    let device = id(
        &db,
        &format!(
            "INSERT INTO devices (account_id, grant_id, public_key, name)
             VALUES ('{ana}', '{grant}', decode(repeat('cd', 32), 'hex'), 'Test Mac') RETURNING id"
        ),
    )
    .await;
    let code = id(
        &db,
        "INSERT INTO email_codes (email, code_hash, expires_at, purpose)
         VALUES ('ana@example.test', decode('02', 'hex'), now() + interval '5 minutes', 'pin_reset') RETURNING id",
    )
    .await;
    let request = |device: &str| {
        format!(
            "INSERT INTO pin_resets (account_id, device_id, grant_id, device_name, code_id, expires_at)
             VALUES ('{ana}', {device}, '{grant}', 'Test Mac', '{code}', now() + interval '5 minutes') RETURNING id"
        )
    };
    let on_device = id(&db, &request(&format!("'{device}'"))).await;
    let practice = id(&db, &request("NULL")).await;
    fails_not_null(
        &db,
        &format!("INSERT INTO pin_resets (account_id, grant_id, expires_at) VALUES ('{ana}', '{grant}', now())"),
    )
    .await;
    exec(&db, &format!("DELETE FROM email_codes WHERE id = '{code}'")).await;
    let codes: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT code_id FROM pin_resets ORDER BY id").fetch_all(&db).await.unwrap();
    assert_eq!(codes, [None, None]);
    exec(&db, &format!("DELETE FROM devices WHERE id = '{device}'")).await;
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM pin_resets").fetch_all(&db).await.unwrap();
    assert_eq!(left, [practice], "{on_device} went with its device");

    // Back to 24: refused once a reset was verified, and only then.
    exec(&db, "UPDATE pin_resets SET used_at = now(), notified_at = now()").await;
    going_back_to_24_is_refused(&db, "1 verified pin_resets row(s)").await;
    // (The test's own clean-ups below; the runbook never deletes or
    // changes a blocking row.)
    exec(&db, "UPDATE pin_resets SET used_at = NULL, notified_at = NULL").await;
    exec(&db, &account_line(ana, "pin_reset_verified", "app")).await;
    going_back_to_24_is_refused(&db, "1 account_audit line(s) of a PIN reset").await;
    exec(&db, "DELETE FROM account_audit WHERE action = 'pin_reset_verified'").await;
    exec(&db, &account_line(ana, "signed_out", "app")).await;
    going_back_to_24_is_refused(&db, "1 account_audit line(s) of a PIN reset").await;
    exec(&db, "DELETE FROM account_audit WHERE source = 'app'").await;
    exec(&db, &code_of("pin_reset")).await;
    exec(&db, "UPDATE email_codes SET consumed_at = now() WHERE purpose = 'pin_reset'").await;
    going_back_to_24_is_refused(&db, "1 used email_codes row(s) of purpose pin_reset").await;
    exec(&db, "UPDATE email_codes SET consumed_at = NULL WHERE purpose = 'pin_reset'").await;
    // An account deleted with its requests leaves none.
    let bob = id(&db, "INSERT INTO accounts (email) VALUES ('bob@example.test') RETURNING id").await;
    let bobs = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ('{bob}', 'buwiz-desktop', 'app') RETURNING id"),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO pin_resets (account_id, grant_id, device_name, expires_at, used_at)
             VALUES ('{bob}', '{bobs}', 'this device', now(), now())"
        ),
    )
    .await;
    exec(&db, &format!("DELETE FROM accounts WHERE id = '{bob}'")).await;
    // Left: a start never verified, and its unused code. They do not block,
    // and go with the way back.
    let unverified: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM pin_resets WHERE used_at IS NULL),
                (SELECT count(*) FROM email_codes WHERE purpose = 'pin_reset' AND consumed_at IS NULL)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(unverified, (1, 1));

    MIGRATOR.undo(&db, 24).await.unwrap();
    assert_eq!(versions(&db).await, (1..=24).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_24, "the schema is migration 24's");
    assert_eq!(pin_reset_checks(&db).await, checks_24);
    // The rows already there stay; the unused reset code went.
    let purposes: Vec<String> = sqlx::query_scalar("SELECT purpose FROM email_codes").fetch_all(&db).await.unwrap();
    assert_eq!(purposes, ["app_sign_in"]);
    release_24().run(&db).await.unwrap();
    fails_with(&db, &code_of("pin_reset"), "email_codes_purpose_check").await;

    // Up again, then back by hand.
    MIGRATOR.run(&db).await.unwrap();
    back_to_25(&db).await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0025_pin_resets.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, (1..=24).collect::<Vec<_>>());
    assert_eq!(schema(&db).await, schema_24);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 25 runs under its own lock_timeout: behind a transaction open
/// on `email_codes` (a read), or one that wrote to `devices` (as a signed
/// request does, which its new table's reference waits for), it fails
/// within seconds instead of waiting, records nothing and changes nothing;
/// once that transaction ends, it goes in.
#[sqlx::test(migrations = false)]
async fn migration_25_fails_behind_a_long_transaction_and_recovers(db: PgPool) {
    release_24().run(&db).await.unwrap();
    let schema_24 = schema(&db).await;
    for open in ["SELECT count(*) FROM email_codes", "UPDATE devices SET last_used_at = now()"] {
        let mut stray = db.begin().await.unwrap();
        sqlx::query(open).execute(&mut *stray).await.unwrap();
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(40), buwiz_cloud::migrate(&db))
            .await
            .expect("the migration waited for the lock without end");
        let error = outcome.expect_err("the migration ran past an open transaction").to_string();
        assert!(error.contains("lock timeout"), "{open}: {error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert_eq!(versions(&db).await, (1..=24).collect::<Vec<_>>());
        assert_eq!(schema(&db).await, schema_24, "{open}: nothing of migration 25 is left");
        stray.rollback().await.unwrap();
    }
    buwiz_cloud::migrate(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

fn release_25() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 25).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 26: the hand-off table and the widened claim-audit checks.
/// Up, the new actions and source hold and the table carries a link;
/// down refuses while a hand-off row or a hand-off audit line the old
/// release cannot hold exists, and otherwise puts the checks back word
/// for word and drops its own version row.
#[sqlx::test(migrations = false)]
async fn migration_26_up_and_down(db: PgPool) {
    release_25().run(&db).await.unwrap();
    let schema_25 = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 26).await.unwrap();

    // The table and the wider checks: a link row, and audit lines with
    // the new actions and the new source.
    let account: Uuid = sqlx::query_scalar("INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id")
        .fetch_one(&db)
        .await
        .unwrap();
    let claim: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status) VALUES ($1, 'personal', '123456789', '00000', 'ANA', 'unverified') RETURNING id",
    )
    .bind(account)
    .fetch_one(&db)
    .await
    .unwrap();
    exec(&db, &format!("INSERT INTO oauth_grants (account_id, client_id) VALUES ('{account}', 'buwiz-ebirforms')"))
        .await;
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM oauth_grants WHERE account_id = $1")
        .bind(account)
        .fetch_one(&db)
        .await
        .unwrap();
    exec(
        &db,
        &format!(
            "INSERT INTO claim_handoffs (claim_id, account_id, grant_id, token_hash, kinds, expires_at)
             VALUES ('{claim}', '{account}', '{grant}', decode('03', 'hex'), '{{tin_id}}', now() + interval '10 minutes')"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO claim_audit
                 (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source, claim_kind)
             VALUES ('{claim}', '{account}', '***-***-789-00000', 'handoff_created', 'new', '{account}', 'ana@example.test',
                     'added from the app', 'app', 'personal'),
                    ('{claim}', '{account}', '***-***-789-00000', 'file_added', 'new', '{account}', 'ana@example.test',
                     'added from the app', 'handoff', 'personal')"
        ),
    )
    .await;

    // Down refuses while those rows the old release cannot hold exist.
    let refused = MIGRATOR.undo(&db, 25).await.unwrap_err().to_string();
    assert!(
        refused.contains(
            "refusing to roll back: 2 claim_audit line(s) are of a phone handoff (action handoff_created or file_added, or source handoff), which the release before this one cannot hold. Stop the rollback. Do not delete or change these lines: they are the record of handoff links and the files that arrived by them. Go forward instead. docs/deploy.md (Migration 26) says what to do."
        ),
        "{refused}"
    );
    assert_eq!(versions(&db).await, embedded_through(26));

    // With the audit lines gone it puts the old checks back word for word
    // and drops its own version row — the links themselves stay: a live
    // link dies with the rollback and never blocks it (docs/deploy.md).
    // The new actions then fail the old check.
    exec(&db, "DELETE FROM claim_audit WHERE action IN ('handoff_created', 'file_added')").await;
    MIGRATOR.undo(&db, 25).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(25));
    assert_eq!(schema(&db).await, schema_25);
    let blocked = sqlx::query(&format!(
        "INSERT INTO claim_audit
             (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source, claim_kind)
         VALUES ('{claim}', '{account}', '***-***-789-00000', 'file_added', 'new', '{account}', 'ana@example.test',
                 'added from the app', 'handoff', 'personal')"
    ))
    .execute(&db)
    .await
    .unwrap_err()
    .to_string();
    assert!(blocked.contains("check"), "{blocked}");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// The migrations embedded by the release before tax profile details.
fn release_before_27() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version < 27).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 27: `claim_details` holds one encrypted details object per
/// account, TIN root and branch, with a positive version, a 12-byte nonce
/// and the writing sign-in's id. It deletes with its account. Going back
/// refuses while a row exists, deleting and changing nothing; empty, it
/// drops only this table and its own migration row, and the release before
/// starts. The way up works again.
#[sqlx::test(migrations = false)]
async fn claim_details_block_going_back_to_26(db: PgPool) {
    release_before_27().run(&db).await.unwrap();
    let schema_26 = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let grant = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ('{ana}', 'buwiz-desktop', 'app') RETURNING id"),
    )
    .await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 27).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(27));
    let refused = release_before_27().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(27)), "{refused}");

    let details = |account: Uuid, writer: Uuid| {
        format!(
            "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
             VALUES ('{account}', '123456789', '00000', 1, decode(repeat('ab', 12), 'hex'), decode(repeat('cd', 16), 'hex'), '{writer}')"
        )
    };
    exec(&db, &details(ana, grant)).await;
    for sql in [
        format!(
            "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
             VALUES ('{ana}', '12345678', '00001', 1, decode(repeat('ab', 12), 'hex'), decode('aa', 'hex'), '{grant}')"
        ),
        format!(
            "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
             VALUES ('{ana}', '123456780', '0000', 1, decode(repeat('ab', 12), 'hex'), decode('aa', 'hex'), '{grant}')"
        ),
        format!(
            "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
             VALUES ('{ana}', '123456780', '00001', 0, decode(repeat('ab', 12), 'hex'), decode('aa', 'hex'), '{grant}')"
        ),
        format!(
            "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
             VALUES ('{ana}', '123456780', '00001', 1, decode('ab', 'hex'), decode('aa', 'hex'), '{grant}')"
        ),
    ] {
        assert!(sqlx::raw_sql(&sql).execute(&db).await.is_err(), "{sql}");
    }
    exec(&db, &format!("DELETE FROM accounts WHERE id = '{ana}'")).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_details").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0, "the details went with their account");

    let bob = id(&db, "INSERT INTO accounts (email) VALUES ('bob@example.test') RETURNING id").await;
    let bobs = id(
        &db,
        &format!("INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ('{bob}', 'buwiz-desktop', 'app') RETURNING id"),
    )
    .await;
    exec(&db, &details(bob, bobs)).await;
    let schema_27 = schema(&db).await;
    let refused = MIGRATOR.undo(&db, 26).await.unwrap_err().to_string();
    assert!(refused.contains("refusing to roll back: 1 claim_details row(s) exist"), "{refused}");
    assert!(refused.contains("taxpayer registration details"), "{refused}");
    assert_eq!(versions(&db).await, embedded_through(27));
    assert_eq!(schema(&db).await, schema_27, "the refusal changed nothing");
    let mut tx = db.begin().await.unwrap();
    let by_hand =
        sqlx::raw_sql(include_str!("../migrations/0027_claim_details.down.sql")).execute(&mut *tx).await.unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{by_hand}");
    drop(tx);

    exec(&db, "DELETE FROM claim_details").await;
    MIGRATOR.undo(&db, 26).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(26));
    assert_eq!(schema(&db).await, schema_26, "only claim_details went");
    release_before_27().run(&db).await.unwrap();

    // Up again, then back by hand as the runbook does.
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 27).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(27));
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0027_claim_details.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(26));
    assert_eq!(schema(&db).await, schema_26);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 27).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(27));
}

/// The migrations embedded by the release before sharing.
fn release_before_28() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version < 28).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 28 (sharing a TIN): its tables, its one-live indexes, the
/// audit without foreign keys, the refused undo while rows exist, and the
/// empty undo restoring exactly the schema before it. The release before
/// never starts on it. The way up works again.
#[sqlx::test(migrations = false)]
async fn sharing_tables_block_going_back_to_27(db: PgPool) {
    release_before_28().run(&db).await.unwrap();
    let schema_before = schema(&db).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 28).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(28));
    let refused = release_before_28().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(28)), "{refused}");

    // The four tables are there, the audit with no foreign keys.
    for table in ["claim_grants", "claim_access_requests", "claim_invites", "grant_audit"] {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE tablename = $1")
            .bind(table)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(count, 1, "{table} missing");
    }
    let audit_fks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.table_constraints
         WHERE table_name = 'grant_audit' AND constraint_type = 'FOREIGN KEY'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audit_fks, 0, "the audit outlives rows and accounts: no foreign keys");
    // The audit names no email ever: there is no column for one.
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT column_name FROM information_schema.columns WHERE table_name = 'grant_audit'")
            .fetch_all(&db)
            .await
            .unwrap();
    assert!(!columns.iter().any(|column| column.contains("email")), "{columns:?}");

    // Rows: a grant, an ask, an invite, audit lines — all without emails.
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let bob = id(&db, "INSERT INTO accounts (email) VALUES ('bob@example.test') RETURNING id").await;
    let owner_row = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{bob}', 'business', '000777001', '00000', 'BOB CORP', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    let ana_row = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ('{ana}', 'business', '000777001', '00000', 'ANA CORP', 'unverified') RETURNING id"
        ),
    )
    .await;
    let grant = id(
        &db,
        &format!("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ('{owner_row}', '{ana_row}', 'file') RETURNING id"),
    )
    .await;
    let request = id(
        &db,
        &format!("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ('{ana_row}', '{owner_row}') RETURNING id"),
    )
    .await;
    let invite = id(
        &db,
        &format!(
            "INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role)
             VALUES ('{owner_row}', decode(repeat('ab', 32), 'hex'), 'r***@example.test', 'view') RETURNING id"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO grant_audit (action, owner_account_id, grantee_account_id, owner_claim_id, grantee_claim_id, grant_id, request_id, invite_id)
             VALUES ('asked', '{bob}', '{ana}', '{owner_row}', '{ana_row}', '{grant}', '{request}', '{invite}')"
        ),
    )
    .await;

    // One live grant per pair of rows; one open ask per row; one open
    // invite per row and address.
    fails_unique(
        &db,
        &format!("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ('{owner_row}', '{ana_row}', 'view')"),
    )
    .await;
    fails_unique(
        &db,
        &format!("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ('{ana_row}', '{owner_row}')"),
    )
    .await;
    fails_unique(
        &db,
        &format!(
            "INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role)
             VALUES ('{owner_row}', decode(repeat('ab', 32), 'hex'), 'r***@example.test', 'file')"
        ),
    )
    .await;
    // A revoked grant does not block a new one.
    exec(&db, &format!("UPDATE claim_grants SET revoked_at = now() WHERE id = '{grant}'")).await;
    exec(
        &db,
        &format!("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ('{owner_row}', '{ana_row}', 'view')"),
    )
    .await;

    // The undo refuses while rows exist, changing nothing.
    let schema_28 = schema(&db).await;
    let refused = MIGRATOR.undo(&db, 27).await.unwrap_err().to_string();
    assert!(refused.contains("refusing to roll back"), "{refused}");
    assert_eq!(versions(&db).await, embedded_through(28));
    assert_eq!(schema(&db).await, schema_28, "the refusal changed nothing");
    let mut tx = db.begin().await.unwrap();
    let by_hand =
        sqlx::raw_sql(include_str!("../migrations/0028_sharing.down.sql")).execute(&mut *tx).await.unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{by_hand}");
    drop(tx);

    // Every row out, then the undo takes the migration back and the schema
    // before it is restored exactly; the release before starts.
    for table in ["grant_audit", "claim_invites", "claim_access_requests", "claim_grants"] {
        exec(&db, &format!("DELETE FROM {table}")).await;
    }
    MIGRATOR.undo(&db, 27).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(27));
    assert_eq!(schema(&db).await, schema_before, "the schema before 28 is restored exactly");
    release_before_28().run(&db).await.unwrap();

    // Up again, then back by hand as the runbook does.
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 28).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0028_sharing.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(27));
    assert_eq!(schema(&db).await, schema_before);
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 28).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(28));
}

/// A statement that must fail on a unique index or constraint.
async fn fails_unique(db: &PgPool, sql: &str) {
    match sqlx::raw_sql(sql).execute(db).await {
        Err(sqlx::Error::Database(error)) => assert_eq!(error.code().as_deref(), Some("23505"), "{sql}: {error}"),
        other => panic!("{sql} should break a unique index: {other:?}"),
    }
}

/// The migrations of the release before object delete retries: 1 to 28.
fn release_before_29() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 28).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 29 (object delete retries): up adds the table, the function
/// and the trigger; the down file by hand restores migration 28's schema
/// exactly, its own versions row with it. A pending record blocks the down
/// file, changing nothing.
#[sqlx::test(migrations = false)]
async fn migration_29_up_and_down(db: PgPool) {
    release_before_29().run(&db).await.unwrap();
    let schema_before = schema(&db).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 29).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(29));
    let refused = release_before_29().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(29)), "{refused}");
    assert!(schema(&db).await.iter().any(|line| line.contains("document_object_retries")));

    // A pending record blocks the down file, changing nothing.
    exec(&db, "INSERT INTO document_object_retries (object_key) VALUES ('claims/x/y')").await;
    let mut tx = db.begin().await.unwrap();
    let by_hand =
        sqlx::raw_sql(include_str!("../migrations/0029_object_retries.down.sql")).execute(&mut *tx).await.unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{by_hand}");
    drop(tx);
    assert!(
        schema(&db).await.iter().any(|line| line.contains("document_object_retries")),
        "the refusal changed nothing"
    );

    // The record out, the down file by hand restores the schema before
    // exactly, its own row with it.
    exec(&db, "DELETE FROM document_object_retries").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0029_object_retries.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(28));
    assert_eq!(schema(&db).await, schema_before, "the schema before 29 is restored exactly");
    release_before_29().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 29's `CREATE TRIGGER` waits for a transaction that wrote
/// `claim_documents` — bounded by the lock timeout, so it fails rather
/// than hangs, and recovers once the stray transaction ends.
#[sqlx::test(migrations = false)]
async fn migration_29_fails_behind_a_long_transaction_and_recovers(db: PgPool) {
    release_before_29().run(&db).await.unwrap();
    let mut stray = db.begin().await.unwrap();
    sqlx::query("UPDATE claim_documents SET id = id").execute(&mut *stray).await.unwrap();

    // 1 to 28 are already applied, so the run's only pending migration is 29.
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), MIGRATOR.run(&db)).await;
    match outcome {
        Ok(Err(error)) => assert!(error.to_string().contains("lock timeout"), "{error}"),
        Ok(Ok(())) => panic!("migration 29 ran behind the open write"),
        Err(_) => panic!("migration 29 hung behind the open write"),
    }
    stray.rollback().await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// The migrations of the release before the BIR confirmations: 1 to 29.
fn release_before_30() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 29).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 30 (the BIR's confirmations): up adds the table; the down
/// file by hand restores migration 29's schema exactly, its own versions
/// row with it. A stored confirmation blocks the down file, changing
/// nothing.
#[sqlx::test(migrations = false)]
async fn migration_30_up_and_down(db: PgPool) {
    release_before_30().run(&db).await.unwrap();
    let schema_before = schema(&db).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 30).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(30));
    let refused = release_before_30().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(30)), "{refused}");
    assert!(schema(&db).await.iter().any(|line| line.contains("tin_confirmations")));

    // A stored confirmation blocks the down file, changing nothing.
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'business', '000777001', '00000', 'ANA CORP', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext,
                                           file_name, received_at, signing_domain, size_bytes)
             VALUES ('{}', '{claim}', 'push-1', '\\x01', '\\x02', '\\x03', 'name', now(), 'bir.gov.ph', 10)",
            Uuid::new_v4()
        ),
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let by_hand = sqlx::raw_sql(include_str!("../migrations/0030_tin_confirmations.down.sql"))
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{by_hand}");
    drop(tx);
    assert!(schema(&db).await.iter().any(|line| line.contains("tin_confirmations")), "the refusal changed nothing");
    assert_eq!(versions(&db).await, embedded_through(30));

    // The row out, the down file by hand restores the schema before
    // exactly, its own row with it.
    exec(&db, "DELETE FROM tin_confirmations").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0030_tin_confirmations.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(29));
    assert_eq!(schema(&db).await, schema_before, "the schema before 30 is restored exactly");
    release_before_30().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

fn release_before_31() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 30).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Migration 31 (every accepted signature): up adds the table and gives
/// each stored confirmation its own signature's row; the down file by hand
/// restores migration 30's schema exactly, its own versions row with it.
/// A row with other bytes than its confirmation's signature blocks the
/// down file, changing nothing; the confirmation's own row does not.
#[sqlx::test(migrations = false)]
async fn migration_31_up_and_down(db: PgPool) {
    release_before_31().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'business', '000777001', '00000', 'ANA CORP', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    let confirmation = Uuid::new_v4();
    exec(
        &db,
        &format!(
            "INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext,
                                           file_name, received_at, signing_domain, size_bytes)
             VALUES ('{confirmation}', '{claim}', 'push-1', '\\x01', '\\x02', '\\x03', 'name', now(), 'bir.gov.ph', 10)"
        ),
    )
    .await;

    // Up: the stored confirmation gets its own signature's row.
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    let rows: Vec<(Vec<u8>, Uuid)> =
        sqlx::query_as("SELECT signature, confirmation_id FROM tin_confirmation_signatures")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows, vec![(vec![1u8], confirmation)]);
    MIGRATOR.undo(&db, 31).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(31));
    let refused = release_before_31().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(31)), "{refused}");

    // sqlx's own undo runs the down file too: the confirmation's own row
    // does not block it, and the up file gives it back.
    MIGRATOR.undo(&db, 30).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(30));
    assert_eq!(schema(&db).await, schema_before, "the undo restores the schema before 31");
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 31).await.unwrap();
    let rows: Vec<(Vec<u8>, Uuid)> =
        sqlx::query_as("SELECT signature, confirmation_id FROM tin_confirmation_signatures")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows, vec![(vec![1u8], confirmation)]);

    // A second signature blocks the down file, changing nothing.
    exec(
        &db,
        &format!(
            "INSERT INTO tin_confirmation_signatures (signature, confirmation_id) VALUES ('\\x09', '{confirmation}')"
        ),
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let by_hand = sqlx::raw_sql(include_str!("../migrations/0031_tin_confirmation_signatures.down.sql"))
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{by_hand}");
    drop(tx);
    assert!(
        schema(&db).await.iter().any(|line| line.contains("tin_confirmation_signatures")),
        "the refusal changed nothing"
    );
    assert_eq!(versions(&db).await, embedded_through(31));

    // That row out, the down file by hand restores the schema before
    // exactly, its own row with it, and the confirmation stays.
    exec(&db, "DELETE FROM tin_confirmation_signatures WHERE signature = '\\x09'").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0031_tin_confirmation_signatures.down.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(30));
    assert_eq!(schema(&db).await, schema_before, "the schema before 31 is restored exactly");
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&db).await.unwrap();
    assert_eq!(kept, 1);
    release_before_31().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// The migrations of the release before the mail boxes: 1 to 32.
fn release_before_33() -> Migrator {
    Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 32).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

const MIGRATION_33_DOWN: &str = include_str!("../migrations/0033_mail_boxes.down.sql");

/// Migration 33's down file, run by hand, refuses and changes nothing.
async fn going_back_to_32_is_refused(db: &PgPool, why: &str) {
    let mut tx = db.begin().await.unwrap();
    let by_hand = sqlx::raw_sql(MIGRATION_33_DOWN).execute(&mut *tx).await.unwrap_err();
    assert!(by_hand.to_string().contains("refusing to roll back"), "{why}: {by_hand}");
    tx.rollback().await.unwrap();
    assert_eq!(versions(db).await, embedded_through(33), "{why}");
}

/// Migration 33 (mail boxes) on a database with a share, its audit and a
/// letter of the BIR's: up leaves each as it was, no mail lent and the
/// letter no test, and the audit takes the two new actions. Mail that is
/// lent, or an audit line that says it was, blocks the down file. Without
/// them it restores migration 32's schema exactly, its own versions row
/// with it: test letters and read marks go, the BIR's letters stay.
#[sqlx::test(migrations = false)]
async fn migration_33_up_and_down(db: PgPool) {
    release_before_33().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let bob = id(&db, "INSERT INTO accounts (email) VALUES ('bob@example.test') RETURNING id").await;
    let row = |account: Uuid, status: &str, verified_by: &str| {
        format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{account}', 'business', '000777001', '00000', 'ANA CORP', '{status}', now(), {verified_by}) RETURNING id"
        )
    };
    let owner_row = id(&db, &row(ana, "approved", "'staff'")).await;
    let firm_row = id(&db, &row(bob, "unverified", "NULL")).await;
    exec(
        &db,
        &format!(
            "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ('{owner_row}', '{firm_row}', 'file');
             INSERT INTO grant_audit (action, owner_account_id) VALUES ('answered', '{ana}')"
        ),
    )
    .await;
    let letter = |delivery: &str, columns: &str, values: &str| {
        format!(
            "INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext,
                                           file_name, received_at, signing_domain, size_bytes{columns})
             VALUES (gen_random_uuid(), '{owner_row}', '{delivery}', decode(md5('{delivery}'), 'hex'), '\\x02', '\\x03',
                     'name', now(), 'bir.gov.ph', 10{values}) RETURNING id"
        )
    };
    let from_the_bir = id(&db, &letter("push-1", "", "")).await;

    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
    MIGRATOR.undo(&db, 33).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(33));
    let refused = release_before_33().run(&db).await.unwrap_err();
    assert!(matches!(refused, sqlx::migrate::MigrateError::VersionMissing(33)), "{refused}");
    let as_it_was: bool = sqlx::query_scalar(
        "SELECT (SELECT bool_and(mail_since IS NULL) FROM claim_grants)
            AND (SELECT bool_and(NOT test) FROM tin_confirmations)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(as_it_was, "no mail is lent, and the letter is no test");

    // A test letter names no return, and the audit takes the new actions
    // and still no unknown one.
    fails_with(
        &db,
        "UPDATE tin_confirmations SET test = true, ticket_jti = gen_random_uuid(), form_type = '1601Cv2018',
             period = '112026', bir_received_at = now()",
        "tin_confirmations_test_check",
    )
    .await;
    exec(&db, "INSERT INTO grant_audit (action) VALUES ('mail_on'), ('mail_off'), ('filed')").await;
    fails_with(&db, "INSERT INTO grant_audit (action) VALUES ('mail_read')", "grant_audit_action_check").await;

    going_back_to_32_is_refused(&db, "the audit says the mail was lent").await;
    exec(&db, "DELETE FROM grant_audit WHERE action IN ('mail_on', 'mail_off')").await;
    exec(&db, "UPDATE claim_grants SET mail_since = now()").await;
    going_back_to_32_is_refused(&db, "the mail is lent").await;
    exec(&db, "UPDATE claim_grants SET mail_since = NULL").await;

    id(&db, &letter("typed-1", ", test", ", true")).await;
    exec(
        &db,
        &format!("INSERT INTO tin_mail_reads (confirmation_id, account_id) SELECT id, '{ana}' FROM tin_confirmations"),
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(MIGRATION_33_DOWN).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(32));
    assert_eq!(schema(&db).await, schema_before, "the schema before 33 is restored exactly");
    let letters: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tin_confirmations").fetch_all(&db).await.unwrap();
    assert_eq!(letters, [from_the_bir]);
    let kept: (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM claim_grants), (SELECT count(*) FROM grant_audit)")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(kept, (1, 2), "the share and its audit stay");
    release_before_33().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 34 (the person behind a claim): up takes the new reason and
/// still no unknown one. The down file refuses while details are kept or a
/// claim was sent back for them; without them it restores migration 33's
/// schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_34_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 33).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0034_claim_people.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, fix_reasons)
             VALUES ('{ana}', 'personal', '123456789', '00000', 'ANA', 'needs_fix', ARRAY['blurry']) RETURNING id"
        ),
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 34).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(34));

    fails_with(&db, "UPDATE tin_claims SET fix_reasons = ARRAY['other']", "tin_claims_fix_reasons_check").await;
    let blocks = [
        (
            "UPDATE tin_claims SET fix_reasons = ARRAY['person_details_missing']".to_owned(),
            "UPDATE tin_claims SET fix_reasons = ARRAY['blurry']",
        ),
        (
            format!(
                "INSERT INTO claim_people (claim_id, nonce, ciphertext) VALUES ('{claim}', decode(repeat('01', 12), 'hex'), '\\x02')"
            ),
            "DELETE FROM claim_people",
        ),
    ];
    for (block, unblock) in blocks {
        exec(&db, &block).await;
        let mut tx = db.begin().await.unwrap();
        let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
        assert!(refused.to_string().contains("refusing to roll back"), "{block}: {refused}");
        tx.rollback().await.unwrap();
        assert_eq!(versions(&db).await, embedded_through(34));
        exec(&db, unblock).await;
    }

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(33));
    assert_eq!(schema(&db).await, schema_before, "the schema before 34 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 35 (the TIN check helper): the claim history takes its line and
/// still no unknown one. The down file refuses while there is such a line;
/// without one it restores migration 34's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_35_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 34).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0035_tin_check.down.sql");
    let line = |action: &str| {
        format!(
            "INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, source)
             VALUES (gen_random_uuid(), gen_random_uuid(), '***-***-789-00000', '{action}', 'pending',
                     gen_random_uuid(), 'staff@example.test', 'app')"
        )
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 35).await.unwrap();
    fails_with(&db, &line("other"), "claim_audit_action_check").await;
    exec(&db, &line("file_added")).await;
    for action in ["tin_check_read", "bir_matched", "bir_differs"] {
        exec(&db, "DELETE FROM claim_audit WHERE action <> 'file_added'").await;
        exec(&db, &line(action)).await;
        let mut tx = db.begin().await.unwrap();
        let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
        assert!(refused.to_string().contains("refusing to roll back"), "{action}: {refused}");
        tx.rollback().await.unwrap();
    }

    exec(&db, "DELETE FROM claim_audit WHERE action <> 'file_added'").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(34));
    assert_eq!(schema(&db).await, schema_before, "the schema before 35 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 36 (the filing record): the down file goes back to migration
/// 35's schema exactly, with a record or without: the sends it was made
/// from stay.
#[sqlx::test(migrations = false)]
async fn migration_36_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 35).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0036_filed_returns.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'business', '000777001', '00000', 'ANA CORP', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 36).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(36));
    exec(
        &db,
        &format!(
            "INSERT INTO filed_returns (owner_claim_id, form_family, period, state) VALUES ('{claim}', '1701Q', '2026Q1', 'filed')"
        ),
    )
    .await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(35));
    assert_eq!(schema(&db).await, schema_before, "the schema before 36 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 37 (returns kept online): the down file refuses while a return
/// is kept and not for the mark of a deleted one; then it restores migration
/// 36's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_37_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 36).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0037_saved_returns.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 37).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(37));
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    exec(
        &db,
        &format!(
            "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family, period_key,
                 state, version, size_bytes, nonce, ciphertext, written_by)
             VALUES ('{ana}', gen_random_uuid(), '000777001', '00000', '1701Qv2018', '2026Q1', '1701Q', '2026Q1',
                 'draft', 1, 1, decode(repeat('01', 12), 'hex'), '\\x02', gen_random_uuid())"
        ),
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE saved_returns SET deleted_at = now(), nonce = NULL, ciphertext = NULL").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(36));
    assert_eq!(schema(&db).await, schema_before, "the schema before 37 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 38 (what a share shows of returns): every share there is shows
/// nothing. The down file refuses once an owner has chosen; without that it
/// restores migration 37's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_38_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 37).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0038_returns_view.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 38).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(38));
    fails_with(&db, "INSERT INTO grant_audit (action) VALUES ('other')", "grant_audit_action_check").await;
    exec(&db, "INSERT INTO grant_audit (action, detail) VALUES ('returns_view', 'all')").await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM grant_audit").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(37));
    assert_eq!(schema(&db).await, schema_before, "the schema before 38 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 39 (filed returns handed over to the owner): nothing is marked
/// at first. The down file refuses once one was handed over; without that it
/// restores migration 38's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_39_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 38).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0039_handed_over.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 39).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(39));
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    exec(
        &db,
        &format!(
            "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family, period_key,
                 state, version, size_bytes, nonce, ciphertext, written_by, handed_over)
             VALUES ('{ana}', gen_random_uuid(), '000777001', '00000', '1701Qv2018', '2026Q1', '1701Q', '2026Q1',
                 'filed', 1, 1, decode(repeat('01', 12), 'hex'), '\\x02', gen_random_uuid(), true)"
        ),
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE saved_returns SET handed_over = false").await;
    fails_with(&db, "INSERT INTO grant_audit (action) VALUES ('other')", "grant_audit_action_check").await;
    exec(&db, "INSERT INTO grant_audit (action) VALUES ('return_given')").await;
    let mut tx = db.begin().await.unwrap();
    assert!(sqlx::raw_sql(down).execute(&mut *tx).await.is_err(), "the record of who gave a return is kept");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM grant_audit").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(38));
    assert_eq!(schema(&db).await, schema_before, "the schema before 39 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 40 (what a share allows, form by form): every share there is
/// stays the whole TIN at its role. The down file refuses while one is by
/// form or managed; without that it restores migration 39's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_40_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 39).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0040_grant_forms.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let mut rows = Vec::new();
    for (email, status) in
        [("ana@example.test", "'approved', now(), 'staff'"), ("ben@example.test", "'unverified', NULL, NULL")]
    {
        let account = id(&db, &format!("INSERT INTO accounts (email) VALUES ('{email}') RETURNING id")).await;
        rows.push(
            id(
                &db,
                &format!(
                    "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at,
                         verified_by)
                     VALUES ('{account}', 'personal', '000777001', '00000', 'ANA SAMPLE', {status}) RETURNING id"
                ),
            )
            .await,
        );
    }
    let grant = id(
        &db,
        &format!(
            "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ('{}', '{}', 'view') RETURNING id",
            rows[0], rows[1]
        ),
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 40).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(40));
    let kept: (String, bool, String) =
        sqlx::query_as("SELECT access, profile, role FROM claim_grants").fetch_one(&db).await.unwrap();
    assert_eq!(kept, ("legacy".to_owned(), true, "view".to_owned()));
    fails_with(&db, "UPDATE claim_grants SET profile = false", "claim_grants_profile_check").await;
    fails_with(&db, "UPDATE claim_grants SET access = 'managed'", "claim_grants_managed_check").await;
    exec(&db, "UPDATE claim_grants SET access = 'forms', profile = false").await;
    exec(&db, &format!("INSERT INTO grant_forms (grant_id, form_family, level) VALUES ('{grant}', '1701Q', 'view')"))
        .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM claim_grants").await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_forms").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0, "the forms go with the share");

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(39));
    assert_eq!(schema(&db).await, schema_before, "the schema before 40 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 41 (asks and invites by form): the ones there are name none. The
/// down file refuses once one does; without that it restores migration 40's
/// schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_41_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 40).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0041_asks_by_form.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    let ana = id(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id").await;
    let claim = id(
        &db,
        &format!(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ('{ana}', 'personal', '000777001', '00000', 'ANA SAMPLE', 'approved', now(), 'staff') RETURNING id"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role)
             VALUES ('{claim}', '\\x01', 'b***@example.test', 'file')"
        ),
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 41).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(41));
    exec(&db, r#"UPDATE claim_invites SET offered = '{"kind": "managed", "profile": true}'"#).await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE claim_invites SET offered = NULL").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(40));
    assert_eq!(schema(&db).await, schema_before, "the schema before 41 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 42 (the forms of a tax profile): the down file refuses while a
/// list is kept; without one it restores migration 41's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_42_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 41).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0042_profile_forms.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 42).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(42));
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id)
         INSERT INTO claim_forms (account_id, tin_root, branch_code, version, years)
         SELECT id, '000777001', '00000', 1, '[]' FROM ana",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM claim_forms").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(41));
    assert_eq!(schema(&db).await, schema_before, "the schema before 42 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 43 (what is viewed follows the share): it refuses while a live
/// share has a choice of its own, and the down file restores migration 42's
/// schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_43_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 42).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    exec(
        &db,
        "WITH people AS (INSERT INTO accounts (email) VALUES ('ana@example.test'), ('ben@example.test') RETURNING id, email),
              claims AS (INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
                         SELECT id, 'personal', '000777001', '00000', 'ANA SAMPLE',
                                CASE WHEN email LIKE 'ana%' THEN 'approved' ELSE 'unverified' END,
                                CASE WHEN email LIKE 'ana%' THEN now() END, CASE WHEN email LIKE 'ana%' THEN 'staff' END
                         FROM people RETURNING id, status)
         INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, returns_view)
         SELECT o.id, g.id, 'view', 'all' FROM claims o, claims g WHERE o.status = 'approved' AND g.status = 'unverified'",
    )
    .await;
    let refused = MIGRATOR.run(&db).await.unwrap_err();
    assert!(format!("{refused:?}").contains("an owner chose which returns a share shows"), "{refused:?}");
    exec(&db, "UPDATE claim_grants SET returns_view = 'none'").await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 43).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(43));

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0043_view_by_form.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(42));
    assert_eq!(schema(&db).await, schema_before, "the schema before 43 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 44 (drafts kept for an owner): the down file refuses while one is
/// kept; without one it restores migration 43's schema exactly. A draft stays
/// with the owner when the account that made it goes.
#[sqlx::test(migrations = false)]
async fn migration_44_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 43).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0044_firm_drafts.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 44).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(44));
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id),
              ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO firm_drafts (account_id, id, firm_id, tin_root, branch_code, form_type, period, form_family,
             version, size_bytes, nonce, ciphertext)
         SELECT ana.id, gen_random_uuid(), ben.id, '000777001', '00000', '1701Qv2018', '2026Q1', '1701Q', 1, 1,
                decode(repeat('00', 12), 'hex'), decode('00', 'hex') FROM ana, ben",
    )
    .await;
    exec(&db, "DELETE FROM accounts WHERE email = 'ben@example.test'").await;
    let left: Vec<Option<uuid::Uuid>> =
        sqlx::query_scalar("SELECT firm_id FROM firm_drafts").fetch_all(&db).await.unwrap();
    assert_eq!(left, [None]);
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM accounts WHERE email = 'ana@example.test'").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(43));
    assert_eq!(schema(&db).await, schema_before, "the schema before 44 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 45 (since when an account is covered): the down file refuses once
/// a cover has an end; else it restores migration 44's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_45_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 44).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0045_covers.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 45).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(45));
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id)
         INSERT INTO covers (account_id, why, started_at, ends_at) SELECT id, 'start', now(), now() + interval '1 day' FROM ana",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE covers SET ends_at = NULL").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(44));
    assert_eq!(schema(&db).await, schema_before, "the schema before 45 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 46 (a firm's name): the down file restores migration 45's schema
/// exactly.
#[sqlx::test(migrations = false)]
async fn migration_46_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 45).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 46).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(46));
    exec(&db, "INSERT INTO accounts (email, firm_name) VALUES ('ana@example.test', 'Cruz & Reyes')").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0046_firm_name.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(45));
    assert_eq!(schema(&db).await, schema_before, "the schema before 46 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 47 (suggestions for a tax profile): the down file restores
/// migration 46's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_47_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 46).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 47).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(47));

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0047_profile_suggestions.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(46));
    assert_eq!(schema(&db).await, schema_before, "the schema before 47 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 48 (changes by a managed share): the down file refuses while an
/// owner has not read one; else it restores migration 47's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_48_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 47).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0048_profile_changes.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 48).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(48));
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id)
         INSERT INTO profile_changes (account_id, tin_root, branch_code, field, nonce, ciphertext)
         SELECT id, '000777001', '00000', 'rdo_code', decode(repeat('00', 12), 'hex'), decode('00', 'hex') FROM ana",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE profile_changes SET read_at = now()").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(47));
    assert_eq!(schema(&db).await, schema_before, "the schema before 48 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 49 (certificates of registration): the down file refuses while
/// one is kept or a file is left to delete; else it restores migration 48's
/// schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_49_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 48).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0049_cor.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 49).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(49));
    exec(&db, "INSERT INTO cor_object_deletes (object_key) VALUES ('a')").await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM cor_object_deletes").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(48));
    assert_eq!(schema(&db).await, schema_before, "the schema before 49 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 50 (certificates on a share): the down file refuses while one
/// waits for an answer; else it restores migration 49's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_50_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 49).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0050_cor_shared.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 50).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(50));
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id)
         INSERT INTO profile_changes (account_id, tin_root, branch_code, field, year, nonce, ciphertext)
         SELECT id, '000777001', '00000', 'cor', 2026, decode(repeat('00', 12), 'hex'), decode('00', 'hex') FROM ana",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM profile_changes").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(49));
    assert_eq!(schema(&db).await, schema_before, "the schema before 50 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 51 (the facts of a year): the down file refuses while one is kept
/// or was changed; else it restores migration 50's schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_51_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 50).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0051_year_facts.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    // Suggestions from before, one that waits and one that was approved.
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id),
              ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id),
              owned AS (INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
                        SELECT id, 'business', '000777001', '00000', 'Ana', 'approved', now(), 'staff' FROM ana RETURNING id),
              listed AS (INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
                         SELECT id, 'business', '000777001', '00000', 'Ana', 'unverified' FROM ben RETURNING id),
              shared AS (INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role)
                         SELECT owned.id, listed.id, 'view' FROM owned, listed RETURNING id)
         INSERT INTO profile_suggestions (grant_id, field, nonce, ciphertext, state, answered_at)
         SELECT shared.id, v.field, decode(repeat('00', 12), 'hex'), decode('00', 'hex'), v.state, v.answered_at
         FROM shared, (VALUES ('phone', 'open', NULL::timestamptz), ('email', 'approved', now())) v (field, state, answered_at)",
    )
    .await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 51).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(51));
    exec(
        &db,
        "INSERT INTO profile_changes (account_id, tin_root, branch_code, field, year, nonce, ciphertext)
         SELECT id, '000777001', '00000', 'eopt_tier', 2026, decode(repeat('00', 12), 'hex'), decode('00', 'hex') FROM accounts WHERE email = 'ana@example.test'",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM profile_changes").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(50));
    assert_eq!(schema(&db).await, schema_before, "the schema before 51 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 52 (the clients of a firm): the down file refuses while there is a
/// client or a firm staff decided about, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_52_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 51).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0052_managed_tins.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 52).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(52));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO managing_firms (account_id, frozen_at) SELECT id, now() FROM ben",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM managing_firms").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(51));
    assert_eq!(schema(&db).await, schema_before, "the schema before 52 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 53 (adding clients of a firm): the down file refuses while a firm
/// gave its word for a client, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_53_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 52).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0053_clients_add.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 53).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(53));
    exec(
        &db,
        "INSERT INTO managed_words (managed_id, account_id, account_email, tin_root, branch_code, version)
         VALUES (gen_random_uuid(), gen_random_uuid(), 'ben@example.test', '000777001', '00000', 1)",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM managed_words").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(52));
    assert_eq!(schema(&db).await, schema_before, "the schema before 53 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 54 (the paper of a firm's client): the down file refuses while one
/// is kept, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_54_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 53).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0054_clients_cor.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 54).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(54));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id),
              listed AS (INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
                         SELECT id, 'business', '000777001', '00000', 'Ana', 'unverified' FROM ben RETURNING id)
         INSERT INTO cor_certificates (id, claim_id, digest) SELECT gen_random_uuid(), id, decode(repeat('00', 32), 'hex') FROM listed",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM cor_certificates").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(53));
    assert_eq!(schema(&db).await, schema_before, "the schema before 54 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 55 (staff and firms with clients): the down file refuses once staff
/// decided about a firm, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_55_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 54).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0055_clients_staff.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 55).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(55));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO managing_firms (account_id, opened_at) SELECT id, now() FROM ben",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM managing_firms").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(54));
    assert_eq!(schema(&db).await, schema_before, "the schema before 55 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 56 (what firms filed for clients): the down file refuses once a
/// return was filed for a client, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_56_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 55).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0056_client_filings.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 56).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(56));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id),
              client AS (INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
                      SELECT id, 'business', '000777001', '00000', 'Ana', 'unverified' FROM ben RETURNING id)
         INSERT INTO filed_returns (owner_claim_id, form_family, period, state, managed_id)
         SELECT id, '1701Q', '2026Q1', 'filed', gen_random_uuid() FROM client",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM filed_returns").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(55));
    assert_eq!(schema(&db).await, schema_before, "the schema before 56 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 57 (what is told about a firm's clients): the down file refuses
/// once somebody was told, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_57_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 56).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0057_client_notes.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 57).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(57));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO client_notes (account_id, what, about) SELECT id, 'frozen', gen_random_uuid() FROM ben",
    )
    .await;

    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM client_notes").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(56));
    assert_eq!(schema(&db).await, schema_before, "the schema before 57 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 58 (the mail to a firm's client): the down file refuses once a client
/// was mailed, and restores the schema exactly.
#[sqlx::test(migrations = false)]
async fn migration_58_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 57).cloned().collect()),
        ..Migrator::DEFAULT
    };
    let down = include_str!("../migrations/0058_client_letters.down.sql");
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 58).await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(58));
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO client_letters (account_id, tin_root, branch_code, firm, address_hash, token_hash)
         SELECT id, '000444300', '00000', 'BEN AND CO', '\\x01', '\\x02' FROM ben",
    )
    .await;

    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM client_letters").await;

    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(57));
    assert_eq!(schema(&db).await, schema_before, "the schema before 58 is restored exactly");
    release_before().run(&db).await.unwrap();
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 59 (the daily mail about a managed share): the down file restores the
/// schema exactly, also after an owner was mailed.
#[sqlx::test(migrations = false)]
async fn migration_59_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 58).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 59).await.unwrap();
    exec(
        &db,
        "WITH ana AS (INSERT INTO accounts (email) VALUES ('ana@example.test') RETURNING id)
         INSERT INTO change_mails (account_id, day) SELECT id, '2027-01-05' FROM ana",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0059_change_mails.down.sql")).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(58));
    assert_eq!(schema(&db).await, schema_before, "the schema before 59 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 60 (stopped firms whose account was deleted): the down file restores the
/// schema exactly, and refuses while one is remembered.
#[sqlx::test(migrations = false)]
async fn migration_60_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 59).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 60).await.unwrap();
    let down = include_str!("../migrations/0060_stopped_firms.down.sql");
    exec(&db, "INSERT INTO stopped_firms (address_hash) VALUES ('x')").await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("a stopped firm is remembered"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM stopped_firms").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(59));
    assert_eq!(schema(&db).await, schema_before, "the schema before 60 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 61 (who agreed that a TIN's owner gets the returns filed for it): the down
/// file restores the schema exactly, and refuses while somebody agreed.
#[sqlx::test(migrations = false)]
async fn migration_61_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 60).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 61).await.unwrap();
    let down = include_str!("../migrations/0061_gives_owner_to.down.sql");
    exec(
        &db,
        "WITH ben AS (INSERT INTO accounts (email) VALUES ('ben@example.test') RETURNING id)
         INSERT INTO tin_claims (account_id, tin_root, branch_code, registered_name, status, kind, gives_owner_to)
         SELECT id, '000444300', '00000', 'ANA SAMPLE', 'unverified', 'personal', id FROM ben",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE tin_claims SET gives_owner_to = NULL").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(60));
    assert_eq!(schema(&db).await, schema_before, "the schema before 61 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 62 (the yes to the years' tax facts): the down file restores the schema
/// exactly, and refuses while somebody said yes.
#[sqlx::test(migrations = false)]
async fn migration_62_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 61).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 62).await.unwrap();
    let down = include_str!("../migrations/0062_year_facts_yes.down.sql");
    exec(&db, "INSERT INTO accounts (email, year_facts_online) VALUES ('ana@example.test', true)").await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE accounts SET year_facts_online = false").await;
    exec(
        &db,
        "INSERT INTO claim_forms (account_id, tin_root, branch_code, version, years)
         SELECT id, '000777001', '00000', 2, NULL FROM accounts",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(61));
    assert_eq!(schema(&db).await, schema_before, "the schema before 62 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 63 (the yes to the rules, and blocks): the down file restores the schema
/// exactly, and refuses while somebody blocked an account.
#[sqlx::test(migrations = false)]
async fn migration_63_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 62).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 63).await.unwrap();
    let down = include_str!("../migrations/0063_rules_and_blocks.down.sql");
    exec(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test'), ('ben@example.test')").await;
    exec(
        &db,
        "INSERT INTO account_blocks (account_id, blocked_id, named)
         SELECT a.id, b.id, true FROM accounts a, accounts b WHERE a.email LIKE 'ana%' AND b.email LIKE 'ben%'",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "DELETE FROM account_blocks").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(62));
    assert_eq!(schema(&db).await, schema_before, "the schema before 63 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}

/// Migration 64 (reports of accounts): the down file restores the schema exactly, and
/// refuses while a report waits.
#[sqlx::test(migrations = false)]
async fn migration_64_up_and_down(db: PgPool) {
    let release_before = || Migrator {
        migrations: Cow::Owned(MIGRATOR.iter().filter(|migration| migration.version <= 63).cloned().collect()),
        ..Migrator::DEFAULT
    };
    release_before().run(&db).await.unwrap();
    let schema_before = schema(&db).await;
    MIGRATOR.run(&db).await.unwrap();
    MIGRATOR.undo(&db, 64).await.unwrap();
    let down = include_str!("../migrations/0064_reports.down.sql");
    exec(&db, "INSERT INTO accounts (email) VALUES ('ana@example.test')").await;
    exec(
        &db,
        "INSERT INTO account_reports (id, reported_id, kind, thing_id, why)
         SELECT gen_random_uuid(), id, 'grant', gen_random_uuid(), 'other' FROM accounts",
    )
    .await;
    let mut tx = db.begin().await.unwrap();
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await.unwrap_err();
    assert!(refused.to_string().contains("refusing to roll back"), "{refused}");
    tx.rollback().await.unwrap();
    exec(&db, "UPDATE account_reports SET done_at = now(), done_note = 'Looked'").await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(down).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&db).await, embedded_through(63));
    assert_eq!(schema(&db).await, schema_before, "the schema before 64 is restored exactly");
    MIGRATOR.run(&db).await.unwrap();
    assert_eq!(versions(&db).await, embedded());
}
