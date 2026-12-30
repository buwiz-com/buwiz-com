//! The paper of a firm's client (docs/relay-protocol.md, section 10): kept under
//! the firm's own row, due 30 days after the client was added, gone 30 days after
//! it ended. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::account::cor;
use buwiz_cloud::base::config::ManagedTins;
use buwiz_cloud::base::storage::DocumentStore;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555061";
const PDF: &[u8] = b"%PDF-1.7 a certificate";
const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];

fn site(db: &PgPool, store: DocumentStore) -> Site {
    Site::with_cor(db.clone(), store, |config| config.managed_tins = ManagedTins::On)
}

async fn send(site: &Site, token: &str, method: &str, path: &str, kind: &str, body: Vec<u8>) -> (u16, Vec<u8>) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", kind)
        .body(Body::from(body))
        .unwrap();
    let response = site.send(request).await;
    (response.status().as_u16(), bytes(response).await.to_vec())
}

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, body) = send(site, token, method, path, "application/json", body.to_string().into_bytes()).await;
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn upload(site: &Site, token: &str, client: &str, paper: &str, pages: &[&[u8]]) -> (u16, Value) {
    let mut body = format!("--x\r\ncontent-disposition: form-data; name=\"paper\"\r\n\r\n{paper}\r\n").into_bytes();
    for page in pages {
        body.extend(b"--x\r\ncontent-disposition: form-data; name=\"page\"; filename=\"a\"\r\n\r\n");
        body.extend(*page);
        body.extend(b"\r\n");
    }
    body.extend(b"--x--\r\n");
    let path = format!("/api/clients/{client}/cor");
    let (status, body) = send(site, token, "POST", &path, "multipart/form-data; boundary=x", body).await;
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn run(db: &PgPool, sql: &str) {
    sqlx::raw_sql(sql).execute(db).await.unwrap();
}

/// Ben's firm with one client; the id of the client's row.
async fn firm(site: &Site) -> (String, String) {
    let (ben, _) = site.person("ben@example.test").await;
    add_claim(&site.db, ben, "000555062", "approved").await;
    let token = app_token(&site.db, ben).await;
    let id = add(site, &token).await;
    (token, id)
}

async fn add(site: &Site, token: &str) -> String {
    let body = json!({ "word": { "version": 1, "given": true },
        "rows": [{ "ref": "a", "tin": ROOT, "name": "Juana Santos", "taxpayer": "person" }] });
    let (status, added) = call(site, token, "POST", "/api/clients", body).await;
    assert_eq!((status, &added["rows"][0]["state"]), (200, &json!("added")), "{added}");
    added["rows"][0]["tax_profile_id"].as_str().unwrap().to_owned()
}

async fn managed(site: &Site, token: &str, client: &str) -> Value {
    let list = call(site, token, "GET", "/api/tax-profiles?include=all", Value::Null).await.1;
    list["profiles"].as_array().unwrap().iter().find(|row| row["id"] == client).unwrap()["managed"].clone()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_late_paper_holds_the_client_until_it_comes(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = site(&db, store);
    let (token, client) = firm(&site).await;
    let path = format!("/api/clients/{client}/cor");
    assert_eq!(call(&site, &token, "GET", &path, Value::Null).await, (200, json!({ "paper": null })));
    run(&db, "UPDATE managed_tins SET cor_due_at = now()").await;
    assert_eq!(managed(&site, &token, &client).await["state"], "cor_late");

    let (status, kept) = upload(&site, &token, &client, "tin_id", &[JPEG]).await;
    assert_eq!((status, &kept["paper"]["paper"]), (201, &json!("tin_id")), "{kept}");
    let now = managed(&site, &token, &client).await;
    assert_eq!((&now["state"], &now["cor"], &now["cor_due_at"]), (&json!("ok"), &json!("kept"), &Value::Null));
    let page = send(&site, &token, "GET", &format!("{path}/pages/1"), "text/plain", Vec::new()).await;
    assert_eq!(page, (200, JPEG.to_vec()));

    // A new one takes its place, in the store too.
    let (status, kept) = upload(&site, &token, &client, "cor", &[PDF, JPEG]).await;
    assert_eq!((status, kept["paper"]["pages"].as_array().unwrap().len()), (201, 2));
    assert_eq!(call(&site, &token, "GET", &path, Value::Null).await.1, kept);
    cor::upkeep(&site.state).await.unwrap();
    let mut names = objects.of_claim_all();
    names.sort();
    assert_eq!(names.len(), 2);
    assert!(
        names[0].contains(&format!("/{ROOT}/00000/")) && names[0].contains("/cor-") && names[0].ends_with("-1.pdf")
    );
}

/// Who proves the TIN reads nothing of the firm's paper, and another account
/// nothing at all.
#[sqlx::test(migrations = "./migrations")]
async fn the_paper_is_the_firms(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let (token, client) = firm(&site).await;
    assert_eq!(upload(&site, &token, &client, "cor", &[PDF]).await.0, 201);
    let (ana, _) = site.person("ana@example.test").await;
    let owned = add_claim(&db, ana, ROOT, "approved").await;
    let ana = app_token(&db, ana).await;
    let (status, own) = call(&site, &ana, "GET", &format!("/api/tax-profiles/{owned}/cor"), Value::Null).await;
    assert_eq!((status, &own["certificates"]), (200, &json!([])));
    for id in [client.clone(), owned.to_string(), Uuid::new_v4().to_string()] {
        assert_eq!(call(&site, &ana, "GET", &format!("/api/clients/{id}/cor"), Value::Null).await.0, 404);
        assert_eq!(upload(&site, &ana, &id, "cor", &[PDF]).await.0, 404);
    }
    for (paper, pages) in [("passport", &[PDF][..]), ("cor", &[])] {
        let (status, body) = upload(&site, &token, &client, paper, pages).await;
        assert_eq!((status, &body["error"]["code"]), (400, &json!("bad_request")));
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn it_goes_thirty_days_after_the_client(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let (token, client) = firm(&site).await;
    assert_eq!(upload(&site, &token, &client, "cor", &[PDF]).await.0, 201);
    let kept = async || -> i64 {
        cor::upkeep(&site.state).await.unwrap();
        sqlx::query_scalar("SELECT count(*) FROM cor_certificates").fetch_one(&db).await.unwrap()
    };
    let stop = async || call(&site, &token, "DELETE", &format!("/api/clients/{client}"), Value::Null).await.0;
    assert_eq!(stop().await, 204);
    assert_eq!(call(&site, &token, "GET", &format!("/api/clients/{client}/cor"), Value::Null).await.0, 404);
    assert_eq!(kept().await, 1);
    // Taken on again in that time, its paper is there.
    assert_eq!(add(&site, &token).await, client);
    assert_eq!(managed(&site, &token, &client).await["cor"], "kept");
    assert_eq!(stop().await, 204);
    run(&db, "UPDATE managed_tins SET ended_at = now() - interval '31 days'").await;
    assert_eq!(kept().await, 0);
}

/// A company needs its certificate, and the paper of a TIN the firm proved is
/// its own certificate from then on.
#[sqlx::test(migrations = "./migrations")]
async fn a_tin_id_is_for_a_person_and_never_an_owners_certificate(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let (token, client) = firm(&site).await;
    assert_eq!(upload(&site, &token, &client, "tin_id", &[JPEG]).await.0, 201);
    run(&db, "UPDATE managed_tins SET taxpayer = 'company', cor_due_at = now()").await;
    assert_eq!(managed(&site, &token, &client).await["state"], "cor_late");
    let (status, body) = upload(&site, &token, &client, "tin_id", &[JPEG]).await;
    assert_eq!((status, &body["error"]["code"]), (400, &json!("cor_needed")));

    run(&db, "UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff'").await;
    assert_eq!(upload(&site, &token, &client, "cor", &[PDF]).await.0, 404, "its own certificates are another page");
    let path = format!("/api/tax-profiles/{client}/cor");
    assert_eq!(call(&site, &token, "GET", &path, Value::Null).await.1["certificates"], json!([]));
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM cor_certificates").fetch_one(&db).await.unwrap();
    assert_eq!(known, 1);
    cor::upkeep(&site.state).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM cor_certificates").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0);
}
