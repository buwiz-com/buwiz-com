//! Sharing a TIN (docs/relay-protocol.md, section 10): asks to file, the
//! owner's invites, grants joining the owner's approved row to the
//! grantee's own row, the grant-aware gate (`tin_view_only`,
//! `tin_share_ended`, the owner's pause), the `include=all` fields, the
//! audit, and the deletion of either account. Each test gets its own
//! database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::filing::submissions::{self, Deployment, RelayStart};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000222001";

/// Owner bob holds `root` approved; grantee ana holds the same TIN
/// unverified. Returns (ana, bob, ana's row, bob's row).
async fn sharing_accounts(site: &Site, root: &str) -> (Uuid, Uuid, Uuid, Uuid) {
    let (ana, _) = site.person("ana@example.test").await;
    let (bob, _) = site.person("bob@example.test").await;
    let owner_row = add_claim(&site.db, bob, root, "approved").await;
    let ana_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
         VALUES ($1, 'business', $2, '00000', 'Ana Corp', 'unverified') RETURNING id",
    )
    .bind(ana)
    .bind(root)
    .fetch_one(&site.db)
    .await
    .unwrap();
    (ana, bob, ana_row, owner_row)
}

async fn api(site: &Site, token: &str, method: &str, path: &str, body: Option<Value>) -> axum::response::Response {
    let mut request =
        Request::builder().method(method).uri(path).header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    site.send(request.body(body).unwrap()).await
}

async fn api_json(response: axum::response::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let body = bytes(response).await;
    (status, serde_json::from_slice(&body).unwrap_or(json!(null)))
}

async fn ask(site: &Site, token: &str, row: Uuid) -> (u16, Value) {
    api_json(api(site, token, "POST", &format!("/api/tax-profiles/{row}/access-request"), None).await).await
}

async fn answer_ask(site: &Site, token: &str, request: &str, answer: &str) -> (u16, Value) {
    api_json(
        api(site, token, "POST", &format!("/api/access-requests/{request}/answer"), Some(json!({"answer": answer})))
            .await,
    )
    .await
}

