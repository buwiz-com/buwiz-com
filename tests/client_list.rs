//! A firm adds clients, one or a list (docs/relay-protocol.md, section 10): what
//! each row answers, what it never tells, the word that is kept, the first 20 and
//! the day's limit. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::ManagedTins;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const FIRM_ROOT: &str = "000444202";

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| config.managed_tins = ManagedTins::On)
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

/// Ben's firm, its own business TIN active.
async fn firm(site: &Site) -> (Uuid, String) {
    let (ben, _) = site.person("ben@example.test").await;
    add_claim(&site.db, ben, FIRM_ROOT, "approved").await;
    (ben, app_token(&site.db, ben).await)
}

fn client(name: &str, tin: &str) -> Value {
    json!({ "ref": name, "tin": tin, "branch": "00000", "name": "Juana Santos", "taxpayer": "person" })
}

fn list(rows: Vec<Value>) -> Option<Value> {
    Some(json!({ "word": { "version": 1, "given": true }, "rows": rows }))
}

/// The states of an answer's rows, in order.
fn states(answer: &(u16, Value)) -> Vec<&str> {
    assert_eq!(answer.0, 200, "{}", answer.1);
    answer.1["rows"].as_array().unwrap().iter().map(|row| row["state"].as_str().unwrap()).collect()
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or(""))
}

