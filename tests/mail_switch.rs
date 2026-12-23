//! "Can read mail", the owner's switch on each account a TIN is shared
//! with (relay-protocol.md §14, D55): in the app's API and on My TINs, and
//! what the other account reads with it on and off.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::confirmations;
use common::*;

const ROOT: &str = "000123453";
const BOXES: &str = "/api/mail/boxes";
const LETTERS: &str = "/api/bir-confirmations?mail=1";

/// A site whose `TIN_MAIL` is `setting`.
fn site_with(db: &PgPool, setting: TinMail) -> Site {
    Site::with_config(db.clone(), move |config| config.tin_mail = setting)
}

/// A TIN whose owner shares it with a firm, "Can read mail" off.
struct Shared {
    owner: Uuid,
    owner_row: Uuid,
    firm: Uuid,
    firm_row: Uuid,
    grant: Uuid,
}

impl Shared {
    async fn new(site: &Site) -> Self {
        let (owner, _) = site.person("owner@example.test").await;
        let (firm, _) = site.person("firm@example.test").await;
        let owner_row = add_claim(&site.db, owner, ROOT, "approved").await;
        let firm_row = add_claim(&site.db, firm, ROOT, "unverified").await;
        let grant = share(&site.db, owner_row, firm_row).await;
        Self { owner, owner_row, firm, firm_row, grant }
    }

    fn api_path(&self) -> String {
        format!("/api/tax-profiles/{}/grants/{}/mail", self.owner_row, self.grant)
    }

    fn web_path(&self) -> String {
        format!("/tins/claims/{}/grants/{}/mail", self.owner_row, self.grant)
    }

    /// Since when the firm reads the letters, as Postgres writes the time.
    async fn since(&self, db: &PgPool) -> Option<String> {
        sqlx::query_scalar("SELECT mail_since::text FROM claim_grants WHERE id = $1")
            .bind(self.grant)
            .fetch_one(db)
            .await
            .unwrap()
    }

    /// The owner's list as the app reads it: its one grant.
    async fn listed(&self, site: &Site, token: &str) -> Value {
        read(site, token, &format!("/api/tax-profiles/{}/grants", self.owner_row)).await["grants"][0].clone()
    }
}

async fn share(db: &PgPool, owner_row: Uuid, firm_row: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(owner_row)
    .bind(firm_row)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn make_practice(db: &PgPool, account: Uuid, set_by: Uuid) {
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'), fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(account)
    .bind(set_by)
    .execute(db)
    .await
    .unwrap();
}

async fn api(site: &Site, token: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    (status, serde_json::from_slice(&bytes(response).await).unwrap_or(Value::Null))
}

async fn read(site: &Site, token: &str, path: &str) -> Value {
    let (status, body) = api(site, token, "GET", path, None).await;
    assert_eq!(status, 200, "{body}");
    body
}

/// The switch in the app: the status, and the answer.
async fn put(site: &Site, token: &str, path: &str, on: bool) -> (u16, Value) {
    api(site, token, "PUT", path, Some(json!({ "can_read_mail": on }))).await
}

/// The switch's lines in the audit, oldest first: what, whose, for whom.
async fn audit_lines(db: &PgPool) -> Vec<(String, Option<Uuid>, Option<Uuid>, Option<Uuid>, String)> {
    sqlx::query_as(
        "SELECT action, owner_account_id, grantee_account_id, grant_id, detail FROM grant_audit
         WHERE action IN ('mail_on', 'mail_off') ORDER BY created_at",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// A letter to `claim_id`, stored `seconds` ago by the database's clock.
async fn letter(db: &PgPool, claim_id: Uuid, seconds: f64) -> Uuid {
    let id = Uuid::new_v4();
    let raw = b"From: ebirforms-noreply@bir.gov.ph\r\n\r\nFile name: 00012345300000-1601Cv2018-112026.xml\r\n";
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim_id), raw).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, created_at)
         SELECT $1, $2, $3, $4, $5, $6, '00012345300000-1601Cv2018-112026.xml', '1601Cv2018', '112026',
                t.came_at, t.came_at, 'bir.gov.ph', $7, t.came_at
         FROM (SELECT now() - make_interval(secs => $8) AS came_at) t",
    )
    .bind(id)
    .bind(claim_id)
    .bind(format!("d-{}", id.simple()))
    .bind(id.into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(raw.len() as i32)
    .bind(seconds)
    .execute(db)
    .await
    .unwrap();
    id
}