/// Ana asks, bob answers `role`; returns the request id.
async fn ask_and_answer(site: &Site, ana: Uuid, bob: Uuid, ana_row: Uuid, role: &str) -> String {
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    let (status, body) = ask(site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    let request_id = body["request"]["id"].as_str().unwrap().to_owned();
    let (status, body) = answer_ask(site, &bob_token, &request_id, role).await;
    assert_eq!(status, 200, "{body}");
    request_id
}

async fn include_all(site: &Site, token: &str) -> Value {
    let (status, body) = api_json(api(site, token, "GET", "/api/tax-profiles?include=all", None).await).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn row_of(list: &Value, row: Uuid) -> Value {
    list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["id"].as_str().unwrap() == row.to_string())
        .cloned()
        .unwrap_or(json!(null))
}

#[sqlx::test(migrations = "./migrations")]
async fn ask_to_file_makes_a_grant_and_the_row_reads_approved(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, ROOT).await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;

    // Before the ask: owned_elsewhere true on ana's own row, never who.
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["owned_elsewhere"], true, "{row}");
    assert_eq!(row["access_request"], Value::Null);
    assert_eq!(row["shared"], Value::Null);
    assert!(row.get("owner_email").is_none(), "{row}");

    // The ask: 201 open.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["request"]["state"], "open");
    let request_id = body["request"]["id"].as_str().unwrap().to_owned();

    // One open request per row: a second ask is 409.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (409, "request_already_open"), "{body}");

    // Bob sees it with ana's email; ana never learns who the owner is.
    let (status, body) = api_json(api(&site, &bob_token, "GET", "/api/access-requests", None).await).await;
    assert_eq!(status, 200, "{body}");
    let requests = body["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["requester_email"], "ana@example.test");
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["access_request"]["state"], "open", "{row}");

    // Bob answers file: the grant joins the two rows.
    let (status, body) = answer_ask(&site, &bob_token, &request_id, "file").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["request"]["state"], "file");

    // Ana's row reads approved and can_send true (D31).
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["status"], "approved", "{row}");
    assert_eq!(row["can_send"], true, "{row}");
    assert_eq!(row["shared"]["role"], "file", "{row}");
    assert_eq!(row["access_request"]["state"], "file", "{row}");

    // Bob sees the grant in his list, with ana's email.
    let (status, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/grants"), None).await).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["grants"][0]["grantee_email"], "ana@example.test");

    // The audit names both accounts, ids only.
    let audit: Vec<(String, Option<Uuid>, Option<Uuid>)> =
        sqlx::query_as("SELECT action, owner_account_id, grantee_account_id FROM grant_audit ORDER BY created_at")
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(audit.len(), 2, "{audit:?}");
    assert_eq!(audit[0].0, "asked");
    assert_eq!(audit[1].0, "answered");
    assert_eq!(audit[0].1, Some(bob));
    assert_eq!(audit[0].2, Some(ana));
    let emails: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE detail LIKE '%@%'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(emails, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_view_grant_refuses_sends_with_tin_view_only(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222002").await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;

    // The row keeps its own state (unverified), shared reads view.
    let ana_token = app_token(&site.db, ana).await;
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["status"], "unverified", "{row}");
    assert_eq!(row["shared"]["role"], "view", "{row}");
    assert_eq!(row["can_send"], false);

    // The gate refuses with the grant's refusal (tin_view_only): the row
    // is unverified — it has no papers of its own, so there is no
    // standing of its own worth keeping (D31). The list still shows the
    // row's own state; the two agree on can_send.
    let device = TestDevice::new(&site.db, ana).await;
    let ticket = json!({
        "tin": "00022200200000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "v1",
    });
    let response = device.post(&site, "/api/tickets", &ticket).await;
    let (status, body) = api_json(response).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "tin_view_only"), "{body}");

    // A v1 send refuses the same way.
    let v1 = json!({
        "filename": "00022200200000-1701Qv2018-2026Q1#ana@example.test#.xml",
        "xml": common::iaf_return("frm1701q", "00022200200000", "2026"),
    });
    let response = api(&site, &ana_token, "POST", "/api/submissions", Some(v1)).await;
    let (status, body) = api_json(response).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "tin_view_only"), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_file_grantee_sends_through_its_own_row_and_the_audit_names_both(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222003").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;

    // The gate answers sendable with ANA'S OWN row as the claim.
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022200300000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert_eq!(standing, buwiz_cloud::filing::gate::Standing::Sendable { claim_id: ana_row });

    // A v1 send works and keeps claim_id = ana's row.
    let ana_token = app_token(&site.db, ana).await;
    let v1 = json!({
        "filename": "00022200300000-1701Qv2018-2026Q1#ana@example.test#.xml",
        "xml": common::iaf_return("frm1701q", "00022200300000", "2026"),
    });
    let response = api(&site, &ana_token, "POST", "/api/submissions", Some(v1)).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    let claim_stored: Uuid = sqlx::query_scalar("SELECT claim_id FROM submissions WHERE account_id = $1")
        .bind(ana)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(claim_stored, ana_row);
    // Nothing of the owner's claim id anywhere in the submission.
    let owner_in_submissions: i64 = sqlx::query_scalar("SELECT count(*) FROM submissions WHERE claim_id = $1")
        .bind(owner_row)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(owner_in_submissions, 0);
    // The audit names both accounts and the submission.
    let filed: (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT owner_account_id, grantee_account_id, submission_id FROM grant_audit WHERE action = 'filed'",
    )
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(
        filed,
        (
            bob,
            ana,
            sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1")
                .bind(ana)
                .fetch_one(&site.db)
                .await
                .unwrap()
        )
    );

    // The relay locks it for sending (grant-aware SENDABLE_SQL).
    let submission: Uuid = sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1")
        .bind(ana)
        .fetch_one(&site.db)
        .await
        .unwrap();
    let start =
        submissions::claim_for_relay(&site.db, ana, submission, Deployment::Lab, Default::default()).await.unwrap();
    assert!(matches!(start, RelayStart::Send(_)), "relay refused a file grantee");

    // A ticket under the grant is audited with its jti.
    let device = TestDevice::new(&site.db, ana).await;
    let ticket = json!({
        "tin": "00022200300000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "t1",
    });
    let response = device.post(&site, "/api/tickets", &ticket).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    let ticket_audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'filed' AND ticket_jti IS NOT NULL")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(ticket_audit, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_revoked_grant_reads_tin_share_ended(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222004").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;

    // Bob revokes the grant.
    let bob_token = app_token(&site.db, bob).await;
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/grants"), None).await).await;
    let grant_id = body["grants"][0]["id"].as_str().unwrap().to_owned();
    let response =
        api(&site, &bob_token, "DELETE", &format!("/api/tax-profiles/{owner_row}/grants/{grant_id}"), None).await;
    assert_eq!(response.status().as_u16(), 204);

    // Ana's row is unverified, so the ended share's refusal wins:
    // tin_share_ended while the row lives (D31) — tin_unverified could
    // never be acted on while bob owns the TIN.
    let device = TestDevice::new(&site.db, ana).await;
    let ticket = json!({
        "tin": "00022200400000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "r1",
    });
    let response = device.post(&site, "/api/tickets", &ticket).await;
    let (status, body) = api_json(response).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "tin_share_ended"), "{body}");

    // The list row reads its own state again, shared null.
    let ana_token = app_token(&site.db, ana).await;
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["status"], "unverified", "{row}");
    assert_eq!(row["shared"], Value::Null);

    // Once the row itself is gone, the ended share reads tin_share_ended,
    // never tin_not_active (D31).
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let ticket = json!({
        "tin": "00022200400000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "r2",
    });
    let response = device.post(&site, "/api/tickets", &ticket).await;
    let (status, body) = api_json(response).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "tin_share_ended"), "{body}");

    // The grantee leaves: a second leave is 404.
    let response = api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/grant"), None).await;
    assert_eq!(response.status().as_u16(), 404);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_grantee_can_leave_and_the_owner_pauses_sends(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222005").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let ana_token = app_token(&site.db, ana).await;

    // The owner pauses: the grantee reads tin_paused, never more.
    sqlx::query(
        "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'Checking.' WHERE id = $1",
    )
    .bind(owner_row)
    .execute(&site.db)
    .await
    .unwrap();
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022200500000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    // The row is unverified, so the grant's refusal wins: the owner's
    // pause reaches the grantee as Paused (D31).
    assert_eq!(standing, buwiz_cloud::filing::gate::Standing::Paused);
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["status"], "unverified", "{row}");
    assert_eq!(row["can_send"], false);

    sqlx::query("UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL WHERE id = $1")
        .bind(owner_row)
        .execute(&site.db)
        .await
        .unwrap();

    // The grantee leaves: 204, and the ended share reads ShareEnded on
    // the unverified row.
    let response = api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/grant"), None).await;
    assert_eq!(response.status().as_u16(), 204);
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert_eq!(standing, buwiz_cloud::filing::gate::Standing::ShareEnded);
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'left'").fetch_one(&site.db).await.unwrap();
    assert_eq!(left, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn declining_waits_seven_days_and_taking_back_works(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222006").await;
    let ana_token = app_token(&site.db, ana).await;
    let request_id = ask_and_answer(&site, ana, bob, ana_row, "decline").await;
    let _ = request_id;

    // Asking again at once: 409 request_too_soon.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (409, "request_too_soon"), "{body}");

    // After 8 days it works again.
    sqlx::query("UPDATE claim_access_requests SET answered_at = now() - interval '8 days' WHERE claim_id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");

    // Taking the open request back: 204, then the row may ask again.
    let response = api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
    assert_eq!(response.status().as_u16(), 204);
    let response = api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
    assert_eq!(response.status().as_u16(), 404);
    let taken: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'taken_back'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(taken, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_answer_is_conflict_and_foreign_ids_are_not_found(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222007").await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    let request_id = body["request"]["id"].as_str().unwrap().to_owned();

    // Ana cannot answer her own request (it is to bob's row).
    let (status, _) = answer_ask(&site, &ana_token, &request_id, "file").await;
    assert_eq!(status, 404);
    // Bob answers once, then a second answer is 409.
    let (status, _) = answer_ask(&site, &bob_token, &request_id, "file").await;
    assert_eq!(status, 200);
    let (status, body) = answer_ask(&site, &bob_token, &request_id, "view").await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (409, "request_already_answered"), "{body}");

    // Bob cannot ask on ana's row; ana cannot list bob's grants: 404 alike.
    let (status, _) = ask(&site, &bob_token, ana_row).await;
    assert_eq!(status, 404);
    let response = api(&site, &ana_token, "GET", &format!("/api/tax-profiles/{owner_row}/grants"), None).await;
    assert_eq!(response.status().as_u16(), 404);

    // A live grant exists: re-asking answers share_exists.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (409, "share_exists"), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn invites_never_tell_whether_the_address_has_an_account(db: PgPool) {
    let site = Site::new(db);
    let (_, bob, _, owner_row) = sharing_accounts(&site, "000222008").await;
    let bob_token = app_token(&site.db, bob).await;

    // Two invites, one to an account, one to none: byte-identical answers.
    let invite = |email: &str| Some(json!({"email": email, "role": "view"}));
    let (status_a, body_a) = api_json(
        api(&site, &bob_token, "POST", &format!("/api/tax-profiles/{owner_row}/invites"), invite("ana@example.test"))
            .await,
    )
    .await;
    let (status_b, body_b) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            invite("nobody@example.test"),
        )
        .await,
    )
    .await;
    assert_eq!((status_a, status_b), (201, 201));
    for body in [&body_a, &body_b] {
        assert_eq!(body["invite"]["state"], "open", "{body}");
        assert!(body["invite"]["email_hint"].as_str().unwrap().ends_with("@example.test"), "{body}");
        assert!(body["invite"]["email_hint"].as_str().unwrap().contains("***"), "{body}");
        // The address itself never appears.
        assert!(!body.to_string().contains("nobody@example.test"), "{body}");
    }

    // The address is never stored: only its HMAC and hint.
    let stored: Vec<(Vec<u8>, String)> =
        sqlx::query_as("SELECT email_hash, email_hint FROM claim_invites").fetch_all(&site.db).await.unwrap();
    assert_eq!(stored.len(), 2);
    for (hash, hint) in &stored {
        assert_eq!(hash.len(), 32);
        assert!(hint.contains("***"));
    }

    // A duplicate invite answers the one already made (same id, still 201).
    let id_a = body_a["invite"]["id"].as_str().unwrap().to_owned();
    let (status, body) = api_json(
        api(&site, &bob_token, "POST", &format!("/api/tax-profiles/{owner_row}/invites"), invite("Ana@Example.TEST "))
            .await,
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["invite"]["id"], id_a, "normalised duplicate must answer the open invite");

    // The owner's list shows hints and states.
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/invites"), None).await).await;
    assert_eq!(body["invites"].as_array().unwrap().len(), 2, "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn accepting_an_invite_makes_the_row_and_the_grant(db: PgPool) {
    let site = Site::new(db);
    let (_, bob, _, owner_row) = sharing_accounts(&site, "000222009").await;
    let (rosa, _) = site.person("rosa@example.test").await;
    // Rosa's address is proven: a sign-in code mailed there was used.
    let bob_token = app_token(&site.db, bob).await;
    let (_, body) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "rosa@example.test", "role": "file"})),
        )
        .await,
    )
    .await;
    assert_eq!(body["invite"]["state"], "open");

    // Rosa sees it: TIN, name, role, expiry and the inviter's email.
    let rosa_token = app_token(&site.db, rosa).await;
    let (status, body) = api_json(api(&site, &rosa_token, "GET", "/api/invites", None).await).await;
    assert_eq!(status, 200, "{body}");
    let invites = body["invites"].as_array().unwrap();
    assert_eq!(invites.len(), 1, "{body}");
    assert_eq!(invites[0]["inviter_email"], "bob@example.test");
    assert_eq!(invites[0]["role"], "file");
    let invite_id = invites[0]["id"].as_str().unwrap().to_owned();

    // Ana does not see it (it is not her address), and cannot accept it.
    let (ana, _) = site.person("ana2@example.test").await;
    let ana_token = app_token(&site.db, ana).await;
    let (_, body) = api_json(api(&site, &ana_token, "GET", "/api/invites", None).await).await;
    assert_eq!(body["invites"].as_array().unwrap().len(), 0);
    let response = api(&site, &ana_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    assert_eq!(response.status().as_u16(), 404);

    // Rosa accepts: her own row is made unverified, the grant joins them.
    let response = api(&site, &rosa_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    let (status, body) = api_json(response).await;
    assert_eq!(status, 201, "{body}");
    let rosa_row: Uuid =
        sqlx::query_scalar("SELECT id FROM tin_claims WHERE account_id = $1 AND tin_root = '000222009'")
            .bind(rosa)
            .fetch_one(&site.db)
            .await
            .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1")
        .bind(rosa_row)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(status, "unverified");
    // The row reads approved in the list: the grant is file.
    let list = include_all(&site, &rosa_token).await;
    let row = row_of(&list, rosa_row);
    assert_eq!(row["status"], "approved", "{row}");
    assert_eq!(row["can_send"], true);

    // Accepting again is not possible: the invite is used.
    let response = api(&site, &rosa_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    assert_eq!(response.status().as_u16(), 404);

    // The owner sees it accepted.
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/invites"), None).await).await;
    let invite = body["invites"].as_array().unwrap().iter().find(|invite| invite["id"] == invite_id).unwrap();
    assert_eq!(invite["state"], "accepted", "{invite}");

    // Audit: invited and invite_accepted, ids only.
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM grant_audit WHERE invite_id IS NOT NULL ORDER BY created_at")
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(actions, vec!["invited".to_owned(), "invite_accepted".to_owned()], "{actions:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn declining_and_revoking_invites(db: PgPool) {
    let site = Site::new(db);
    let (_, bob, _, owner_row) = sharing_accounts(&site, "000222010").await;
    let (rosa, _) = site.person("rosa@example.test").await;
    let bob_token = app_token(&site.db, bob).await;
    let rosa_token = app_token(&site.db, rosa).await;
    let make = |role: &str| Some(json!({"email": "rosa@example.test", "role": role}));
    let (_, body) =
        api_json(api(&site, &bob_token, "POST", &format!("/api/tax-profiles/{owner_row}/invites"), make("view")).await)
            .await;
    let invite_id = body["invite"]["id"].as_str().unwrap().to_owned();

    // Rosa declines: 200, the owner sees declined, accepting then is 404.
    let response = api(&site, &rosa_token, "POST", &format!("/api/invites/{invite_id}/decline"), None).await;
    assert_eq!(response.status().as_u16(), 200);
    let response = api(&site, &rosa_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    assert_eq!(response.status().as_u16(), 404);
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/invites"), None).await).await;
    assert_eq!(body["invites"][0]["state"], "declined");

    // A fresh invite: the owner revokes it before rosa accepts.
    sqlx::query("DELETE FROM claim_invites").execute(&site.db).await.unwrap();
    let (_, body) =
        api_json(api(&site, &bob_token, "POST", &format!("/api/tax-profiles/{owner_row}/invites"), make("file")).await)
            .await;
    let invite_id = body["invite"]["id"].as_str().unwrap().to_owned();
    let response =
        api(&site, &bob_token, "DELETE", &format!("/api/tax-profiles/{owner_row}/invites/{invite_id}"), None).await;
    assert_eq!(response.status().as_u16(), 204);
    let (_, body) = api_json(api(&site, &rosa_token, "GET", "/api/invites", None).await).await;
    assert_eq!(body["invites"].as_array().unwrap().len(), 0, "a revoked invite is not for the invitee");
    let response = api(&site, &rosa_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    assert_eq!(response.status().as_u16(), 404);
}

#[sqlx::test(migrations = "./migrations")]
async fn practice_accounts_and_test_tins_never_share(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222011").await;
    // Ana is a practice account (a fixed sign-in code stored).
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'), fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(ana)
    .bind(bob)
    .execute(&site.db)
    .await
    .unwrap();
    let ana_token = app_token(&site.db, ana).await;
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "account_practice"), "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("never reviews or shares"), "{body}");

    // Test TINs: bob's own approved test-TIN row cannot invite.
    sqlx::query(
        "UPDATE accounts SET fixed_code_hash = NULL, fixed_code_set_by = NULL, fixed_code_set_at = NULL WHERE id = $1",
    )
    .bind(ana)
    .execute(&site.db)
    .await
    .unwrap();
    let bob_token = app_token(&site.db, bob).await;
    let test_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', '111111114', '00000', 'TEST', 'approved', now(), 'admin') RETURNING id",
    )
    .bind(bob)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let _ = test_row;
    let (_, body) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{test_row}/invites"),
            Some(json!({"email": "x@example.test", "role": "view"})),
        )
        .await,
    )
    .await;
    assert_eq!(body["error"]["code"], "test_tin", "{body}");
    let _ = owner_row;
}

#[sqlx::test(migrations = "./migrations")]
async fn agents_and_books_never_see_sharing(db: PgPool) {
    let site = Site::new(db);
    let (ana, _, ana_row, _) = sharing_accounts(&site, "000222012").await;
    // An AI agent's token (scope agent) is refused on every sharing path.
    let agent = token(&site.db, ana, "mcp", "agent").await;
    for (method, path) in [
        ("POST", format!("/api/tax-profiles/{ana_row}/access-request")),
        ("GET", "/api/access-requests".to_owned()),
        ("GET", "/api/invites".to_owned()),
        ("POST", format!("/api/tax-profiles/{ana_row}/invites")),
    ] {
        let response =
            api(&site, &agent, method, &path, Some(json!({"email": "x@example.test", "role": "view"}))).await;
        assert_eq!(response.status().as_u16(), 403, "{method} {path}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn either_account_can_delete_with_live_sharing(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222013").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    // An open invite too.
    let bob_token = app_token(&site.db, bob).await;
    api(
        &site,
        &bob_token,
        "POST",
        &format!("/api/tax-profiles/{owner_row}/invites"),
        Some(json!({"email": "z@example.test", "role": "view"})),
    )
    .await;

    // The owner deletes its account: claims, grants, requests, invites go
    // with it; the audit stays, ids only.
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(bob).execute(&site.db).await.unwrap();
    for table in ["claim_grants", "claim_access_requests", "claim_invites"] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table}")).fetch_one(&site.db).await.unwrap();
        assert_eq!(count, 0, "{table} must cascade with the owner's rows");
    }
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit").fetch_one(&site.db).await.unwrap();
    assert!(audit >= 2, "the audit outlives the account");
    // Ana's row survives; the gate reads tin_share_ended.
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022201300000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert_eq!(standing, buwiz_cloud::filing::gate::Standing::Unverified, "{standing:?}: no grant rows remain");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_grantee_can_delete_with_live_sharing(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222014").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;

    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(ana).execute(&site.db).await.unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!(grants, 0, "the grant cascades with the grantee's row");
    // The owner's row is untouched and still approved.
    let owner_status: String = sqlx::query_scalar("SELECT status FROM tin_claims WHERE account_id = $1")
        .bind(bob)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(owner_status, "approved");
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit").fetch_one(&site.db).await.unwrap();
    assert!(audit >= 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn asks_are_rate_limited_per_sign_in(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222015").await;
    let ana_token = app_token(&site.db, ana).await;
    // Take the first ask back each time so the row may ask again: 5 pass,
    // the 6th is 429.
    for round in 0..5 {
        let (status, body) = ask(&site, &ana_token, ana_row).await;
        assert_eq!(status, 201, "round {round}: {body}");
        let response =
            api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
        assert_eq!(response.status().as_u16(), 204);
    }
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited", "{body}");
    let _ = bob;
}

/// 50 open asks on the owner's row: the next ask is `429 rate_limited`
/// with a day's `Retry-After`, saying nothing about other askers (D28).
#[sqlx::test(migrations = "./migrations")]
async fn a_full_owner_queue_is_a_days_rate_limit(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222020").await;
    // 50 other accounts, each with its own row of the TIN and an open ask.
    for index in 0..50 {
        let account: Uuid = sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
            .bind(format!("asker{index}@example.test"))
            .fetch_one(&site.db)
            .await
            .unwrap();
        let row: Uuid = sqlx::query_scalar(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ($1, 'business', '000222020', '00000', 'ASKER CORP', 'unverified') RETURNING id",
        )
        .bind(account)
        .fetch_one(&site.db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ($1, $2)")
            .bind(row)
            .bind(owner_row)
            .execute(&site.db)
            .await
            .unwrap();
    }
    let ana_token = app_token(&site.db, ana).await;
    let response = api(&site, &ana_token, "POST", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
    assert_eq!(response.status().as_u16(), 429);
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or_default();
    assert!((86300..=86400).contains(&retry), "a day's Retry-After: {retry}");
    let (_, body) = api_json(response).await;
    assert_eq!(body["error"]["code"], "rate_limited", "{body}");
    assert!(
        !body.to_string().contains("50") && !body.to_string().contains("asker"),
        "nothing about other askers: {body}"
    );
    let _ = bob;
    let _ = ana_row;
}

#[sqlx::test(migrations = "./migrations")]
async fn the_list_the_row_and_the_gate_agree(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222016").await;
    let ana_token = app_token(&site.db, ana).await;
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022201600000").unwrap();

    // Before any share: unverified everywhere.
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    let list = include_all(&site, &ana_token).await;
    assert_eq!(row_of(&list, ana_row)["status"], standing.api_status());

    // With a file grant: approved everywhere, can_send true.
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert!(standing.can_send());
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["status"], "approved");
    assert_eq!(row["can_send"], true);
    // `approved` exactly when `can_send` holds through the share.
    assert_eq!(row["status"] == "approved", row["can_send"].as_bool().unwrap());

    // of_claim agrees with own for the same row.
    let of_claim = buwiz_cloud::filing::gate::of_claim(&site.db, ana, ana_row, Default::default()).await.unwrap();
    assert_eq!(of_claim.can_send(), standing.can_send());
}

#[sqlx::test(migrations = "./migrations")]
async fn rows_with_a_live_grant_do_not_count_toward_unverified(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222017").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    // Ana has one unverified row with a live grant: it does not count, so
    // besides it she can hold the maximum of unverified rows.
    let ana_token = app_token(&site.db, ana).await;
    for index in 0..19 {
        let root = format!("00031{index:04}");
        sqlx::query(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ($1, 'business', $2, '00000', 'A Corp', 'unverified')",
        )
        .bind(ana)
        .bind(&root)
        .execute(&site.db)
        .await
        .unwrap();
    }
    // 19 unverified + 1 granted (not counted): the 20th unverified add passes.
    let body = json!({"kind": "business", "tin": "00032000000000", "registered_name": "A Corp"});
    let response = api(&site, &ana_token, "POST", "/api/tax-profiles", Some(body)).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    // Now 20 unverified rows count: the next is too many.
    let body = json!({"kind": "business", "tin": "00032000100000", "registered_name": "A Corp"});
    let (_, body) = api_json(api(&site, &ana_token, "POST", "/api/tax-profiles", Some(body)).await).await;
    assert_eq!(body["error"]["code"], "too_many_unverified", "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn changing_a_role_is_audited_and_applies(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222018").await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let bob_token = app_token(&site.db, bob).await;
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/grants"), None).await).await;
    let grant_id = body["grants"][0]["id"].as_str().unwrap().to_owned();

    // Change to file: the grantee can now send.
    let response = api(
        &site,
        &bob_token,
        "PUT",
        &format!("/api/tax-profiles/{owner_row}/grants/{grant_id}"),
        Some(json!({"role": "file"})),
    )
    .await;
    assert_eq!(response.status().as_u16(), 200);
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022201800000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert!(standing.can_send(), "{standing:?}");
    let changed: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'role_changed'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(changed, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_website_shows_asks_and_people_and_answers(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222019").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, _) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201);
    let (_, bob_cookie) = (bob, site.person_session(bob).await);

    // My TINs shows the ask with the three buttons.
    let page = text(site.get("/tins", &bob_cookie).await).await;
    assert!(page.contains("Asks to file"), "no asks section");
    assert!(page.contains("ana@example.test"), "no asker email");
    assert!(page.contains("Allow filing"), "no Allow filing button");
    assert!(page.contains("Allow view"), "no Allow view button");
    assert!(page.contains("Decline"), "no Decline button");

    // Bob answers Allow filing on the website.
    let request: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE state = 'open'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    let path = format!("/tins/claims/{owner_row}/requests/{request}/answer");
    let response = site.post(&path, &bob_cookie, "answer=file").await;
    assert_eq!(response.status().as_u16(), 303, "{}", text(response).await);
    let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE id = $1")
        .bind(request)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(state, "file");

    // The People section now lists ana with the revoke and role change.
    let page = text(site.get("/tins", &bob_cookie).await).await;
    assert!(page.contains("People"), "no People section");
    assert!(page.contains("Revoke"), "no Revoke button");
    assert!(page.contains("Change to view only"), "no role change button");

    // The website revoke ends it.
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM claim_grants").fetch_one(&site.db).await.unwrap();
    let response = site.post(&format!("/tins/claims/{owner_row}/grants/{grant}/revoke"), &bob_cookie, "").await;
    assert_eq!(response.status().as_u16(), 303);
    let revoked: bool = sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM claim_grants WHERE id = $1")
        .bind(grant)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(revoked);
}

fn owner_details_input() -> Value {
    json!({
        "taxpayer_type": "corporation",
        "registered_address": "1 Example Street, Pasig",
        "zip_code": "1600",
        "rdo_code": "040",
        "phone": "09170000000",
        "email": "owner@example.test",
        "line_of_business": "Consulting"
    })
}

async fn put_owner_details(site: &Site, bob: Uuid, owner_row: Uuid) {
    let bob_token = app_token(&site.db, bob).await;
    let body = json!({ "version": 0, "details": owner_details_input() });
    let response = api(site, &bob_token, "PUT", &format!("/api/tax-profiles/{owner_row}/details"), Some(body)).await;
    assert_eq!(response.status().as_u16(), 200, "{}", text(response).await);
}

/// The owner's gender stays the owner's; the name in parts goes along.
#[sqlx::test(migrations = "./migrations")]
async fn owner_details_leave_the_gender_out(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222029").await;
    let bob_token = app_token(&site.db, bob).await;
    let details = json!({ "taxpayer_type": "individual", "first_name": "Juan", "gender": "male" });
    let path = format!("/api/tax-profiles/{owner_row}/details");
    let body = json!({ "version": 0, "details": details });
    assert_eq!(api_json(api(&site, &bob_token, "PUT", &path, Some(body)).await).await.0, 200);
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, body) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["details"]["first_name"], "Juan", "{body}");
    assert!(body["details"].get("gender").is_none(), "{body}");
}

/// The list's `owner_details` is what `owner-details` answers, on a shared
/// row alone and as long as the share lives.
#[sqlx::test(migrations = "./migrations")]
async fn the_list_has_the_owners_details_on_a_shared_row(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222044").await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    let listed = async |token: &str, row: Uuid| {
        let (_, list) = api_json(api(&site, token, "GET", "/api/tax-profiles?include=all,details", None).await).await;
        row_of(&list, row)
    };
    put_owner_details(&site, bob, owner_row).await;
    assert!(listed(&ana_token, ana_row).await.get("owner_details").is_none(), "nothing is shared yet");
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let (_, asked) = owner_details(&site, &ana_token, ana_row).await;
    let row = listed(&ana_token, ana_row).await;
    assert_eq!(row["owner_details"], asked, "{row}");
    assert!(row["owner_details"]["details"].get("gender").is_none(), "{row}");
    assert_eq!(row["details_version"], 0, "the row's own details stay apart");
    assert!(listed(&bob_token, owner_row).await.get("owner_details").is_none(), "the owner's own row has none");
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&site.db).await.unwrap();
    assert!(listed(&ana_token, ana_row).await.get("owner_details").is_none(), "the share ended");
}

async fn owner_details(site: &Site, token: &str, row: Uuid) -> (u16, Value) {
    api_json(api(site, token, "GET", &format!("/api/tax-profiles/{row}/owner-details"), None).await).await
}

#[sqlx::test(migrations = "./migrations")]
async fn owner_details_answers_the_owners_details_for_a_live_view_or_file_grant(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222020").await;
    put_owner_details(&site, bob, owner_row).await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let ana_token = app_token(&site.db, ana).await;

    for role in ["view", "file"] {
        if role == "file" {
            sqlx::query("UPDATE claim_grants SET role = 'file'").execute(&site.db).await.unwrap();
        }
        let (status, body) = owner_details(&site, &ana_token, ana_row).await;
        assert_eq!(status, 200, "{role}: {body}");
        assert_eq!(body["version"], 1, "{role}: {body}");
        assert!(body["updated_at"].is_number(), "{role}: {body}");
        let details = &body["details"];
        assert_eq!(details["registered_name"], "Juan", "{role}: {body}");
        assert_eq!(details["registered_address"], "1 Example Street, Pasig", "{role}: {body}");
        assert_eq!(details["zip_code"], "1600", "{role}: {body}");
        assert_eq!(details["rdo_code"], "040", "{role}: {body}");
        assert_eq!(details["phone"], "09170000000", "{role}: {body}");
        assert_eq!(details["email"], "owner@example.test", "{role}: {body}");
        assert_eq!(details["line_of_business"], "Consulting", "{role}: {body}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn owner_details_carry_a_branch_owners_deliberate_blanks(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222028").await;
    // Both rows are the same branch, not the head office.
    sqlx::query("UPDATE tin_claims SET branch_code = '00001' WHERE id = ANY($1)")
        .bind(vec![ana_row, owner_row])
        .execute(&site.db)
        .await
        .unwrap();
    let bob_token = app_token(&site.db, bob).await;
    let body =
        json!({ "version": 0, "details": { "registered_address": "2 Branch Road, Cebu", "email": "", "phone": "" } });
    let response = api(&site, &bob_token, "PUT", &format!("/api/tax-profiles/{owner_row}/details"), Some(body)).await;
    assert_eq!(response.status().as_u16(), 200, "{}", text(response).await);
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let ana_token = app_token(&site.db, ana).await;

    let (status, body) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!(status, 200, "{body}");
    let details = &body["details"];
    assert_eq!(details["registered_address"], "2 Branch Road, Cebu", "{body}");
    assert_eq!(details["email"], "", "the owner's deliberate blank: {body}");
    assert_eq!(details["phone"], "", "the owner's deliberate blank: {body}");
    assert!(details.get("zip_code").is_none(), "omitted stays absent: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_owner_without_saved_details_answers_empty_details(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222024").await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let ana_token = app_token(&site.db, ana).await;

    let response = api(&site, &ana_token, "GET", &format!("/api/tax-profiles/{ana_row}/owner-details"), None).await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    let (status, body) = api_json(response).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["version"], 0, "{body}");
    assert_eq!(body["updated_at"], Value::Null, "{body}");
    assert_eq!(body["details"].as_object().unwrap().len(), 1, "{body}");
    assert_eq!(body["details"]["registered_name"], "Juan", "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn owner_details_needs_app_scope_and_a_live_unbanned_grant(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222021").await;
    let ana_token = app_token(&site.db, ana).await;

    let (status, _) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!(status, 404, "no grant yet");

    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let books_token = token(&site.db, ana, "buwiz-books", "books").await;
    let (status, body) = owner_details(&site, &books_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "insufficient_scope"), "{body}");

    let bob_token = app_token(&site.db, bob).await;
    let (status, _) = owner_details(&site, &bob_token, owner_row).await;
    assert_eq!(status, 404, "the owner's own row is not a grantee row");

    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'test' WHERE id = $1")
        .bind(bob)
        .execute(&site.db)
        .await
        .unwrap();
    let (status, _) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!(status, 404, "a banned owner's grant shows nothing");
    sqlx::query("UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1")
        .bind(bob)
        .execute(&site.db)
        .await
        .unwrap();

    let rows_before: Vec<(Uuid, String)> = sqlx::query_as("SELECT id, status FROM tin_claims WHERE id IN ($1, $2)")
        .bind(owner_row)
        .bind(ana_row)
        .fetch_all(&site.db)
        .await
        .unwrap();
    for (row, restore) in rows_before {
        sqlx::query("UPDATE tin_claims SET status = 'rejected' WHERE id = $1")
            .bind(row)
            .execute(&site.db)
            .await
            .unwrap();
        let (status, _) = owner_details(&site, &ana_token, ana_row).await;
        assert_eq!(status, 404, "a row that is no longer live ends the read");
        sqlx::query("UPDATE tin_claims SET status = $2 WHERE id = $1")
            .bind(row)
            .bind(restore)
            .execute(&site.db)
            .await
            .unwrap();
    }

    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&site.db).await.unwrap();
    let (status, _) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!(status, 404, "a revoked grant is not live");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_unreadable_owner_details_row_is_never_shown(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222022").await;
    put_owner_details(&site, bob, owner_row).await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    sqlx::query("UPDATE claim_details SET ciphertext = decode('00', 'hex') WHERE account_id = $1")
        .bind(bob)
        .execute(&site.db)
        .await
        .unwrap();
    let ana_token = app_token(&site.db, ana).await;
    let (status, body) = owner_details(&site, &ana_token, ana_row).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (500, "internal"), "{body}");
    assert!(body.get("details").is_none(), "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn owner_details_uses_the_tin_lists_read_limiter(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222023").await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let ana_token = app_token(&site.db, ana).await;
    for _ in 0..buwiz_cloud::account::claims::PROFILE_READS_PER_SIGN_IN {
        let (status, body) = owner_details(&site, &ana_token, ana_row).await;
        assert_eq!(status, 200, "{body}");
    }
    let response = api(&site, &ana_token, "GET", &format!("/api/tax-profiles/{ana_row}/owner-details"), None).await;
    assert_eq!(response.status().as_u16(), 429);
    assert!(response.headers().contains_key(header::RETRY_AFTER));
    let body = api_json(response).await.1;
    assert_eq!(body["error"]["code"], "rate_limited", "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_revoked_invite_cannot_be_accepted_and_leaves_no_grant(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, _ana_row, owner_row) = sharing_accounts(&site, "000222030").await;
    let bob_token = app_token(&site.db, bob).await;
    let ana_token = app_token(&site.db, ana).await;
    let (_, body) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "ana@example.test", "role": "file"})),
        )
        .await,
    )
    .await;
    let invite_id = body["invite"]["id"].as_str().unwrap().to_owned();
    // The owner revokes it before ana accepts (the review's race, played
    // in order: the re-read inside the accept's transaction must catch it).
    let response =
        api(&site, &bob_token, "DELETE", &format!("/api/tax-profiles/{owner_row}/invites/{invite_id}"), None).await;
    assert_eq!(response.status().as_u16(), 204, "{}", text(response).await);
    let (status, body) =
        api_json(api(&site, &ana_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await).await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (404, "not_found"), "{body}");
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!(grants, 0, "a revoked invite must leave no grant");
    // Same for a declined one.
    let (_, body) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "ana@example.test", "role": "file"})),
        )
        .await,
    )
    .await;
    let second = body["invite"]["id"].as_str().unwrap().to_owned();
    let (status, _) =
        api_json(api(&site, &ana_token, "POST", &format!("/api/invites/{second}/decline"), None).await).await;
    assert_eq!(status, 200);
    let (status, _) =
        api_json(api(&site, &ana_token, "POST", &format!("/api/invites/{second}/accept"), None).await).await;
    assert_eq!(status, 404);
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!(grants, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_invite_accept_closes_the_open_ask_and_a_second_allow_is_share_exists(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222031").await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    // Ana asks first.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    let request_id = body["request"]["id"].as_str().unwrap().to_owned();
    // Bob invites her instead; accepting makes the grant and closes the ask.
    let (_, invite) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "ana@example.test", "role": "file"})),
        )
        .await,
    )
    .await;
    let invite_id = invite["invite"]["id"].as_str().unwrap().to_owned();
    let (status, body) =
        api_json(api(&site, &ana_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await).await;
    assert_eq!(status, 201, "{body}");
    let ask_state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE id = $1")
        .bind(Uuid::parse_str(&request_id).unwrap())
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(ask_state, "file", "the grant answers the open ask");
    // Direct SQL: a fresh open ask on the pair that already has the grant
    // (the race the review names), then bob's allow answers share_exists
    // and the ask is closed, not duplicated.
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&site.db).await.unwrap();
    // Re-open one manually to simulate the ask surviving the grant.
    sqlx::query("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ($1, $2)")
        .bind(ana_row)
        .bind(owner_row)
        .execute(&site.db)
        .await
        .unwrap();
    sqlx::query("UPDATE claim_grants SET revoked_at = NULL").execute(&site.db).await.unwrap();
    let open: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE state = 'open'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    let (status, body) = answer_ask(&site, &bob_token, &open.to_string(), "file").await;
    assert_eq!((status, body["error"]["code"].as_str().unwrap()), (409, "share_exists"), "{body}");
    let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE id = $1")
        .bind(open)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_ne!(state, "open", "the ask is closed even when the answer is share_exists");
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM claim_grants WHERE owner_claim_id = $1 AND grantee_claim_id = $2 AND revoked_at IS NULL AND left_at IS NULL",
    )
    .bind(owner_row)
    .bind(ana_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(grants, 1, "exactly one live grant ever joins the pair");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_ended_grantee_row_can_not_be_relayed_through_a_file_grant(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222032").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let ana_token = app_token(&site.db, ana).await;
    let v1 = json!({
        "filename": "00022203200000-1701Qv2018-2026Q1#ana@example.test#.xml",
        "xml": common::iaf_return("frm1701q", "00022203200000", "2026"),
    });
    let response = api(&site, &ana_token, "POST", "/api/submissions", Some(v1)).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    let submission: Uuid = sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1")
        .bind(ana)
        .fetch_one(&site.db)
        .await
        .unwrap();
    // Ana's row ends (she withdraws it, staff end it, anything): the grant
    // dies with it, and the relay must not lock the send.
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let start =
        submissions::claim_for_relay(&site.db, ana, submission, Deployment::Lab, Default::default()).await.unwrap();
    assert!(matches!(start, RelayStart::Answer(_)), "an ended grantee row must not relay through a grant");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_accounts_web_answer_and_role_change_are_refused(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222033").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, _) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201);
    // Bob is a practice account: the website write paths refuse him as the
    // app's endpoints do.
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'), fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(bob)
    .bind(ana)
    .execute(&site.db)
    .await
    .unwrap();
    let bob_cookie = site.person_session(bob).await;
    let request: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE state = 'open'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    let response =
        site.post(&format!("/tins/claims/{owner_row}/requests/{request}/answer"), &bob_cookie, "answer=file").await;
    assert_eq!(response.status().as_u16(), 403, "practice web answer must be refused");
    let still_open: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE id = $1")
        .bind(request)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(still_open, "open");
    // Role change too: make a grant first (unpractice), then try as practice.
    sqlx::query(
        "UPDATE accounts SET fixed_code_hash = NULL, fixed_code_set_by = NULL, fixed_code_set_at = NULL WHERE id = $1",
    )
    .bind(bob)
    .execute(&site.db)
    .await
    .unwrap();
    let response =
        site.post(&format!("/tins/claims/{owner_row}/requests/{request}/answer"), &bob_cookie, "answer=file").await;
    assert_eq!(response.status().as_u16(), 303, "{}", text(response).await);
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'), fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(bob)
    .bind(ana)
    .execute(&site.db)
    .await
    .unwrap();
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM claim_grants").fetch_one(&site.db).await.unwrap();
    let response = site.post(&format!("/tins/claims/{owner_row}/grants/{grant}/role"), &bob_cookie, "role=view").await;
    assert_eq!(response.status().as_u16(), 403, "practice web role change must be refused");
    let role: String = sqlx::query_scalar("SELECT role FROM claim_grants WHERE id = $1")
        .bind(grant)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(role, "file", "unchanged");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_documented_field_names_are_what_the_api_sends(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222034").await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    // The owner's read of an ask (docs/relay-protocol.md section 10):
    // {"id","requester_email","tax_profile_id","tin_masked","state","asked_at","answered_at"}.
    let (status, _) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201);
    let (_, body) = api_json(api(&site, &bob_token, "GET", "/api/access-requests", None).await).await;
    let request = body["requests"][0].clone();
    let mut keys: Vec<&str> = request.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        ["answered_at", "asked_at", "id", "requester_email", "state", "tax_profile_id", "tin_masked"],
        "{request}"
    );
    // The owner's invite: {"id","email_hint","role","state","created_at","expires_at","answered_at"}.
    let (_, body) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "ana@example.test", "role": "view"})),
        )
        .await,
    )
    .await;
    let invite = body["invite"].clone();
    let mut keys: Vec<&str> = invite.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["answered_at", "created_at", "email_hint", "expires_at", "id", "role", "state"], "{invite}");
    // GET /api/invites: {"id","tin_masked","registered_name","role","inviter_email","created_at","expires_at"}.
    let (_, body) = api_json(api(&site, &ana_token, "GET", "/api/invites", None).await).await;
    let listed = body["invites"][0].clone();
    let mut keys: Vec<&str> = listed.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        ["created_at", "expires_at", "id", "inviter_email", "registered_name", "role", "tin_masked"],
        "{listed}"
    );
    assert!(listed.get("tin").is_none(), "never the full TIN: {listed}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_owners_share_does_nothing_until_the_ban_lifts(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222035").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let ana_token = app_token(&site.db, ana).await;
    let bob_token = app_token(&site.db, bob).await;
    // Carol has an invite outstanding too.
    let (carol, _) = site.person("carol@example.test").await;
    let carol_token = app_token(&site.db, carol).await;
    let (_, invite) = api_json(
        api(
            &site,
            &bob_token,
            "POST",
            &format!("/api/tax-profiles/{owner_row}/invites"),
            Some(json!({"email": "carol@example.test", "role": "view"})),
        )
        .await,
    )
    .await;
    let invite_id = invite["invite"]["id"].as_str().unwrap().to_owned();
    let v1 = json!({
        "filename": "00022203500000-1701Qv2018-2026Q1#ana@example.test#.xml",
        "xml": common::iaf_return("frm1701q", "00022203500000", "2026"),
    });
    let response = api(&site, &ana_token, "POST", "/api/submissions", Some(v1)).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    let submission: Uuid = sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1")
        .bind(ana)
        .fetch_one(&site.db)
        .await
        .unwrap();

    // Bob's account is banned: the share does nothing (D30).
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = $2, ban_reason = 'test ban' WHERE id = $1")
        .bind(bob)
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    let start =
        submissions::claim_for_relay(&site.db, ana, submission, Deployment::Lab, Default::default()).await.unwrap();
    assert!(matches!(start, RelayStart::Answer(_)), "a banned owner's grantee must not relay");
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022203500000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert!(!standing.can_send(), "the gate must not send through a banned owner's grant: {standing:?}");
    let list = include_all(&site, &ana_token).await;
    let row = row_of(&list, ana_row);
    assert_eq!(row["shared"], Value::Null, "a banned owner's share reads as nothing in the list: {row}");
    assert_eq!(row["status"], "unverified", "the row keeps its own standing: {row}");
    // The owner's invites answer 404 while banned, and hide in the list.
    let (status, _) =
        api_json(api(&site, &carol_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await).await;
    assert_eq!(status, 404, "a banned owner's invite must not be accepted");
    let (_, body) = api_json(api(&site, &carol_token, "GET", "/api/invites", None).await).await;
    assert_eq!(body["invites"].as_array().unwrap().len(), 0, "banned owner's invites hide: {body}");

    // Lifting the ban brings the share back: the relay locks the send and
    // the invite accepts.
    sqlx::query("UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1")
        .bind(bob)
        .execute(&site.db)
        .await
        .unwrap();
    let start =
        submissions::claim_for_relay(&site.db, ana, submission, Deployment::Lab, Default::default()).await.unwrap();
    assert!(matches!(start, RelayStart::Send(_)), "lifting the ban must restore the share");
    let (status, body) =
        api_json(api(&site, &carol_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await).await;
    assert_eq!(status, 201, "{body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn ending_a_row_writes_ended_and_closes_its_open_asks(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222036").await;
    let ana_token = app_token(&site.db, ana).await;
    // A live grant, and an open ask on another row of ana's against bob's
    // branch row. Both of ana's rows stand pending so she can withdraw
    // them (the production end this test drives).
    sqlx::query("UPDATE tin_claims SET status = 'pending', submitted_at = now() WHERE account_id = $1")
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    let second_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, submitted_at)
         VALUES ($1, 'business', '000222036', '00001', 'Ana Branch', 'pending', now()) RETURNING id",
    )
    .bind(ana)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let owner_branch: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', '000222036', '00001', 'Bob Branch', 'approved', now(), 'admin') RETURNING id",
    )
    .bind(bob)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let _ = owner_branch;
    let (status, _) = ask(&site, &ana_token, second_row).await;
    assert_eq!(status, 201);
    // Ana withdraws her grantee row: the grant audit writes `ended` in the
    // same transaction (D34).
    let store = buwiz_cloud::base::storage::DocumentStore::Database;
    let withdrew = buwiz_cloud::account::claims::withdraw(&site.db, &store, ana_row, ana).await.unwrap();
    assert!(withdrew, "the pending row withdraws");
    let ended: (Uuid, Uuid) =
        sqlx::query_as("SELECT owner_claim_id, grantee_claim_id FROM grant_audit WHERE action = 'ended'")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(ended, (owner_row, ana_row));
    // Ana withdraws the second row: its open ask ends with it — it never
    // reads open on an ended row.
    let withdrew = buwiz_cloud::account::claims::withdraw(&site.db, &store, second_row, ana).await.unwrap();
    assert!(withdrew);
    let ask_state: String = sqlx::query_scalar(
        "SELECT state FROM claim_access_requests WHERE claim_id = $1 ORDER BY asked_at DESC LIMIT 1",
    )
    .bind(second_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_ne!(ask_state, "open", "an ask on an ended row never reads open");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_take_back_and_an_answer_never_both_apply(db: PgPool) {
    let site = Site::new(db);
    // Both orders: the loser's error changes nothing.
    for (i, first) in ["taken_back", "answered"].iter().enumerate() {
        let root = format!("0002220{}", 40 + i);
        let ana = site.person(&format!("ana{i}@example.test")).await.0;
        let bob = site.person(&format!("bob{i}@example.test")).await.0;
        let owner_row = add_claim(&site.db, bob, &root, "approved").await;
        let _ = owner_row;
        let ana_row: Uuid = sqlx::query_scalar(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ($1, 'business', $2, '00000', 'Ana Corp', 'unverified') RETURNING id",
        )
        .bind(ana)
        .bind(&root)
        .fetch_one(&site.db)
        .await
        .unwrap();
        let ana_token = app_token(&site.db, ana).await;
        let bob_token = app_token(&site.db, bob).await;
        let (status, body) = ask(&site, &ana_token, ana_row).await;
        assert_eq!(status, 201, "{body}");
        let request_id = body["request"]["id"].as_str().unwrap().to_owned();
        if *first == "taken_back" {
            let response =
                api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
            assert_eq!(response.status().as_u16(), 204);
            let (_, body) = answer_ask(&site, &bob_token, &request_id, "file").await;
            assert!(
                ["request_already_answered", "request_expired", "not_found"]
                    .contains(&body["error"]["code"].as_str().unwrap_or("")),
                "{body}"
            );
            let grants: i64 =
                sqlx::query_scalar("SELECT count(*) FROM claim_grants").fetch_one(&site.db).await.unwrap();
            assert_eq!(grants, 0, "an answer after a take-back makes no grant");
        } else {
            let (status, _) = answer_ask(&site, &bob_token, &request_id, "file").await;
            assert_eq!(status, 200);
            let response =
                api(&site, &ana_token, "DELETE", &format!("/api/tax-profiles/{ana_row}/access-request"), None).await;
            assert_eq!(response.status().as_u16(), 404, "an answered ask cannot be taken back");
            let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE id = $1")
                .bind(Uuid::parse_str(&request_id).unwrap())
                .fetch_one(&site.db)
                .await
                .unwrap();
            assert_eq!(state, "file", "the answer stands");
        }
        // Clean up for the next round.
        sqlx::query("DELETE FROM claim_access_requests").execute(&site.db).await.unwrap();
        sqlx::query("DELETE FROM claim_grants").execute(&site.db).await.unwrap();
    }
}

/// A grantee deleting its own unverified row ends the grant with it, the
/// audit in the same transaction (D34). The DELETE /api/tax-profiles/{id}
/// of D41 goes through this path.
#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_grantee_row_writes_ended(db: PgPool) {
    let site = Site::new(db);
    let (ana, _bob, ana_row, owner_row) = sharing_accounts(&site, "000222050").await;
    ask_and_answer(&site, ana, _bob, ana_row, "file").await;
    // The grantee row stands unverified, so its owner may delete it.
    sqlx::query("UPDATE tin_claims SET status = 'unverified', verified_by = NULL, decided_at = NULL WHERE id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let store = buwiz_cloud::base::storage::DocumentStore::Database;
    let session = buwiz_cloud::account::accounts::start_session(&site.db, ana).await.unwrap();
    let account = buwiz_cloud::account::accounts::session_account(&site.db, &session).await.unwrap().unwrap();
    let notice = buwiz_cloud::account::claims::delete(
        &site.db,
        &store,
        ana_row,
        &account,
        buwiz_cloud::account::claims::By::Owner,
    )
    .await
    .unwrap();
    assert_eq!(notice, buwiz_cloud::account::notice::Notice::ClaimDeleted);
    let ended: (Uuid, Uuid) =
        sqlx::query_as("SELECT owner_claim_id, grantee_claim_id FROM grant_audit WHERE action = 'ended'")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(ended, (owner_row, ana_row));
}

/// The owner's pause reaches a grantee whose row is unverified as
/// `tin_paused` on the send path — for a file grantee and a view one
/// alike (D31): the row has no papers of its own, so there is no
/// standing of its own worth keeping. (Verifying stays open to it — a
/// true owner's way to contest.)
#[sqlx::test(migrations = "./migrations")]
async fn the_owners_pause_reaches_an_unverified_grantee_as_tin_paused(db: PgPool) {
    let site = Site::new(db);
    for (i, role) in ["file", "view"].iter().enumerate() {
        let root = format!("0002220{}", 60 + i);
        let ana = site.person(&format!("ana{p}@example.test", p = 60 + i)).await.0;
        let bob = site.person(&format!("bob{p}@example.test", p = 60 + i)).await.0;
        let owner_row = add_claim(&site.db, bob, &root, "approved").await;
        let ana_row: Uuid = sqlx::query_scalar(
            "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
             VALUES ($1, 'business', $2, '00000', 'Ana Corp', 'unverified') RETURNING id",
        )
        .bind(ana)
        .bind(&root)
        .fetch_one(&site.db)
        .await
        .unwrap();
        ask_and_answer(&site, ana, bob, ana_row, role).await;
        sqlx::query(
            "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'Checking.' WHERE id = $1",
        )
        .bind(owner_row)
        .execute(&site.db)
        .await
        .unwrap();
        let device = TestDevice::new(&site.db, ana).await;
        let ticket = json!({
            "tin": format!("{root}00000"), "form": "1701Qv2018", "period": "2026Q1",
            "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": format!("p{i}"),
        });
        let response = device.post(&site, "/api/tickets", &ticket).await;
        let (status, body) = api_json(response).await;
        assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "tin_paused"), "{role}: {body}");
    }
}