async fn count(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn each_row_has_its_own_answer(db: PgPool) {
    let site = site(&db);
    let (ben, token) = firm(&site).await;
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&db, ana, "000444301", "approved").await;
    // Papers of an owner that wait, and another firm's client, tell nothing.
    add_claim(&db, ana, "000444302", "pending").await;
    let mine = add_claim(&db, ben, "000444303", "unverified").await;
    let rows = vec![
        client("new", "000-444-300"),
        client("owned", "000444301"),
        client("waits-elsewhere", "000444302"),
        client("listed", "000444303"),
        client("again", "000444300"),
        client("firm", FIRM_ROOT),
        client("short", "12345"),
        client("test", "111111114"),
    ];
    let looked = call(&site, &token, "POST", "/api/clients/check", Some(json!({ "rows": rows }))).await;
    let expected = ["ready", "owner_uses_buwiz", "ready", "ready", "twice", "yours", "bad_tin", "bad_tin"];
    assert_eq!(states(&looked), expected);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_tins").await, 0, "a look adds nothing");

    let mut rows = rows;
    rows.push(json!({ "ref": "no-name", "tin": "000444304", "name": " ", "taxpayer": "company" }));
    let mut bad_email = client("bad-email", "000444305");
    bad_email["email"] = json!("not an address");
    rows.push(bad_email);
    let mut broken = client("broken", "000444306");
    broken["name"] = json!("Juana\u{0}Santos");
    rows.push(broken);
    let added = call(&site, &token, "POST", "/api/clients", list(rows.clone())).await;
    let expected = [
        "added",
        "owner_uses_buwiz",
        "added",
        "added",
        "twice",
        "yours",
        "bad_tin",
        "bad_tin",
        "bad_name",
        "bad_email",
        "bad_name",
    ];
    assert_eq!(states(&added), expected);
    assert_eq!(added.1["rows"][3]["tax_profile_id"], json!(mine), "the row there was is the client's");
    let name: String = sqlx::query_scalar("SELECT registered_name FROM tin_claims WHERE id = $1")
        .bind(mine)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(name, "Juana Santos", "as typed now");

    // The answer was lost: the same rows again add nobody.
    let again = call(&site, &token, "POST", "/api/clients", list(rows)).await;
    assert_eq!(again.1, added.1);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_tins").await, 3);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_words WHERE version = 1").await, 3);
    assert_eq!(
        states(&call(&site, &token, "POST", "/api/clients", list(vec![client("other", "000444300")])).await),
        ["yours"]
    );

    let listed = call(&site, &token, "GET", "/api/tax-profiles?include=all", None).await.1;
    let id = &added.1["rows"][0]["tax_profile_id"];
    let row = listed["profiles"].as_array().unwrap().iter().find(|row| row["id"] == *id).unwrap();
    assert_eq!((&row["can_send"], &row["managed"]["state"]), (&json!(true), &json!("ok")), "{row}");
    assert_eq!((&row["registered_name"], &row["managed"]["cor"]), (&json!("Juana Santos"), &json!("missing")));
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_checked_firm_with_its_word_adds(db: PgPool) {
    let site = site(&db);
    let (ben, _) = site.person("ben@example.test").await;
    let token = app_token(&db, ben).await;
    let rows = || list(vec![client("a", "000444300")]);
    let add = async |body| call(&site, &token, "POST", "/api/clients", body).await;
    assert_eq!(code(&add(rows()).await), (403, "firm_not_checked"));
    let own = add_claim(&db, ben, FIRM_ROOT, "approved").await;
    sqlx::query("UPDATE tin_claims SET kind = 'personal' WHERE id = $1").bind(own).execute(&db).await.unwrap();
    assert_eq!(code(&add(rows()).await), (403, "firm_not_checked"), "a TIN proven by an ID alone");
    sqlx::query("UPDATE tin_claims SET kind = 'business' WHERE id = $1").bind(own).execute(&db).await.unwrap();

    let without = json!({ "rows": [client("a", "000444300")] });
    assert_eq!(code(&add(Some(without)).await), (400, "no_word"));
    let old = json!({ "word": { "version": 0, "given": true }, "rows": [client("a", "000444300")] });
    let changed = add(Some(old)).await;
    let word = call(&site, &token, "GET", "/api/clients/word", None).await.1;
    assert_eq!(code(&changed), (409, "word_changed"));
    assert_eq!((&changed.1["version"], &changed.1["text"]), (&word["version"], &word["text"]));

    sqlx::query("INSERT INTO managing_firms (account_id, frozen_at) VALUES ($1, now())")
        .bind(ben)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(code(&add(rows()).await), (403, "firm_frozen"));
    sqlx::query("DELETE FROM managing_firms").execute(&db).await.unwrap();
    assert_eq!(states(&add(rows()).await), ["added"]);

    let off = Site::new(db.clone());
    assert_eq!(code(&call(&off, &token, "POST", "/api/clients", rows()).await), (403, "clients_off"));
    let many = (0..201).map(|n| client(&n.to_string(), "000444300")).collect();
    assert_eq!(code(&add(list(many)).await), (400, "too_many_rows"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_first_twenty_are_open_and_a_day_has_its_limit(db: PgPool) {
    let site = site(&db);
    let (_, token) = firm(&site).await;
    let rows = |from: usize, to: usize| -> Vec<Value> {
        (from..to).map(|n| client(&format!("r{n}"), &format!("000445{n:03}"))).collect()
    };
    let looked = call(&site, &token, "POST", "/api/clients/check", Some(json!({ "rows": rows(0, 21) }))).await;
    let looked = states(&looked);
    assert_eq!((looked[19], looked[20]), ("ready", "waits"));
    let added = call(&site, &token, "POST", "/api/clients", list(rows(0, 21))).await;
    let added = states(&added);
    assert_eq!((added[19], added[20]), ("added", "waits"));
    assert_eq!(count(&db, "SELECT count(*) FROM managed_tins WHERE opened_at IS NULL").await, 1);

    let rest = Some(json!({ "rows": rows(21, 40) }));
    assert_eq!(call(&site, &token, "POST", "/api/clients/check", rest).await.0, 200);
    let one_more = Some(json!({ "rows": rows(40, 41) }));
    let over = call(&site, &token, "POST", "/api/clients/check", one_more).await;
    assert_eq!(code(&over), (429, "rate_limited"));
    // A TIN looked at before is no new one.
    let known = Some(json!({ "rows": rows(0, 1) }));
    assert_eq!(states(&call(&site, &token, "POST", "/api/clients/check", known).await), ["yours"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_stops_working_for_a_client(db: PgPool) {
    let site = site(&db);
    let (_, token) = firm(&site).await;
    let mut row = client("a", "000444300");
    row["email"] = json!(" Juana@Example.test ");
    let added = call(&site, &token, "POST", "/api/clients", list(vec![row.clone()])).await;
    let id = added.1["rows"][0]["tax_profile_id"].as_str().unwrap().to_owned();
    let sealed = "SELECT count(*) FROM managed_tins WHERE email_ciphertext IS NOT NULL";
    assert_eq!(count(&db, sealed).await, 1);

    let (ana, _) = site.person("ana@example.test").await;
    let other = app_token(&db, ana).await;
    let path = format!("/api/clients/{id}");
    assert_eq!(call(&site, &other, "DELETE", &path, None).await.0, 404);
    assert_eq!(call(&site, &token, "DELETE", &path, None).await.0, 204);
    assert_eq!(call(&site, &token, "DELETE", &path, None).await.0, 404);
    assert_eq!(count(&db, sealed).await, 0);
    let listed = call(&site, &token, "GET", &format!("/api/tax-profiles/{id}"), None).await.1.to_string();
    assert!(!listed.contains("\"managed\""), "{listed}");
    // Taken on again: a new line and a new word.
    assert_eq!(states(&call(&site, &token, "POST", "/api/clients", list(vec![row])).await), ["added"]);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_words").await, 2);
    // The owner's share ends it too, and takes the email along.
    let owned = add_claim(&db, ana, "000444300", "approved").await;
    let ask = format!("/api/tax-profiles/{id}/access-request");
    assert_eq!(call(&site, &token, "POST", &ask, None).await.0, 201);
    let ask: Uuid = sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE owner_claim_id = $1")
        .bind(owned)
        .fetch_one(&db)
        .await
        .unwrap();
    let answer = Some(json!({ "answer": "decline" }));
    assert_eq!(call(&site, &other, "POST", &format!("/api/access-requests/{ask}/answer"), answer).await.0, 200);
    assert_eq!(count(&db, sealed).await, 0);
}

/// 200 rows, each as long as it may be, fit in one call of a firm that staff
/// opened; the day's limit refuses them to any other, and adds nothing.
#[sqlx::test(migrations = "./migrations")]
async fn a_full_list_fits(db: PgPool) {
    let site = site(&db);
    let (ben, token) = firm(&site).await;
    let rows: Vec<Value> = (0..200)
        .map(|n| {
            json!({ "ref": format!("{n:064}"), "tin": format!("000446{n:03}"), "branch": "00000", "name": "ñ".repeat(100),
                    "taxpayer": "company", "email": format!("{}@example.test", "a".repeat(240)) })
        })
        .collect();
    let added = call(&site, &token, "POST", "/api/clients", list(rows.clone())).await;
    assert_eq!(code(&added), (429, "rate_limited"));
    assert_eq!(count(&db, "SELECT count(*) FROM managed_tins").await, 0);
    sqlx::query("INSERT INTO managing_firms (account_id, opened_at) VALUES ($1, now())")
        .bind(ben)
        .execute(&db)
        .await
        .unwrap();
    let added = call(&site, &token, "POST", "/api/clients", list(rows)).await;
    assert_eq!(states(&added).len(), 200);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_tins").await, 200);
}

/// The word stays when the firm's account goes, without its address.
#[sqlx::test(migrations = "./migrations")]
async fn a_deleted_firm_leaves_its_word_without_an_address(db: PgPool) {
    let site = site(&db);
    let (ben, token) = firm(&site).await;
    let cookie = site.person_session(ben).await;
    assert_eq!(
        states(&call(&site, &token, "POST", "/api/clients", list(vec![client("a", "000444300")])).await),
        ["added"]
    );
    site.post("/delete/code", &cookie, "").await;
    let code = site.state.mailer.deletion_codes().pop().unwrap().1;
    site.post("/delete/confirm", &cookie, &format!("code={code}")).await;
    assert_eq!(count(&db, "SELECT count(*) FROM accounts").await, 0);
    assert_eq!(count(&db, "SELECT count(*) FROM managed_words WHERE account_email IS NULL").await, 1);
}
