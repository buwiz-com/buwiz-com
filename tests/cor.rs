//! Certificates of registration kept for a TIN's owner
//! (docs/relay-protocol.md, section 10). Each test gets its own database from
//! `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::account::cor;
use buwiz_cloud::base::config::SharingForms;
use buwiz_cloud::base::storage::{DocumentStore, ObjectStore};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555049";
const PDF: &[u8] = b"%PDF-1.7 a certificate";
const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];

struct Owner {
    token: String,
    row: Uuid,
}

async fn owner(site: &Site, email: &str) -> Owner {
    let (account, _) = site.person(email).await;
    let row = add_claim(&site.db, account, ROOT, "approved").await;
    Owner { token: app_token(&site.db, account).await, row }
}

fn site(db: &PgPool, store: DocumentStore) -> Site {
    Site::with_cor(db.clone(), store, |config| config.sharing_forms = SharingForms::On)
}

impl Owner {
    async fn send(&self, site: &Site, method: &str, path: &str, kind: &str, body: Vec<u8>) -> axum::response::Response {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/tax-profiles/{}/{path}", self.row))
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", kind)
            .body(Body::from(body))
            .unwrap();
        site.send(request).await
    }

    async fn call(&self, site: &Site, method: &str, path: &str, body: Value) -> (u16, Value) {
        let response = self.send(site, method, path, "application/json", body.to_string().into_bytes()).await;
        (response.status().as_u16(), serde_json::from_str(&text(response).await).unwrap_or_default())
    }

    async fn add(&self, site: &Site, year: i32, pages: &[&[u8]]) -> (u16, Value) {
        self.upload(site, "cor", year, pages).await
    }