/// A rejected invitee row with an unrevoked file grant never reads
/// sendable: the single-row read shows can_send false and its own ended
/// status, as the gate refuses it (grant_live's conditions, D30/D31).
/// Ended rows are not in `include=all` at all.
#[sqlx::test(migrations = "./migrations")]
async fn a_rejected_grantee_row_never_reads_sendable(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222070").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    sqlx::query("UPDATE tin_claims SET status = 'rejected', decided_at = now() WHERE id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let ana_token = app_token(&site.db, ana).await;
    let response = api(&site, &ana_token, "GET", &format!("/api/tax-profiles/{ana_row}"), None).await;
    let (status, body) = api_json(response).await;
    assert_eq!(status, 200, "{body}");
    let profile = &body["profile"];
    assert_eq!(profile["can_send"], false, "{profile}");
    assert_eq!(profile["status"], "rejected", "{profile}");
    // And the gate agrees: the grant is dead with the row.
    let tin = buwiz_cloud::account::tin::Tin::parse_combined_any("00022207000000").unwrap();
    let standing = buwiz_cloud::filing::gate::own(&site.db, ana, &tin, Default::default()).await.unwrap();
    assert_eq!(standing, buwiz_cloud::filing::gate::Standing::ShareEnded);
}

/// Two identical asks made at once: exactly one is created, the other is
/// the documented `409 request_already_open` — never a 500 on the
/// one-open index.
#[sqlx::test(migrations = "./migrations")]
async fn two_asks_at_once_answer_one_conflict(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222071").await;
    let _ = bob;
    let ana_token = app_token(&site.db, ana).await;
    let path = format!("/api/tax-profiles/{ana_row}/access-request");
    let one = api(&site, &ana_token, "POST", &path, None);
    let two = api(&site, &ana_token, "POST", &path, None);
    let (one, two) = tokio::join!(one, two);
    let mut created = 0;
    let mut conflicts = 0;
    for response in [one, two] {
        match response.status().as_u16() {
            201 => created += 1,
            409 => {
                let (status, body) = api_json(response).await;
                assert_eq!(body["error"]["code"].as_str().unwrap(), "request_already_open", "{body}");
                let _ = status;
                conflicts += 1;
            }
            other => panic!("never a 500: {other}"),
        }
    }
    assert_eq!((created, conflicts), (1, 1), "one created, one conflict");
}