#[sqlx::test(migrations = "./migrations")]
async fn the_field_is_there_only_while_the_owner_has_mail(db: PgPool) {
    let on = site_with(&db, TinMail::On);
    let shared = Shared::new(&on).await;
    let token = app_token(&db, shared.owner).await;
    // Under `staff` an owner without a staff role has no Mail.
    for setting in [TinMail::Off, TinMail::Test, TinMail::Staff] {
        let site = site_with(&db, setting);
        let grant = shared.listed(&site, &token).await;
        assert!(grant["id"].is_string() && grant.get("can_read_mail").is_none(), "{setting:?}: {grant}");
        let (status, body) = put(&site, &token, &shared.api_path(), true).await;
        assert_eq!((status, &body["error"]["code"]), (404, &json!("not_found")), "{setting:?}: {body}");
    }
    assert_eq!(shared.since(&db).await, None);
    assert_eq!(shared.listed(&on, &token).await["can_read_mail"], false);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_role_change_answers_with_the_field_and_leaves_it(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let token = app_token(&db, shared.owner).await;
    assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 200);
    let path = format!("/api/tax-profiles/{}/grants/{}", shared.owner_row, shared.grant);
    let (status, body) = api(&site, &token, "PUT", &path, Some(json!({ "role": "view" }))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!((&body["grant"]["role"], &body["grant"]["can_read_mail"]), (&json!("view"), &json!(true)), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_app_turns_it_on_and_off_with_one_audit_line_each(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let token = app_token(&db, shared.owner).await;
    let (status, body) = put(&site, &token, &shared.api_path(), true).await;
    assert_eq!((status, &body["grant"]["can_read_mail"]), (200, &json!(true)), "{body}");
    let first = shared.since(&db).await;
    assert!(first.is_some());
    // A second yes keeps the time of the first.
    assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 200);
    assert_eq!(shared.since(&db).await, first);
    assert_eq!(shared.listed(&site, &token).await["can_read_mail"], true);

    for _ in 0..2 {
        let (status, body) = put(&site, &token, &shared.api_path(), false).await;
        assert_eq!((status, &body["grant"]["can_read_mail"]), (200, &json!(false)), "{body}");
        assert_eq!(shared.since(&db).await, None);
    }
    let line =
        |action: &str| (action.to_owned(), Some(shared.owner), Some(shared.firm), Some(shared.grant), String::new());
    assert_eq!(audit_lines(&db).await, [line("mail_on"), line("mail_off")]);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_website_turns_it_on_and_off(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let cookie = site.person_session(shared.owner).await;
    let page = text(site.get("/tins", &cookie).await).await;
    assert!(page.contains(&shared.web_path()) && page.contains("Can read mail"), "no switch");
    assert!(page.contains("aria-checked=\"false\"") && page.contains("Off until you switch it on."), "not off");

    let response = site.post(&shared.web_path(), &cookie, "read=on").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/tins?notice=share_mail_on");
    assert!(shared.since(&db).await.is_some());
    let page = text(site.get("/tins?notice=share_mail_on", &cookie).await).await;
    assert!(page.contains("They can read the mail of this TIN now."), "no notice");
    assert!(page.contains("aria-checked=\"true\"") && page.contains("This person can read the BIR"), "not on");

    let response = site.post(&shared.web_path(), &cookie, "read=off").await;
    assert_eq!(location(&response), "/tins?notice=share_mail_off");
    assert_eq!(shared.since(&db).await, None);
    let actions: Vec<String> = audit_lines(&db).await.into_iter().map(|line| line.0).collect();
    assert_eq!(actions, ["mail_on", "mail_off"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_website_form_needs_our_own_page_and_a_session(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let cookie = site.person_session(shared.owner).await;
    let foreign = Request::post(shared.web_path())
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("read=on"))
        .unwrap();
    assert_eq!(site.send(foreign).await.status(), StatusCode::FORBIDDEN);
    let response = site.post(&shared.web_path(), "", "read=on").await;
    assert!(location(&response).starts_with("/login?"), "{}", location(&response));
    // Neither yes nor no.
    let response = site.post(&shared.web_path(), &cookie, "read=maybe").await;
    assert_eq!(location(&response), "/tins?notice=share_gone");
    assert_eq!(shared.since(&db).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_shows_the_switch_and_the_link_only_with_mail(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let cookie = site.person_session(shared.owner).await;
    let link = format!("href=\"/mail/{}\"", shared.owner_row);
    let page = text(site_with(&db, TinMail::Staff).get("/tins", &cookie).await).await;
    assert!(page.contains("People"), "no People section");
    assert!(!page.contains("Can read mail") && !page.contains(&link), "Mail shows while it is off");
    assert!(text(site.get("/tins", &cookie).await).await.contains(&link), "no link");
    // The owner reads the letters of a paused TIN too.
    sqlx::query(
        "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'a test pause' WHERE id = $1",
    )
    .bind(shared.owner_row)
    .execute(&db)
    .await
    .unwrap();
    assert!(text(site.get("/tins", &cookie).await).await.contains(&link), "no link while paused");
    // The firm's own row is not verified: no link on its card.
    let cookie = site.person_session(shared.firm).await;
    assert!(!text(site.get("/tins", &cookie).await).await.contains("href=\"/mail/"), "a link for the firm");
}

#[sqlx::test(migrations = "./migrations")]
async fn another_accounts_grant_is_not_found(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let (other, other_cookie) = site.person("other@example.test").await;
    let other_row = add_claim(&db, other, "000222111", "approved").await;
    // Nor does the firm turn it on for itself.
    for account in [other, shared.firm] {
        let token = app_token(&db, account).await;
        assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 404);
    }
    // The owner's grant under a row of the other's own.
    let token = app_token(&db, other).await;
    let path = format!("/api/tax-profiles/{other_row}/grants/{}/mail", shared.grant);
    assert_eq!(put(&site, &token, &path, true).await.0, 404);
    let response = site.post(&shared.web_path(), &other_cookie, "read=on").await;
    assert_eq!(location(&response), "/tins?notice=share_gone");
    assert_eq!(shared.since(&db).await, None);
    assert!(audit_lines(&db).await.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn an_ended_grant_is_not_found(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let token = app_token(&db, shared.owner).await;
    // Each end in turn, and the share whole again after it.
    for (why, id, end, again) in [
        (
            "the owner took the share back",
            shared.grant,
            "UPDATE claim_grants SET revoked_at = now() WHERE id = $1",
            "UPDATE claim_grants SET revoked_at = NULL WHERE id = $1",
        ),
        (
            "the firm left",
            shared.grant,
            "UPDATE claim_grants SET left_at = now() WHERE id = $1",
            "UPDATE claim_grants SET left_at = NULL WHERE id = $1",
        ),
        (
            "the firm's row ended",
            shared.firm_row,
            "UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1",
            "UPDATE tin_claims SET status = 'unverified', removed_at = NULL, verified_by = NULL WHERE id = $1",
        ),
        (
            "the owner's row ended",
            shared.owner_row,
            "UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1",
            "UPDATE tin_claims SET status = 'approved', removed_at = NULL WHERE id = $1",
        ),
    ] {
        sqlx::query(end).bind(id).execute(&db).await.unwrap();
        for on in [true, false] {
            assert_eq!(put(&site, &token, &shared.api_path(), on).await.0, 404, "{why}");
        }
        sqlx::query(again).bind(id).execute(&db).await.unwrap();
    }
    assert!(audit_lines(&db).await.is_empty());
    assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_tin_has_no_switch(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (owner, cookie) = site.person("owner@example.test").await;
    let (firm, _) = site.person("firm@example.test").await;
    // One root has one approved row per branch: two of its branches.
    let mut rows = Vec::new();
    for (account, branch) in [(owner, "00000"), (firm, "00001")] {
        let row: Uuid = sqlx::query_scalar(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
             VALUES ($1, 'business', '000000000', $2, 'Test', 'approved', now(), 'admin') RETURNING id",
        )
        .bind(account)
        .bind(branch)
        .fetch_one(&db)
        .await
        .unwrap();
        rows.push(row);
    }
    let grant = share(&db, rows[0], rows[1]).await;
    let shared = Shared { owner, owner_row: rows[0], firm, firm_row: rows[1], grant };
    let token = app_token(&db, owner).await;
    assert!(shared.listed(&site, &token).await.get("can_read_mail").is_none());
    assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 404);
    let page = text(site.get("/tins", &cookie).await).await;
    assert!(page.contains("firm@example.test") && !page.contains("Can read mail"), "a switch on a test TIN");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_account_turns_it_off_and_never_on(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let token = app_token(&db, shared.owner).await;
    let cookie = site.person_session(shared.owner).await;
    assert_eq!(put(&site, &token, &shared.api_path(), true).await.0, 200);
    make_practice(&db, shared.owner, shared.firm).await;
    let (status, body) = put(&site, &token, &shared.api_path(), false).await;
    assert_eq!((status, &body["grant"]["can_read_mail"]), (200, &json!(false)), "{body}");
    let (status, body) = put(&site, &token, &shared.api_path(), true).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!("account_practice")), "{body}");
    let response = site.post(&shared.web_path(), &cookie, "read=on").await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(shared.since(&db).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn other_bodies_and_other_scopes_are_refused(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let app = app_token(&db, shared.owner).await;
    for body in [json!({}), json!({ "can_read_mail": "yes" }), json!({ "can_read_mail": null }), json!("on")] {
        let (status, answer) = api(&site, &app, "PUT", &shared.api_path(), Some(body.clone())).await;
        assert_eq!((status, &answer["error"]["code"]), (400, &json!("bad_request")), "{body}: {answer}");
    }
    let agent = token(&db, shared.owner, "mcp", "agent").await;
    assert_eq!(put(&site, &agent, &shared.api_path(), true).await.0, 403);
    assert_eq!(shared.since(&db).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_firm_reads_the_letters_while_it_is_on(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let shared = Shared::new(&site).await;
    let owner = app_token(&db, shared.owner).await;
    let firm = app_token(&db, shared.firm).await;
    let older = letter(&db, shared.owner_row, 3600.0).await;
    assert_eq!(read(&site, &firm, BOXES).await["boxes"], json!([]));

    assert_eq!(put(&site, &owner, &shared.api_path(), true).await.0, 200);
    let mail = read(&site, &firm, BOXES).await;
    assert_eq!(mail["boxes"][0]["tin"], "000-123-453", "{mail}");
    let branch = &mail["boxes"][0]["branches"][0];
    assert_eq!((&branch["profile_id"], &branch["access"]), (&json!(shared.firm_row), &json!("lent")), "{mail}");
    // The older letter is there to read, and is not new.
    assert_eq!(mail["unread"], json!([]), "{mail}");
    let list = read(&site, &firm, LETTERS).await;
    let item = &list["confirmations"][0];
    assert_eq!((&item["id"], &item["new"]), (&json!(older), &json!(false)), "{list}");
    let raw = format!("/api/bir-confirmations/{older}/raw");
    assert_eq!(api(&site, &firm, "GET", &raw, None).await.0, 200);
    // One that comes now is.
    let newer = letter(&db, shared.owner_row, 0.0).await;
    assert_eq!(read(&site, &firm, BOXES).await["unread"], json!([newer]));

    assert_eq!(put(&site, &owner, &shared.api_path(), false).await.0, 200);
    let mail = read(&site, &firm, BOXES).await;
    assert_eq!((&mail["boxes"], &mail["unread"]), (&json!([]), &json!([])), "{mail}");
    assert_eq!(read(&site, &firm, LETTERS).await["confirmations"], json!([]));
    assert_eq!(api(&site, &firm, "GET", &raw, None).await.0, 404);
}