    async fn upload(&self, site: &Site, path: &str, year: i32, pages: &[&[u8]]) -> (u16, Value) {
        let mut body = format!("--x\r\ncontent-disposition: form-data; name=\"year\"\r\n\r\n{year}\r\n").into_bytes();
        for page in pages {
            body.extend(b"--x\r\ncontent-disposition: form-data; name=\"page\"; filename=\"a\"\r\n\r\n");
            body.extend(*page);
            body.extend(b"\r\n");
        }
        body.extend(b"--x--\r\n");
        let response = self.send(site, "POST", path, "multipart/form-data; boundary=x", body).await;
        (response.status().as_u16(), serde_json::from_str(&text(response).await).unwrap_or_default())
    }
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

async fn left(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM cor_object_deletes").fetch_one(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn an_owner_keeps_certificates_by_year(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = site(&db, store);
    let ana = owner(&site, "ana@example.test").await;
    let (status, answer) = ana.add(&site, 2026, &[PDF, JPEG]).await;
    assert_eq!(status, 201, "{answer}");
    let id = answer["certificate"].as_str().unwrap().to_owned();
    assert_eq!(answer["years"], json!([{ "year": 2026, "certificate": id }]));
    let pages = json!([
        { "page": 1, "content_type": "application/pdf", "size": PDF.len() },
        { "page": 2, "content_type": "image/jpeg", "size": JPEG.len() },
    ]);
    assert_eq!(answer["certificates"][0]["pages"], pages);
    let mut stored = objects.of_claim_all();
    stored.sort();
    let named = |page: &str| format!("/buwiz-test/{ROOT}/00000/2026/cor-{id}-{page}");
    assert_eq!(stored, [named("1.pdf"), named("2.jpg")]);
    assert_eq!(left(&db).await, 0);

    let paper = ana.send(&site, "GET", &format!("cor/{id}/pages/2"), "text/plain", Vec::new()).await;
    assert_eq!(paper.headers()["content-type"], "image/jpeg");
    assert_eq!(paper.headers()["cache-control"], "no-store");
    assert_eq!(axum::body::to_bytes(paper.into_body(), 100).await.unwrap(), JPEG);

    // The same paper sent again is the same certificate, for another year too.
    let (status, again) = ana.add(&site, 2027, &[PDF, JPEG]).await;
    assert_eq!((status, &again["certificate"], objects.of_claim_all().len()), (200, &json!(id), 2));
    let (status, other) = ana.add(&site, 2027, &[PDF]).await;
    assert_eq!((status, other["certificates"].as_array().unwrap().len()), (201, 2));
    let other = other["certificate"].as_str().unwrap().to_owned();
    // The same as the year before.
    assert_eq!(ana.call(&site, "PUT", "cor/years/2027", json!({ "certificate": id })).await.0, 200);
    assert_eq!(ana.call(&site, "DELETE", &format!("cor/{other}"), Value::Null).await.0, 204);
    assert_eq!(code(&ana.call(&site, "PUT", "cor/years/2027", json!({})).await), (400, "bad_request"));
    let used = ana.call(&site, "DELETE", &format!("cor/{id}"), Value::Null).await;
    assert_eq!((code(&used), &used.1["years"]), ((409, "cor_in_use"), &json!([2026, 2027])));
    for year in [2026, 2027] {
        assert_eq!(ana.call(&site, "PUT", &format!("cor/years/{year}"), json!({ "certificate": null })).await.0, 200);
    }
    assert_eq!(ana.call(&site, "DELETE", &format!("cor/{id}"), Value::Null).await.0, 204);
    assert_eq!(ana.call(&site, "GET", "cor", Value::Null).await.1, json!({ "certificates": [], "years": [] }));
    cor::upkeep(&site.state).await.unwrap();
    assert!(objects.of_claim_all().is_empty() && left(&db).await == 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn what_is_refused(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let ana = owner(&site, "ana@example.test").await;
    assert_eq!(code(&ana.add(&site, 2026, &[b"words"]).await), (400, "bad_file"));
    assert_eq!(code(&ana.add(&site, 2026, &[PDF; 11]).await), (400, "bad_file"));
    assert_eq!(code(&ana.add(&site, 1900, &[PDF]).await), (400, "bad_field"));
    assert_eq!(code(&ana.add(&site, 2026, &[]).await), (400, "bad_request"));
    let mut big = PDF.to_vec();
    big.resize(10 * 1024 * 1024 + 1, 0);
    assert_eq!(code(&ana.add(&site, 2026, &[&big]).await), (413, "file_too_large"));
    let id = ana.add(&site, 2026, &[PDF]).await.1["certificate"].as_str().unwrap().to_owned();

    // Another account, also on its own row, sees and changes none of it.
    let (ben_id, _) = site.person("ben@example.test").await;
    let row = add_claim(&db, ben_id, "000555050", "approved").await;
    let ben = Owner { token: app_token(&db, ben_id).await, row };
    let stranger = Owner { token: ben.token.clone(), row: ana.row };
    assert_eq!(stranger.call(&site, "GET", "cor", Value::Null).await.0, 404);
    for (method, path) in [("GET", format!("cor/{id}/pages/1")), ("DELETE", format!("cor/{id}"))] {
        assert_eq!(ben.call(&site, method, &path, Value::Null).await.0, 404, "{method}");
    }
    assert_eq!(ben.call(&site, "PUT", "cor/years/2026", json!({ "certificate": id })).await.0, 404);

    // The list says where they are kept: on an owner's active row.
    add_claim(&db, ben_id, "000555051", "unverified").await;
    let request = Request::builder()
        .uri("/api/tax-profiles?include=all")
        .header("authorization", format!("Bearer {}", ben.token))
        .body(Body::empty())
        .unwrap();
    let list: Value = serde_json::from_str(&text(site.send(request).await).await).unwrap();
    let kept: Vec<_> = list["profiles"].as_array().unwrap().iter().map(|row| (&row["status"], &row["cor"])).collect();
    assert_eq!(kept, [(&json!("approved"), &json!(true)), (&json!("unverified"), &Value::Null)]);

    sqlx::query(
        "INSERT INTO cor_certificates (id, claim_id, digest)
         SELECT gen_random_uuid(), $1, sha256(n::text::bytea) FROM generate_series(1, 29) n",
    )
    .bind(ana.row)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(code(&ana.add(&site, 2026, &[JPEG]).await), (409, "too_many_certificates"));

    // Without the switch nothing is added; what is there is read and deleted.
    let off = Site::with_cor(db.clone(), DocumentStore::Database, |_| {});
    assert_eq!(code(&ana.add(&off, 2026, &[JPEG]).await), (403, "cor_off"));
    assert_eq!(ana.send(&off, "GET", &format!("cor/{id}/pages/1"), "text/plain", Vec::new()).await.status(), 200);
    assert_eq!(ana.call(&off, "PUT", "cor/years/2026", json!({ "certificate": null })).await.0, 200);
    assert_eq!(ana.call(&off, "DELETE", &format!("cor/{id}"), Value::Null).await.0, 204);
    // Without a store there is nothing to do.
    let none = Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On);
    assert_eq!(code(&ana.call(&none, "GET", "cor", Value::Null).await), (403, "cor_off"));
}

/// Every paper leaves the store: with the TIN, and after a failed upload or a
/// failed delete.
#[sqlx::test(migrations = "./migrations")]
async fn no_paper_is_left_behind(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = site(&db, store);
    let ana = owner(&site, "ana@example.test").await;
    let run = async |sql: &str| {
        sqlx::query(sql).execute(&db).await.unwrap();
    };
    objects.lose_put_answers(true);
    assert_eq!(ana.add(&site, 2026, &[PDF]).await.0, 500);
    objects.lose_put_answers(false);
    cor::upkeep(&site.state).await.unwrap();
    assert_eq!((objects.of_claim_all().len(), left(&db).await), (1, 1), "an upload may still be under way");
    run("UPDATE cor_object_deletes SET due_at = now()").await;
    cor::upkeep(&site.state).await.unwrap();
    assert_eq!((objects.of_claim_all().len(), left(&db).await), (0, 0));

    ana.add(&site, 2026, &[PDF, JPEG]).await;
    run("UPDATE tin_claims SET status = 'removed', removed_at = now()").await;
    assert_eq!(ana.call(&site, "GET", "cor", Value::Null).await.0, 404, "at once");
    objects.fail_deletes(true);
    cor::upkeep(&site.state).await.unwrap();
    assert_eq!((objects.of_claim_all().len(), left(&db).await), (2, 2));
    objects.fail_deletes(false);
    run("UPDATE cor_object_deletes SET due_at = now()").await;
    cor::upkeep(&site.state).await.unwrap();
    assert_eq!((objects.of_claim_all().len(), left(&db).await), (0, 0));
}

/// The name of a paper has the TIN in it: an error does not repeat it.
#[tokio::test]
async fn an_error_of_the_store_names_no_object() {
    let store = ObjectStore::new("http://127.0.0.1:9", "auto", "buwiz-test", "key", "secret").unwrap();
    let key = format!("{ROOT}/00000/2026/cor-1.pdf");
    let errors = [
        store.put(&key, Vec::new()).await.unwrap_err(),
        store.get(&key).await.unwrap_err(),
        store.delete(&key).await.unwrap_err(),
    ];
    for error in errors {
        assert!(!format!("{error:?} {error:#}").contains(ROOT), "{error:?}");
    }
}

/// Ana's TIN shared with Ben by form with its tax profile, or managed.
async fn shared(site: &Site, access: &str) -> (Owner, Owner) {
    let ana = owner(site, "ana@example.test").await;
    let (ben, _) = site.person("ben@example.test").await;
    let row = add_claim(&site.db, ben, ROOT, "unverified").await;
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, CASE $3 WHEN 'managed' THEN 'file' ELSE 'view' END, $3, true)",
    )
    .bind(ana.row)
    .bind(row)
    .bind(access)
    .execute(&site.db)
    .await
    .unwrap();
    (ana, Owner { token: app_token(&site.db, ben).await, row })
}

