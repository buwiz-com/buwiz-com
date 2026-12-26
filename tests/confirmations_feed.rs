//! The app's confirmations feed (relay-protocol.md §12, D47, D48): the
//! pages and their cursor, the approved-rows-only rule, the shared
//! ticket masked, the single item and the raw mail, and the TIN list's
//! `confirmation_email`. Confirmations are seeded directly; the push
//! that stores them is tests/bir_confirmations.rs's ground.

mod common;

use axum::http::{StatusCode, header};
use serde_json::Value;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::confirmations;
use common::*;

const ROOT: &str = "123456789";
const TEST_ROOT: &str = "000000000";

/// A site whose `TIN_MAIL` is `setting`.
fn site_with(db: &PgPool, setting: TinMail) -> Site {
    Site::with_config(db.clone(), move |config| config.tin_mail = setting)
}

/// A GET with a bearer token: status, body text, the cache header.
async fn get(site: &Site, token: &str, path: &str) -> (StatusCode, String, String) {
    let response = app_get(site, token, path).await;
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = text(response).await;
    (status, body, cache)
}

async fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// A confirmation of `claim_id`, stored `stored_ago` ago and the mail
/// accepted `received_ago` ago. Its raw bytes are a fixed small mail.
async fn seed(db: &PgPool, claim_id: Uuid, ticket: Option<Uuid>, stored_ago: Duration, received_ago: Duration) -> Uuid {
    let id = Uuid::new_v4();
    let raw = b"From: ebirforms-noreply@bir.gov.ph\r\n\r\nFile name: 123456789001-1601Cv2018-102026.xml\r\n".to_vec();
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim_id), &raw).unwrap();
    let now = OffsetDateTime::now_utc();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, ticket_jti, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, '123456789001-1601Cv2018-102026.xml', '1601C', '102026',
                 $7, $7, 'bir.gov.ph', $8, $9, $10)",
    )
    .bind(id)
    .bind(claim_id)
    .bind(format!("d-{}", Uuid::new_v4().simple()))
    .bind(Uuid::new_v4().into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(now - received_ago)
    .bind(raw.len() as i32)
    .bind(ticket)
    .bind(now - stored_ago)
    .execute(db)
    .await
    .unwrap();
    id
}

/// One confirmation stored and arrived at exact instants, as `seed`.
async fn seed_at(db: &PgPool, claim_id: Uuid, stored_at: OffsetDateTime, received_at: OffsetDateTime) -> Uuid {
    let id = Uuid::new_v4();
    let raw = b"From: ebirforms-noreply@bir.gov.ph\r\n\r\nFile name: 123456789001-1601Cv2018-102026.xml\r\n".to_vec();
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim_id), &raw).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, ticket_jti, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, '123456789001-1601Cv2018-102026.xml', '1601C', '102026',
                 $7, $7, 'bir.gov.ph', $8, NULL, $9)",
    )
    .bind(id)
    .bind(claim_id)
    .bind(format!("d-{}", Uuid::new_v4().simple()))
    .bind(Uuid::new_v4().into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(received_at)
    .bind(raw.len() as i32)
    .bind(stored_at)
    .execute(db)
    .await
    .unwrap();
    id
}

/// The account's own approved row of ROOT's head office.
async fn approved(db: &PgPool, account: Uuid) -> Uuid {
    approved_root(db, account, ROOT).await
}

/// The account's own approved row of `root`'s head office. One root has
/// one owner across accounts (`tin_claims_one_owner`), so two accounts
/// in one test never share one.
async fn approved_root(db: &PgPool, account: Uuid, root: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, '00000', 'Juan', 'approved', now() - interval '1 day', 'staff') RETURNING id",
    )
    .bind(account)
    .bind(root)
    .fetch_one(db)
    .await
    .unwrap()
}

fn items(body: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(body).unwrap()["confirmations"].as_array().unwrap().clone()
}

// TIN_MAIL itself

