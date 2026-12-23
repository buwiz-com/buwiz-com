//! Mail: the boxes of the TINs, who reads the letters in them, the read
//! marks, the test letters and the returns that wait for a letter (D52 to
//! D57, relay-protocol.md §14). Letters are seeded directly; the push that
//! stores them is tests/bir_confirmations.rs's ground.
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::{confirmations, mail_box, test_letters};
use common::*;

const ROOT: &str = "000123453";
const OTHER_ROOT: &str = "000222111";
const THIRD_ROOT: &str = "000333222";
const TEST_ROOT: &str = "000000000";

fn site_with(db: &PgPool, setting: TinMail) -> Site {
    Site::with_config(db.clone(), move |config| config.tin_mail = setting)
}

async fn exec(db: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(db).await.unwrap_or_else(|error| panic!("{error}: {sql}"));
}

/// An approved row of the account: branch `code` of `root`.
async fn add_branch(db: &PgPool, account: Uuid, root: &str, code: &str, name: &str, trade_name: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, trade_name, status,
             decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, $4, $5, 'approved', now() - interval '1 day', 'staff') RETURNING id",
    )
    .bind(account)
    .bind(root)
    .bind(code)
    .bind(name)
    .bind(trade_name)
    .fetch_one(db)
    .await
    .unwrap()
}

/// An approved head office of the account.
async fn own(db: &PgPool, account: Uuid, root: &str) -> Uuid {
    add_branch(db, account, root, "00000", "Santos Bakery", None).await
}

/// Shares `owner_row` with `reader`, who may read its mail since `since`
/// ago, or not at all. Returns the reader's own row of the same TIN.
async fn share(db: &PgPool, owner_row: Uuid, reader: Uuid, since: Option<Duration>) -> Uuid {
    let reader_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
         SELECT $2, kind, tin_root, branch_code, registered_name, 'unverified' FROM tin_claims WHERE id = $1
         RETURNING id",
    )
    .bind(owner_row)
    .bind(reader)
    .fetch_one(db)
    .await
    .unwrap();
    grant(db, owner_row, reader_row, since).await;
    reader_row
}

async fn grant(db: &PgPool, owner_row: Uuid, reader_row: Uuid, since: Option<Duration>) {
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, mail_since) VALUES ($1, $2, 'view', $3)",
    )
    .bind(owner_row)
    .bind(reader_row)
    .bind(since.map(|since| OffsetDateTime::now_utc() - since))
    .execute(db)
    .await
    .unwrap();
}

/// A letter of the BIR's at the row `claim`, come and stored `ago`.
async fn letter(db: &PgPool, claim: Uuid, ago: Duration) -> Uuid {
    letter_of(db, claim, ago, None, false).await
}

/// [`letter`], naming a ticket, or a test letter.
async fn letter_of(db: &PgPool, claim: Uuid, ago: Duration, ticket: Option<Uuid>, test: bool) -> Uuid {
    let id = Uuid::new_v4();
    let raw = b"From: ebirforms-noreply@bir.gov.ph\r\n\r\nThis confirms receipt of your submission.\r\n";
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim), raw).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, ticket_jti, test, created_at)
         SELECT $1, c.id, $3, $4, $5, $6, c.tin_root || c.branch_code || '-1601Cv2018-112026.xml', '1601Cv2018',
                '112026', $7, $7, 'bir.gov.ph', $8, $9, $10, $7
         FROM tin_claims c WHERE c.id = $2",
    )
    .bind(id)
    .bind(claim)
    .bind(format!("d-{}", id.simple()))
    .bind(id.into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(OffsetDateTime::now_utc() - ago)
    .bind(raw.len() as i32)
    .bind(ticket)
    .bind(test)
    .execute(db)
    .await
    .unwrap();
    id
}

/// The JSON of a GET that answers 200.
async fn read(site: &Site, token: &str, path: &str) -> Value {
    let response = app_get(site, token, path).await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    serde_json::from_str(&text(response).await).unwrap()
}

async fn boxes(site: &Site, token: &str) -> Value {
    read(site, token, "/api/mail/boxes").await
}

/// The items of the feed's first page, asked for with `query`.
async fn feed(site: &Site, token: &str, query: &str) -> Vec<Value> {
    read(site, token, &format!("/api/bir-confirmations{query}")).await["confirmations"].as_array().unwrap().clone()
}

async fn item(site: &Site, token: &str, id: Uuid) -> Value {
    read(site, token, &format!("/api/bir-confirmations/{id}")).await["confirmation"].clone()
}

/// How a letter and its original answer.
async fn statuses(site: &Site, token: &str, id: Uuid) -> [StatusCode; 2] {
    [
        app_get(site, token, &format!("/api/bir-confirmations/{id}")).await.status(),
        app_get(site, token, &format!("/api/bir-confirmations/{id}/raw")).await.status(),
    ]
}

/// The ids of items, in their order.
fn ids(items: &[Value]) -> Vec<Uuid> {
    items.iter().map(|item| Uuid::parse_str(item["id"].as_str().unwrap()).unwrap()).collect()
}

/// The TINs of the boxes, in their order.
fn tins(mail: &Value) -> Vec<&str> {
    mail["boxes"].as_array().unwrap().iter().map(|mail_box| mail_box["tin"].as_str().unwrap()).collect()
}

async fn mark(site: &Site, token: &str, body: &str) -> Response {
    let request = Request::post("/api/mail/read")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    site.send(request).await
}

