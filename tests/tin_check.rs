//! The staff's TIN check helper (docs/accounts.md, "The TIN check helper"):
//! staff let it in on a page of its own, it reads one waiting claim a call
//! and nothing else, and its sign-in ends after 15 minutes.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

const CLIENT: &str = "buwiz-tin-check";
const WAITING: &str = "/api/staff/claims/waiting";

async fn json_of(response: axum::http::Response<Body>) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = text(response).await;
    (status, serde_json::from_str(&text).unwrap_or(json!({ "raw": text })))
}

async fn post_json(site: &Site, path: &str, body: Value) -> (u16, Value) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    json_of(site.send(request).await).await
}

async fn read(site: &Site, token: &str, path: &str) -> (u16, Value) {
    json_of(app_get(site, token, path).await).await
}

/// A helper's token, approved by `staff`.
async fn helper(db: &PgPool, staff: Uuid) -> String {
    token(db, staff, CLIENT, "tin_check").await
}

/// A personal claim sent with its papers and details, waiting.
async fn send_claim(site: &Site, cookie: &str, account: Uuid, tin: &'static str) -> Uuid {
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text(tin)),
        ("registered_name", Text("SANTOS, ANA MARIE")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", cookie, &parts).await;
    let claim = site.newest_claim(account).await;
    assert_eq!(site.claim_status(claim).await, "pending");
    claim
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_let_the_helper_in_on_its_own_page(db: PgPool) {
    let site = Site::new(db);
    let (_, staff) = site.staff_with_role("support@example.test", "support").await;
    let (_, ana) = site.person("ana@example.test").await;
    let (status, started) = post_json(&site, "/auth/device/start", json!({ "client_id": CLIENT })).await;
    assert_eq!(status, 200, "{started}");
    assert!(started["verification_uri"].as_str().unwrap().ends_with("/device/tin-check"), "{started}");
    let form = format!("user_code={}&decision=approve", started["user_code"].as_str().unwrap());

    // Not on the apps' page, and not by anyone who does not review.
    let response = site.post("/device/decision", &staff, &form).await;
    assert_eq!(location(&response), "/device?notice=device_invalid");
    assert_eq!(site.post("/device/tin-check/decision", &ana, &form).await.status(), 404);
    assert_eq!(site.get("/device/tin-check", &ana).await.status(), 404);
    let page = text(site.get("/device/tin-check", &staff).await).await;
    assert!(page.contains("Let the TIN check helper in") && page.contains("support@example.test"), "{page}");

    let response = site.post("/device/tin-check/decision", &staff, &form).await;
    assert_eq!(location(&response), "/device/tin-check?notice=tin_check_approved");
    let poll = json!({ "client_id": CLIENT, "device_code": started["device_code"] });
    let (status, tokens) = post_json(&site, "/auth/device/poll", poll).await;
    assert_eq!((status, &tokens["scope"], &tokens["expires_in"]), (200, &json!("tin_check"), &json!(900)), "{tokens}");
    assert!(tokens.get("refresh_token").is_none(), "nothing renews it: {tokens}");
    let refreshable: i64 =
        sqlx::query_scalar("SELECT count(*) FROM oauth_refresh_tokens").fetch_one(&site.db).await.unwrap();
    assert_eq!(refreshable, 0);
    let token = tokens["access_token"].as_str().unwrap();
    assert_eq!(read(&site, token, WAITING).await, (200, json!({ "waiting": 0, "claim": null })));

    // An app's code is not approved on the helper's page.
    let (_, started) = post_json(&site, "/auth/device/start", json!({ "client_id": "buwiz-desktop" })).await;
    let form = format!("user_code={}&decision=approve", started["user_code"].as_str().unwrap());
    let response = site.post("/device/tin-check/decision", &staff, &form).await;
    assert_eq!(location(&response), "/device/tin-check?notice=device_invalid");
}

/// A post by a browser or a helper at `address`.
async fn post_from(
    site: &Site,
    address: &str,
    path: &str,
    kind: &str,
    cookie: &str,
    body: String,
) -> axum::http::Response<Body> {
    let request = Request::post(path)
        .header("cf-connecting-ip", address)
        .header(header::CONTENT_TYPE, kind)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, cookie)
        .body(Body::from(body))
        .unwrap();
    site.send(request).await
}