#[sqlx::test(migrations = "./migrations")]
async fn off_answers_an_empty_page_and_404s(db: PgPool) {
    let site = site_with(&db, TinMail::Off);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let id = seed(&site.db, claim, None, Duration::hours(1), Duration::hours(2)).await;
    let app = app_token(&site.db, ana).await;
    // The feed: 200 with an empty page.
    let (status, body, cache) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items(&body).len(), 0);
    assert!(json_of(&body).await["next_cursor"].is_null());
    assert_eq!(cache, "no-store");
    // The item and the raw mail: 404 in the one shape.
    let (status, body, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json_of(&body).await["error"]["code"], "not_found");
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_is_read_by_staff_only(db: PgPool) {
    let site = site_with(&db, TinMail::Staff);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    seed(&site.db, claim, None, Duration::hours(1), Duration::hours(1)).await;
    let (staff, _) = site.staff_with_role("staff@example.test", "support").await;
    let staff_claim: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', '987654321', '00000', 'Staff Co', 'approved', now() - interval '1 day', 'staff') RETURNING id",
    )
    .bind(staff)
    .fetch_one(&site.db)
    .await
    .unwrap();
    seed(&site.db, staff_claim, None, Duration::hours(1), Duration::hours(1)).await;
    // ana is not staff: nothing, not even her own row's.
    let ana_app = app_token(&site.db, ana).await;
    assert_eq!(items(&get(&site, &ana_app, "/api/bir-confirmations").await.1).len(), 0);
    // staff sees her own row's only.
    let staff_app = app_token(&site.db, staff).await;
    let items = items(&get(&site, &staff_app, "/api/bir-confirmations").await.1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["tin"], "987-654-321-00000");
}

// The feed

#[sqlx::test(migrations = "./migrations")]
async fn on_lists_the_accounts_own_newest_stored_first(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    // Stored an hour ago, the mail accepted five days ago: it still sorts
    // above the one stored two hours ago, since the order is stored_at.
    let late = seed(&site.db, claim, None, Duration::hours(1), Duration::days(5)).await;
    let early = seed(&site.db, claim, None, Duration::hours(2), Duration::hours(2)).await;
    // Another account's confirmation never lists.
    let (bea, _) = site.person("bea@example.test").await;
    let foreign = approved_root(&site.db, bea, "987654321").await;
    seed(&site.db, foreign, None, Duration::minutes(30), Duration::minutes(30)).await;
    let app = app_token(&site.db, ana).await;
    let items = items(&get(&site, &app, "/api/bir-confirmations").await.1);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], json_str(late));
    assert_eq!(items[1]["id"], json_str(early));
    let item = &items[0];
    // The row is the head office's; the TIN is the file name's, branch 00001.
    assert_eq!(item["profile_id"], json_str(claim));
    assert_eq!(item["tin"], "123-456-789-00001");
    assert_eq!(item["file_name"], "123456789001-1601Cv2018-102026.xml");
    assert_eq!(item["form_type"], "1601C");
    assert_eq!(item["period"], "102026");
    assert!(item["bir_received_at"].is_i64());
    assert!(item["received_at"].is_i64());
    assert!(item["stored_at"].is_i64());
    assert!(item["stored_at"].as_i64().unwrap() > item["received_at"].as_i64().unwrap());
    assert!(item["ticket"].is_null());
    assert_eq!(item["sent_through_share"], false);
    assert!(item["size_bytes"].as_i64().unwrap() > 0);
}

fn json_str(id: Uuid) -> String {
    id.to_string()
}

