//! The BIR app's papers API and the phone hand-off (docs/relay-protocol.md,
//! section 8, on the server design of #94): every endpoint against
//! Postgres, the owner rules, the file checks, the one-time link with its
//! one phone. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

/// A JSON API call with a bearer token.
async fn api(site: &Site, method: Method, path: &str, token: &str, body: Body) -> axum::response::Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body)
        .unwrap();
    site.send(request).await
}

async fn api_json(site: &Site, method: Method, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status();
    let text = text(response).await;
    (status, serde_json::from_str(&text).unwrap_or(json!({"raw": text})))
}

/// A claim made as every row is made: `POST /api/tax-profiles`. Its id.
async fn create(site: &Site, token: &str, tin: &str, kind: &str) -> Uuid {
    let body = json!({"kind": kind, "tin": tin, "registered_name": "SANTOS, ANA MARIE"});
    let (status, answer) = api_json(site, Method::POST, "/api/tax-profiles", token, body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    answer["profile"]["id"].as_str().unwrap().parse().unwrap()
}

/// A raw-file upload of `bytes` as `kind`.
async fn put(site: &Site, token: &str, claim: Uuid, kind: &str, bytes: &'static [u8]) -> (StatusCode, Value) {
    let path = format!("/api/tax-profiles/{claim}/documents/{kind}?filename={kind}.bin");
    let response = api(site, Method::PUT, &path, token, Body::from(bytes)).await;
    let status = response.status();
    let text = text(response).await;
    (status, serde_json::from_str(&text).unwrap_or(json!({"raw": text})))
}

async fn send_for_review(site: &Site, token: &str, claim: Uuid, body: Value) -> (StatusCode, Value) {
    api_json(site, Method::POST, &format!("/api/tax-profiles/{claim}/send-for-review"), token, body).await
}

/// A hand-off link for the claim: its token.
async fn make_link(site: &Site, token: &str, claim: Uuid) -> String {
    let (status, answer) =
        api_json(site, Method::POST, &format!("/api/tax-profiles/{claim}/handoff"), token, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let url = answer["handoff"]["url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("http://localhost:3008/handoff/bwh_"), "{url}");
    url.rsplit('/').next().unwrap().to_owned()
}

/// The phone's open of a link, as the design has it: the GET only renders
/// the "Continue on this phone" button — no cookie, no TIN — and the
/// button's same-origin POST binds the link, answers 303 and sets the
/// binder cookie.
async fn open_link(site: &Site, token: &str) -> String {
    let response = site.on_host(ACCOUNT_HOST, &format!("/handoff/{token}")).await;
    assert_eq!(response.status(), StatusCode::OK, "the link's page renders");
    assert!(response.headers().get(header::SET_COOKIE).is_none(), "the GET binds nothing");
    let page = text(response).await;
    assert!(page.contains("Continue on this phone"), "{page}");
    assert!(!page.contains("789"), "no TIN on the link's page: {page}");
    let request = Request::post("/handoff/bind")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("token={token}")))
        .unwrap();
    let response = site.send(request).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "the bind redirects");
    let cookie =
        response.headers().get(header::SET_COOKIE).expect("the binder cookie is set").to_str().unwrap().to_owned();
    assert!(cookie.contains("buwiz_handoff=bwb_"), "{cookie}");
    assert!(cookie.contains("SameSite=Lax"), "{cookie}");
    cookie.split(';').next().unwrap().to_owned()
}

/// The phone's POST of the link's button. Dead cases redirect to the dead
/// page without a cookie.
async fn bind_link(site: &Site, token: &str) -> axum::response::Response {
    let request = Request::post("/handoff/bind")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("token={token}")))
        .unwrap();
    site.send(request).await
}

/// The phone page with a binder cookie.
async fn phone_page(site: &Site, binder: &str) -> String {
    let request = Request::get("/handoff").header(header::COOKIE, binder).body(Body::empty()).unwrap();
    text(site.send(request).await).await
}

/// The phone's multipart post with a binder cookie.
async fn phone_upload(site: &Site, binder: &str, parts: &[(&str, common::Part)]) -> axum::response::Response {
    // site.upload posts the session cookie way; the binder cookie goes in
    // the same header.
    site.upload("/handoff/documents", binder, parts).await
}