#[sqlx::test(migrations = "./migrations")]
async fn a_code_is_approved_only_from_where_the_helper_runs(db: PgPool) {
    const JSON: &str = "application/json";
    const FORM: &str = "application/x-www-form-urlencoded";
    let site = Site::new(db);
    let (_, staff) = site.staff_with_role("support@example.test", "support").await;
    let start = async |address: &str| {
        let body = json!({ "client_id": CLIENT }).to_string();
        json_of(post_from(&site, address, "/auth/device/start", JSON, "", body).await).await.1
    };
    let poll = async |address: &str, started: &Value| {
        let body = json!({ "client_id": CLIENT, "device_code": started["device_code"] }).to_string();
        json_of(post_from(&site, address, "/auth/device/poll", JSON, "", body).await).await.1
    };
    let approve = async |address: &str, started: &Value| {
        let form = format!("user_code={}&decision=approve", started["user_code"].as_str().unwrap());
        location(&post_from(&site, address, "/device/tin-check/decision", FORM, &staff, form).await)
    };
    let (elsewhere, approved) =
        ("/device/tin-check?notice=tin_check_elsewhere", "/device/tin-check?notice=tin_check_approved");

    // A stranger's code, typed by staff: refused, a neighbour's too, and the
    // stranger waits for nothing.
    let sent = start("203.0.113.7").await;
    for staff_at in ["198.51.100.4", "203.0.113.8", "2001:db8:1:2::9"] {
        assert_eq!(approve(staff_at, &sent).await, elsewhere, "{staff_at}");
    }
    assert_eq!(poll("203.0.113.7", &sent).await["error"], json!("authorization_pending"));
    let page = text(site.get("/device/tin-check?notice=tin_check_elsewhere", &staff).await).await;
    assert!(page.contains("Start the helper on this computer"), "{page}");

    // The same address; for IPv6 the same /64.
    assert_eq!(approve("198.51.100.4", &start("198.51.100.4").await).await, approved);
    let own = start("2001:db8:1:2::9").await;
    assert_eq!(approve("2001:db8:1:3::9", &own).await, elsewhere);
    assert_eq!(approve("2001:db8:1:2:aaaa::1", &own).await, approved);

    // Started over IPv4, the browser over IPv6: once the helper asked over
    // IPv6 too, it is the same computer.
    let own = start("198.51.100.4").await;
    assert_eq!(approve("2001:db8:1:2::9", &own).await, elsewhere);
    poll("2001:db8:1:2::1", &own).await;
    assert_eq!(approve("2001:db8:1:2::9", &own).await, approved);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_new_sign_in_ends_the_last_one(db: PgPool) {
    let site = Site::new(db);
    let (id, staff) = site.staff_with_role("support@example.test", "support").await;
    let before = helper(&site.db, id).await;
    let (_, started) = post_json(&site, "/auth/device/start", json!({ "client_id": CLIENT })).await;
    let form = format!("user_code={}&decision=approve", started["user_code"].as_str().unwrap());
    site.post("/device/tin-check/decision", &staff, &form).await;
    let poll = json!({ "client_id": CLIENT, "device_code": started["device_code"] });
    let (_, tokens) = post_json(&site, "/auth/device/poll", poll).await;
    assert_eq!(read(&site, &before, WAITING).await.0, 401);
    assert_eq!(read(&site, tokens["access_token"].as_str().unwrap(), WAITING).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_oldest_waiting_claim_is_given_with_what_the_check_asks(db: PgPool) {
    let site = Site::new(db);
    let (staff, _) = site.staff_with_role("support@example.test", "support").await;
    let (ana, cookie) = site.person("ana@example.test").await;
    let first = send_claim(&site, &cookie, ana, "123456789").await;
    let second = add_claim(&site.db, ana, "223456789", "pending").await;
    add_claim(&site.db, ana, "323456789", "approved").await;
    site.readings(first).await;
    sqlx::query(
        "UPDATE document_readings SET status = 'read', error = NULL, fields = $1
         WHERE document_id IN (SELECT id FROM claim_documents WHERE claim_id = $2)",
    )
    .bind(json!({ "kind": "tin_id", "tin": "123-456-789", "name": "SANTOS ANA MARIE", "trade_name": null,
                  "birth_date": null, "rdo": null }))
    .bind(first)
    .execute(&site.db)
    .await
    .unwrap();
    let token = helper(&site.db, staff).await;

    let (status, answer) = read(&site, &token, WAITING).await;
    assert_eq!((status, &answer["waiting"]), (200, &json!(2)), "{answer}");
    let claim = &answer["claim"];
    assert_eq!(claim["id"], json!(first));
    assert_eq!((&claim["kind"], &claim["tin"]), (&json!("personal"), &json!("123-456-789-00000")));
    assert_eq!(claim["registered_name"], json!("SANTOS, ANA MARIE"));
    assert_eq!(claim["test_account"], json!(false));
    for field in ["first_name", "middle_name", "no_middle_name", "last_name", "name_suffix", "gender", "birth_date"] {
        assert!(!claim["person"][field].is_null(), "{field}: {claim}");
    }
    assert_eq!(
        claim["read"],
        json!({ "document": "tin_id", "tin": "123-456-789", "name": "SANTOS ANA MARIE", "birth_date": null })
    );
    assert!(claim["page"].as_str().unwrap().ends_with(&format!("/staff/claims/{first}")), "{claim}");

    // The next one: a business, without a person or a reading.
    let (_, answer) = read(&site, &token, &format!("{WAITING}?after={first}")).await;
    let claim = &answer["claim"];
    assert_eq!((&claim["id"], &claim["kind"]), (&json!(second), &json!("business")));
    assert!(claim["person"].is_null() && claim["read"].is_null(), "{claim}");
    let (_, answer) = read(&site, &token, &format!("{WAITING}?after={second}")).await;
    assert_eq!(answer, json!({ "waiting": 2, "claim": null }));
    let (status, answer) = read(&site, &token, &format!("{WAITING}?after={}", Uuid::new_v4())).await;
    assert_eq!((status, &answer["error"]["code"]), (404, &json!("claim_not_found")), "{answer}");

    // One line for each claim given out, under who let the helper in; the
    // claims are as they were.
    let lines: Vec<_> = claim_audit_lines(&site.db, ana)
        .await
        .into_iter()
        .filter(|line| line.0 == "tin_check_read")
        .map(|line| (line.1, line.2, line.3))
        .collect();
    let line = ("pending".to_owned(), "support@example.test".to_owned(), "app".to_owned());
    assert_eq!(lines, [line.clone(), line]);
    for claim in [first, second] {
        assert_eq!(site.claim_status(claim).await, "pending");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_helper_reads_only_that_and_only_while_its_person_is_staff(db: PgPool) {
    let site = Site::new(db);
    let (staff, _) = site.staff_with_role("support@example.test", "support").await;
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(&site.db, ana, "123456789", "pending").await;
    let token = helper(&site.db, staff).await;
    for path in ["/me", "/api/tax-profiles?include=all", "/api/devices", "/api/submissions"] {
        let (status, answer) = read(&site, &token, path).await;
        assert_eq!((status, &answer["error"]["code"]), (403, &json!("insufficient_scope")), "{path}: {answer}");
    }

    // No other sign-in reads it, a staff member's own app included, nor a
    // helper let in by somebody who is not staff.
    let app = app_token(&site.db, staff).await;
    assert_eq!(read(&site, &app, WAITING).await.1["error"]["code"], json!("insufficient_scope"));
    let not_staff = helper(&site.db, ana).await;
    assert_eq!(read(&site, &not_staff, WAITING).await.1["error"]["code"], json!("not_staff"));
    assert_eq!(json_of(site.get(WAITING, "").await).await.0, 401);

    assert_eq!(read(&site, &token, WAITING).await.1["claim"]["id"], json!(claim));
    sqlx::query("UPDATE accounts SET role = NULL WHERE id = $1").bind(staff).execute(&site.db).await.unwrap();
    assert_eq!(read(&site, &token, WAITING).await.1["error"]["code"], json!("not_staff"));
    assert_eq!(claim_audit_lines(&site.db, ana).await.len(), 1, "a refused read gives nothing out");
}

/// A network's codes for the helper are limited, and one that used up its own
/// holds back nobody else's helper and no app.
#[sqlx::test(migrations = "./migrations")]
async fn the_helpers_codes_are_limited_for_each_network(db: PgPool) {
    let site = Site::new(db);
    let start = async |address: &str, client: &str| {
        let body = json!({ "client_id": client }).to_string();
        json_of(post_from(&site, address, "/auth/device/start", "application/json", "", body).await).await
    };
    for n in 0..buwiz_cloud::account::guard::HELPER_CODES_PER_NETWORK {
        assert_eq!(start(&format!("203.0.113.{n}"), CLIENT).await.0, 200, "{n}");
    }
    let (status, answer) = start("203.0.113.250", CLIENT).await;
    assert_eq!((status, &answer["error"]), (429, &json!("too_many_requests")), "{answer}");
    assert_eq!(start("198.51.100.4", CLIENT).await.0, 200, "another network has its own");
    assert_eq!(start("203.0.113.250", "buwiz-desktop").await.0, 200, "the apps' own sign-in is not held back");
}