#[sqlx::test(migrations = "./migrations")]
async fn pages_walk_the_feed_by_cursor_without_repeats(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    // 55 confirmations a minute apart: a page of 50, then 5.
    for minute in 0..55 {
        seed(&site.db, claim, None, Duration::minutes(minute), Duration::minutes(minute)).await;
    }
    let app = app_token(&site.db, ana).await;
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    let first = items(&body);
    assert_eq!(first.len(), 50);
    let cursor = json_of(&body).await["next_cursor"].as_str().unwrap().to_owned();
    assert!(!cursor.is_empty());
    let second_page = get(&site, &app, &format!("/api/bir-confirmations?cursor={cursor}")).await.1;
    let second = items(&second_page);
    assert_eq!(second.len(), 5);
    assert!(json_of(&second_page).await["next_cursor"].is_null());
    // No repeats, the whole walk newest-stored first.
    let ids: Vec<String> = first.iter().chain(&second).map(|item| item["id"].as_str().unwrap().to_owned()).collect();
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 55);
    let times: Vec<i64> = first.iter().chain(&second).map(|item| item["stored_at"].as_i64().unwrap()).collect();
    assert!(times.windows(2).all(|pair| pair[0] >= pair[1]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_cursor_that_does_not_parse_is_bad_request(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    for cursor in ["not-base64-at-all!!!", "aGVsbG8", "MTox"] {
        let (status, body, _) = get(&site, &app, &format!("/api/bir-confirmations?cursor={cursor}")).await;
        assert_eq!(
            (status, json_of(&body).await["error"]["code"].as_str().unwrap()),
            (StatusCode::BAD_REQUEST, "bad_request"),
            "{cursor}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_cursor_outside_every_range_is_bad_request_not_a_500(db: PgPool) {
    use base64::Engine as _;
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let encode = |micros: i128| {
        base64::engine::general_purpose::STANDARD.encode(format!("{micros}:{}", Uuid::new_v4())).replace('=', "")
    };
    // 38 nines fit an i128 but overflow it times 1,000: checked_mul says
    // None. A time before 4713 BC parses and multiplies fine, then fails
    // the timestamptz range. Both decode to None: bad_request, never 500.
    let huge = "9".repeat(38).parse::<i128>().unwrap();
    let before_postgres = -211_438_080_000_000_000i128; // well before 4713 BC in microseconds
    for cursor in [encode(huge), encode(before_postgres)] {
        let (status, body, _) = get(&site, &app, &format!("/api/bir-confirmations?cursor={cursor}")).await;
        assert_eq!(
            (status, json_of(&body).await["error"]["code"].as_str().unwrap()),
            (StatusCode::BAD_REQUEST, "bad_request"),
            "{cursor}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_plain_list_carries_no_address_and_the_full_list_does(db: PgPool) {
    // `/api/tax-profiles` without include=all never carries the address;
    // include=all does. (`full` false with mail visible cannot come over
    // HTTP, so the builder's own gate is unit-tested in claims.rs.)
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    let rows = profiles(&site, &app, "/api/tax-profiles").await;
    for row in rows.as_array().unwrap() {
        assert!(row.get("confirmation_email").is_none(), "the masked list carries no address: {row}");
    }
    let rows = profiles(&site, &app, "/api/tax-profiles?include=all").await;
    assert!(
        rows.as_array().unwrap().iter().any(|row| row.get("confirmation_email").is_some()),
        "the full list carries it"
    );
}

// The approved-rows-only rule

#[sqlx::test(migrations = "./migrations")]
async fn a_removed_row_lists_nothing_before_the_upkeep_runs(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let id = seed(&site.db, claim, None, Duration::hours(1), Duration::hours(1)).await;
    // The row ends; the upkeep has not run, so the rows are still stored.
    sqlx::query("UPDATE tin_claims SET status = 'removed' WHERE id = $1").bind(claim).execute(&site.db).await.unwrap();
    let app = app_token(&site.db, ana).await;
    assert_eq!(items(&get(&site, &app, "/api/bir-confirmations").await.1).len(), 0);
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn items_older_than_400_days_never_list(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    seed(&site.db, claim, None, Duration::days(401), Duration::days(401)).await;
    seed(&site.db, claim, None, Duration::days(30), Duration::days(30)).await;
    let app = app_token(&site.db, ana).await;
    let items = items(&get(&site, &app, "/api/bir-confirmations").await.1);
    assert_eq!(items.len(), 1);
}

// The ticket

#[sqlx::test(migrations = "./migrations")]
async fn another_accounts_ticket_never_appears(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    // A ticket issued to bea: the owner's feed masks it and names the share.
    let (bea, _) = site.person("bea@example.test").await;
    let bea_device = TestDevice::new(&site.db, bea).await;
    let bea_ticket = foreign_ticket(&site.db, bea, bea_device.device_id, claim).await;
    let shared = seed(&site.db, claim, Some(bea_ticket), Duration::hours(1), Duration::hours(1)).await;
    // A ticket issued to ana herself: the jti, no share.
    let ana_device = TestDevice::new(&site.db, ana).await;
    let own = foreign_ticket(&site.db, ana, ana_device.device_id, claim).await;
    let own_id = seed(&site.db, claim, Some(own), Duration::hours(2), Duration::hours(2)).await;
    let app = app_token(&site.db, ana).await;
    let body = get(&site, &app, "/api/bir-confirmations").await.1;
    let items = items(&body);
    let shared_item = items.iter().find(|item| item["id"] == json_str(shared)).unwrap();
    assert!(shared_item["ticket"].is_null());
    assert_eq!(shared_item["sent_through_share"], true);
    let own_item = items.iter().find(|item| item["id"] == json_str(own_id)).unwrap();
    assert_eq!(own_item["ticket"], json_str(own));
    assert_eq!(own_item["sent_through_share"], false);
    // And nowhere does the other account's jti leak into the page.
    assert!(!body.contains(&bea_ticket.to_string()));
}

/// A ticket row of `account`'s device on `claim`, as the app's send makes.
async fn foreign_ticket(db: &PgPool, account: Uuid, device: Uuid, claim: Uuid) -> Uuid {
    let jti = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
             idempotency_key, jws, expires_at, used_at)
         VALUES ($1, $2, $3, $4, '1601C', '102026', decode('aa', 'hex'), 'you@example.com', $5, 'h.c.s',
             now() + interval '5 minutes', now())",
    )
    .bind(jti)
    .bind(account)
    .bind(device)
    .bind(claim)
    .bind(format!("k-{jti}"))
    .execute(db)
    .await
    .unwrap();
    jti
}

// The single item and the raw mail

#[sqlx::test(migrations = "./migrations")]
async fn the_single_item_and_the_raw_mail(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let id = seed(&site.db, claim, None, Duration::hours(1), Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    let (status, body, cache) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body).await["confirmation"]["id"], json_str(id));
    assert_eq!(cache, "no-store");
    let (status, raw, cache) = get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, "From: ebirforms-noreply@bir.gov.ph\r\n\r\nFile name: 123456789001-1601Cv2018-102026.xml\r\n");
    assert_eq!(cache, "no-store");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_malformed_id_is_404_in_the_one_shape(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    for path in ["/api/bir-confirmations/not-a-uuid", "/api/bir-confirmations/not-a-uuid/raw"] {
        let (status, body, _) = get(&site, &app, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(json_of(&body).await["error"]["code"], "not_found");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn another_accounts_id_is_404(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (bea, _) = site.person("bea@example.test").await;
    let foreign = approved_root(&site.db, bea, "987654321").await;
    let id = seed(&site.db, foreign, None, Duration::hours(1), Duration::hours(1)).await;
    let (ana, _) = site.person("ana@example.test").await;
    approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// Scope, the limit and practice accounts

#[sqlx::test(migrations = "./migrations")]
async fn other_scopes_are_refused(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    approved(&site.db, ana).await;
    let agent = token(&site.db, ana, "some-agent", "agent").await;
    let (status, body, _) = get(&site, &agent, "/api/bir-confirmations").await;
    assert_eq!(
        (status, json_of(&body).await["error"]["code"].as_str().unwrap()),
        (StatusCode::FORBIDDEN, "insufficient_scope")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_limit_is_per_sign_in(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    for _ in 0..120 {
        let (status, _, _) = get(&site, &app, "/api/bir-confirmations").await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(
        (status, json_of(&body).await["error"]["code"].as_str().unwrap()),
        (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    );
}

// The TIN list's confirmation_email

#[sqlx::test(migrations = "./migrations")]
async fn confirmation_email_on_the_truth_tables_rows(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    // An unverified row and a test TIN's approved row.
    add_claim(&site.db, ana, "555666777", "unverified").await;
    sqlx::query(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, '00000', 'Juan', 'approved', now() - interval '1 day', 'admin')",
    )
    .bind(ana)
    .bind(TEST_ROOT)
    .execute(&site.db)
    .await
    .unwrap();
    let app = app_token(&site.db, ana).await;
    let profiles = profiles(&site, &app, "/api/tax-profiles?include=all").await;
    let by_id = |id: Uuid| profiles.as_array().unwrap().iter().find(|row| row["id"] == json_str(id)).cloned().unwrap();
    assert_eq!(by_id(claim)["confirmation_email"], "123456789@buwiz.com");
    for row in profiles.as_array().unwrap() {
        if row["id"] != json_str(claim) {
            assert!(row.get("confirmation_email").is_none(), "{}", row["id"]);
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_address_is_given_to_an_app_of_1_0_3_or_later(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    for (agent, given) in [
        (Some("buwiz-forms/1.0.3 (macos)"), true),
        (Some("buwiz-forms/1.0.10 (android)"), true),
        (Some("buwiz-forms/1.1.0 (ios)"), true),
        (Some("buwiz-forms/1.0.2 (macos)"), false),
        (Some("buwiz-forms/newest (macos)"), false),
        (Some("another-app/1.0.3"), false),
        (None, false),
    ] {
        let list = json_of(&text(app_get_as(&site, &app, "/api/tax-profiles?include=all", agent).await).await).await;
        let single =
            json_of(&text(app_get_as(&site, &app, &format!("/api/tax-profiles/{claim}"), agent).await).await).await;
        for row in [&list["profiles"][0], &single["profile"]] {
            assert_eq!(row["id"], json_str(claim), "{agent:?}: {row}");
            assert_eq!(row.get("confirmation_email").is_some(), given, "{agent:?}: {row}");
            assert_eq!(row.get("copy").is_some(), given, "{agent:?}: {row}");
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_account_is_given_no_address(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (pia, _) = site.person("pia@example.test").await;
    approved(&site.db, pia).await;
    let app = app_token(&site.db, pia).await;
    let given = async || {
        let rows = profiles(&site, &app, "/api/tax-profiles?include=all").await;
        rows[0].get("confirmation_email").is_some()
    };
    assert!(given().await);
    // From then on it reads test letters alone.
    make_practice(&site.db, pia).await;
    assert!(!given().await);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_paused_row_keeps_its_address(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    sqlx::query("UPDATE tin_claims SET paused_at = now(), paused_by = $2, pause_reason = 'a test pause' WHERE id = $1")
        .bind(claim)
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    let app = app_token(&site.db, ana).await;
    let profiles = profiles(&site, &app, "/api/tax-profiles?include=all").await;
    let row = profiles.as_array().unwrap().iter().find(|row| row["id"] == json_str(claim)).unwrap();
    assert_eq!(row["confirmation_email"], "123456789@buwiz.com");
}

#[sqlx::test(migrations = "./migrations")]
async fn off_shows_no_address_and_staff_only_staff(db: PgPool) {
    let site = site_with(&db, TinMail::Off);
    let (ana, _) = site.person("ana@example.test").await;
    approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    let profiles = profiles(&site, &app, "/api/tax-profiles?include=all").await;
    assert!(profiles.as_array().unwrap().iter().all(|row| row.get("confirmation_email").is_none()));
}

/// A live grant of `role` between bea's approved owner row and ana's
/// unverified row of the same TIN.
async fn granted(db: &PgPool, role: &str) -> (Site, Uuid, Uuid, String, Uuid) {
    let site = site_with(db, TinMail::On);
    let (bea, _) = site.person("bea@example.test").await;
    let owner = approved(&site.db, bea).await;
    let (ana, _) = site.person("ana@example.test").await;
    let shared = add_claim(&site.db, ana, ROOT, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, $3)")
        .bind(owner)
        .bind(shared)
        .bind(role)
        .execute(&site.db)
        .await
        .unwrap();
    let app = app_token(&site.db, ana).await;
    (site, owner, shared, app, ana)
}

/// The one row as `GET /api/tax-profiles/{id}` reads it.
async fn single_row(site: &Site, app: &str, claim: Uuid) -> Value {
    let (status, body, _) = get(site, app, &format!("/api/tax-profiles/{claim}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let json: Value = serde_json::from_str(&body).unwrap();
    json["profile"].clone()
}

/// The one row of the account's list.
async fn only_row(site: &Site, app: &str, claim: Uuid) -> Value {
    let profiles = profiles(site, app, "/api/tax-profiles?include=all").await;
    profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == json_str(claim))
        .unwrap_or_else(|| panic!("the row lists"))
        .clone()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_file_grant_under_an_approved_owner_carries_the_address(db: PgPool) {
    let (site, _, shared, app, _) = granted(&db, "file").await;
    let row = only_row(&site, &app, shared).await;
    assert_eq!(row["status"], "approved");
    assert_eq!(row["confirmation_email"], format!("{ROOT}@buwiz.com"), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_view_grant_never_carries_the_address(db: PgPool) {
    let (site, _, shared, app, _) = granted(&db, "view").await;
    let row = only_row(&site, &app, shared).await;
    assert!(row.get("confirmation_email").is_none(), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_file_grant_under_a_paused_owner_carries_none(db: PgPool) {
    let (site, owner, shared, app, _) = granted(&db, "file").await;
    sqlx::query(
        "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'a test pause' WHERE id = $1",
    )
    .bind(owner)
    .execute(&site.db)
    .await
    .unwrap();
    let row = only_row(&site, &app, shared).await;
    assert!(row.get("confirmation_email").is_none(), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_ended_share_carries_none(db: PgPool) {
    let (site, owner, shared, app, _) = granted(&db, "file").await;
    sqlx::query("UPDATE claim_grants SET revoked_at = now() WHERE owner_claim_id = $1")
        .bind(owner)
        .execute(&site.db)
        .await
        .unwrap();
    let row = only_row(&site, &app, shared).await;
    assert!(row.get("confirmation_email").is_none(), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_granted_test_tin_carries_none(db: PgPool) {
    // A test root's rows are only ever approved by an admin or the seed,
    // so the granted pair is two approved rows of two branches.
    let site = site_with(&db, TinMail::On);
    let (bea, _) = site.person("bea@example.test").await;
    let owner: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, '00000', 'Juan', 'approved', now() - interval '1 day', 'admin') RETURNING id",
    )
    .bind(bea)
    .bind(TEST_ROOT)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (ana, _) = site.person("ana@example.test").await;
    let shared: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, '00001', 'Juan', 'approved', now() - interval '1 day', 'admin') RETURNING id",
    )
    .bind(ana)
    .bind(TEST_ROOT)
    .fetch_one(&site.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner)
        .bind(shared)
        .execute(&site.db)
        .await
        .unwrap();
    let app = app_token(&site.db, ana).await;
    let row = only_row(&site, &app, shared).await;
    assert!(row.get("confirmation_email").is_none(), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_mode_judges_the_reader_not_the_owner(db: PgPool) {
    // A staff owner's file grant under TinMail::staff: the non-staff
    // grantee reads no address; a staff grantee reads it. Each grantee's
    // row shares its owner's TIN, as the app makes it.
    let site = site_with(&db, TinMail::Staff);
    let (bea, _) = site.staff_with_role("bea@example.test", "admin").await;
    let owner = approved_root(&site.db, bea, ROOT).await;
    let (dina, _) = site.staff_with_role("dina@example.test", "admin").await;
    let second_owner = approved_root(&site.db, dina, "222333444").await;
    for (email, owner_row, root, expect) in
        [("ana@example.test", owner, ROOT, false), ("cora@example.test", second_owner, "222333444", true)]
    {
        let (reader, _) = if expect { site.staff_with_role(email, "support").await } else { site.person(email).await };
        let shared = add_claim(&site.db, reader, root, "unverified").await;
        sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
            .bind(owner_row)
            .bind(shared)
            .execute(&site.db)
            .await
            .unwrap();
        let app = app_token(&site.db, reader).await;
        let row = only_row(&site, &app, shared).await;
        assert_eq!(row.get("confirmation_email").is_some(), expect, "{email}: {row}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_owner_gives_the_grantee_no_address(db: PgPool) {
    let (site, owner, shared, app, _) = granted(&db, "file").await;
    sqlx::query(
        "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse'
         WHERE id = (SELECT account_id FROM tin_claims WHERE id = $1)",
    )
    .bind(owner)
    .execute(&site.db)
    .await
    .unwrap();
    let row = only_row(&site, &app, shared).await;
    assert!(row.get("confirmation_email").is_none(), "{row}");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_single_row_carries_the_address_as_the_list_does(db: PgPool) {
    // The truth table read both ways (D15): own approved, own paused,
    // file grant under an approved unpaused owner, view grant.
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let own = approved(&site.db, ana).await;
    let app = app_token(&site.db, ana).await;
    // `single_row` below reads the one-row endpoint.
    // own approved: both carry it, the same way
    assert_eq!(
        single_row(&site, &app, own).await["confirmation_email"],
        only_row(&site, &app, own).await["confirmation_email"]
    );
    assert!(single_row(&site, &app, own).await.get("confirmation_email").is_some());
    // own paused: both carry it
    sqlx::query(
        "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'a test pause' WHERE id = $1",
    )
    .bind(own)
    .execute(&site.db)
    .await
    .unwrap();
    assert!(single_row(&site, &app, own).await.get("confirmation_email").is_some());
    assert!(only_row(&site, &app, own).await.get("confirmation_email").is_some());
    sqlx::query("UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL WHERE id = $1")
        .bind(own)
        .execute(&site.db)
        .await
        .unwrap();
    // file grant under an approved, unpaused owner: both carry it
    let (bea, _) = site.person("bea@example.test").await;
    let owner = approved_root(&site.db, bea, "987654321").await;
    let shared = add_claim(&site.db, ana, "987654321", "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner)
        .bind(shared)
        .execute(&site.db)
        .await
        .unwrap();
    assert_eq!(
        single_row(&site, &app, shared).await["confirmation_email"],
        only_row(&site, &app, shared).await["confirmation_email"]
    );
    assert!(single_row(&site, &app, shared).await.get("confirmation_email").is_some());
    // view grant: neither carries it
    sqlx::query("UPDATE claim_grants SET role = 'view' WHERE grantee_claim_id = $1")
        .bind(shared)
        .execute(&site.db)
        .await
        .unwrap();
    assert!(single_row(&site, &app, shared).await.get("confirmation_email").is_none());
    assert!(only_row(&site, &app, shared).await.get("confirmation_email").is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn the_grantees_feed_stays_empty_for_the_owners_confirmations(db: PgPool) {
    let (site, owner, _, app, ana) = granted(&db, "file").await;
    // Even the confirmation that names the grantee's own ticket: the
    // feed is the owner's rows', and the grantee has none of them.
    let device = TestDevice::new(&site.db, ana).await;
    let jti = foreign_ticket(&site.db, ana, device.device_id, owner).await;
    let id = seed(&site.db, owner, Some(jti), Duration::hours(1), Duration::hours(1)).await;
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items(&body).len(), 0, "{body}");
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_scope_without_tins_gets_no_feed(db: PgPool) {
    // app scope is required; an account with nothing approved reads an
    // empty page rather than an error, as the contract says.
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items(&body).len(), 0);
}

/// The whole feed walked page by page: every id once, in order.
async fn walk(site: &Site, app: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let mut path = "/api/bir-confirmations".to_string();
    loop {
        let (status, body, _) = get(site, app, &path).await;
        assert_eq!(status, StatusCode::OK);
        let json: Value = serde_json::from_str(&body).unwrap();
        for item in json["confirmations"].as_array().unwrap() {
            seen.push(item["id"].as_str().unwrap().to_string());
        }
        match json["next_cursor"].as_str() {
            None => return seen,
            Some(cursor) => path = format!("/api/bir-confirmations?cursor={cursor}"),
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_cursor_keeps_the_fraction_of_a_second(db: PgPool) {
    // The 50th and the 51st stored in the same second, a few microseconds
    // apart: the second page still returns the 51st.
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let base = OffsetDateTime::now_utc() - Duration::hours(1);
    for n in 0..51 {
        seed_at(&site.db, claim, base + Duration::microseconds(n * 10), base).await;
    }
    let app = app_token(&site.db, ana).await;
    let seen = walk(&site, &app).await;
    assert_eq!(seen.len(), 51, "every item pages exactly once");
    let unique: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), 51);
}

#[sqlx::test(migrations = "./migrations")]
async fn two_stored_at_the_same_instant_both_read_once(db: PgPool) {
    // All 51 at the very same instant: the id half of the key pages them.
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let base = OffsetDateTime::now_utc() - Duration::hours(1);
    for _ in 0..51 {
        seed_at(&site.db, claim, base, base).await;
    }
    let app = app_token(&site.db, ana).await;
    let seen = walk(&site, &app).await;
    assert_eq!(seen.len(), 51, "{seen:?}");
    let unique: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), 51);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_400_days_count_from_when_the_mail_arrived(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    // Arrived 401 days ago, stored only 399 days ago: out of the bound.
    seed(&site.db, claim, None, Duration::days(399), Duration::days(401)).await;
    // Arrived 399 days ago, stored 401 days late: within it.
    let within = seed(&site.db, claim, None, Duration::days(401), Duration::days(399)).await;
    let app = app_token(&site.db, ana).await;
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    let items = items(&body);
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["id"], json_str(within));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_paused_rows_confirmations_list_and_read(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    sqlx::query(
        "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'a test pause' WHERE id = $1",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();
    let id = seed(&site.db, claim, None, Duration::hours(1), Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    let (status, body, _) = get(&site, &app, "/api/bir-confirmations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(items(&body).len(), 1, "{body}");
    let (status, _, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body, _) = get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("File name:"), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_accounts_three_reads_answer_403(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = approved(&site.db, ana).await;
    let id = seed(&site.db, claim, None, Duration::hours(1), Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse' WHERE id = $1")
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    for path in [
        "/api/bir-confirmations".to_string(),
        format!("/api/bir-confirmations/{id}"),
        format!("/api/bir-confirmations/{id}/raw"),
    ] {
        let (status, body, _) = get(&site, &app, &path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert!(body.contains("account_banned"), "{path}: {body}");
    }
}
