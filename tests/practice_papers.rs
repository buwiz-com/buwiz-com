//! A practice account (a store reviewer's, signing in with a fixed code)
//! sends Buwiz no papers. Every form of the site, the phone link and the
//! app's API refuse them and store nothing, and the four pages under My TINs
//! that take papers say so first. Adding a TIN without papers and taking back
//! what is there stay open. Each test gets its own database from
//! `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

const SAYS_SO: &str = "This is a practice account. Buwiz takes no papers for it.";

/// The form of a personal TIN with both its papers.
fn personal(tin: &'static str) -> [(&'static str, Part); 5] {
    [
        ("kind", Text("personal")),
        ("tin", Text(tin)),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ]
}

/// Stores a fixed sign-in code for the account, as an Admin does.
async fn make_practice(site: &Site, account: Uuid) {
    let (boss, _) = site.staff_with_role("boss@example.test", "admin").await;
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = decode(repeat('aa', 32), 'hex'),
                             fixed_code_set_by = $2, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(account)
    .bind(boss)
    .execute(&site.db)
    .await
    .unwrap();
}

/// The papers on file: each one's id and name.
async fn on_file(db: &PgPool) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT id, filename FROM claim_documents ORDER BY id").fetch_all(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn no_form_of_the_site_takes_a_practice_accounts_papers(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    // From before the fixed code: a TIN without papers, one whose papers
    // wait for review, and one staff sent back.
    site.upload("/tins/claims?skip=1", &cookie, &personal("000123451")).await;
    let unverified = site.newest_claim(ana).await;
    site.upload("/tins/claims", &cookie, &personal("000123452")).await;
    let waiting = site.newest_claim(ana).await;
    site.upload("/tins/claims", &cookie, &personal("000123453")).await;
    let sent_back = site.newest_claim(ana).await;
    site.post(&format!("/staff/claims/{sent_back}/decision"), &staff, "decision=fix&reasons=blurry").await;
    let paper: Uuid = sqlx::query_scalar("SELECT id FROM claim_documents WHERE claim_id = $1 AND kind = 'tin_id'")
        .bind(waiting)
        .fetch_one(&site.db)
        .await
        .unwrap();
    let pages = [
        "/tins/new".to_owned(),
        format!("/tins/claims/{unverified}/verify"),
        format!("/tins/claims/{sent_back}/fix"),
        format!("/tins/claims/{waiting}/files"),
    ];
    for page in &pages {
        assert!(!text(site.get(page, &cookie).await).await.contains(SAYS_SO), "{page}");
    }
    let before = (on_file(&site.db).await, objects.of_claim_all().len());
    assert_eq!((before.0.len(), before.1), (4, 4));

    make_practice(&site, ana).await;
    for page in &pages {
        assert!(text(site.get(page, &cookie).await).await.contains(SAYS_SO), "{page}");
    }
    let both = [
        ("registered_name", Text("SANTOS, ANA")),
        ("tin_id", File("new.png", PNG)),
        ("selfie", File("new-me.png", PNG)),
    ];
    let answers = [
        site.upload("/tins/claims", &cookie, &personal("000123454")).await,
        site.upload(&format!("/tins/claims/{unverified}/papers"), &cookie, &both).await,
        site.upload(&format!("/tins/claims/{sent_back}/resend"), &cookie, &both).await,
        site.upload(&format!("/tins/claims/{waiting}/documents/{paper}/replace"), &cookie, &both[1..2]).await,
    ];
    for (page, answer) in pages.iter().zip(&answers) {
        assert_eq!(location(answer), format!("{page}?notice=practice_papers"));
    }
    assert_eq!((on_file(&site.db).await, objects.of_claim_all().len()), before, "nothing stored, nothing deleted");
    for (claim, status) in [(unverified, "unverified"), (waiting, "pending"), (sent_back, "needs_fix")] {
        assert_eq!(site.claim_status(claim).await, status);
    }
    let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_claims").fetch_one(&site.db).await.unwrap();
    assert_eq!(claims, 3);

    // "Skip for now" keeps no papers, so it stays open, and so does taking
    // the ones on file back.
    let skipped = site.upload("/tins/claims?skip=1", &cookie, &personal("000123454")).await;
    assert_eq!(location(&skipped), "/tins?notice=tin_saved");
    assert_eq!(on_file(&site.db).await, before.0);
    let back = site.post(&format!("/tins/claims/{waiting}/withdraw"), &cookie, "").await;
    assert_eq!(location(&back), "/tins?notice=claim_withdrawn");
    assert!(objects.of_claim(waiting).is_empty());
}

/// A phone link made before the fixed code was set takes no papers either.
#[sqlx::test(migrations = "./migrations")]
async fn neither_the_phone_link_nor_the_app_takes_them(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let call = async |method: &str, path: String, body: &'static [u8]| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {app}"))
            .body(Body::from(body))
            .unwrap();
        let response = site.send(request).await;
        (response.status().as_u16(), serde_json::from_str::<Value>(&text(response).await).unwrap())
    };
    site.upload("/tins/claims?skip=1", &cookie, &personal("000123451")).await;
    let claim = site.newest_claim(ana).await;
    let (status, made) = call("POST", format!("/api/tax-profiles/{claim}/handoff"), b"{}").await;
    assert_eq!(status, 201, "{made}");
    let link = made["handoff"]["url"].as_str().unwrap().rsplit('/').next().unwrap();
    let opened = site.post("/handoff/bind", "", &format!("token={link}")).await;
    let phone = opened.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_owned();
    make_practice(&site, ana).await;

    let sent = site.upload("/handoff/documents", &phone, &[("tin_id", File("id.png", PNG))]).await;
    assert_eq!(location(&sent), "/handoff?notice=practice_papers");
    let page = Request::get("/handoff?notice=practice_papers").header(header::COOKIE, &phone);
    let page = text(site.send(page.body(Body::empty()).unwrap()).await).await;
    assert!(page.contains(SAYS_SO), "{page}");
    let (status, refused) = call("PUT", format!("/api/tax-profiles/{claim}/documents/tin_id"), PNG).await;
    assert_eq!((status, refused["error"]["code"].as_str()), (403, Some("account_practice")), "{refused}");
    assert!(on_file(&site.db).await.is_empty());
}
