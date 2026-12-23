//! The new-device mail of a sign-in by emailed code in an app
//! (`POST /auth/email/verify`; docs/accounts.md, "The new-device mail"): an
//! account that was there before is mailed when an install it does not know
//! signs in. The browser's ways to sign in an app are in
//! tests/app_authorize.rs. Each test gets its own database from
//! `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buwiz_cloud::base::crypto;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ANA: &str = "ana@example.test";
const PHONE: &str = "install-phone-0001";
const LAPTOP: &str = "install-laptop-0002";

/// A post of the app's: the status and the JSON answer.
async fn post(site: &Site, path: &str, body: &Value) -> (u16, Value) {
    let request = Request::post(path)
        .header(header::HOST, "api.localhost:3008")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text(response).await).unwrap())
}

/// Starts a sign-in of `email`, with what the app says of its install: the
/// body that finishes it, with the code mailed last.
async fn start(site: &Site, email: &str, from: Value) -> Value {
    let secret = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let mut asked = json!({
        "client_id": "buwiz-desktop",
        "email": email,
        "intent": "sign_in",
        "secret_hash": URL_SAFE_NO_PAD.encode(Sha256::digest(secret.as_bytes())),
    });
    asked.as_object_mut().unwrap().extend(from.as_object().unwrap().clone());
    let (status, started) = post(site, "/auth/email/start", &asked).await;
    assert_eq!(status, 200, "{started}");
    let code = site.state.mailer.app_sign_in_mails().last().map(|mail| mail.code.clone());
    json!({ "request_id": started["request_id"], "secret": secret, "code": code })
}