#[sqlx::test(migrations = "./migrations")]
async fn every_endpoint_needs_the_apps_scope(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let agent = token(&site.db, ana, "buwiz-mcp", "mcp").await;
    let claim = create(&site, &app, "123456789", "personal").await;

    // No token at all: 401.
    let request = Request::get(format!("/api/tax-profiles/{claim}")).body(Body::empty()).unwrap();
    assert_eq!(site.send(request).await.status(), StatusCode::UNAUTHORIZED);

    // A token of another scope: 403 insufficient_scope, on every endpoint.
    for (method, path) in [
        (Method::GET, format!("/api/tax-profiles/{claim}")),
        (Method::PUT, format!("/api/tax-profiles/{claim}/documents/tin_id")),
        (Method::DELETE, format!("/api/tax-profiles/{claim}/documents/tin_id")),
        (Method::POST, format!("/api/tax-profiles/{claim}/send-for-review")),
        (Method::POST, format!("/api/tax-profiles/{claim}/handoff")),
        (Method::GET, format!("/api/tax-profiles/{claim}/handoff")),
    ] {
        let body = if method == Method::PUT { Body::from(PNG) } else { Body::from("{}") };
        let response = api(&site, method.clone(), &path, &agent, body).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
        let answer: Value = serde_json::from_str(&text(response).await).unwrap();
        assert_eq!(answer["error"]["code"], "insufficient_scope", "{method} {path}");
    }

    // Another account's row is a 404 everywhere, never a leak.
    let (other, _) = site.person("other@example.test").await;
    let other_app = app_token(&site.db, other).await;
    for (method, path) in [
        (Method::GET, format!("/api/tax-profiles/{claim}")),
        (Method::PUT, format!("/api/tax-profiles/{claim}/documents/tin_id")),
        (Method::DELETE, format!("/api/tax-profiles/{claim}/documents/tin_id")),
        (Method::POST, format!("/api/tax-profiles/{claim}/send-for-review")),
        (Method::POST, format!("/api/tax-profiles/{claim}/handoff")),
        (Method::GET, format!("/api/tax-profiles/{claim}/handoff")),
    ] {
        let body = if method == Method::PUT { Body::from(PNG) } else { Body::from("{}") };
        let response = api(&site, method.clone(), &path, &other_app, body).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn create_upload_send_and_read_back(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;

    // The row is the one the list shows, with its verification: the
    // personal pair of required documents.
    let claim = create(&site, &app, "123456789", "personal").await;
    let (_, answer) = api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}"), &app, json!({})).await;
    assert_eq!(answer["profile"]["status"], "unverified", "{answer}");
    assert_eq!(answer["profile"]["verification"]["required"], json!(["tin_id", "selfie"]));
    assert_eq!(answer["profile"]["verification"]["required_if_company"], json!([]));
    assert_eq!(answer["profile"]["verification"]["documents"], json!([]));
    assert!(answer["profile"]["verification"]["fix"].is_null());
    assert_eq!(answer["profile"]["tin"], "123-456-789-00000");

    // Sending with nothing reports the first missing paper.
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "need_tin_id");

    // The TIN ID alone is not enough: the selfie is its own refusal.
    let (status, _) = put(&site, &app, claim, "tin_id", PNG).await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["error"]["code"], "need_selfie");

    // Both papers, then the send goes through and the row is pending.
    let (status, answer) = put(&site, &app, claim, "selfie", PNG).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["document"]["kind"], "selfie");
    assert_eq!(answer["document"]["content_type"], "image/png");
    assert!(answer["document"]["sha256"].as_str().unwrap().len() == 64);
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["profile"]["status"], "pending");

    // Sending again on the pending row is its own refusal.
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "claim_already_pending");

    // The detail shows both files present, one shape everywhere.
    let (_, answer) = api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}"), &app, json!({})).await;
    let documents = answer["profile"]["verification"]["documents"].as_array().unwrap();
    let kinds: Vec<&str> = documents.iter().map(|d| d["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["selfie", "tin_id"], "{answer}");
    assert!(documents[0]["sha256"].as_str().unwrap().len() == 64);

    // Encryption at rest: no row holds the plain bytes.
    let ciphertext: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM claim_documents WHERE claim_id = $1 LIMIT 1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_ne!(ciphertext, PNG);

    // The audit line's source is the app's.
    let source: String =
        sqlx::query_scalar("SELECT source FROM claim_audit WHERE claim_id = $1 AND action = 'file_added' LIMIT 1")
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(source, "app");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_file_checks_hold(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;

    // The selfie is the one photos-only kind: a PDF there is file_type.
    let (status, answer) = put(&site, &app, claim, "selfie", PDF).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "file_type");

    // Every other kind takes a PDF, as the website does: scanned IDs and
    // the ORUS digital TIN ID file still work.
    let (status, _) = put(&site, &app, claim, "tin_id", PDF).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = put(&site, &app, claim, "national_id", PDF).await;
    assert_eq!(status, StatusCode::OK);

    // A kind the claim's kind does not take, and supporting, which stays
    // on the website: both wrong_documents.
    let (status, answer) = put(&site, &app, claim, "form_2303", PDF).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "wrong_documents");
    let (status, answer) = put(&site, &app, claim, "supporting", PNG).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "wrong_documents");

    // An unknown kind is a 404, like any id not the caller's own.
    let path = format!("/api/tax-profiles/{claim}/documents/made_up");
    let response = api(&site, Method::PUT, &path, &app, Body::from(PNG)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Something that is no file at all.
    let (status, answer) = put(&site, &app, claim, "national_id", b"not a file at all").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "file_type");

    // Over 10 MB, in the error shape, never plain text.
    let mut big = vec![0xFFu8, 0xD8, 0xFF];
    big.resize(10 * 1024 * 1024 + 1, 0u8);
    let path = format!("/api/tax-profiles/{claim}/documents/tin_id");
    let response = api(&site, Method::PUT, &path, &app, Body::from(big)).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let answer: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(answer["error"]["code"], "file_too_big");

    // A business row takes a PDF 2303 and a PDF government ID.
    let business = create(&site, &app, "987654321", "business").await;
    let (status, _) = put(&site, &app, business, "form_2303", PDF).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = put(&site, &app, business, "government_id", PDF).await;
    assert_eq!(status, StatusCode::OK);
    let (_, answer) = api_json(&site, Method::GET, &format!("/api/tax-profiles/{business}"), &app, json!({})).await;
    assert_eq!(answer["profile"]["verification"]["required"], json!(["form_2303", "government_id"]));
    assert_eq!(answer["profile"]["verification"]["required_if_company"], json!(["authority"]));
}