#[sqlx::test(migrations = "./migrations")]
async fn a_share_suggests_a_certificate(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let (ana, ben) = shared(&site, "forms").await;
    let kept = ana.add(&site, 2025, &[PDF]).await.1["certificate"].clone();
    let read = ben.call(&site, "GET", "owner-cor", Value::Null).await;
    assert_eq!((read.0, &read.1["years"]), (200, &json!([{ "year": 2025, "certificate": kept }])));
    let paper = format!("owner-cor/{}/pages/1", kept.as_str().unwrap());
    assert_eq!(ben.send(&site, "GET", &paper, "text/plain", Vec::new()).await.status(), 200);

    let (status, sent) = ben.upload(&site, "owner-cor", 2026, &[JPEG]).await;
    assert_eq!(status, 201, "{sent}");
    let new = sent["certificate"].as_str().unwrap().to_owned();
    // It waits: not in the list, and no year can use it but by the answer.
    assert_eq!(ana.call(&site, "GET", "cor", Value::Null).await.1["certificates"].as_array().unwrap().len(), 1);
    assert_eq!(ana.call(&site, "PUT", "cor/years/2026", json!({ "certificate": new })).await.0, 404);
    let list = ana.call(&site, "GET", "suggestions", Value::Null).await.1["suggestions"].clone();
    let asked = &list[0];
    assert_eq!((&asked["field"], &asked["year"], &asked["value"]), (&json!("cor"), &json!(2026), &json!(new)));
    assert_eq!((&asked["now"], &asked["pages"][0]["content_type"]), (&Value::Null, &json!("image/jpeg")));
    for (who, path) in [(&ana, format!("cor/{new}/pages/1")), (&ben, format!("owner-cor/{new}/pages/1"))] {
        assert_eq!(who.send(&site, "GET", &path, "text/plain", Vec::new()).await.status(), 200, "{path}");
    }
    let path = format!("suggestions/{}/answer", asked["id"].as_str().unwrap());
    let (status, answer) = ana.call(&site, "POST", &path, json!({ "answer": "approve" })).await;
    assert_eq!((status, answer["cor"]["years"].as_array().map(Vec::len)), (200, Some(2)), "{answer}");
    assert_eq!(code(&ben.upload(&site, "owner-cor", 2026, &[JPEG]).await), (400, "no_change"));

    // Declined, taken back, or left for 30 days, the paper goes.
    let count =
        async || -> i64 { sqlx::query_scalar("SELECT count(*) FROM cor_certificates").fetch_one(&db).await.unwrap() };
    for way in ["declined", "taken back", "left"] {
        let (_, sent) = ben.upload(&site, "owner-cor", 2027, &[PDF, JPEG]).await;
        assert_eq!(count().await, 3, "{way}");
        let id = sent["suggestions"][0]["id"].as_str().unwrap();
        match way {
            "declined" => {
                let path = format!("suggestions/{id}/answer");
                assert_eq!(ana.call(&site, "POST", &path, json!({ "answer": "decline" })).await.0, 200);
            }
            "taken back" => {
                assert_eq!(ben.call(&site, "DELETE", &format!("suggestions/{id}"), Value::Null).await.0, 204);
            }
            _ => {
                sqlx::query(
                    "UPDATE profile_suggestions SET created_at = now() - interval '31 days' WHERE state = 'open'",
                )
                .execute(&db)
                .await
                .unwrap();
                cor::upkeep(&site.state).await.unwrap();
            }
        }
        assert_eq!(count().await, 2, "{way}");
    }
    // One the owner no longer keeps can still be taken from a suggestion.
    let free = ana.add(&site, 2028, &[JPEG, PDF]).await.1["certificate"].as_str().unwrap().to_owned();
    assert_eq!(ana.call(&site, "PUT", "cor/years/2028", json!({ "certificate": null })).await.0, 200);
    let (_, sent) = ben.upload(&site, "owner-cor", 2029, &[JPEG, PDF]).await;
    assert_eq!(sent["certificate"], json!(free));
    assert_eq!(ana.call(&site, "DELETE", &format!("cor/{free}"), Value::Null).await.0, 204);
    assert_eq!(ana.call(&site, "GET", "cor", Value::Null).await.1["certificates"].as_array().unwrap().len(), 2);
    let path = format!("suggestions/{}/answer", sent["suggestions"][0]["id"].as_str().unwrap());
    assert_eq!(ana.call(&site, "POST", &path, json!({ "answer": "approve" })).await.0, 200);
    // At most five wait.
    for year in 2030..2035 {
        assert_eq!(ben.upload(&site, "owner-cor", year, &[PDF]).await.0, 201);
    }
    assert_eq!(code(&ben.upload(&site, "owner-cor", 2035, &[PDF]).await), (409, "too_many_suggestions"));

    // Not without the tax profile, and not on a share from before.
    for change in ["access = 'forms', profile = false", "access = 'legacy', profile = false"] {
        sqlx::query(&format!("UPDATE claim_grants SET {change}")).execute(&db).await.unwrap();
        assert_eq!(code(&ben.call(&site, "GET", "owner-cor", Value::Null).await), (403, "profile_not_shared"));
        assert_eq!(ben.upload(&site, "owner-cor", 2028, &[PDF]).await.0, 403);
        assert_eq!(ben.send(&site, "GET", &paper, "text/plain", Vec::new()).await.status(), 403);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_managed_share_adds_a_certificate_and_the_owner_is_told(db: PgPool) {
    let site = site(&db, DocumentStore::Database);
    let (ana, ben) = shared(&site, "managed").await;
    let before = ana.add(&site, 2026, &[PDF]).await.1["certificate"].clone();
    let (status, answer) = ben.upload(&site, "owner-cor", 2026, &[JPEG]).await;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(answer["years"], json!([{ "year": 2026, "certificate": answer["certificate"] }]));
    let again = ben.upload(&site, "owner-cor", 2026, &[JPEG]).await;
    assert_eq!((again.0, &again.1), (200, &answer), "a repeat is safe");
    let told = ana.call(&site, "GET", "changes", Value::Null).await.1["changes"][0].clone();
    assert_eq!((&told["field"], &told["year"]), (&json!("cor"), &json!(2026)));
    assert_eq!((&told["was"], &told["now"]), (&before, &answer["certificate"]));
    assert_eq!(ana.call(&site, "GET", "cor", Value::Null).await.1["certificates"].as_array().unwrap().len(), 2);
}