/// Finishes a started sign-in and waits for its new-device check: the app's
/// access token.
async fn finish(site: &Site, started: &Value) -> String {
    let checks = site.state.mailer.new_device_checks();
    let (status, tokens) = post(site, "/auth/email/verify", started).await;
    assert_eq!(status, 200, "{tokens}");
    // The mail goes on its own task after the answer.
    for _ in 0..100 {
        if site.state.mailer.new_device_checks() > checks {
            return tokens["access_token"].as_str().unwrap().to_owned();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the new-device check never finished");
}

/// The whole sign-in of `email` from `install` on `platform`.
async fn sign_in(site: &Site, email: &str, install: &str, platform: &str) -> String {
    let started = start(site, email, json!({ "install_id": install, "platform": platform })).await;
    finish(site, &started).await
}

/// The new-device mails so far: to whom, about what.
fn mails(site: &Site) -> Vec<(String, String)> {
    site.state.mailer.new_device_mails().into_iter().map(|mail| (mail.to, mail.subject)).collect()
}

fn mail_to(email: &str, device: &str) -> (String, String) {
    (email.to_owned(), format!("New device signed in: {device}"))
}

async fn newest_grant(db: &PgPool, account: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM oauth_grants WHERE account_id = $1 ORDER BY created_at DESC LIMIT 1")
        .bind(account)
        .fetch_one(db)
        .await
        .unwrap()
}

/// An app registers its device only when it first needs to, so an install
/// is known by its last sign-in too, also after the app signed itself out.
#[sqlx::test(migrations = "./migrations")]
async fn a_new_install_is_mailed_and_a_known_one_is_not(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    sign_in(&site, ANA, PHONE, "ios").await;
    let mailed = vec![mail_to(ANA, "Buwiz Forms on iPhone")];
    assert_eq!(mails(&site), mailed);
    let again = sign_in(&site, ANA, PHONE, "ios").await;
    assert_eq!(mails(&site), mailed, "the same phone");

    let out = Request::post("/api/auth/logout")
        .header(header::AUTHORIZATION, format!("Bearer {again}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(site.send(out).await.status(), StatusCode::OK);
    sign_in(&site, ANA, PHONE, "ios").await;
    assert_eq!(mails(&site), mailed, "the same phone, signed out in between");

    // Another product's sign-in on the laptop does not make this app's known.
    sqlx::query(
        "INSERT INTO oauth_grants (account_id, client_id, scope, install_id)
         SELECT id, 'buwiz-books', 'books', $2 FROM accounts WHERE email = $1",
    )
    .bind(ANA)
    .bind(LAPTOP)
    .execute(&site.db)
    .await
    .unwrap();
    sign_in(&site, ANA, LAPTOP, "macos").await;
    assert_eq!(mails(&site), [mail_to(ANA, "Buwiz Forms on iPhone"), mail_to(ANA, "Buwiz Forms on Mac")]);
    let devices: i64 = sqlx::query_scalar("SELECT count(*) FROM devices").fetch_one(&site.db).await.unwrap();
    assert_eq!(devices, 0, "none of them registered a device");
}

/// The sign-in that makes an account is no news to its owner, and its phone
/// is known from then on. The next device is new.
#[sqlx::test(migrations = "./migrations")]
async fn an_account_the_sign_in_makes_is_not_mailed(db: PgPool) {
    let site = Site::with_mailbox(db);
    for _ in 0..2 {
        sign_in(&site, "new@example.test", PHONE, "android").await;
        assert!(mails(&site).is_empty(), "{:?}", mails(&site));
    }
    sign_in(&site, "new@example.test", LAPTOP, "windows").await;
    assert_eq!(mails(&site), [mail_to("new@example.test", "Buwiz Forms on Windows")]);
}

/// A sign-in without a device that the owner logs out in My devices, or
/// staff on the account's page, is as a removed device: if its install
/// comes back, it is mailed as new.
#[sqlx::test(migrations = "./migrations")]
async fn an_install_logged_out_by_the_owner_or_staff_is_new_again(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (ana, cookie) = site.person(ANA).await;
    let (_, staff) = site.staff_with_role("boss@example.test", "admin").await;
    sign_in(&site, ANA, PHONE, "ios").await;
    assert_eq!(mails(&site).len(), 1);

    let grant = newest_grant(&site.db, ana).await;
    let out = site.post(&format!("/apps/{grant}/sign-out"), &cookie, "").await;
    assert_eq!(location(&out), "/tins?notice=app_signed_out");
    sign_in(&site, ANA, PHONE, "ios").await;
    assert_eq!(mails(&site).len(), 2);

    let grant = newest_grant(&site.db, ana).await;
    let out = site.post(&format!("/staff/users/{ana}/apps/{grant}/sign-out"), &staff, "reason=Lost+phone").await;
    assert!(location(&out).contains("notice=app_signed_out"), "{}", location(&out));
    sign_in(&site, ANA, PHONE, "ios").await;
    assert_eq!(mails(&site).len(), 3);
}

/// No mail for an app that names no install (it cannot be told apart), nor
/// to a practice account, whose address may be nobody's.
#[sqlx::test(migrations = "./migrations")]
async fn no_mail_without_an_install_or_to_a_practice_account(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let started = start(&site, ANA, json!({ "platform": "ios" })).await;
    assert_eq!(post(&site, "/auth/email/verify", &started).await.0, 200);
    assert_eq!(site.state.mailer.new_device_checks(), 0);

    let (boss, _) = site.staff_with_role("boss@example.test", "admin").await;
    let (reviewer, _) = site.person("reviewer@example.test").await;
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = $2, fixed_code_set_by = $3, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(reviewer)
    .bind(crypto::hash("reviewer@example.test:481516"))
    .bind(boss)
    .execute(&site.db)
    .await
    .unwrap();
    let mut started = start(&site, "reviewer@example.test", json!({ "install_id": PHONE, "platform": "ios" })).await;
    started["code"] = json!("481516");
    finish(&site, &started).await;
    assert!(mails(&site).is_empty(), "{:?}", mails(&site));
}

/// The day's new-device mails are counted under a lock (held here), waited
/// for three seconds at most: then the app hears `busy`, nothing is
/// written, and the same code signs in on the next try.
#[sqlx::test(migrations = "./migrations")]
async fn a_sign_in_that_cannot_count_its_mail_is_busy_and_keeps_its_code(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (ana, _) = site.person(ANA).await;
    let started = start(&site, ANA, json!({ "install_id": PHONE, "platform": "ios" })).await;
    let mut holder = site.db.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1, hashtext($2::text))")
        .bind(0x6277_6e64_i32)
        .bind(ana)
        .execute(&mut *holder)
        .await
        .unwrap();
    let begun = std::time::Instant::now();
    let (status, busy) = post(&site, "/auth/email/verify", &started).await;
    assert_eq!((status, busy["error"].as_str()), (503, Some("busy")), "{busy}");
    let waited = begun.elapsed();
    assert!(
        waited >= std::time::Duration::from_millis(2900) && waited < std::time::Duration::from_secs(6),
        "{waited:?}: three seconds for the lock, and a little more for the rest"
    );
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM oauth_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!(grants, 0);
    sqlx::query("SELECT pg_advisory_unlock_all()").execute(&mut *holder).await.unwrap();
    drop(holder);

    finish(&site, &started).await;
    assert_eq!(mails(&site), [mail_to(ANA, "Buwiz Forms on iPhone")]);
}