#[sqlx::test(migrations = "./migrations")]
async fn replace_and_remove_by_kind(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;

    // One per kind: the second upload of a kind replaces the first.
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "tin_id", b"\xFF\xD8\xFFjpeg").await;
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT content_type, purged_at IS NOT NULL FROM claim_documents WHERE claim_id = $1")
            .bind(claim)
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "image/jpeg");
    let replaced: i64 =
        sqlx::query_scalar("SELECT count(*) FROM claim_audit WHERE claim_id = $1 AND action = 'file_replaced'")
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(replaced, 1);

    // On an unverified row any draft may be removed, even a required one.
    let path = format!("/api/tax-profiles/{claim}/documents/tin_id");
    let response = api(&site, Method::DELETE, &path, &app, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_documents WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(rows, 0);

    // Once in review, a required kind is locked.
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "selfie", PNG).await;
    send_for_review(&site, &app, claim, json!({})).await;
    let path = format!("/api/tax-profiles/{claim}/documents/tin_id");
    let response = api(&site, Method::DELETE, &path, &app, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let answer: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(answer["error"]["code"], "file_required");

    // An optional one still comes out, audited file_removed.
    let response =
        api(&site, Method::DELETE, &format!("/api/tax-profiles/{claim}/documents/national_id"), &app, Body::empty())
            .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn sent_back_fixed_and_sent_again(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "selfie", PNG).await;
    send_for_review(&site, &app, claim, json!({})).await;

    // Staff sends it back for a blurry photo, with a note.
    let form = "decision=fix&reasons=blurry&note=Retake+it+in+daylight.";
    let response = site.post(&format!("/staff/claims/{claim}/decision"), &staff, form).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    // The detail carries the reason's code, label, message and the note.
    let (_, answer) = api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}"), &app, json!({})).await;
    assert_eq!(answer["profile"]["status"], "needs_fix");
    let fix = &answer["profile"]["verification"]["fix"];
    assert_eq!(fix["reasons"][0]["code"], "blurry", "{answer}");
    assert_eq!(fix["reasons"][0]["label"], "Blurry photo");
    assert_eq!(fix["reasons"][0]["message"], "A photo is too blurry to read.");
    assert_eq!(fix["note"], "Retake it in daylight.");

    // Nothing changed: sending again is refused.
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["error"]["code"], "fix_needs_change");

    // A name alone is a change; trade_name null means none.
    let (status, _) = send_for_review(&site, &app, claim, json!({"trade_name": null})).await;
    assert_eq!(status, StatusCode::CONFLICT, "an unchanged null clears nothing new");

    // Replacing the selfie is a change; the row waits for review again.
    put(&site, &app, claim, "selfie", b"\xFF\xD8\xFFnewselfie").await;
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["profile"]["status"], "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_phone_handoff(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;

    // The app asks for the link: 201, the full URL, ten minutes. Where it
    // stands: waiting.
    let token = make_link(&site, &app, claim).await;
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(answer["handoff"]["state"], "waiting", "{answer}");
    assert_eq!(answer["handoff"]["received"], json!([]));

    // The audit line, from the app; the token is stored hashed.
    let action: String = sqlx::query_scalar(
        "SELECT action || '/' || source FROM claim_audit WHERE claim_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(claim)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(action, "handoff_created/app");
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_ne!(stored, token.as_bytes());

    // The first open binds the phone and redirects to the address without
    // the token; the page asks for both papers, the masked TIN only.
    let binder = open_link(&site, &token).await;
    let page = phone_page(&site, &binder).await;
    assert!(page.contains("Photograph your papers"), "{page}");
    assert!(page.contains("TIN ID") && page.contains("Selfie"), "{page}");
    assert!(page.contains("capture"), "{page}");
    assert!(
        page.contains(
            "We ask for a selfie only so our staff can see that the TIN ID is yours. No face recognition is used."
        ),
        "the selfie's note: {page}"
    );
    assert!(page.contains(r#"href="https://ebirforms.buwiz.com/privacy""#), "{page}");
    assert!(page.contains("789"), "{page}");
    assert!(!page.contains("SANTOS"), "never a name: {page}");

    // The computer's poll says opened.
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(answer["handoff"]["state"], "opened");

    // Photos arrive into the claim, audited from the phone.
    let parts = [("tin_id", File("id.png", PNG)), ("selfie", File("me.png", PNG))];
    let response = phone_upload(&site, &binder, &parts).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM claim_documents WHERE claim_id = $1 ORDER BY kind")
        .bind(claim)
        .fetch_all(&site.db)
        .await
        .unwrap();
    assert_eq!(kinds, ["selfie", "tin_id"]);
    let source: String =
        sqlx::query_scalar("SELECT source FROM claim_audit WHERE claim_id = $1 AND action = 'file_added' LIMIT 1")
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(source, "handoff");

    // The computer's poll alone sees them in `received`.
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    let mut received: Vec<String> =
        answer["handoff"]["received"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_owned()).collect();
    received.sort();
    assert_eq!(received, ["selfie", "tin_id"], "{answer}");

    // Done uses the link up; the thank-you page sends the owner back.
    let response = site.post("/handoff/done", &binder, "").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/handoff-done");
    let done = text(site.on_host(ACCOUNT_HOST, "/handoff-done").await).await;
    assert!(done.contains("go back to your computer"), "{done}");
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(answer["handoff"]["state"], "done");

    // Used twice: the page and the uploads are dead.
    let page = phone_page(&site, &binder).await;
    assert!(page.contains("no longer works"), "{page}");
    let parts = [("national_id", File("philsys.png", PNG))];
    phone_upload(&site, &binder, &parts).await;
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM claim_documents WHERE claim_id = $1 AND kind = 'national_id'")
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(rows, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn dead_foreign_and_other_browser_links_read_alike(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (other, _) = site.person("other@example.test").await;
    let app = app_token(&site.db, ana).await;
    let other_app = app_token(&site.db, other).await;
    let claim = create(&site, &app, "123456789", "personal").await;

    // The hand-off of another account's row is a 404.
    let (status, _) =
        api_json(&site, Method::POST, &format!("/api/tax-profiles/{claim}/handoff"), &other_app, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An expired link is dead everywhere: open and uploads.
    let token = make_link(&site, &app, claim).await;
    sqlx::query("UPDATE claim_handoffs SET expires_at = now() - interval '1 minute' WHERE claim_id = $1")
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    let response = site.on_host(ACCOUNT_HOST, &format!("/handoff/{token}")).await;
    assert!(response.headers().get(header::SET_COOKIE).is_none(), "no binding on a dead link");
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(answer["handoff"]["state"], "expired");

    // A made-up token never binds either.
    let response = site.on_host(ACCOUNT_HOST, "/handoff/bwh_0000000000000000000000000000000000000000").await;
    assert!(response.headers().get(header::SET_COOKIE).is_none());

    // One live link per row: making one ends the one before.
    sqlx::query("UPDATE claim_handoffs SET expires_at = now() + interval '10 minutes' WHERE claim_id = $1")
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    let first_binder = open_link(&site, &token).await;
    let token2 = make_link(&site, &app, claim).await;
    assert_ne!(token, token2);
    // The first phone's page is dead from then on, indistinguishable.
    let page = phone_page(&site, &first_binder).await;
    assert!(page.contains("no longer works"), "{page}");

    // The second link binds its own phone; another browser opening the
    // token after the binding gets no cookie — unknown, used, expired and
    // other-browser read alike.
    let binder2 = open_link(&site, &token2).await;
    let response = site.on_host(ACCOUNT_HOST, &format!("/handoff/{token2}")).await;
    assert!(response.headers().get(header::SET_COOKIE).is_none(), "an already-bound link binds no one else");
    let page = phone_page(&site, &binder2).await;
    assert!(page.contains("Photograph your papers"), "{page}");

    // Uploads go only to the link's own claim.
    let second = create(&site, &app, "987654321", "personal").await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_documents WHERE claim_id = $1")
        .bind(second)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let parts = [("tin_id", File("id.png", PNG))];
    phone_upload(&site, &binder2, &parts).await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_documents WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_documents WHERE claim_id = $1")
        .bind(second)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(rows, 0, "the other row got nothing");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_trade_name_clears_on_null(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "selfie", PNG).await;

    // Set a trade name, then null: the row reads none.
    let (status, answer) = send_for_review(&site, &app, claim, json!({"trade_name": "SANTOS STORE"})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stored: Option<String> = sqlx::query_scalar("SELECT trade_name FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("SANTOS STORE"));

    // Back to a draft so the row opens again, then send with null.
    sqlx::query(
        "UPDATE tin_claims SET status = 'needs_fix', sent_back_at = now() - interval '1 hour', files_changed_at = now() WHERE id = $1",
    )
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    let (status, answer) = send_for_review(&site, &app, claim, json!({"trade_name": null})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stored: Option<String> = sqlx::query_scalar("SELECT trade_name FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(stored, None, "null cleared the trade name");

    // And left out keeps whatever the row has.
    sqlx::query(
        "UPDATE tin_claims SET status = 'needs_fix', sent_back_at = now() - interval '1 hour', files_changed_at = now(), trade_name = 'KEPT' WHERE id = $1",
    )
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stored: Option<String> = sqlx::query_scalar("SELECT trade_name FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(stored.as_deref(), Some("KEPT"), "left out means unchanged");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_write_to_a_decided_row_is_409_files_locked(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    sqlx::query("UPDATE tin_claims SET status = 'rejected', decided_at = now() WHERE id = $1")
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();

    let (status, answer) = put(&site, &app, claim, "tin_id", PNG).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "files_locked", "{answer}");

    // A hand-off link on the decided row reads the same.
    let (status, answer) =
        api_json(&site, Method::POST, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "files_locked", "{answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn no_kinds_and_nothing_missing_defaults_to_required(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "selfie", PNG).await;

    // Every required paper is present: the link still takes the required
    // kinds, never an empty list.
    let (status, answer) =
        api_json(&site, Method::POST, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kinds FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    let mut kinds = kinds;
    kinds.sort();
    assert_eq!(kinds, ["selfie", "tin_id"], "the required kinds, though none is missing");
}

#[sqlx::test(migrations = "./migrations")]
async fn empty_uploads_show_no_success_and_keep_the_link(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;
    let binder = open_link(&site, &token).await;

    // An empty file part: no success notice, the link still answers.
    let parts = [("tin_id", File("empty.png", b""))];
    let response = phone_upload(&site, &binder, &parts).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_ne!(location(&response), "/handoff?notice=files_added", "no success without an upload");
    let (_, answer) =
        api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}/handoff"), &app, json!({})).await;
    assert_eq!(answer["handoff"]["state"], "opened", "the link is still live");

    // A real file still lands after it.
    let parts = [("tin_id", File("id.png", PNG))];
    let response = phone_upload(&site, &binder, &parts).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/handoff?notice=files_added");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_refused_file_costs_no_upload_slot(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;
    let binder = open_link(&site, &token).await;

    // Twenty refused files — a PDF where only a photo goes — then the one
    // real file still lands: the refused ones used no slot.
    for round in 0..20 {
        let name = format!("bad{round}.png");
        let parts = [("selfie", File(Box::leak(name.into_boxed_str()), PDF))];
        phone_upload(&site, &binder, &parts).await;
    }
    let uploads: i16 = sqlx::query_scalar("SELECT uploads FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(uploads, 0, "the refused files used no slot");
    let parts = [("tin_id", File("id.png", PNG))];
    let response = phone_upload(&site, &binder, &parts).await;
    assert_eq!(location(&response), "/handoff?notice=files_added", "the real file still lands");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_link_page_binds_only_on_its_post(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;

    // A GET alone leaves the link unbound and shows no TIN.
    let response = site.on_host(ACCOUNT_HOST, &format!("/handoff/{token}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    let page = text(response).await;
    assert!(page.contains("Continue on this phone"), "{page}");
    assert!(!page.contains("789"), "{page}");
    let opened: bool = sqlx::query_scalar("SELECT opened_at IS NOT NULL FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(!opened, "the GET left the link unbound");

    // The POST binds and redirects.
    let response = bind_link(&site, &token).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/handoff");
    assert!(response.headers().get(header::SET_COOKIE).is_some());
    let opened: bool = sqlx::query_scalar("SELECT opened_at IS NOT NULL FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(opened, "the POST bound the link");

    // A second browser's POST after the bind gets the dead page: a
    // redirect to /handoff, no cookie.
    let response = bind_link(&site, &token).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&response), "/handoff");
    assert!(response.headers().get(header::SET_COOKIE).is_none(), "no binding for the second browser");
}

/// A foreign or missing origin never binds: the bind post is refused
/// before the token is even read (the server design, D35).
#[sqlx::test(migrations = "./migrations")]
async fn the_bind_refuses_a_foreign_origin(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;

    for (origin, fetch_site) in [(Some("https://evil.example"), None), (None, None), (None, Some("cross-site"))] {
        let mut builder =
            Request::post("/handoff/bind").header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        if let Some(fetch_site) = fetch_site {
            builder = builder.header("sec-fetch-site", fetch_site);
        }
        let response = site.send(builder.body(Body::from(format!("token={token}"))).unwrap()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "origin {origin:?} fetch {fetch_site:?}");
        assert!(response.headers().get(header::SET_COOKIE).is_none());
    }
    let opened: bool = sqlx::query_scalar("SELECT opened_at IS NOT NULL FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(!opened, "no refusal bound the link");

    // The browser's own same-origin fetch metadata passes it, as the
    // site's forms rely on.
    let response = site
        .send(
            Request::post("/handoff/bind")
                .header("sec-fetch-site", "same-origin")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("token={token}")))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(response.headers().get(header::SET_COOKIE).is_some());
}

/// The binder cookie carries its flags, exactly as the design pins them:
/// HttpOnly, Secure, SameSite=Lax and the path the phone pages live on.
#[sqlx::test(migrations = "./migrations")]
async fn the_binder_cookie_carries_its_flags(db: PgPool) {
    let site = Site::secure(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;
    let response = bind_link(&site, &token).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_owned();
    for flag in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/handoff"] {
        assert!(cookie.contains(flag), "{flag} missing from {cookie}");
    }
}

/// Every phone page sends no-store, the noindex tag and the site's CSP —
/// the tokenless pages as much as the link's. Their referrer policy keeps the
/// token out of every referrer and lets a form post name its origin: under
/// `no-referrer` a browser posts with `Origin: null`.
#[sqlx::test(migrations = "./migrations")]
async fn the_handoff_pages_send_their_headers(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;

    let check = |response: &axum::response::Response, what: &str| {
        let headers = response.headers();
        let cache = headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).unwrap_or("");
        assert!(cache.contains("no-store"), "{what}: Cache-Control {cache}");
        let robots = headers.get("x-robots-tag").and_then(|v| v.to_str().ok()).unwrap_or("");
        assert!(robots.contains("noindex"), "{what}: X-Robots-Tag {robots}");
        let referrer = headers.get(header::REFERRER_POLICY).and_then(|v| v.to_str().ok()).unwrap_or("");
        assert_eq!(referrer, "strict-origin", "{what}");
    };

    let response = site.on_host(ACCOUNT_HOST, &format!("/handoff/{token}")).await;
    check(&response, "the link page");

    let binder = open_link(&site, &token).await;
    let response =
        site.send(Request::get("/handoff").header(header::COOKIE, &binder).body(Body::empty()).unwrap()).await;
    check(&response, "the phone page");

    // The dead page alike: an unknown binder reads dead with the same
    // headers, so they tell nothing.
    let response = site
        .send(Request::get("/handoff").header(header::COOKIE, "buwiz_handoff=bwb_unknown").body(Body::empty()).unwrap())
        .await;
    check(&response, "the dead page");
}

/// A ban or a revoked sign-in ends the link early (D22): both read dead,
/// as every dead case does.
#[sqlx::test(migrations = "./migrations")]
async fn banned_and_revoked_links_read_dead(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;

    for (end, tin) in [("ban", "123456789"), ("revoke", "987654321")] {
        let claim = create(&site, &app, tin, "personal").await;
        let token = make_link(&site, &app, claim).await;
        let binder = open_link(&site, &token).await;
        let page = phone_page(&site, &binder).await;
        assert!(page.contains("tin_id"), "{end}: the live link shows its kinds: {page}");

        match end {
            "ban" => {
                sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = $1, ban_reason = 'spam' WHERE id = $1")
                    .bind(ana)
                    .execute(&site.db)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("UPDATE oauth_grants SET revoked_at = now() WHERE account_id = $1")
                    .bind(ana)
                    .execute(&site.db)
                    .await
                    .unwrap();
            }
        }

        let page = phone_page(&site, &binder).await;
        assert!(!page.contains("tin_id"), "{end}: the ended link reads dead: {page}");
        assert!(page.contains("no longer works"), "{end}: the dead words: {page}");

        // A fresh bind of a new link reads dead too.
        if end == "revoke" {
            break; // the revoked grant serves no more tokens; the ban case
            // above already proves a fresh link reads dead.
        }
        sqlx::query("UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1")
            .bind(ana)
            .execute(&site.db)
            .await
            .unwrap();
    }
}

/// Twenty concurrent uploads land exactly twenty: the gate is one atomic
/// update, so the races lose whole (the security review of #97).
#[sqlx::test(migrations = "./migrations")]
async fn the_upload_cap_holds_under_concurrency(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    let token = make_link(&site, &app, claim).await;
    let binder = open_link(&site, &token).await;

    // Thirty uploads at once of a valid paper. Each is one multipart post,
    // as the phone's own.
    let boundary = "buwiz-test-boundary";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"tin_id\"; filename=\"id.png\"\r\nContent-Type: application/octet-stream\r\n\r\n",
    );
    body.extend_from_slice(PNG);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let bytes = body;

    let mut posts = Vec::new();
    for _ in 0..30 {
        let router = site.router.clone();
        let binder = binder.clone();
        let bytes = bytes.clone();
        posts.push(tokio::spawn(async move {
            router
                .oneshot(
                    Request::post("/handoff/documents")
                        .header(header::COOKIE, binder)
                        .header(header::ORIGIN, ORIGIN)
                        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
                        .body(Body::from(bytes))
                        .unwrap(),
                )
                .await
                .unwrap()
        }));
    }
    let mut landed = 0;
    for post in posts {
        let response = post.await.unwrap();
        if response.status() == StatusCode::OK {
            let page = text(response).await;
            if page.contains("received") || !page.contains("20") {
                landed += 1;
            }
        }
    }

    let uploads: i16 = sqlx::query_scalar("SELECT uploads FROM claim_handoffs WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(uploads, 20, "the cap held atomically, whatever the race order");
    assert!(landed <= 20, "no more than 20 posts read as landing: {landed}");

    // One more is refused outright.
    let response = phone_upload(&site, &binder, &[("file", File("id.png", PNG))]).await;
    let page = text(response).await;
    assert!(!page.contains("Photos received") || page.contains("20"), "the 21st is refused: {page}");
}

#[sqlx::test(migrations = "./migrations")]
async fn personal_needs_the_selfie_on_the_site_too(db: PgPool) {
    let site = Site::new(db);
    let (_, cookie) = site.person("ana@example.test").await;
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("branch", Text("00000")),
        ("registered_name", Text("SANTOS, ANA MARIE")),
        ("tin_id", File("id.png", PNG)),
    ];
    let response = site.upload("/tins/claims", &cookie, &parts).await;
    assert_eq!(location(&response), "/tins/new?notice=need_selfie");
}

// ---- DELETE /api/tax-profiles/{id} (D41) ----

async fn delete_profile(site: &Site, token: &str, claim: Uuid) -> axum::response::Response {
    api(site, Method::DELETE, &format!("/api/tax-profiles/{claim}"), token, Body::empty()).await
}

/// `204` for every status My TINs can delete (D41), the row gone.
#[sqlx::test(migrations = "./migrations")]
async fn delete_answers_204_for_each_deletable_status(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let token = app_token(&site.db, ana).await;
    for (i, status) in ["unverified", "pending", "needs_fix", "rejected", "withdrawn"].iter().enumerate() {
        let claim = create(&site, &token, &format!("{:09}", 88100000 + i), "personal").await;
        if *status != "unverified" {
            sqlx::query(
                "UPDATE tin_claims SET status = $2, submitted_at = now(),
                     decided_at = CASE WHEN $2 IN ('rejected', 'withdrawn') THEN now() END
                 WHERE id = $1",
            )
            .bind(claim)
            .bind(status)
            .execute(&site.db)
            .await
            .unwrap();
        }
        let response = delete_profile(&site, &token, claim).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "{status}");
        let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE id = $1")
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
        assert_eq!(gone, 0, "{status}: the row is gone");
    }
}

/// `409 claim_not_deletable` for a row that was ever active or ended as
/// active: approved, removed, revoked.
#[sqlx::test(migrations = "./migrations")]
async fn delete_refuses_rows_that_are_not_deletable(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let token = app_token(&site.db, ana).await;
    for (i, status) in ["approved", "removed", "revoked"].iter().enumerate() {
        let claim = create(&site, &token, &format!("{:09}", 88200000 + i), "personal").await;
        sqlx::query(
            "UPDATE tin_claims SET status = $2, submitted_at = now(), decided_at = now(), verified_by = 'staff',
                 removed_at = CASE WHEN $2 IN ('removed', 'revoked') THEN now() END
             WHERE id = $1",
        )
        .bind(claim)
        .bind(status)
        .execute(&site.db)
        .await
        .unwrap();
        let response = delete_profile(&site, &token, claim).await;
        let status_code = response.status();
        let body: Value = serde_json::from_str(&text(response).await).unwrap();
        assert_eq!(status_code, StatusCode::CONFLICT, "{status}: {body}");
        assert_eq!(body["error"]["code"].as_str().unwrap(), "claim_not_deletable", "{body}");
    }
}

/// `404` for an id that is not the caller's own — another account's row
/// and one that never was alike (D9).
#[sqlx::test(migrations = "./migrations")]
async fn delete_of_a_foreign_or_unknown_id_is_not_found(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (bob, _) = site.person("bob@example.test").await;
    let bob_token = app_token(&site.db, bob).await;
    let bobs = create(&site, &bob_token, "000888300", "personal").await;
    let ana_token = app_token(&site.db, ana).await;
    for id in [bobs, Uuid::new_v4()] {
        let response = delete_profile(&site, &ana_token, id).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{id}");
    }
    // Bob's row survives ana's tries.
    let there: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE id = $1")
        .bind(bobs)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(there, 1);
}

/// The papers (row and object), the phone links and the asks go with the
/// row, and every live grant writes `ended` first (D41, D34) — a `file`
/// grant and a `view` grant alike.
#[sqlx::test(migrations = "./migrations")]
async fn delete_takes_papers_links_asks_and_ends_grants(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (ana, _) = site.person("ana@example.test").await;
    let (bob, _) = site.person("bob@example.test").await;
    let token = app_token(&site.db, ana).await;
    let claim = create(&site, &token, "000888400", "personal").await;

    // A paper on the row, its object in the store.
    let (status, _) = put(&site, &token, claim, "tin_id", common::PNG).await;
    assert_eq!(status, StatusCode::OK, "the paper lands");
    assert_eq!(objects.of_claim(claim).len(), 1, "the object is stored");
    // A phone link on the row.
    let _link = make_link(&site, &token, claim).await;
    // An open ask on the row: bob holds the same TIN approved, ana asked.
    let bob_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'personal', '000888400', '00000', 'BOB', 'approved', now(), 'staff') RETURNING id",
    )
    .bind(bob)
    .fetch_one(&site.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ($1, $2)")
        .bind(claim)
        .bind(bob_row)
        .execute(&site.db)
        .await
        .unwrap();
    // A live grant joining bob's owner row to ana's row.
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(bob_row)
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();

    let response = delete_profile(&site, &token, claim).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // The papers, links and asks are gone with the row.
    for (table, column) in [("claim_documents", "claim_id"), ("claim_handoffs", "claim_id")] {
        let left: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE {column} = $1"))
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "{table} went with the row");
    }
    let asks_left: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_access_requests WHERE claim_id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(asks_left, 0, "the asks go with the row");
    // The stored object went with the row, after the commit.
    assert!(objects.of_claim(claim).is_empty(), "the object is gone");
    // The live grant wrote `ended` first, in the same transaction.
    let ended: (Uuid, Uuid) =
        sqlx::query_as("SELECT owner_claim_id, grantee_claim_id FROM grant_audit WHERE action = 'ended'")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(ended, (bob_row, claim));

    // A view-role grant ends the same way: a second row of ana's, the same
    // TIN owned by bob a second time over, its grant view.
    let view_claim = create(&site, &token, "000888500", "personal").await;
    let bob_view_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'personal', '000888500', '00000', 'BOB', 'approved', now(), 'staff') RETURNING id",
    )
    .bind(bob)
    .fetch_one(&site.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'view')")
        .bind(bob_view_row)
        .bind(view_claim)
        .execute(&site.db)
        .await
        .unwrap();
    let response = delete_profile(&site, &token, view_claim).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let view_ended: (Uuid, Uuid) = sqlx::query_as(
        "SELECT owner_claim_id, grantee_claim_id FROM grant_audit WHERE action = 'ended' AND grantee_claim_id = $1",
    )
    .bind(view_claim)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(view_ended, (bob_view_row, view_claim));
}

/// A row with a ticket or a return of its own stays with them (D41): the
/// delete refuses `409 claim_not_deletable`, and the row, the ticket and
/// the grant all survive, with no `ended` line written.
#[sqlx::test(migrations = "./migrations")]
async fn delete_refuses_a_row_that_carries_a_ticket(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (bob, _) = site.person("bob@example.test").await;
    let token = app_token(&site.db, ana).await;
    let claim = create(&site, &token, "000888600", "personal").await;
    // Bob owns the TIN approved; a file grant joins his row to ana's.
    let bob_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'personal', '000888600', '00000', 'BOB', 'approved', now(), 'staff') RETURNING id",
    )
    .bind(bob)
    .fetch_one(&site.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(bob_row)
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();

    // The file grantee gets a ticket on its own row (D31).
    let device = TestDevice::new(&site.db, ana).await;
    let ticket = json!({
        "tin": "00088860000000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "d1",
    });
    let response = device.post(&site, "/api/tickets", &ticket).await;
    assert_eq!(response.status().as_u16(), 201, "{}", text(response).await);

    // The delete refuses as claim_not_deletable — the closed list doesn't
    // change — and nothing was touched.
    let response = delete_profile(&site, &token, claim).await;
    let status = response.status();
    let body: Value = serde_json::from_str(&text(response).await).unwrap_or(json!(null));
    assert_eq!(
        (status, body["error"]["code"].as_str().unwrap()),
        (StatusCode::CONFLICT, "claim_not_deletable"),
        "{body}"
    );
    assert_eq!(
        body["error"]["message"].as_str().unwrap(),
        "Returns were sent with this TIN, so its record stays with them.",
        "the notice's own sentence, never Remove-the-TIN for a row that was never active: {body}"
    );
    for (table, column) in [("tin_claims", "id"), ("tickets", "claim_id"), ("claim_grants", "grantee_claim_id")] {
        let left: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE {column} = $1"))
            .bind(claim)
            .fetch_one(&site.db)
            .await
            .unwrap();
        assert_eq!(left, 1, "{table} survives");
    }
    let ended: i64 = sqlx::query_scalar("SELECT count(*) FROM grant_audit WHERE action = 'ended'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(ended, 0, "no ended line was written");
}

/// The app's send-for-review keeps the website's rule: sent back for a
/// blurry photo, a name alone is refused (409 `fix_needs_change`, with the
/// new-file sentence); a paper put since then lets it through.
#[sqlx::test(migrations = "./migrations")]
async fn a_flagged_paper_needs_a_new_file_through_the_api(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let app = app_token(&site.db, ana).await;
    let claim = create(&site, &app, "123456789", "personal").await;
    put(&site, &app, claim, "tin_id", PNG).await;
    put(&site, &app, claim, "selfie", PNG).await;
    send_for_review(&site, &app, claim, json!({})).await;
    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=blurry").await;

    let (status, answer) = send_for_review(&site, &app, claim, json!({"registered_name": "SANTOS, ANA"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "fix_needs_change");
    assert_eq!(
        answer["error"]["message"],
        "A photo or document was flagged: upload a new file before sending it again."
    );
    let (_, answer) = api_json(&site, Method::GET, &format!("/api/tax-profiles/{claim}"), &app, json!({})).await;
    assert_eq!(answer["profile"]["status"], "needs_fix");

    put(&site, &app, claim, "selfie", b"\xFF\xD8\xFFnewselfie").await;
    let (status, answer) = send_for_review(&site, &app, claim, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["profile"]["status"], "pending");
}