/// Two identical invites made at once answer the same open invite — one
/// made, one echoed — never a 500 on the one-open index.
#[sqlx::test(migrations = "./migrations")]
async fn two_invites_at_once_answer_the_same_invite(db: PgPool) {
    let site = Site::new(db);
    let (_, bob, _, owner_row) = sharing_accounts(&site, "000222072").await;
    let bob_token = app_token(&site.db, bob).await;
    let path = format!("/api/tax-profiles/{owner_row}/invites");
    let invite = json!({"email": "rosa@example.test", "role": "view"});
    let one = api(&site, &bob_token, "POST", &path, Some(invite.clone()));
    let two = api(&site, &bob_token, "POST", &path, Some(invite));
    let (one, two) = tokio::join!(one, two);
    let mut ids = Vec::new();
    for response in [one, two] {
        let (status, body) = api_json(response).await;
        assert_eq!(status, 201, "never a 500: {body}");
        ids.push(body["invite"]["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(ids[0], ids[1], "both answers name the one open invite");
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM claim_invites WHERE owner_claim_id = $1 AND state = 'open'")
            .bind(owner_row)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(open, 1);
}

/// A practice account may not take an ask back nor leave a grant: every
/// sharing write is refused it (D7).
#[sqlx::test(migrations = "./migrations")]
async fn a_practice_account_never_takes_back_nor_leaves(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, _) = sharing_accounts(&site, "000222073").await;
    ask_and_answer(&site, ana, bob, ana_row, "file").await;
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'), fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(ana)
    .bind(bob)
    .execute(&site.db)
    .await
    .unwrap();
    let ana_token = app_token(&site.db, ana).await;
    for path in [format!("/api/tax-profiles/{ana_row}/access-request"), format!("/api/tax-profiles/{ana_row}/grant")] {
        let response = api(&site, &ana_token, "DELETE", &path, None).await;
        let (status, body) = api_json(response).await;
        assert_eq!((status, body["error"]["code"].as_str().unwrap()), (403, "account_practice"), "{path}: {body}");
    }
}

/// A role change on a grant whose row ended is `404` and writes no audit
/// line — the grant already read its end.
#[sqlx::test(migrations = "./migrations")]
async fn a_role_change_on_a_dead_grant_is_not_found(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222074").await;
    ask_and_answer(&site, ana, bob, ana_row, "view").await;
    let bob_token = app_token(&site.db, bob).await;
    let (_, body) =
        api_json(api(&site, &bob_token, "GET", &format!("/api/tax-profiles/{owner_row}/grants"), None).await).await;
    let grant_id = body["grants"][0]["id"].as_str().unwrap().to_owned();
    // The grantee row ends; the grant is unrevoked but dead.
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    let response = api(
        &site,
        &bob_token,
        "PUT",
        &format!("/api/tax-profiles/{owner_row}/grants/{grant_id}"),
        Some(json!({"role": "file"})),
    )
    .await;
    assert_eq!(response.status().as_u16(), 404);
    let audit_lines: i64 =
        sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'role_changed' AND grant_id = $1")
            .bind(Uuid::parse_str(&grant_id).unwrap())
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(audit_lines, 0, "no audit line for a grant that is not live");
    // The role is unchanged.
    let role: String = sqlx::query_scalar("SELECT role FROM claim_grants WHERE id = $1")
        .bind(Uuid::parse_str(&grant_id).unwrap())
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(role, "view");
}

/// An ask unanswered past 30 days expires with one `ask_expired` line
/// (D34) when the lazy expiry next runs.
#[sqlx::test(migrations = "./migrations")]
async fn an_old_ask_expires_audited(db: PgPool) {
    let site = Site::new(db);
    let (ana, _bob, ana_row, _) = sharing_accounts(&site, "000222075").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, _) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201);
    sqlx::query("UPDATE claim_access_requests SET asked_at = now() - interval '31 days' WHERE claim_id = $1")
        .bind(ana_row)
        .execute(&site.db)
        .await
        .unwrap();
    // The lazy expiry runs inside the next ask: ana asks again, which is
    // exactly what the expiry makes possible.
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    let expired: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'ask_expired'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(expired, 1, "one ask_expired line");
    let line: (Uuid, Uuid) =
        sqlx::query_as("SELECT request_id, grantee_claim_id FROM grant_audit WHERE action = 'ask_expired'")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(line.1, ana_row, "the asker's own row is the grantee side");
    let _ = line.0;
}

