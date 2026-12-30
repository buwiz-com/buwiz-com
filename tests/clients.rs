//! The clients of a firm (docs/relay-protocol.md, section 10): when the firm's
//! own row of a TIN nobody has proven sends, at the ticket, at the spend and at
//! the relay, and what the list says of it. Each test gets its own database
//! from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::{FilingRecord, ManagedTins};
use buwiz_cloud::filing::submissions::{self, Deployment, RelayStart};
use buwiz_cloud::relay::Control;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444201";
const FIRM_ROOT: &str = "000444202";

fn site(db: &PgPool, setting: ManagedTins) -> Site {
    Site::with_config(db.clone(), |config| {
        config.managed_tins = setting;
        config.filing_record = FilingRecord::Warn;
    })
}

struct Firm {
    account: Uuid,
    token: String,
    device: TestDevice,
    /// Its row of the client's TIN.
    client: Uuid,
}

/// Ben's firm with one client that is open, its certificate due in 14 days.
async fn firm(site: &Site) -> Firm {
    let (account, _) = site.person("ben@example.test").await;
    let own = add_claim(&site.db, account, FIRM_ROOT, "approved").await;
    let client = add_claim(&site.db, account, ROOT, "unverified").await;
    exec(&site.db, "UPDATE tin_claims SET kind = 'business'").await;
    sqlx::query(
        "INSERT INTO managed_tins (claim_id, firm_claim_id, taxpayer, opened_at, cor_due_at)
         VALUES ($1, $2, 'company', now(), now() + interval '14 days')",
    )
    .bind(client)
    .bind(own)
    .execute(&site.db)
    .await
    .unwrap();
    let token = app_token(&site.db, account).await;
    let device = TestDevice::new(&site.db, account).await;
    Firm { account, token, device, client }
}

async fn exec(db: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(db).await.unwrap();
}

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text(response).await).unwrap_or_default())
}

async fn ticket(site: &Site, firm: &Firm, period: &str) -> (u16, Value) {
    let body = json!({
        "tin": format!("{ROOT}00000"), "form": "2550Qv2024", "period": period, "payload_sha256": "ab".repeat(32),
        "email": "ben@example.test", "idempotency_key": Uuid::new_v4().to_string(),
    });
    let response = firm.device.post(site, "/api/tickets", &body).await;
    (response.status().as_u16(), serde_json::from_str(&text(response).await).unwrap_or_default())
}

/// A return of the client that waits for its relay.
async fn store(site: &Site, firm: &Firm) -> Uuid {
    let body = json!({
        "filename": format!("{ROOT}00000-1701Qv2018-2026Q1#ben@example.test#.xml"),
        "xml": iaf_return("frm1701q", &format!("{ROOT}00000"), "2026"),
    });
    let (status, stored) = call(site, &firm.token, "POST", "/api/submissions", Some(body)).await;
    assert_eq!(status, 201, "{stored}");
    stored["id"].as_str().unwrap().parse().unwrap()
}

