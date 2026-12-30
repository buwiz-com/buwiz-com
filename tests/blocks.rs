//! The yes to the rules for sharing, and blocking an account (docs/relay-protocol.md,
//! section 10). Each test gets its own database, as in tests/filing_site.rs.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::{HandOver, SharingForms};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444101";

fn site(db: &PgPool, setting: SharingForms) -> Site {
    Site::with_config(db.clone(), |config| (config.sharing_forms, config.hand_over) = (setting, HandOver::Off))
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

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

struct People {
    ana: Uuid,
    ana_row: Uuid,
    ana_token: String,
    ben: Uuid,
    ben_row: Uuid,
    ben_token: String,
}

/// Ana's active TIN, and ben's own row of it.
async fn people(site: &Site) -> People {
    let (ana, _) = site.person("ana@example.test").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ana_row = add_claim(&site.db, ana, ROOT, "approved").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let (ana_token, ben_token) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    People { ana, ana_row, ana_token, ben, ben_row, ben_token }
}

fn ask_path(people: &People) -> String {
    format!("/api/tax-profiles/{}/access-request", people.ben_row)
}

fn forms() -> Option<Value> {
    Some(json!({ "forms": [{ "form": "1701Q", "level": "view" }] }))
}

async fn grant(db: &PgPool, people: &People) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(people.ana_row)
    .bind(people.ben_row)
    .fetch_one(db)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn nobody_shares_by_form_before_the_yes_to_the_rules(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = people(&site).await;
    sqlx::query("UPDATE accounts SET rules_version = NULL, rules_accepted_at = NULL").execute(&db).await.unwrap();
    let grant = grant(&db, &people).await;
    let refused = (403, "rules_not_accepted");
    let ben_row = people.ben_row;
    let access = json!({ "kind": "managed" });
    let invite = json!({ "email": "eva@example.test", "managed": true });
    let suggestion = json!({ "details_version": 0, "items": [{ "field": "rdo_code", "value": "044" }] });
    for (token, method, path, body) in [
        (&people.ben_token, "POST", ask_path(&people), forms()),
        (&people.ben_token, "POST", format!("/api/tax-profiles/{ben_row}/suggestions"), Some(suggestion)),
        (&people.ana_token, "POST", format!("/api/tax-profiles/{}/invites", people.ana_row), Some(invite)),
        (&people.ana_token, "PUT", format!("/api/tax-profiles/{}/grants/{grant}/access", people.ana_row), Some(access)),
    ] {
        assert_eq!(code(&call(&site, token, method, &path, body).await), refused, "{path}");
    }

    let read = call(&site, &people.ben_token, "GET", "/api/rules", None).await.1;
    assert_eq!(read, json!({ "version": 1, "url": "https://forms.buwiz.com/rules", "accepted": null }));
    let old = call(&site, &people.ben_token, "PUT", "/api/rules", Some(json!({ "version": 0 }))).await;
    assert_eq!(code(&old), (409, "rules_changed"));
    let said = call(&site, &people.ben_token, "PUT", "/api/rules", Some(json!({ "version": 1 }))).await.1;
    assert_eq!(said["accepted"]["version"], 1);
    assert!(said["accepted"]["at"].is_i64());
    // The first yes keeps its date.
    sqlx::query("UPDATE accounts SET rules_accepted_at = '2026-01-01T00:00:00Z' WHERE rules_version = 1")
        .execute(&db)
        .await
        .unwrap();
    let again = call(&site, &people.ben_token, "PUT", "/api/rules", Some(json!({ "version": 1 }))).await.1;
    assert_eq!(again["accepted"]["at"], 1_767_225_600);
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await.0, 201);
}