/// Ending the owner's row with an open ask writes one `ask_expired` line
/// for it in the same transaction (D34).
#[sqlx::test(migrations = "./migrations")]
async fn ending_a_row_audits_its_open_asks_expiry(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222076").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, _) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201);
    // Bob ends his ownership of the owner row.
    let session = buwiz_cloud::account::accounts::start_session(&site.db, bob).await.unwrap();
    let account = buwiz_cloud::account::accounts::session_account(&site.db, &session).await.unwrap().unwrap();
    buwiz_cloud::account::claims::end_ownership(&site.db, owner_row, &account, buwiz_cloud::account::claims::By::Owner)
        .await
        .unwrap();
    let expired: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'ask_expired'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(expired, 1, "the open ask's expiry is audited");
    let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE claim_id = $1")
        .bind(ana_row)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(state, "expired");
}

/// Accepting an invite answers the invitee's open ask on the row the
/// grant joins — with an `answered` audit line, as the owner's own answer
/// would write (D34).
#[sqlx::test(migrations = "./migrations")]
async fn accepting_an_invite_audits_the_answered_ask(db: PgPool) {
    let site = Site::new(db);
    let (ana, bob, ana_row, owner_row) = sharing_accounts(&site, "000222077").await;
    let ana_token = app_token(&site.db, ana).await;
    let (status, body) = ask(&site, &ana_token, ana_row).await;
    assert_eq!(status, 201, "{body}");
    // Bob invites ana's address instead of answering.
    let bob_token = app_token(&site.db, bob).await;
    let response = api(
        &site,
        &bob_token,
        "POST",
        &format!("/api/tax-profiles/{owner_row}/invites"),
        Some(json!({"email": "ana@example.test", "role": "file"})),
    )
    .await;
    let (status, body) = api_json(response).await;
    assert_eq!(status, 201, "{body}");
    let invite_id = body["invite"]["id"].as_str().unwrap().to_owned();
    // Ana's account is proven (her sign-in made a web session), so she
    // sees the invite and accepts it.
    let response = api(&site, &ana_token, "POST", &format!("/api/invites/{invite_id}/accept"), None).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);
    let answered: i64 =
        sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'answered' AND request_id IS NOT NULL")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(answered, 1, "the ask the grant answered is audited");
    let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests WHERE claim_id = $1")
        .bind(ana_row)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(state, "file");
}