/// The client's row as the app lists it.
async fn row(site: &Site, firm: &Firm) -> Value {
    let (_, list) = call(site, &firm.token, "GET", "/api/tax-profiles?include=all", None).await;
    let id = json!(firm.client);
    list["profiles"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap().clone()
}

/// The ticket is refused so, and the list agrees.
async fn assert_held(site: &Site, firm: &Firm, code: &str, reason: &str) {
    let (status, body) = ticket(site, firm, "122026Q1").await;
    assert_eq!((status, &body["error"]["code"], &body["reason"]), (403, &json!(code), &json!(reason)), "{body}");
    let row = row(site, firm).await;
    assert_eq!((&row["can_send"], &row["managed"]["state"]), (&json!(false), &json!(reason)), "{row}");
    assert_eq!(row["message"], body["error"]["message"]);
    assert_eq!((&row["status"], &row["next"]), (&json!("managed"), &json!("wait")));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_client_sends_while_every_condition_holds(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    let (status, given) = ticket(&site, &firm, "122026Q1").await;
    assert_eq!(status, 201, "{given}");
    let listed = row(&site, &firm).await;
    assert_eq!((&listed["status"], &listed["can_send"]), (&json!("managed"), &json!(true)));
    let managed = &listed["managed"];
    assert_eq!((&managed["state"], &managed["taxpayer"]), (&json!("ok"), &json!("company")));
    assert_eq!((&managed["cor"], &managed["answer_due_at"]), (&json!("missing"), &Value::Null));
    assert!(listed.get("confirmation_email").is_none());

    let cases = [
        (
            "UPDATE managed_tins SET cor_due_at = now()",
            "tin_paused",
            "cor_late",
            "UPDATE managed_tins SET cor_due_at = NULL",
        ),
        (
            "UPDATE managed_tins SET opened_at = NULL",
            "tin_pending",
            "waits_for_look",
            "UPDATE managed_tins SET opened_at = now()",
        ),
        (
            "UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'Checking.' WHERE status = 'approved'",
            "tin_paused",
            "firm_not_active",
            "UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL",
        ),
        (
            "INSERT INTO managing_firms (account_id, frozen_at) SELECT id, now() FROM accounts",
            "tin_paused",
            "frozen",
            "UPDATE managing_firms SET frozen_at = NULL",
        ),
    ];
    for (hold, code, reason, lift) in cases {
        exec(&db, hold).await;
        assert_held(&site, &firm, code, reason).await;
        exec(&db, lift).await;
        assert_eq!(row(&site, &firm).await["can_send"], true, "after {reason}");
    }
    assert_eq!(row(&site, &firm).await["managed"]["cor"], "kept");

    // Held between the ticket and the send: the ticket is not spent.
    exec(&db, "UPDATE managing_firms SET frozen_at = now()").await;
    let sealed = json!({ "ticket": given["ticket"], "envelope": { "kid": "k", "enc": "e", "ct": "c" } });
    let response = firm.device.post(&site, "/api/v2/submissions", &sealed).await;
    assert_eq!(response.status().as_u16(), 403);
    let unused: bool =
        sqlx::query_scalar("SELECT bool_and(used_at IS NULL) FROM tickets").fetch_one(&db).await.unwrap();
    assert!(unused);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_switch_decides_for_the_clients_there_are_too(db: PgPool) {
    let on = site(&db, ManagedTins::On);
    let firm = firm(&on).await;
    assert_held(&site(&db, ManagedTins::Off), &firm, "tin_paused", "off").await;
    let test = site(&db, ManagedTins::Test);
    assert_held(&test, &firm, "tin_paused", "off").await;
    exec(&db, "UPDATE accounts SET test_account = true").await;
    assert_eq!(ticket(&test, &firm, "122026Q1").await.0, 201);
}

/// Once the TIN is active on its owner's account the firm has 30 days, or as
/// long as the line says; a share of the owner takes the line's place.
#[sqlx::test(migrations = "./migrations")]
async fn an_owner_of_the_tin_has_time_to_answer(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    let (ana, _) = site.person("ana@example.test").await;
    let owned = add_claim(&db, ana, ROOT, "approved").await;
    let set = async |sql: &str| {
        sqlx::query(sql).bind(owned).execute(&db).await.unwrap();
    };
    set("UPDATE tin_claims SET decided_at = now() - interval '29 days' WHERE id = $1").await;
    let listed = row(&site, &firm).await;
    assert_eq!((&listed["can_send"], &listed["managed"]["state"]), (&json!(true), &json!("owner_asked")), "{listed}");
    assert!(listed["managed"]["answer_due_at"].is_i64());
    set("UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'Checking.' WHERE id = $1")
        .await;
    assert_held(&site, &firm, "tin_paused", "tin_paused").await;
    set("UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL,
                decided_at = now() - interval '31 days' WHERE id = $1")
    .await;
    assert_held(&site, &firm, "tin_paused", "answer_late").await;
    exec(&db, "UPDATE managed_tins SET answer_due_at = now() + interval '1 day'").await;
    assert_eq!(ticket(&site, &firm, "122026Q1").await.0, 201);
}

/// What the owner decides holds from then on, for a new ticket and for a return
/// that waits: a share takes the line's place, also once it is revoked, and a no
/// ends it.
#[sqlx::test(migrations = "./migrations")]
async fn the_owners_answer_takes_the_place_of_the_line(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&db, ana, ROOT, "approved").await;
    let ana = app_token(&db, ana).await;
    let answer = async |answer: &str| {
        let ask = format!("/api/tax-profiles/{}/access-request", firm.client);
        let (status, body) = call(&site, &firm.token, "POST", &ask, None).await;
        assert!((200..300).contains(&status), "{body}");
        let id: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE state = 'open'")
            .fetch_one(&db)
            .await
            .unwrap();
        let path = format!("/api/access-requests/{id}/answer");
        let (status, body) = call(&site, &ana, "POST", &path, Some(json!({ "answer": answer }))).await;
        assert!((200..300).contains(&status), "{body}");
    };
    let refused = async |code: &str| {
        let (status, body) = ticket(&site, &firm, "122026Q1").await;
        assert_eq!((status, &body["error"]["code"]), (403, &json!(code)), "{body}");
        assert!(row(&site, &firm).await.get("managed").is_none());
    };
    let waiting = store(&site, &firm).await;
    answer("view").await;
    refused("tin_view_only").await;
    let start =
        submissions::claim_for_relay(&db, firm.account, waiting, Deployment::Lab, ManagedTins::On).await.unwrap();
    assert!(matches!(start, RelayStart::Answer(_)), "a share to view relays nothing");
    exec(&db, "UPDATE claim_grants SET revoked_at = now()").await;
    refused("tin_share_ended").await;

    exec(&db, "DELETE FROM claim_access_requests; DELETE FROM claim_grants").await;
    exec(&db, "UPDATE managed_tins SET ended_at = NULL, ended_as = NULL").await;
    assert_eq!(ticket(&site, &firm, "122026Q1").await.0, 201);
    answer("decline").await;
    refused("tin_share_ended").await;
}

/// Once the firm proved the TIN itself, its row stands on its own.
#[sqlx::test(migrations = "./migrations")]
async fn a_line_never_lifts_the_pause_of_an_active_row(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    let waiting = store(&site, &firm).await;
    sqlx::query(
        "UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff', paused_at = now(),
                paused_by = account_id, pause_reason = 'Checking.' WHERE id = $1",
    )
    .bind(firm.client)
    .execute(&db)
    .await
    .unwrap();
    let (status, body) = ticket(&site, &firm, "122026Q1").await;
    assert_eq!((status, &body["error"]["code"], body.get("reason")), (403, &json!("tin_paused"), None));
    assert_eq!(row(&site, &firm).await["can_send"], false);
    let start =
        submissions::claim_for_relay(&db, firm.account, waiting, Deployment::Lab, ManagedTins::On).await.unwrap();
    assert!(matches!(start, RelayStart::Answer(_)));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_line_that_ended_sends_nothing(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    for (ended_as, code) in
        [("not_hired", "tin_share_ended"), ("ended", "tin_share_ended"), ("by_firm", "tin_unverified")]
    {
        sqlx::query("UPDATE managed_tins SET ended_at = now(), ended_as = $1")
            .bind(ended_as)
            .execute(&db)
            .await
            .unwrap();
        let (status, body) = ticket(&site, &firm, "122026Q1").await;
        assert_eq!((status, &body["error"]["code"]), (403, &json!(code)), "{ended_as}");
        let listed = row(&site, &firm).await;
        assert_eq!((&listed["status"], listed.get("managed")), (&json!("unverified"), None));
    }
}

/// A return that waits is not relayed once the client is held, and is while it
/// is not.
#[sqlx::test(migrations = "./migrations")]
async fn a_waiting_return_follows_the_client(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    let waiting = store(&site, &firm).await;
    let relay = async |id, setting| {
        submissions::claim_for_relay(&db, firm.account, id, Deployment::Lab, setting).await.unwrap()
    };
    let RelayStart::Answer(Control::Result { status, error, .. }) = relay(waiting, ManagedTins::Off).await else {
        panic!("nothing is relayed for a client that is held");
    };
    assert_eq!(status, "failed");
    assert!(error.unwrap().ends_with("(tin_paused)"));
    let waiting = store(&site, &firm).await;
    assert!(matches!(relay(waiting, ManagedTins::On).await, RelayStart::Send(_)));
}

/// The firm reads what it filed for the client, and a client is none of the
/// TINs that wait for their papers.
#[sqlx::test(migrations = "./migrations")]
async fn filings_and_the_limit_of_tins(db: PgPool) {
    let site = site(&db, ManagedTins::On);
    let firm = firm(&site).await;
    assert_eq!(ticket(&site, &firm, "122026Q1").await.0, 201);
    let (status, list) = call(&site, &firm.token, "GET", "/api/filings", None).await;
    assert_eq!(status, 200, "{list}");
    let filing = &list["filings"][0];
    assert_eq!((&filing["tax_profile_id"], &filing["by"]), (&json!(firm.client), &json!("you")), "{list}");

    for n in 0..19 {
        add_claim(&db, firm.account, &format!("0004443{n:02}"), "unverified").await;
    }
    let add = async |tin: &str| {
        let body = json!({ "kind": "business", "tin": tin, "registered_name": "One More" });
        call(&site, &firm.token, "POST", "/api/tax-profiles", Some(body)).await
    };
    let (status, body) = add("000-444-401-00000").await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(add("000-444-402-00000").await.1["error"]["code"], "too_many_unverified");
}