#[sqlx::test(migrations = "./migrations")]
async fn allowing_on_my_tins_is_a_yes_to_the_rules(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = people(&site).await;
    assert_eq!(call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await.0, 201);
    sqlx::query("UPDATE accounts SET rules_version = NULL, rules_accepted_at = NULL").execute(&db).await.unwrap();
    let cookie = site.person_session(people.ana).await;
    let page = text(site.get("/tins", &cookie).await).await;
    assert!(page.contains(r#"<a href="https://forms.buwiz.com/rules">rules for sharing</a>"#), "{page}");
    let request: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests").fetch_one(&db).await.unwrap();
    let action = format!("/tins/claims/{}/requests/{request}/answer", people.ana_row);
    assert!(page.contains(&action), "{page}");
    assert!(page.contains(r#"name="rules" value="1""#), "{page}");
    let said = async || -> Vec<Uuid> {
        sqlx::query_scalar("SELECT id FROM accounts WHERE rules_version = 1").fetch_all(&db).await.unwrap()
    };
    // A page from before the rules, or with others, shows them first.
    for form in ["answer=view", "answer=view&rules=0"] {
        assert_eq!(location(&site.post(&action, &cookie, form).await), "/tins?notice=rules_first");
    }
    assert!(said().await.is_empty());
    assert_eq!(location(&site.post(&action, &cookie, "answer=view&rules=1").await), "/tins?notice=share_answered");
    assert_eq!(said().await, [people.ana]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_block_ends_what_is_open_and_stops_new_asks(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = people(&site).await;
    let ben_tin = add_claim(&db, people.ben, "000444102", "approved").await;
    let grant = grant(&db, &people).await;
    let invite = async |email: &str, token: &str, row: Uuid| {
        let path = format!("/api/tax-profiles/{row}/invites");
        call(&site, token, "POST", &path, Some(json!({ "email": email, "managed": true }))).await
    };
    assert_eq!(invite("ana@example.test", &people.ben_token, ben_tin).await.0, 201);
    let list = call(&site, &people.ben_token, "GET", "/api/tax-profiles?include=all", None).await.1;
    let shared: Vec<&Value> =
        list["profiles"].as_array().unwrap().iter().filter_map(|row| row["shared"].get("grant_id")).collect();
    assert_eq!(shared, [&json!(grant)]);

    let block = Some(json!({ "grant": grant }));
    let (status, said) = call(&site, &people.ana_token, "POST", "/api/blocks", block.clone()).await;
    assert_eq!(status, 201, "{said}");
    assert_eq!(said["block"]["email"], "ben@example.test");
    assert_eq!(said["ended"], json!({ "requests": 0, "invites": 1, "shares": 1 }));
    // The same thing again, now ended, answers the same block.
    let again = call(&site, &people.ana_token, "POST", "/api/blocks", block).await.1;
    assert_eq!(again["block"], said["block"]);
    assert_eq!(again["ended"], json!({ "requests": 0, "invites": 0, "shares": 0 }));
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM grant_audit WHERE action IN ('grant_revoked', 'invite_declined') ORDER BY action",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(actions, ["grant_revoked", "invite_declined"]);

    // Ben is not told: his ask meets a full queue, his invitation is made and not shown.
    assert_eq!(code(&call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await).0, 429);
    assert_eq!(invite("ana@example.test", &people.ben_token, ben_tin).await.0, 201);
    let theirs: Uuid =
        sqlx::query_scalar("SELECT id FROM claim_invites WHERE state = 'open'").fetch_one(&db).await.unwrap();
    assert_eq!(call(&site, &people.ana_token, "GET", "/api/invites", None).await.1["invites"], json!([]));
    let accept = format!("/api/invites/{theirs}/accept");
    assert_eq!(call(&site, &people.ana_token, "POST", &accept, None).await.0, 404);
    assert_eq!(call(&site, &people.ben_token, "GET", "/api/blocks", None).await.1["blocks"], json!([]));
    // Nor does ana ask it to share while she blocks it.
    assert_eq!(code(&invite("ben@example.test", &people.ana_token, people.ana_row).await), (409, "you_blocked"));

    let id = said["block"]["id"].as_str().unwrap();
    let path = format!("/api/blocks/{id}");
    assert_eq!(call(&site, &people.ben_token, "DELETE", &path, None).await.0, 404, "only who blocked it");
    assert_eq!(call(&site, &people.ana_token, "DELETE", &path, None).await.0, 204);
    assert_eq!(call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await.0, 201);
    let request: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests").fetch_one(&db).await.unwrap();
    let asked = Some(json!({ "access_request": request }));
    let blocked = call(&site, &people.ana_token, "POST", "/api/blocks", asked).await.1;
    assert_eq!(blocked["ended"]["requests"], 1);
    let state: String = sqlx::query_scalar("SELECT state FROM claim_access_requests").fetch_one(&db).await.unwrap();
    assert_eq!(state, "declined");
}

/// Who blocked the owner of a TIN asks for none of its TINs, and is not told whose one is.
#[sqlx::test(migrations = "./migrations")]
async fn who_blocks_an_owner_gets_nothing_more_of_it(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = people(&site).await;
    let grant = grant(&db, &people).await;
    sqlx::query("UPDATE tin_claims SET gives_owner_to = $1 WHERE id = $2")
        .bind(people.ana)
        .bind(people.ben_row)
        .execute(&db)
        .await
        .unwrap();
    let block = Some(json!({ "grant": grant }));
    let said = call(&site, &people.ben_token, "POST", "/api/blocks", block.clone()).await;
    assert_eq!((said.0, &said.1["block"]["email"], &said.1["ended"]), (201, &Value::Null, &Value::Null));
    assert_eq!(code(&call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await).0, 429);
    let given: Option<Uuid> = sqlx::query_scalar("SELECT gives_owner_to FROM tin_claims WHERE id = $1")
        .bind(people.ben_row)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(given, None);
    // An invitation says whose the TIN is, and so does the share made with it.
    sqlx::query(
        "INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role, state, answered_at, grant_id)
         VALUES ($1, decode('00', 'hex'), 'b…', 'file', 'accepted', now(), $2)",
    )
    .bind(people.ana_row)
    .bind(grant)
    .execute(&db)
    .await
    .unwrap();
    let named = call(&site, &people.ben_token, "POST", "/api/blocks", block).await.1;
    assert_eq!(named["block"]["email"], "ana@example.test");
    assert_ne!(named["block"]["id"], said.1["block"]["id"]);
}

/// Who filed a return is not named, not by the block either.
#[sqlx::test(migrations = "./migrations")]
async fn an_account_known_by_a_filing_is_blocked_without_its_address(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = people(&site).await;
    let filing: Uuid = sqlx::query_scalar(
        "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, state, filed_at)
         VALUES ($1, $2, '1701Q', '2026Q1', 'filed', now()) RETURNING id",
    )
    .bind(people.ana_row)
    .bind(people.ben)
    .fetch_one(&db)
    .await
    .unwrap();
    let path = format!("/api/tax-profiles/{}/invites", people.ana_row);
    let invite = Some(json!({ "email": "ben@example.test", "managed": true }));
    assert_eq!(call(&site, &people.ana_token, "POST", &path, invite.clone()).await.0, 201);
    let body = Some(json!({ "filing": filing }));
    assert_eq!(call(&site, &people.ben_token, "POST", "/api/blocks", body.clone()).await.0, 404, "ben's own");
    let said = call(&site, &people.ana_token, "POST", "/api/blocks", body).await;
    assert_eq!((said.0, &said.1["block"]["email"], &said.1["block"]["name"]), (201, &Value::Null, &Value::Null));
    assert_eq!(said.1["ended"], Value::Null, "what it ended would say who it is");
    assert_eq!(call(&site, &people.ana_token, "POST", &path, invite).await.0, 201, "it does not say whose it is");
    let open: Vec<String> = sqlx::query_scalar("SELECT state FROM claim_invites").fetch_all(&db).await.unwrap();
    assert_eq!(open, ["open"]);
    assert_eq!(call(&site, &people.ben_token, "GET", "/api/invites", None).await.1["invites"], json!([]));
    assert_eq!(code(&call(&site, &people.ben_token, "POST", &ask_path(&people), forms()).await).0, 429);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_block_names_one_thing_and_is_offered_with_sharing(db: PgPool) {
    let on = site(&db, SharingForms::On);
    let people = people(&on).await;
    for body in [json!({}), json!({ "account": people.ben }), json!({ "grant": people.ben, "invite": people.ben })] {
        let answer = call(&on, &people.ana_token, "POST", "/api/blocks", Some(body.clone())).await;
        assert_eq!(code(&answer), (400, "bad_request"), "{body}");
    }
    let unknown = Some(json!({ "grant": Uuid::new_v4() }));
    assert_eq!(call(&on, &people.ana_token, "POST", "/api/blocks", unknown).await.0, 404);
    let off = site(&db, SharingForms::Off);
    for path in ["/api/blocks", "/api/rules"] {
        assert_eq!(code(&call(&off, &people.ana_token, "GET", path, None).await), (403, "rules_off"));
    }
}