async fn mark_ids(site: &Site, token: &str, ids: &[Uuid]) {
    let response = mark(site, token, &json!({ "ids": ids }).to_string()).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(text(response).await, "");
}

async fn count(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

// The switch

/// What a person hears whom Mail is not on for.
fn off() -> Value {
    json!({ "on": false, "boxes": [], "unread": [], "newest_stored_at": null })
}

/// An account with a TIN: its sign-in, and the one letter to that TIN.
struct Reader {
    app: String,
    letter: Uuid,
}

impl Reader {
    async fn new(site: &Site, account: Uuid, root: &str) -> Self {
        let row = own(&site.db, account, root).await;
        Self { app: app_token(&site.db, account).await, letter: letter(&site.db, row, Duration::hours(1)).await }
    }
}

/// An ordinary account, a staff account and a practice account, which has a
/// test TIN too, whose letter is `test_letter`.
struct People {
    ordinary: Reader,
    staff: Reader,
    practice: Reader,
    test_letter: Uuid,
}

async fn people(site: &Site) -> People {
    let (ana, _) = site.person("ana@example.test").await;
    let (dina, _) = site.staff_with_role("dina@example.test", "support").await;
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    let test_row = add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    People {
        ordinary: Reader::new(site, ana, ROOT).await,
        staff: Reader::new(site, dina, OTHER_ROOT).await,
        practice: Reader::new(site, pia, THIRD_ROOT).await,
        test_letter: letter_of(&site.db, test_row, Duration::hours(2), None, true).await,
    }
}

/// Mail is off for the account: no box, and its own letter nowhere.
async fn assert_no_mail(site: &Site, reader: &Reader, who: &str) {
    assert_eq!(boxes(site, &reader.app).await, off(), "{who}");
    assert_reads_nothing(site, &reader.app, reader.letter, who).await;
}

/// The practice account is shown its test TIN's box and letter alone.
async fn assert_only_the_test_box(site: &Site, people: &People) {
    let Reader { app, letter } = &people.practice;
    let mail = boxes(site, app).await;
    assert_eq!(mail["on"], true);
    assert_eq!(tins(&mail), ["000-000-000"], "{mail}");
    assert_eq!(mail["boxes"][0]["test"], true);
    assert_eq!(mail["unread"], json!([people.test_letter]));
    assert_eq!(ids(&feed(site, app, "?mail=1").await), [people.test_letter]);
    assert_eq!(statuses(site, app, people.test_letter).await, [StatusCode::OK; 2]);
    assert_eq!(statuses(site, app, *letter).await, [StatusCode::NOT_FOUND; 2]);
}

#[sqlx::test(migrations = "./migrations")]
async fn off_is_off_for_everybody(db: PgPool) {
    let site = site_with(&db, TinMail::Off);
    let people = people(&site).await;
    assert_no_mail(&site, &people.ordinary, "an ordinary account").await;
    assert_no_mail(&site, &people.staff, "a staff account").await;
    assert_no_mail(&site, &people.practice, "a practice account").await;
    assert_eq!(statuses(&site, &people.practice.app, people.test_letter).await, [StatusCode::NOT_FOUND; 2]);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_is_on_for_a_practice_accounts_test_tin_alone(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    let people = people(&site).await;
    assert_no_mail(&site, &people.ordinary, "an ordinary account").await;
    assert_no_mail(&site, &people.staff, "a staff account").await;
    assert_only_the_test_box(&site, &people).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_is_on_for_staff_too(db: PgPool) {
    let site = site_with(&db, TinMail::Staff);
    let people = people(&site).await;
    assert_no_mail(&site, &people.ordinary, "an ordinary account").await;
    let Reader { app, letter } = &people.staff;
    let mail = boxes(&site, app).await;
    assert_eq!((&mail["on"], tins(&mail)), (&json!(true), vec!["000-222-111"]), "{mail}");
    assert_eq!(statuses(&site, app, *letter).await, [StatusCode::OK; 2]);
    assert_only_the_test_box(&site, &people).await;
    // An address in ADMIN_EMAILS is staff without a stored role.
    let (listed, _) = site.person(STAFF).await;
    let token = app_token(&site.db, listed).await;
    assert_eq!(boxes(&site, &token).await["on"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn on_is_on_for_everybody_and_a_practice_account_still_reads_its_test_tin_alone(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let people = people(&site).await;
    for (Reader { app, letter }, tin) in [(&people.ordinary, "000-123-453"), (&people.staff, "000-222-111")] {
        let mail = boxes(&site, app).await;
        assert_eq!((&mail["on"], tins(&mail)), (&json!(true), vec![tin]), "{mail}");
        assert_eq!(mail["unread"], json!([letter]));
    }
    assert_only_the_test_box(&site, &people).await;
}

// The boxes

#[sqlx::test(migrations = "./migrations")]
async fn the_branches_of_a_tin_are_one_box(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let cebu = add_branch(&site.db, ana, ROOT, "00003", "Santos Bakery", Some("Santos Bakery Cebu")).await;
    let head_office = own(&site.db, ana, ROOT).await;
    let app = app_token(&site.db, ana).await;
    assert_eq!(
        boxes(&site, &app).await,
        json!({
            "on": true,
            "boxes": [{
                "tin": "000-123-453",
                "name": "Santos Bakery",
                "address": "000123453@buwiz.com",
                "test": false,
                "branches": [
                    {
                        "profile_id": head_office, "code": "00000", "name": "Santos Bakery",
                        "label": "Head office", "access": "own"
                    },
                    {
                        "profile_id": cebu, "code": "00003", "name": "Santos Bakery Cebu",
                        "label": "Santos Bakery Cebu", "access": "own"
                    }
                ]
            }],
            "unread": [],
            "newest_stored_at": null
        })
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn own_boxes_come_first_then_lent_ones_each_by_name(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    add_branch(&site.db, ana, ROOT, "00000", "Zamora Store", None).await;
    add_branch(&site.db, ana, OTHER_ROOT, "00000", "bautista store", None).await;
    let lent = add_branch(&site.db, bea, THIRD_ROOT, "00000", "Aling Nena", None).await;
    share(&site.db, lent, ana, Some(Duration::ZERO)).await;
    let app = app_token(&site.db, ana).await;
    assert_eq!(tins(&boxes(&site, &app).await), ["000-222-111", "000-123-453", "000-333-222"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn one_box_holds_an_own_and_a_lent_branch(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    own(&site.db, ana, ROOT).await;
    let branch = add_branch(&site.db, bea, ROOT, "00003", "Santos Bakery", None).await;
    share(&site.db, branch, ana, Some(Duration::ZERO)).await;
    let app = app_token(&site.db, ana).await;
    let mail = boxes(&site, &app).await;
    assert_eq!(tins(&mail), ["000-123-453"]);
    let branches = mail["boxes"][0]["branches"].as_array().unwrap();
    let access: Vec<_> = branches.iter().map(|branch| (&branch["code"], &branch["access"])).collect();
    assert_eq!(access, [(&json!("00000"), &json!("own")), (&json!("00003"), &json!("lent"))]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_paused_tin_keeps_its_box_and_its_letters(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let id = letter(&site.db, row, Duration::hours(1)).await;
    exec(&site.db, "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'a test pause'")
        .await;
    let app = app_token(&site.db, ana).await;
    assert_eq!(tins(&boxes(&site, &app).await), ["000-123-453"]);
    assert_eq!(statuses(&site, &app, id).await, [StatusCode::OK; 2]);
}

#[sqlx::test(migrations = "./migrations")]
async fn unread_is_newest_first_and_the_newest_time_counts_read_letters(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let head_office = own(&site.db, ana, ROOT).await;
    let other = own(&site.db, ana, OTHER_ROOT).await;
    let old = letter(&site.db, head_office, Duration::hours(3)).await;
    let late = letter(&site.db, other, Duration::hours(2)).await;
    let read = letter(&site.db, head_office, Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    mark_ids(&site, &app, &[read]).await;
    let mail = boxes(&site, &app).await;
    assert_eq!(mail["unread"], json!([late, old]));
    assert_eq!(mail["newest_stored_at"], item(&site, &app, read).await["stored_at"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn unread_names_the_newest_1000(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    // One a minute. No text of theirs is read here.
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, received_at, signing_domain,
            size_bytes, created_at)
         SELECT gen_random_uuid(), $1, 'd-' || n, int4send(n), '', '', '', now() - make_interval(mins => n),
                'bir.gov.ph', 1, now() - make_interval(mins => n)
         FROM generate_series(1, 1001) n",
    )
    .bind(row)
    .execute(&site.db)
    .await
    .unwrap();
    let newest_first: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tin_confirmations ORDER BY created_at DESC")
        .fetch_all(&site.db)
        .await
        .unwrap();
    let app = app_token(&site.db, ana).await;
    let unread = boxes(&site, &app).await["unread"].clone();
    assert_eq!(unread.as_array().unwrap().len(), 1000);
    assert!(unread == json!(newest_first[..1000]), "not the newest, or in another order");
    // The one past them says so itself.
    assert_eq!(item(&site, &app, newest_first[1000]).await["new"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_over_400_days_old_is_gone(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let id = letter(&site.db, row, Duration::days(401)).await;
    let app = app_token(&site.db, ana).await;
    let mail = boxes(&site, &app).await;
    assert_eq!((&mail["unread"], &mail["newest_stored_at"]), (&json!([]), &Value::Null));
    assert!(feed(&site, &app, "?mail=1").await.is_empty());
    assert_eq!(statuses(&site, &app, id).await, [StatusCode::NOT_FOUND; 2]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_says_the_branch_of_its_file_name_only_when_that_name_was_taken(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let id = letter(&site.db, row, Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    exec(&site.db, &format!("UPDATE tin_confirmations SET file_name = '{ROOT}00007-1601Cv2018-112026.xml'")).await;
    assert_eq!(item(&site, &app, id).await["tin"], "000-123-453-00007");
    // A mail with two file names names no return (D44).
    exec(&site.db, "UPDATE tin_confirmations SET form_type = NULL, period = NULL").await;
    assert_eq!(item(&site, &app, id).await["tin"], "000-123-453-00000");
}

// A lent box

/// bea's TIN, shared with ana, and both their sign-ins.
struct Lent {
    site: Site,
    owner_row: Uuid,
    reader: Uuid,
    reader_row: Uuid,
    owner_app: String,
    app: String,
}

/// ana may read the mail since `since` ago, or not at all.
async fn lent(db: &PgPool, since: Option<Duration>) -> Lent {
    let site = site_with(db, TinMail::On);
    let (bea, _) = site.person("bea@example.test").await;
    let (reader, _) = site.person("ana@example.test").await;
    let owner_row = own(&site.db, bea, ROOT).await;
    let reader_row = share(&site.db, owner_row, reader, since).await;
    let owner_app = app_token(&site.db, bea).await;
    let app = app_token(&site.db, reader).await;
    Lent { site, owner_row, reader, reader_row, owner_app, app }
}

/// Whose row it is.
async fn owner_of(db: &PgPool, row: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1").bind(row).fetch_one(db).await.unwrap()
}

/// The app reads no box, and `id` nowhere.
async fn assert_reads_nothing(site: &Site, app: &str, id: Uuid, why: &str) {
    let mail = boxes(site, app).await;
    assert_eq!((&mail["boxes"], &mail["unread"]), (&json!([]), &json!([])), "{why}");
    assert!(feed(site, app, "?mail=1").await.is_empty(), "{why}");
    assert_eq!(statuses(site, app, id).await, [StatusCode::NOT_FOUND; 2], "{why}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_lent_box_is_read_through_the_readers_own_row(db: PgPool) {
    let Lent { site, owner_row, reader_row, app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    let mail = boxes(&site, &app).await;
    let branch = &mail["boxes"][0]["branches"][0];
    assert_eq!((&branch["profile_id"], &branch["access"]), (&json!(reader_row), &json!("lent")));
    let listed = feed(&site, &app, "?mail=1").await;
    assert_eq!(ids(&listed), [id]);
    let single = item(&site, &app, id).await;
    assert_eq!(listed[0], single);
    assert_eq!((&single["profile_id"], &single["access"]), (&json!(reader_row), &json!("lent")));
    let original = app_get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await;
    assert!(text(original).await.contains("This confirms receipt"));
}

#[sqlx::test(migrations = "./migrations")]
async fn letters_from_before_the_mail_was_lent_are_readable_and_not_new(db: PgPool) {
    let Lent { site, owner_row, app, owner_app, .. } = lent(&db, Some(Duration::hours(1))).await;
    let before = letter(&site.db, owner_row, Duration::hours(2)).await;
    let since = letter(&site.db, owner_row, Duration::minutes(30)).await;
    assert_eq!(boxes(&site, &app).await["unread"], json!([since]));
    let new: Vec<_> = feed(&site, &app, "?mail=1").await.iter().map(|item| item["new"].clone()).collect();
    assert_eq!(new, [true, false]);
    assert_eq!(statuses(&site, &app, before).await, [StatusCode::OK; 2]);
    // To the owner both are new.
    assert_eq!(boxes(&site, &owner_app).await["unread"], json!([since, before]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_share_without_the_mail_reads_nothing(db: PgPool) {
    let Lent { site, owner_row, app, .. } = lent(&db, None).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    assert_eq!(boxes(&site, &app).await["on"], true);
    assert_reads_nothing(&site, &app, id, "the mail is not lent").await;
}

#[sqlx::test(migrations = "./migrations")]
async fn the_mail_ends_at_once_with_the_share(db: PgPool) {
    let Lent { site, owner_row, app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    for (why, end, back) in [
        (
            "the owner took it back",
            "UPDATE claim_grants SET revoked_at = now()",
            "UPDATE claim_grants SET revoked_at = NULL",
        ),
        ("the reader left", "UPDATE claim_grants SET left_at = now()", "UPDATE claim_grants SET left_at = NULL"),
        (
            "the owner's TIN is removed",
            "UPDATE tin_claims SET status = 'removed' WHERE verified_by = 'staff'",
            "UPDATE tin_claims SET status = 'approved' WHERE verified_by = 'staff'",
        ),
        (
            "the owner is banned",
            "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse'
             WHERE email = 'bea@example.test'",
            "UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL",
        ),
        (
            "the reader's own row is rejected",
            "UPDATE tin_claims SET status = 'rejected', decided_at = now() WHERE verified_by IS NULL",
            "UPDATE tin_claims SET status = 'unverified', decided_at = NULL WHERE verified_by IS NULL",
        ),
    ] {
        assert_eq!(statuses(&site, &app, id).await, [StatusCode::OK; 2], "before {why}");
        exec(&site.db, end).await;
        assert_reads_nothing(&site, &app, id, why).await;
        exec(&site.db, back).await;
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_reader_reads_nothing(db: PgPool) {
    let Lent { site, owner_row, reader, app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    exec(
        &site.db,
        "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse' WHERE email = 'ana@example.test'",
    )
    .await;
    let response = app_get(&site, &app, "/api/mail/boxes").await;
    assert_eq!(refusal(response).await.1, "account_banned");
    // The same from under the sign-in, for the website's page too.
    let config = &site.state.config;
    let mail = mail_box::mail(&site.db, config, reader).await.unwrap();
    assert!(!mail.on && mail.boxes.is_empty() && mail.unread.is_empty(), "{mail:?}");
    assert!(mail_box::letter(&site.db, config, reader, id).await.unwrap().is_none());
    assert!(mail_box::original(&site.db, config, reader, id).await.unwrap().is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_account_neither_reads_nor_lends_a_real_box(db: PgPool) {
    let Lent { site, owner_row, reader, app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    let owner = owner_of(&site.db, owner_row).await;
    for (who, account) in [("the reader", reader), ("the owner", owner)] {
        assert_eq!(statuses(&site, &app, id).await, [StatusCode::OK; 2], "before {who}");
        make_practice(&site.db, account).await;
        assert_reads_nothing(&site, &app, id, who).await;
        exec(
            &site.db,
            "UPDATE accounts SET test_account = false, fixed_code_hash = NULL, fixed_code_set_by = NULL,
                 fixed_code_set_at = NULL",
        )
        .await;
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_tin_is_never_lent(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (bea, _) = site.person("bea@example.test").await;
    let (ana, _) = site.person("ana@example.test").await;
    let owner_row = add_test_tin(&site.db, bea, TEST_ROOT, "00000").await;
    let reader_row = add_test_tin(&site.db, ana, TEST_ROOT, "00001").await;
    grant(&site.db, owner_row, reader_row, Some(Duration::hours(2))).await;
    let id = letter_of(&site.db, owner_row, Duration::hours(1), None, true).await;
    let app = app_token(&site.db, ana).await;
    // Her own branch of it is all she reads.
    let mail = boxes(&site, &app).await;
    let branches = mail["boxes"][0]["branches"].as_array().unwrap();
    assert_eq!((branches.len(), &branches[0]["access"]), (1, &json!("own")), "{mail}");
    assert!(feed(&site, &app, "?mail=1").await.is_empty());
    assert_eq!(statuses(&site, &app, id).await, [StatusCode::NOT_FOUND; 2]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_lent_box_needs_mail_on_for_its_owner_too(db: PgPool) {
    let site = site_with(&db, TinMail::Staff);
    let (bea, _) = site.person("bea@example.test").await;
    let (dina, _) = site.staff_with_role("dina@example.test", "support").await;
    let owner_row = own(&site.db, bea, ROOT).await;
    share(&site.db, owner_row, dina, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    let app = app_token(&site.db, dina).await;
    assert_reads_nothing(&site, &app, id, "Mail is off for the owner").await;
    exec(&site.db, "UPDATE accounts SET role = 'support' WHERE email = 'bea@example.test'").await;
    assert_eq!(statuses(&site, &app, id).await, [StatusCode::OK; 2]);
}

// The feed

/// ana's letters: one of her own TIN, one of the box bea lends her, one of
/// her test TIN, oldest first.
async fn three_kinds(lent: &Lent) -> [Uuid; 3] {
    let db = &lent.site.db;
    let own_row = own(db, lent.reader, OTHER_ROOT).await;
    let test_row = add_test_tin(db, lent.reader, TEST_ROOT, "00000").await;
    [
        letter(db, own_row, Duration::minutes(30)).await,
        letter(db, lent.owner_row, Duration::minutes(20)).await,
        letter_of(db, test_row, Duration::minutes(10), None, true).await,
    ]
}

#[sqlx::test(migrations = "./migrations")]
async fn without_mail_1_the_feed_is_the_birs_letters_to_the_readers_own_tins(db: PgPool) {
    let lent = lent(&db, Some(Duration::hours(1))).await;
    let [own, _, _] = three_kinds(&lent).await;
    let items = feed(&lent.site, &lent.app, "").await;
    assert_eq!(ids(&items), [own]);
    for key in ["access", "test", "new"] {
        assert!(items[0].get(key).is_none(), "{key}: {}", items[0]);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn with_mail_1_the_feed_has_lent_and_test_letters_and_says_which(db: PgPool) {
    let lent = lent(&db, Some(Duration::hours(1))).await;
    let [own, lent_one, test] = three_kinds(&lent).await;
    mark_ids(&lent.site, &lent.app, &[own]).await;
    let items = feed(&lent.site, &lent.app, "?mail=1").await;
    assert_eq!(ids(&items), [test, lent_one, own]);
    let said: Vec<_> = items.iter().map(|item| json!([item["access"], item["test"], item["new"]])).collect();
    assert_eq!(said, [json!(["own", true, true]), json!(["lent", false, true]), json!(["own", false, false])]);
}

#[sqlx::test(migrations = "./migrations")]
async fn profile_id_gives_the_letters_of_one_row(db: PgPool) {
    let lent = lent(&db, Some(Duration::hours(1))).await;
    let [_, lent_one, _] = three_kinds(&lent).await;
    let of_row = |row: Uuid| format!("?mail=1&profile_id={row}");
    assert_eq!(ids(&feed(&lent.site, &lent.app, &of_row(lent.reader_row)).await), [lent_one]);
    // The owner's own row is no row of the reader's.
    assert!(feed(&lent.site, &lent.app, &of_row(lent.owner_row)).await.is_empty());
    let response = app_get(&lent.site, &lent.app, "/api/bir-confirmations?mail=1&profile_id=the-bakery").await;
    let (status, code, _) = refusal(response).await;
    assert_eq!((status, code.as_str()), (400, "bad_request"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_pages_walk_own_and_lent_letters_once_each(db: PgPool) {
    let lent = lent(&db, Some(Duration::hours(2))).await;
    let own_row = own(&lent.site.db, lent.reader, OTHER_ROOT).await;
    let mut stored = Vec::new();
    for minute in 0..60 {
        let row = if minute % 2 == 0 { own_row } else { lent.owner_row };
        stored.push(letter(&lent.site.db, row, Duration::minutes(minute)).await);
    }
    let first = read(&lent.site, &lent.app, "/api/bir-confirmations?mail=1").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = read(&lent.site, &lent.app, &format!("/api/bir-confirmations?mail=1&cursor={cursor}")).await;
    assert!(second["next_cursor"].is_null());
    let pages = [&first, &second].map(|page| ids(page["confirmations"].as_array().unwrap()));
    assert_eq!(pages[0].len(), 50);
    assert_eq!(pages.concat(), stored);
}

// The read marks

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_is_read_only_by_the_account_that_marked_it(db: PgPool) {
    let Lent { site, owner_row, app, owner_app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let id = letter(&site.db, owner_row, Duration::hours(1)).await;
    // Marked twice is marked once.
    mark_ids(&site, &app, &[id]).await;
    mark_ids(&site, &app, &[id]).await;
    assert_eq!(boxes(&site, &app).await["unread"], json!([]));
    assert_eq!(item(&site, &app, id).await["new"], false);
    assert_eq!(boxes(&site, &owner_app).await["unread"], json!([id]));
    assert_eq!(item(&site, &owner_app, id).await["new"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_the_account_does_not_read_is_passed_over(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let mine = letter(&site.db, row, Duration::hours(1)).await;
    let row = own(&site.db, bea, OTHER_ROOT).await;
    let hers = letter(&site.db, row, Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    mark_ids(&site, &app, &[hers, Uuid::new_v4(), mine]).await;
    let marks: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT confirmation_id, account_id FROM tin_mail_reads").fetch_all(&site.db).await.unwrap();
    assert_eq!(marks, [(mine, ana)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn one_call_marks_1_to_100_letters(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let many = |count: usize| (0..count).map(|_| Uuid::new_v4()).collect::<Vec<_>>();
    mark_ids(&site, &app, &many(100)).await;
    for body in [
        json!({ "ids": [] }).to_string(),
        json!({ "ids": many(101) }).to_string(),
        json!({ "ids": ["the first one"] }).to_string(),
        json!({ "letters": many(1) }).to_string(),
        "not json".to_owned(),
        String::new(),
    ] {
        let (status, code, _) = refusal(mark(&site, &app, &body).await).await;
        assert_eq!((status, code.as_str()), (400, "bad_request"), "{body}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_mark_goes_with_its_letter_and_with_its_account(db: PgPool) {
    let Lent { site, owner_row, reader, app, owner_app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let goes = letter(&site.db, owner_row, Duration::hours(1)).await;
    let stays = letter(&site.db, owner_row, Duration::hours(1)).await;
    mark_ids(&site, &app, &[goes, stays]).await;
    mark_ids(&site, &owner_app, &[stays]).await;
    sqlx::query("DELETE FROM tin_confirmations WHERE id = $1").bind(goes).execute(&site.db).await.unwrap();
    assert_eq!(count(&site.db, "SELECT count(*) FROM tin_mail_reads").await, 2);
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(reader).execute(&site.db).await.unwrap();
    assert_eq!(count(&site.db, "SELECT count(*) FROM tin_mail_reads").await, 1);
    assert_eq!(count(&site.db, "SELECT count(*) FROM tin_confirmations").await, 1);
}

// Who sent the return

/// A ticket `account` got on its own row `claim`.
async fn ticket(db: &PgPool, account: Uuid, claim: Uuid) -> Uuid {
    let device = TestDevice::new(db, account).await;
    let jti = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
             idempotency_key, jws, expires_at, used_at)
         VALUES ($1, $2, $3, $4, '1601Cv2018', '112026', decode('aa', 'hex'), 'you@example.com', $5, 'h.c.s',
             now() + interval '5 minutes', now())",
    )
    .bind(jti)
    .bind(account)
    .bind(device.device_id)
    .bind(claim)
    .bind(format!("k-{jti}"))
    .execute(db)
    .await
    .unwrap();
    jti
}

/// The `ticket` and `sent_through_share` one reader is given.
async fn sender(site: &Site, token: &str, id: Uuid) -> (Value, Value) {
    let item = item(site, token, id).await;
    (item["ticket"].clone(), item["sent_through_share"].clone())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firms_return_gives_the_firm_its_ticket_and_the_owner_the_share(db: PgPool) {
    let Lent { site, owner_row, reader, reader_row, app, owner_app } = lent(&db, Some(Duration::hours(2))).await;
    let jti = ticket(&site.db, reader, reader_row).await;
    let id = letter_of(&site.db, owner_row, Duration::hours(1), Some(jti), false).await;
    assert_eq!(sender(&site, &app, id).await, (json!(jti), json!(false)));
    assert_eq!(sender(&site, &owner_app, id).await, (Value::Null, json!(true)));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owners_return_gives_the_owner_the_ticket_and_the_firm_none(db: PgPool) {
    let Lent { site, owner_row, app, owner_app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let jti = ticket(&site.db, owner_of(&site.db, owner_row).await, owner_row).await;
    let id = letter_of(&site.db, owner_row, Duration::hours(1), Some(jti), false).await;
    assert_eq!(sender(&site, &owner_app, id).await, (json!(jti), json!(false)));
    assert_eq!(sender(&site, &app, id).await, (Value::Null, json!(false)));
}

#[sqlx::test(migrations = "./migrations")]
async fn another_firms_return_is_told_to_the_owner_alone(db: PgPool) {
    let Lent { site, owner_row, app, owner_app, .. } = lent(&db, Some(Duration::hours(2))).await;
    let (cora, _) = site.person("cora@example.test").await;
    let cora_row = share(&site.db, owner_row, cora, None).await;
    let jti = ticket(&site.db, cora, cora_row).await;
    let id = letter_of(&site.db, owner_row, Duration::hours(1), Some(jti), false).await;
    assert_eq!(sender(&site, &app, id).await, (Value::Null, json!(false)));
    assert_eq!(sender(&site, &owner_app, id).await, (Value::Null, json!(true)));
}

// The test letters

/// A practice account with a test TIN: its row and its sign-in.
async fn practice(site: &Site) -> (Uuid, String) {
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    let row = add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    (row, app_token(&site.db, pia).await)
}

async fn write_test_letters(site: &Site) {
    test_letters::upkeep(&site.db, &site.state.config, OffsetDateTime::now_utc()).await.unwrap();
}

/// Every stored letter's id, in one fixed order.
async fn stored(db: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM tin_confirmations ORDER BY id").fetch_all(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_account_finds_three_test_letters(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    let (_, app) = practice(&site).await;
    write_test_letters(&site).await;
    let items = feed(&site, &app, "?mail=1").await;
    let mut forms: Vec<_> = items.iter().map(|item| item["form_type"].as_str().unwrap()).collect();
    forms.sort_unstable();
    assert_eq!(forms, ["0619Ev2018", "1601Cv2018", "2550Qv2024"]);
    for item in &items {
        assert_eq!((&item["test"], &item["ticket"], &item["new"]), (&json!(true), &Value::Null, &json!(true)));
        assert_eq!(item["tin"], "000-000-000-00000");
        assert!(item["period"].is_string() && item["bir_received_at"].is_i64(), "{item}");
    }
    assert_eq!(boxes(&site, &app).await["unread"].as_array().unwrap().len(), 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_letter_never_comes_without_mail_1(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (_, app) = practice(&site).await;
    write_test_letters(&site).await;
    assert!(feed(&site, &app, "").await.is_empty());
    assert_eq!(feed(&site, &app, "?mail=1").await.len(), 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_letters_original_says_that_buwiz_made_it(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    let (_, app) = practice(&site).await;
    write_test_letters(&site).await;
    for id in stored(&site.db).await {
        let raw = bytes(app_get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await).await;
        let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let words = mail.body_text(0).unwrap();
        assert!(words.starts_with("This is a test letter that Buwiz made. The BIR did not send it."), "{words}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn no_test_letters_are_written_while_off(db: PgPool) {
    let site = site_with(&db, TinMail::Off);
    practice(&site).await;
    write_test_letters(&site).await;
    assert!(stored(&site.db).await.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn no_test_letters_are_written_for_an_ordinary_account(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    own(&site.db, ana, ROOT).await;
    add_test_tin(&site.db, ana, TEST_ROOT, "00000").await;
    write_test_letters(&site).await;
    assert!(stored(&site.db).await.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_run_writes_no_more_test_letters(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    practice(&site).await;
    write_test_letters(&site).await;
    let first = stored(&site.db).await;
    write_test_letters(&site).await;
    assert_eq!(stored(&site.db).await, first);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_test_letters_are_written_anew_when_one_of_them_ends(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    let (row, _) = practice(&site).await;
    write_test_letters(&site).await;
    let typed = letter_of(&site.db, row, Duration::hours(1), None, true).await;
    let old = stored(&site.db).await;
    // The three came 1, 3 and 20 days ago: 370 days on, all are in their
    // 400 days; 11 more, and the oldest is not.
    let days_on = |days: u32| {
        format!(
            "UPDATE tin_confirmations SET created_at = created_at - interval '{days} days',
                 received_at = received_at - interval '{days} days'
             WHERE starts_with(delivery_id, 'buwiz-test:')"
        )
    };
    exec(&site.db, &days_on(370)).await;
    write_test_letters(&site).await;
    assert_eq!(stored(&site.db).await, old);
    exec(&site.db, &days_on(11)).await;
    write_test_letters(&site).await;
    let now = stored(&site.db).await;
    assert_eq!(now.len(), 4);
    assert_eq!(now.iter().filter(|id| old.contains(id)).collect::<Vec<_>>(), [&typed], "the old three are gone");
}

// The limits and the sign-in

#[sqlx::test(migrations = "./migrations")]
async fn the_61st_call_of_a_sign_in_waits(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    // The boxes and the marks count together.
    let marks = json!({ "ids": [Uuid::new_v4()] }).to_string();
    for call in 0..30 {
        assert_eq!(app_get(&site, &app, "/api/mail/boxes").await.status(), StatusCode::OK, "{call}");
        assert_eq!(mark(&site, &app, &marks).await.status(), StatusCode::NO_CONTENT, "{call}");
    }
    for response in [app_get(&site, &app, "/api/mail/boxes").await, mark(&site, &app, &marks).await] {
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let wait: i64 = response.headers()[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
        assert!((1..=600).contains(&wait), "{wait}");
        assert_eq!(refusal(response).await.1, "rate_limited");
    }
    // The letters have their own limit, and another sign-in its own calls.
    feed(&site, &app, "?mail=1").await;
    let second = app_token(&site.db, ana).await;
    boxes(&site, &second).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn no_answer_of_mail_is_kept(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let id = letter(&site.db, row, Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    let marks = json!({ "ids": [id] }).to_string();
    for (response, status) in [
        (app_get(&site, &app, "/api/mail/boxes").await, 200_u16),
        (mark(&site, &app, &marks).await, 204),
        (mark(&site, &app, "not json").await, 400),
        (app_get(&site, &app, "/api/bir-confirmations?mail=1").await, 200),
        (app_get(&site, &app, &format!("/api/bir-confirmations/{id}")).await, 200),
        (app_get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await, 200),
        (app_get(&site, &app, &format!("/api/bir-confirmations/{}", Uuid::new_v4())).await, 404),
    ] {
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store", "{status}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn only_the_apps_own_sign_in_reads_mail(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let agent = token(&site.db, ana, "some-agent", "agent").await;
    let marks = json!({ "ids": [Uuid::new_v4()] }).to_string();
    for response in [app_get(&site, &agent, "/api/mail/boxes").await, mark(&site, &agent, &marks).await] {
        let (status, code, _) = refusal(response).await;
        assert_eq!((status, code.as_str()), (403, "insufficient_scope"));
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn mails_own_calls_do_not_look_at_the_apps_version(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    let id = letter(&site.db, row, Duration::hours(1)).await;
    let app = app_token(&site.db, ana).await;
    let letter_path = format!("/api/bir-confirmations/{id}");
    for path in ["/api/mail/boxes", "/api/bir-confirmations?mail=1", &letter_path] {
        let newest = text(app_get(&site, &app, path).await).await;
        for agent in [Some("buwiz-forms/1.0.2 (macos)"), Some("another-app"), None] {
            assert_eq!(text(app_get_as(&site, &app, path, agent).await).await, newest, "{agent:?}: {path}");
        }
    }
    assert_eq!(boxes(&site, &app).await["boxes"][0]["address"], "000123453@buwiz.com");
}

// The returns that wait for a letter

/// A return `account` sent on its own row `claim` with `address` in it,
/// `ago`, for the form and the month of [`letter`].
async fn add_return(db: &PgPool, account: Uuid, claim: Uuid, address: &str, status: &str, ago: Duration) {
    let sent_at = OffsetDateTime::now_utc() - ago;
    sqlx::query(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status,
             sending_since, sent_at)
         VALUES ($1, $2, '1601Cv2018', '112026', $3, decode('aa', 'hex'), $4, $5, $6)",
    )
    .bind(account)
    .bind(claim)
    .bind(format!("{ROOT}00000-1601Cv2018-112026#{address}#.xml"))
    .bind(status)
    .bind(sent_at - Duration::minutes(1))
    .bind(sent_at)
    .execute(db)
    .await
    .unwrap();
}

/// The rows whose returns wait.
async fn waiting(site: &Site, account: Uuid) -> Vec<Uuid> {
    let waiting = mail_box::waiting(&site.db, &site.state.config, account).await.unwrap();
    waiting.iter().map(|sent| sent.profile_id).collect()
}

const OWN_ADDRESS: &str = "000123453@buwiz.com";

#[sqlx::test(migrations = "./migrations")]
async fn a_return_with_the_tins_own_address_waits_until_its_letter_comes(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    add_return(&site.db, ana, row, OWN_ADDRESS, "sent", Duration::hours(2)).await;
    // The letter of an earlier return for the same month is not its own.
    letter(&site.db, row, Duration::hours(3)).await;
    let found = mail_box::waiting(&site.db, &site.state.config, ana).await.unwrap();
    let [sent] = found.as_slice() else { panic!("{found:?}") };
    assert_eq!((sent.profile_id, sent.form_type.as_str(), sent.period.as_str()), (row, "1601Cv2018", "112026"));
    letter(&site.db, row, Duration::hours(1)).await;
    assert!(waiting(&site, ana).await.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_for_another_branch_in_the_head_offices_row_ends_no_wait(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    add_return(&site.db, ana, row, OWN_ADDRESS, "sent", Duration::hours(2)).await;
    // Branch 00007 is on no account, so its letter is here (D54).
    let id = letter(&site.db, row, Duration::hours(1)).await;
    for (branch, waits) in [("00007", true), ("007", true), ("000", false), ("00000", false)] {
        exec(
            &site.db,
            &format!(
                "UPDATE tin_confirmations SET file_name = '{ROOT}{branch}-1601Cv2018-112026.xml' WHERE id = '{id}'"
            ),
        )
        .await;
        assert_eq!(waiting(&site, ana).await.is_empty(), !waits, "{branch}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_return_that_brings_no_letter_here_does_not_wait(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let row = own(&site.db, ana, ROOT).await;
    for (address, status, ago) in [
        ("you@example.com", "sent", Duration::hours(2)),
        ("000222111@buwiz.com", "sent", Duration::hours(2)),
        (OWN_ADDRESS, "dry_run", Duration::hours(2)),
        (OWN_ADDRESS, "failed", Duration::hours(2)),
        (OWN_ADDRESS, "sent", Duration::days(31)),
    ] {
        add_return(&site.db, ana, row, address, status, ago).await;
        assert!(waiting(&site, ana).await.is_empty(), "{address} {status} {ago}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firms_return_waits_for_the_firm_until_the_letter_is_in_the_lent_box(db: PgPool) {
    let Lent { site, owner_row, reader, reader_row, .. } = lent(&db, Some(Duration::hours(3))).await;
    add_return(&site.db, reader, reader_row, OWN_ADDRESS, "sent", Duration::hours(2)).await;
    assert_eq!(waiting(&site, reader).await, [reader_row]);
    letter(&site.db, owner_row, Duration::hours(1)).await;
    assert!(waiting(&site, reader).await.is_empty());
}
