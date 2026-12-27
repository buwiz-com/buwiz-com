//! In-app email sign-in (`/auth/email/start`, `/resend`, `/verify` in
//! JSON; [`buwiz_cloud::account::app_sign_in`]): the code is the web's,
//! under the web's limits, and only the device holding the request's
//! secret can use it. Also the caps on codes to every address together.
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buwiz_cloud::base::crypto;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ANA: &str = "ana@example.test";
/// The Buwiz Forms app's client id on every platform.
const CLIENT: &str = "buwiz-desktop";
/// A token the fake Turnstile accepts from the app-check page's widget.
const GOOD_TOKEN: &str = "an-app";
/// A token it accepts from the sign-in form's widget.
const WEB_TOKEN: &str = "a-person";
/// A token it accepts from the app-check widget on another host.
const OTHER_HOST_TOKEN: &str = "elsewhere";

/// A fake Turnstile, with the site's secret: [`GOOD_TOKEN`] passes as the
/// app check on the test site's host, [`WEB_TOKEN`] as the sign-in form,
/// [`OTHER_HOST_TOKEN`] as the app check on another host. Its URL.
async fn turnstile() -> String {
    turnstile_counted().await.0
}

/// [`turnstile`], with how many times it was asked. Its answers for tokens
/// `web-no-hostname`, `web-no-action`, `app-no-hostname` and
/// `app-no-action` pass, without that field.
async fn turnstile_counted() -> (String, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let verify = move |Json(asked): Json<Value>| {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let (action, hostname) = match asked["response"].as_str() {
                Some(GOOD_TOKEN) => (Some("app-check"), Some("localhost")),
                Some(WEB_TOKEN) => (Some("sign-in"), Some("localhost")),
                Some(OTHER_HOST_TOKEN) => (Some("app-check"), Some("evil.example.test")),
                Some("web-no-hostname") => (Some("sign-in"), None),
                Some("web-no-action") => (None, Some("localhost")),
                Some("app-no-hostname") => (Some("app-check"), None),
                Some("app-no-action") => (None, Some("localhost")),
                _ => return Json(json!({ "success": false })),
            };
            let mut answer = json!({ "success": asked["secret"] == TURNSTILE_SECRET_KEY });
            if let Some(action) = action {
                answer["action"] = json!(action);
            }
            if let Some(hostname) = hostname {
                answer["hostname"] = json!(hostname);
            }
            Json(answer)
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().route("/siteverify", post(verify))).await.unwrap() });
    (url, calls)
}

/// A secret as the app makes one, and the hash it sends at the start.
fn secret() -> (String, String) {
    let secret = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(secret.as_bytes()));
    (secret, hash)
}

/// The API host, where the apps post (`api.buwiz.com` in production).
const API_HOST: &str = "api.localhost:3008";

async fn post_json(site: &Site, path: &str, body: &Value) -> Response {
    post_json_to(site, API_HOST, path, body).await
}

async fn post_json_to(site: &Site, host: &str, path: &str, body: &Value) -> Response {
    let request = Request::post(path)
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    site.send(request).await
}

/// The status and JSON of an answer.
async fn read(response: Response) -> (u16, Value) {
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text(response).await).unwrap())
}

/// A started request: its id and secret.
struct Started {
    id: String,
    secret: String,
}

async fn start_with(site: &Site, email: &str, extra: Value) -> (u16, Value, String) {
    let (secret, hash) = secret();
    let mut body = json!({ "client_id": CLIENT, "email": email, "intent": "sign_in", "secret_hash": hash });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    let (status, answer) = read(post_json(site, "/auth/email/start", &body).await).await;
    (status, answer, secret)
}

async fn start(site: &Site, email: &str) -> Started {
    let (status, answer, secret) = start_with(site, email, json!({})).await;
    assert_eq!(status, 200, "{answer}");
    Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret }
}

async fn verify(site: &Site, started: &Started, code: &str) -> (u16, Value) {
    let body = json!({ "request_id": started.id, "secret": started.secret, "code": code });
    read(post_json(site, "/auth/email/verify", &body).await).await
}

async fn resend(site: &Site, started: &Started) -> (u16, Value) {
    let body = json!({ "request_id": started.id, "secret": started.secret });
    read(post_json(site, "/auth/email/resend", &body).await).await
}

/// The newest code mailed to `email` by an app's request.
fn last_code(site: &Site, email: &str) -> String {
    site.state.mailer.app_sign_in_mails().iter().rev().find(|mail| mail.to == email).unwrap().code.clone()
}

/// Lets `seconds` go by for the request's code: it was mailed that much
/// earlier, and ends that much sooner.
async fn pass(site: &Site, started: &Started, seconds: f64) {
    sqlx::query(
        "WITH r AS (UPDATE app_sign_ins SET expires_at = expires_at - make_interval(secs => $2)
                    WHERE id = $1::uuid RETURNING code_id)
         UPDATE email_codes SET created_at = created_at - make_interval(secs => $2),
                                expires_at = expires_at - make_interval(secs => $2)
         WHERE id = (SELECT code_id FROM r)",
    )
    .bind(&started.id)
    .bind(seconds)
    .execute(&site.db)
    .await
    .unwrap();
}

/// The ten minutes of the request's code go by.
async fn expire(site: &Site, started: &Started) {
    pass(site, started, 600.0).await;
}

async fn count(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_code_typed_in_the_app_gives_the_device_flows_tokens(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (status, answer, secret) = start_with(&site, ANA, json!({})).await;
    assert_eq!(status, 200);
    let keys: Vec<&String> = answer.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["code_length", "expires_in", "request_id", "resend_after"]);
    assert_eq!((answer["expires_in"].as_i64(), answer["resend_after"].as_i64()), (Some(600), Some(60)));
    assert_eq!(answer["code_length"], 6);
    let started = Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret };
    // No mail for the web; one for the app.
    assert!(site.state.mailer.sign_in_codes().is_empty());
    let code = last_code(&site, ANA);

    let (status, tokens) = verify(&site, &started, &code).await;
    assert_eq!(status, 200, "{tokens}");
    let keys: Vec<&String> = tokens.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["access_token", "expires_in", "refresh_token", "scope", "token_type"]);
    assert_eq!((tokens["token_type"].as_str(), tokens["scope"].as_str()), (Some("Bearer"), Some("app")));
    assert_eq!(tokens["expires_in"], 900);
    let client: String = sqlx::query_scalar("SELECT client_id FROM oauth_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!(client, CLIENT);

    let me = Request::get("/me")
        .header(header::AUTHORIZATION, format!("Bearer {}", tokens["access_token"].as_str().unwrap()))
        .body(Body::empty())
        .unwrap();
    let (status, me) = read(site.send(me).await).await;
    assert_eq!((status, me["email"].as_str()), (200, Some(ANA)));

    let refresh = Request::post("/oauth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "grant_type=refresh_token&client_id={CLIENT}&refresh_token={}",
            tokens["refresh_token"].as_str().unwrap()
        )))
        .unwrap();
    let (status, refreshed) = read(site.send(refresh).await).await;
    assert_eq!(status, 200, "{refreshed}");
    assert_eq!(refreshed["scope"], "app");

    // The request is spent.
    assert_eq!(verify(&site, &started, &code).await, (400, refused("invalid_request")));
}

/// Checks that `answer` is the refusal of a cap on codes to every address
/// together: that no code can be sent, and when to try again. The seconds
/// it asks to wait.
fn cannot_send(status: u16, answer: Value, when: &str) -> i64 {
    not_mailed(status, answer, &format!("We can't send a code right now. Please try again {when}."))
}

/// The same for the refusal of a network that had its share of the codes.
fn network_full(status: u16, answer: Value, when: &str) -> i64 {
    let message = format!(
        "Too many codes were asked for from your network. Please try again {when}, or use another internet connection."
    );
    not_mailed(status, answer, &message)
}

fn not_mailed(status: u16, mut answer: Value, message: &str) -> i64 {
    let wait = answer.as_object_mut().unwrap().remove("retry_after").and_then(|wait| wait.as_i64());
    assert_eq!((status, answer), (503, json!({ "error": "mail_failed", "message": message })));
    wait.unwrap()
}

/// `{"error": code}` with the message of that code, for comparing whole
/// answers.
fn refused(code: &str) -> Value {
    let message = match code {
        "invalid_request" => "This sign-in request is not valid any more. Start again.",
        "code_expired" => "This code expired. Ask for a new one.",
        "too_many_attempts" => "That code was tried too many times. Ask for a new one.",
        other => panic!("{other}"),
    };
    json!({ "error": code, "message": message })
}

#[sqlx::test(migrations = "./migrations")]
async fn a_new_address_gets_an_account_and_the_same_answer_as_a_known_one(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let (_, mut known, _) = start_with(&site, ANA, json!({})).await;
    let (_, mut unknown, _) = start_with(&site, "new@example.test", json!({ "intent": "create" })).await;
    for answer in [&mut known, &mut unknown] {
        answer.as_object_mut().unwrap().remove("request_id");
    }
    assert_eq!(known, unknown);

    let started = start(&site, "new@example.test").await;
    let (status, _) = verify(&site, &started, &last_code(&site, "new@example.test")).await;
    assert_eq!(status, 200);
    assert_eq!(count(&site.db, "SELECT count(*) FROM accounts WHERE email = 'new@example.test'").await, 1);
    // The create wording, for the address that asked to create.
    let mails = site.state.mailer.app_sign_in_mails();
    assert!(mails[1].text.contains("to create your Buwiz account"), "{}", mails[1].text);
    assert!(mails[0].text.contains("to sign in"), "{}", mails[0].text);
}

#[sqlx::test(migrations = "./migrations")]
async fn only_the_right_secret_and_code_before_the_expiry_sign_in(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let code = last_code(&site, ANA);
    let wrong_code = if code == "000000" { "111111" } else { "000000" };

    // Another secret, or an unknown request.
    let other = Started { id: started.id.clone(), secret: secret().0 };
    assert_eq!(verify(&site, &other, &code).await, (400, refused("invalid_request")));
    let unknown = Started { id: Uuid::new_v4().to_string(), secret: started.secret.clone() };
    assert_eq!(verify(&site, &unknown, &code).await, (400, refused("invalid_request")));

    // Wrong codes count down, then the code is dead.
    for left in (1..=4).rev() {
        let (status, answer) = verify(&site, &started, wrong_code).await;
        assert_eq!(
            (status, answer["error"].as_str(), answer["attempts_left"].as_i64()),
            (400, Some("invalid_code"), Some(left))
        );
    }
    assert_eq!(verify(&site, &started, wrong_code).await, (400, refused("too_many_attempts")));
    assert_eq!(verify(&site, &started, &code).await, (400, refused("too_many_attempts")));

    // Expired.
    let later = start(&site, "bea@example.test").await;
    sqlx::query("UPDATE app_sign_ins SET expires_at = now() - interval '1 second' WHERE id = $1::uuid")
        .bind(&later.id)
        .execute(&site.db)
        .await
        .unwrap();
    assert_eq!(verify(&site, &later, &last_code(&site, "bea@example.test")).await, (400, refused("code_expired")));
    assert_eq!(count(&site.db, "SELECT count(*) FROM oauth_grants").await, 0);
}

/// Reads a refusal that asks to wait for the rest of the minute after a
/// code.
fn wait_a_minute((status, answer): (u16, Value), error: &str) {
    assert_eq!((status, answer["error"].as_str()), (429, Some(error)), "{answer}");
    assert!((50..=60).contains(&answer["retry_after"].as_i64().unwrap()), "{answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_code_works_for_ten_minutes(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (early, late) = (start(&site, ANA).await, start(&site, "bea@example.test").await);
    pass(&site, &early, 590.0).await;
    assert_eq!(verify(&site, &early, &last_code(&site, ANA)).await.0, 200);
    expire(&site, &late).await;
    assert_eq!(verify(&site, &late, &last_code(&site, "bea@example.test")).await, (400, refused("code_expired")));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_resend_waits_a_minute_and_then_only_the_newest_code_works(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let first = last_code(&site, ANA);
    wait_a_minute(resend(&site, &started).await, "too_many_requests");
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 1);

    // The wrong secret cannot resend.
    pass(&site, &started, 60.0).await;
    let other = Started { id: started.id.clone(), secret: secret().0 };
    assert_eq!(resend(&site, &other).await, (400, refused("invalid_request")));

    // Of two at once, one mails a code.
    let (one, two) = tokio::join!(resend(&site, &started), resend(&site, &started));
    let ((status, answer), held) = if one.0 == 200 { (one, two) } else { (two, one) };
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["request_id"], started.id.as_str());
    assert_eq!((answer["expires_in"].as_i64(), answer["resend_after"].as_i64()), (Some(600), Some(60)));
    wait_a_minute(held, "too_many_requests");
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 2);
    let second = last_code(&site, ANA);
    // The ten minutes started again.
    let left = count(
        &site.db,
        &format!("SELECT extract(epoch FROM expires_at - now())::bigint FROM app_sign_ins WHERE id = '{}'", started.id),
    )
    .await;
    assert!((590..=600).contains(&left), "{left}");
    if first != second {
        let (status, answer) = verify(&site, &started, &first).await;
        assert_eq!((status, answer["error"].as_str()), (400, Some("invalid_code")));
    }
    assert_eq!(verify(&site, &started, &second).await.0, 200);
}

/// While the last code works, a resend that cannot be mailed costs nothing:
/// `code_already_sent`, at which the app stays on its code page, and that
/// code signs in.
#[sqlx::test(migrations = "./migrations")]
async fn a_resend_that_cannot_be_mailed_leaves_the_last_code_working(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let code = last_code(&site, ANA);
    pass(&site, &started, 60.0).await;

    // The mail service fails.
    site.state.mailer.fail_app_codes(true);
    let (status, answer) = resend(&site, &started).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("code_already_sent")), "{answer}");
    assert_eq!(answer["retry_after"], 60);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes").await, 1, "the new code is taken back");
    site.state.mailer.fail_app_codes(false);

    // A cap is reached: the wait is the cap's.
    unchecked(&site.db, 20, "20 minutes").await;
    let (status, answer) = resend(&site, &started).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("code_already_sent")), "{answer}");
    let wait = answer["retry_after"].as_i64().unwrap();
    assert!((2300..=2400).contains(&wait), "{wait}");
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes WHERE email NOT LIKE 'filler%'").await, 1);

    assert_eq!(verify(&site, &started, &code).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_request_is_resent_for_an_hour_only(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    expire(&site, &started).await;
    sqlx::query("UPDATE app_sign_ins SET created_at = now() - interval '61 minutes' WHERE id = $1::uuid")
        .bind(&started.id)
        .execute(&site.db)
        .await
        .unwrap();
    assert_eq!(resend(&site, &started).await, (400, refused("invalid_request")));
}

/// A start for `email` from the install `install`: its status, answer and
/// the request.
async fn start_from(site: &Site, email: &str, install: &str) -> (u16, Value, Started) {
    let (status, answer, secret) = start_with(site, email, json!({ "install_id": install })).await;
    let id = answer["request_id"].as_str().unwrap_or_default().to_owned();
    (status, answer, Started { id, secret })
}

const PHONE: &str = "install-phone-0001";
const LAPTOP: &str = "install-laptop-0002";

#[sqlx::test(migrations = "./migrations")]
async fn one_install_gets_a_new_code_a_minute_after_the_last_which_then_ends(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (status, _, first) = start_from(&site, ANA, PHONE).await;
    assert_eq!(status, 200);
    let first_code = last_code(&site, ANA);
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!(answer["message"], "A sign-in code was already sent to this address. Use it, or try again in 1 minute.");
    wait_a_minute((status, answer), "code_already_sent");
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 1, "no second mail");
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 1, "no second request");

    // Another address from the same install is a new mail.
    let (status, _, _) = start_from(&site, "bea@example.test", PHONE).await;
    assert_eq!(status, 200);

    // A minute after it, whoever lost the code page starts again. Of two at
    // once, one gets a code.
    pass(&site, &first, 60.0).await;
    let (one, two) = tokio::join!(start_from(&site, ANA, PHONE), start_from(&site, ANA, PHONE));
    let ((status, answer, again), held) = if one.0 == 200 { (one, two) } else { (two, one) };
    assert_eq!(status, 200, "{answer}");
    wait_a_minute((held.0, held.1), "code_already_sent");
    // The first request has ended, and its code with it.
    assert_ne!(again.id, first.id);
    assert_eq!(verify(&site, &first, &first_code).await, (400, refused("invalid_request")));
    assert_eq!(resend(&site, &first).await, (400, refused("invalid_request")));
    assert_eq!(verify(&site, &again, &last_code(&site, ANA)).await.0, 200);
}

/// A start that is refused ends nothing: here the sixth in the hour.
#[sqlx::test(migrations = "./migrations")]
async fn a_refused_start_leaves_the_last_code_working(db: PgPool) {
    let site = Site::with_mailbox(db);
    let mut asked = Vec::new();
    for n in 0..5 {
        let (status, answer, started) = start_from(&site, ANA, PHONE).await;
        assert_eq!(status, 200, "{n}: {answer}");
        pass(&site, &started, 60.0).await;
        asked.push(started);
    }
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")), "{answer}");
    assert_eq!(verify(&site, &asked[4], &last_code(&site, ANA)).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn another_install_gets_its_own_code_and_both_work(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (_, _, phone) = start_from(&site, ANA, PHONE).await;
    let phone_code = last_code(&site, ANA);
    let (status, _, laptop) = start_from(&site, ANA, LAPTOP).await;
    assert_eq!(status, 200);
    let laptop_code = last_code(&site, ANA);
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 2);
    assert_eq!(verify(&site, &laptop, &laptop_code).await.0, 200);
    assert_eq!(verify(&site, &phone, &phone_code).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn without_an_install_id_only_the_address_limit_holds(db: PgPool) {
    let site = Site::with_config(db, |config| config.sign_in_limits.app_unused_codes_per_hour = 20);
    for n in 0..5 {
        let (status, answer, _) = start_with(&site, ANA, json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")));
    // With installs, the address's five an hour still stop a sixth.
    let site_installs = &site;
    for n in 0..5 {
        let (status, _, _) = start_from(site_installs, "bea@example.test", &format!("install-number-{n:04}")).await;
        assert_eq!(status, 200);
    }
    let (status, answer, _) = start_from(site_installs, "bea@example.test", "install-number-0099").await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")));
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 10);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_code_works_only_with_its_own_request(db: PgPool) {
    let site = Site::with_mailbox(db);
    let first = start(&site, ANA).await;
    let first_code = last_code(&site, ANA);
    let second = start(&site, ANA).await;
    let second_code = last_code(&site, ANA);
    // The first request's digits on the second: wrong, counted there.
    if first_code != second_code {
        let (status, answer) = verify(&site, &second, &first_code).await;
        assert_eq!(
            (status, answer["error"].as_str(), answer["attempts_left"].as_i64()),
            (400, Some("invalid_code"), Some(4))
        );
    }
    // A web code in the app.
    let sent = site.post("/auth/email/start", "", "email=ana%40example.test").await;
    assert_eq!(sent.status(), StatusCode::SEE_OTHER);
    let (_, web_code) = site.state.mailer.sign_in_codes().pop().unwrap();
    if web_code != first_code {
        let (status, answer) = verify(&site, &first, &web_code).await;
        assert_eq!((status, answer["error"].as_str()), (400, Some("invalid_code")));
    }
    // An app code on the web: refused as any wrong code.
    if web_code != second_code {
        let refused =
            site.post("/auth/email/verify", "", &format!("email=ana%40example.test&code={second_code}")).await;
        assert!(location(&refused).contains("notice=code_invalid"), "{}", location(&refused));
    }
    assert_eq!(verify(&site, &first, &first_code).await.0, 200);
    assert_eq!(verify(&site, &second, &second_code).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn bad_install_ids_are_refused(db: PgPool) {
    let site = Site::with_mailbox(db);
    for bad in ["short", "has spaces in it ok", "x!xxxxxxxxxxxxxxxxx"] {
        let (status, answer, _) = start_with(&site, ANA, json!({ "install_id": bad })).await;
        assert_eq!((status, answer["error"].as_str()), (400, Some("bad_install_id")), "{bad}");
    }
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn both_times_are_settings_and_the_mail_says_the_codes(db: PgPool) {
    let site = Site::with_config(db, |config| {
        config.app_sign_in_minutes = 2;
        config.app_sign_in_resend_seconds = 30;
    });
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    assert_eq!(status, 200);
    assert_eq!((answer["expires_in"].as_i64(), answer["resend_after"].as_i64()), (Some(120), Some(30)));
    let mail = site.state.mailer.app_sign_in_mails().pop().unwrap();
    assert!(mail.text.contains("It expires in two minutes"), "{}", mail.text);
    // The web's code still lasts ten minutes.
    site.post("/auth/email/start", "", "email=bea%40example.test").await;
    let left = count(
        &site.db,
        "SELECT extract(epoch FROM expires_at - now())::bigint FROM email_codes WHERE email = 'bea@example.test'",
    )
    .await;
    assert!(left > 590, "{left}");
}

const REVIEWER: &str = "reviewer@example.test";

/// Makes [`REVIEWER`] a test account whose fixed code is 481516.
async fn reviewer(site: &Site) {
    let (boss, _) = site.staff_with_role("boss@example.test", "admin").await;
    let (reviewer, _) = site.person(REVIEWER).await;
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = $2, fixed_code_set_by = $3, fixed_code_set_at = now()
         WHERE id = $1",
    )
    .bind(reviewer)
    .bind(crypto::hash(&format!("{REVIEWER}:481516")))
    .bind(boss)
    .execute(&site.db)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_account_is_mailed_nothing_and_its_fixed_code_works(db: PgPool) {
    let site = Site::with_mailbox(db);
    reviewer(&site).await;
    let (_, _, earlier) = start_from(&site, REVIEWER, PHONE).await;
    // Never held: a new request each time, the earlier one ended.
    let (status, _, started) = start_from(&site, REVIEWER, PHONE).await;
    assert_eq!(status, 200);
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
    assert_eq!(verify(&site, &earlier, "481516").await, (400, refused("invalid_request")));
    assert_eq!(verify(&site, &started, "481516").await.0, 200);
}

/// Nothing is mailed to a test account with a fixed code, so it signs in
/// while the codes to every address together are at their caps, and takes no
/// place in one. Its own limit is 100 an hour.
#[sqlx::test(migrations = "./migrations")]
async fn a_test_account_with_a_fixed_code_signs_in_while_the_caps_are_reached(db: PgPool) {
    let site = Site::with_mailbox(db);
    reviewer(&site).await;
    unchecked(&site.db, 50, "1 minute").await;
    unchecked_unused(&site.db, 10, "1 minute").await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    cannot_send(status, answer, "in 24 hours");

    let started = start(&site, REVIEWER).await;
    assert_eq!(verify(&site, &started, "481516").await.0, 200);
    // Resend too.
    let started = start(&site, REVIEWER).await;
    expire(&site, &started).await;
    assert_eq!(resend(&site, &started).await.0, 200);
    assert_eq!(verify(&site, &started, "481516").await.0, 200);

    // Three codes so far; the sixth and every one up to the hundredth is
    // given, and works.
    let mut last = started;
    for _ in 4..=100 {
        last = start(&site, REVIEWER).await;
    }
    let (status, answer, _) = start_with(&site, REVIEWER, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")));
    assert_eq!(verify(&site, &last, "481516").await.0, 200);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes WHERE NOT mailed").await, 100);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes WHERE mailed").await, 60, "no place taken");
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_account_gets_no_tokens(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (ana, _) = site.person(ANA).await;
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Test' WHERE id = $1")
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    let started = start(&site, ANA).await;
    let (status, answer) = verify(&site, &started, &last_code(&site, ANA)).await;
    assert_eq!(status, 403);
    assert_eq!(answer["error"], "account_banned");
    assert_eq!(answer["message"], buwiz_cloud::oauth::BANNED_MESSAGE);
    assert_eq!(count(&site.db, "SELECT count(*) FROM oauth_grants").await, 0);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_web_and_the_app_share_an_addresss_five_codes_an_hour(db: PgPool) {
    let site = Site::with_mailbox(db);
    for _ in 0..3 {
        let sent = site.post("/auth/email/start", "", "email=ana%40example.test").await;
        assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
    }
    start(&site, ANA).await;
    start(&site, ANA).await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")));
    assert!(answer["retry_after"].as_i64().unwrap() > 0);
    let refused = site.post("/auth/email/start", "", "email=ana%40example.test").await;
    assert!(location(&refused).ends_with("notice=code_too_many"), "{}", location(&refused));
}

#[sqlx::test(migrations = "./migrations")]
async fn only_bir_apps_and_addresses_are_taken(db: PgPool) {
    let site = Site::with_mailbox(db);
    for client in ["buwiz-books", "an-agent"] {
        let (status, answer, _) = start_with(&site, ANA, json!({ "client_id": client })).await;
        assert_eq!((status, answer["error"].as_str()), (400, Some("unknown_client")), "{client}");
    }
    let (status, answer, _) = start_with(&site, "ana", json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (400, Some("invalid_email")));
    let (status, answer, _) = start_with(&site, ANA, json!({ "secret_hash": "short" })).await;
    assert_eq!((status, answer["error"].as_str()), (400, Some("invalid_request")));
    // An odd intent is not an error.
    let (status, _, _) = start_with(&site, ANA, json!({ "intent": "whatever", "attestation": { "a": 1 } })).await;
    assert_eq!(status, 200);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_mail_names_the_device_in_fixed_words_only(db: PgPool) {
    let site = Site::with_mailbox(db);
    let platforms = [
        (json!("ios"), "Buwiz Forms on iPhone"),
        (json!("ipados"), "Buwiz Forms on iPad"),
        (json!("android"), "Buwiz Forms on Android"),
        (json!("macos"), "Buwiz Forms on Mac"),
        (json!("windows"), "Buwiz Forms on Windows"),
        (json!("linux"), "Buwiz Forms on Linux"),
        (json!("<a href=x>Evil phone</a>"), "Buwiz Forms"),
        (json!(42), "Buwiz Forms"),
        (Value::Null, "Buwiz Forms"),
    ];
    for (n, (platform, device)) in platforms.iter().enumerate() {
        let email = format!("person{n}@example.test");
        let extra = if platform.is_null() { json!({}) } else { json!({ "platform": platform }) };
        let (status, _, _) = start_with(&site, &email, extra).await;
        assert_eq!(status, 200);
        let mail = site.state.mailer.app_sign_in_mails().pop().unwrap();
        assert_eq!(mail.subject, format!("{} is your Buwiz Forms sign-in code", mail.code));
        assert!(
            mail.text.contains(&format!(
                "Someone asked to sign in to {device} with this address. If it wasn't you, ignore this mail."
            )),
            "{}",
            mail.text
        );
        assert!(mail.text.contains("Never give this code to anyone"));
        assert!(mail.text.contains(&mail.code) && mail.html.contains(&mail.code));
        for part in [&mail.subject, &mail.text, &mail.html] {
            assert!(!part.contains("Evil") && !part.contains("href=x"), "{part}");
        }
    }
    let stored: Vec<Option<String>> =
        sqlx::query_scalar("SELECT platform FROM app_sign_ins ORDER BY created_at, email")
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(stored.iter().filter(|platform| platform.is_none()).count(), 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_resend_keeps_the_platform(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (_, answer, secret) = start_with(&site, ANA, json!({ "platform": "android", "intent": "create" })).await;
    let started = Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret };
    expire(&site, &started).await;
    assert_eq!(resend(&site, &started).await.0, 200);
    let mails = site.state.mailer.app_sign_in_mails();
    assert_eq!(mails.len(), 2);
    assert!(mails[1].text.contains("in Buwiz Forms on Android to create your Buwiz account"), "{}", mails[1].text);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_code_that_could_not_be_mailed_leaves_nothing_usable(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.state.mailer.fail_app_codes(true);
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")));
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 0);

    site.state.mailer.fail_app_codes(false);
    let started = start(&site, ANA).await;
    expire(&site, &started).await;
    site.state.mailer.fail_app_codes(true);
    assert_eq!(resend(&site, &started).await.0, 503);
    site.state.mailer.fail_app_codes(false);
    assert_eq!(verify(&site, &started, &last_code(&site, ANA)).await, (400, refused("invalid_request")));
}

#[sqlx::test(migrations = "./migrations")]
async fn while_stopping_nothing_starts(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    site.state.stopping.begin();
    for (path, body) in [
        ("/auth/email/start", json!({ "client_id": CLIENT, "email": ANA, "secret_hash": secret().1 })),
        ("/auth/email/resend", json!({ "request_id": started.id, "secret": started.secret })),
        ("/auth/email/verify", json!({ "request_id": started.id, "secret": started.secret, "code": "123456" })),
    ] {
        let response = post_json(&site, path, &body).await;
        assert_eq!(response.headers()[header::RETRY_AFTER], "30");
        let (status, answer) = read(response).await;
        assert_eq!((status, answer["error"].as_str()), (503, Some("restarting")), "{path}");
    }
}

/// Codes given without an app check this long ago that somebody signed in
/// with: they count towards the cap on every code, and not towards the one
/// on the codes nobody used.
async fn unchecked(db: &PgPool, n: i64, ago: &str) {
    filler(db, n, ago, "filler-used", true, "now()").await;
}

/// The same, unused: they count towards both.
async fn unchecked_unused(db: &PgPool, n: i64, ago: &str) {
    filler(db, n, ago, "filler-unused", true, "NULL").await;
}

/// Codes nobody used that came with an app check: they count as the web's.
async fn checked_unused(db: &PgPool, n: i64, ago: &str) {
    filler(db, n, ago, "filler-checked", false, "NULL").await;
}

/// `n` codes an app asked for `ago`, each to an address of its own that
/// starts with `to`.
async fn filler(db: &PgPool, n: i64, ago: &str, to: &str, unchecked: bool, used: &str) {
    sqlx::query(&format!(
        "INSERT INTO email_codes (email, code_hash, expires_at, created_at, purpose, unchecked, consumed_at)
         SELECT '{to}-' || n || '@example.test', decode('00', 'hex'), now(), now() - interval '{ago}', 'app_sign_in',
                $2, {used}
         FROM generate_series(1, $1) n"
    ))
    .bind(n)
    .bind(unchecked)
    .execute(db)
    .await
    .unwrap();
}

async fn unchecked_codes(db: &PgPool) -> i64 {
    count(db, "SELECT count(*) FROM email_codes WHERE unchecked").await
}

#[sqlx::test(migrations = "./migrations")]
async fn requests_without_an_app_check_are_capped_at_twenty_an_hour(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    // Twenty people sign in, so no code stays unused.
    for n in 0..20 {
        let email = format!("person{n}@example.test");
        let started = start(&site, &email).await;
        assert_eq!(verify(&site, &started, &last_code(&site, &email)).await.0, 200, "{n}");
    }
    // Then nobody is sent one, and everybody reads so: with an account and
    // without, the same.
    for email in [ANA, "new@example.test"] {
        let (status, answer, _) = start_with(&site, email, json!({})).await;
        let wait = cannot_send(status, answer, "in an hour");
        assert!((3500..=3600).contains(&wait), "{wait}");
    }
    // Kept in the database, and the refused ones wrote and mailed nothing.
    assert_eq!(unchecked_codes(&site.db).await, 20);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 20);
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 20);
    // Counted for the hourly log line.
    assert_eq!(site.state.sign_in_guard.refusals_this_hour().starts_by_cap, 2);
}

/// Each of the four numbers is a setting: reached, it refuses, and says for
/// how long. A code counts the same whether its address has an account or
/// not, and both are refused.
#[sqlx::test(migrations = "./migrations")]
async fn each_cap_is_a_setting_of_its_own(db: PgPool) {
    let people = Site::with_mailbox(db.clone());
    for n in 0..4 {
        people.person(&format!("known{n}@example.test")).await;
    }
    for (caps, served, when) in [
        ((3, 100, 100, 100), 3, "in an hour"),
        ((100, 3, 100, 100), 3, "in 24 hours"),
        ((100, 100, 2, 100), 2, "in an hour"),
        ((100, 100, 100, 2), 2, "in 24 hours"),
    ] {
        for who in ["known", "new"] {
            for table in ["app_sign_ins", "email_codes"] {
                sqlx::query(&format!("DELETE FROM {table}")).execute(&db).await.unwrap();
            }
            let site = Site::with_config(db.clone(), |config| {
                let limits = &mut config.sign_in_limits;
                (limits.app_codes_per_hour, limits.app_codes_per_day) = (caps.0, caps.1);
                (limits.app_unused_codes_per_hour, limits.app_unused_codes_per_day) = (caps.2, caps.3);
            });
            for n in 0..served {
                let (status, answer, _) = start_with(&site, &format!("{who}{n}@example.test"), json!({})).await;
                assert_eq!(status, 200, "{caps:?} {who}: {answer}");
            }
            for next in ["known", "new"] {
                let (status, answer, _) = start_with(&site, &format!("{next}3@example.test"), json!({})).await;
                cannot_send(status, answer, when);
            }
            assert_eq!(site.state.mailer.app_sign_in_mails().len(), served, "{caps:?} {who}");
        }
    }
}

/// Once somebody signed in, no code their address asked for before counts as
/// unused, the one that ran out before the second was sent included. So
/// people who finish do not fill that cap. A code asked for after that
/// counts again.
#[sqlx::test(migrations = "./migrations")]
async fn a_finished_sign_in_gives_its_places_to_the_next(db: PgPool) {
    let site = Site::with_mailbox(db);
    let first = start(&site, "new0@example.test").await;
    expire(&site, &first).await;
    assert_eq!(resend(&site, &first).await.0, 200);
    for n in 1..9 {
        start(&site, &format!("new{n}@example.test")).await;
    }
    let (status, answer, _) = start_with(&site, "next0@example.test", json!({})).await;
    cannot_send(status, answer, "in an hour");
    assert_eq!(verify(&site, &first, &last_code(&site, "new0@example.test")).await.0, 200);
    // Two places are free: one goes to a new address, the other to the same
    // person once more.
    start(&site, "next0@example.test").await;
    start(&site, "new0@example.test").await;
    let (status, answer, _) = start_with(&site, "next1@example.test", json!({})).await;
    cannot_send(status, answer, "in an hour");
}

/// With both caps reached the longer wait is told, so nobody comes back to
/// the other one.
#[sqlx::test(migrations = "./migrations")]
async fn with_both_caps_reached_the_longer_wait_is_told(db: PgPool) {
    // Every code at its hour's cap, and the unused at their day's.
    let site = Site::with_config(db.clone(), |config| {
        config.sign_in_limits.app_codes_per_hour = 3;
        config.sign_in_limits.app_unused_codes_per_day = 2;
    });
    unchecked(&db, 3, "1 minute").await;
    unchecked_unused(&db, 2, "2 hours").await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    let wait = cannot_send(status, answer, "in 22 hours");
    assert!((22 * 3600 - 100..=22 * 3600).contains(&wait), "{wait}");

    // The other way round.
    sqlx::query("DELETE FROM email_codes").execute(&db).await.unwrap();
    let site = Site::with_config(db.clone(), |config| {
        config.sign_in_limits.app_codes_per_day = 5;
        config.sign_in_limits.app_unused_codes_per_hour = 2;
    });
    unchecked(&db, 3, "5 hours").await;
    unchecked_unused(&db, 2, "1 minute").await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    let wait = cannot_send(status, answer, "in 19 hours");
    assert!((19 * 3600 - 100..=19 * 3600).contains(&wait), "{wait}");
}

/// The wait ends when there is a place again: with more codes in the hour
/// than the cap, when the twentieth newest is an hour old.
#[sqlx::test(migrations = "./migrations")]
async fn the_wait_ends_when_there_is_room_again(db: PgPool) {
    let site = Site::with_mailbox(db);
    unchecked(&site.db, 5, "55 minutes").await;
    unchecked(&site.db, 5, "30 minutes").await;
    unchecked(&site.db, 15, "1 minute").await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    let wait = cannot_send(status, answer, "in an hour");
    assert!((1700..=1800).contains(&wait), "{wait}");
}

/// What the next request is answered tells nothing about the last one's
/// address: a code takes its place whether the address has an account or
/// not, here the last one of the unused, without an app check and with one.
#[sqlx::test(migrations = "./migrations")]
async fn the_last_place_goes_the_same_with_an_account_and_without(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    site.person(ANA).await;
    for extra in [json!({}), json!({ "turnstile": GOOD_TOKEN })] {
        for email in [ANA, "new@example.test"] {
            for table in ["app_sign_ins", "email_codes"] {
                sqlx::query(&format!("DELETE FROM {table}")).execute(&site.db).await.unwrap();
            }
            unchecked_unused(&site.db, 9, "1 minute").await;
            checked_unused(&site.db, 19, "1 minute").await;
            let (status, answer, _) = start_with(&site, email, extra.clone()).await;
            assert_eq!(status, 200, "{email} {extra}: {answer}");
            let (status, answer, _) = start_with(&site, "next@example.test", extra.clone()).await;
            cannot_send(status, answer, "in an hour");
        }
    }
}

/// Several starts at once with one place left: one is served, the others
/// read that no code can be sent. For either cap, and for the web's budget.
#[sqlx::test(migrations = "./migrations")]
async fn starts_at_once_for_the_last_place_mail_one(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    for (n, (used, unused, web, extra)) in
        [(19, 0, 0, json!({})), (0, 9, 0, json!({})), (0, 0, 19, json!({ "turnstile": GOOD_TOKEN }))]
            .into_iter()
            .enumerate()
    {
        for table in ["app_sign_ins", "email_codes"] {
            sqlx::query(&format!("DELETE FROM {table}")).execute(&site.db).await.unwrap();
        }
        unchecked(&site.db, used, "1 minute").await;
        unchecked_unused(&site.db, unused, "1 minute").await;
        checked_unused(&site.db, web, "1 minute").await;
        let answers = futures_util::future::join_all(
            ["a@example.test", "b@example.test", "c@example.test", "d@example.test"]
                .map(|email| start_with(&site, email, extra.clone())),
        )
        .await;
        let (served, refused): (Vec<_>, Vec<_>) = answers.into_iter().partition(|(status, _, _)| *status == 200);
        assert_eq!((served.len(), refused.len()), (1, 3), "{n}");
        for (status, answer, _) in refused {
            cannot_send(status, answer, "in an hour");
        }
        assert_eq!(site.state.mailer.app_sign_in_mails().len(), n + 1);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn refused_requests_leave_the_cap_and_write_nothing(db: PgPool) {
    let site = Site::with_config(db, |config| config.sign_in_limits.app_unused_codes_per_hour = 20);
    site.person(ANA).await;
    // Twenty starts for one address: five codes, fifteen refusals.
    for n in 0..20 {
        let (status, answer, _) = start_with(&site, ANA, json!({})).await;
        let expected = if n < 5 { 200 } else { 429 };
        assert_eq!(status, expected, "{n}: {answer}");
    }
    assert_eq!(unchecked_codes(&site.db).await, 5, "the refusals took no place in the cap");
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 5, "and wrote no request");
    // Another address still starts.
    assert_eq!(start_with(&site, "bea@example.test", json!({})).await.0, 200);

    // A network over its hour of tries: refused before anything is
    // written.
    let rows = count(&site.db, "SELECT count(*) FROM app_sign_ins").await;
    for n in 0..9 {
        let (status, answer) = start_from_network(&site, &format!("net{n}@example.test"), n, json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    for n in 9..200 {
        let (status, answer) = start_from_network(&site, "not an address", n, json!({})).await;
        assert_eq!(status, 400, "{n}: {answer}");
    }
    let (status, _) = start_from_network(&site, "net77@example.test", 77, json!({})).await;
    assert_eq!(status, 429);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, rows + 9);
}

/// A start for `email` from `203.0.113.<n>`, with `extra` in the body.
async fn start_from_network(site: &Site, email: &str, n: u32, extra: Value) -> (u16, Value) {
    let (status, answer, _) = start_at(site, &format!("203.0.113.{n}"), email, extra).await;
    (status, answer)
}

/// `body` posted from `address` (`CF-Connecting-IP`).
async fn post_json_at(site: &Site, address: &str, path: &str, body: &Value) -> (u16, Value) {
    let request = Request::post(path)
        .header(header::HOST, API_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("cf-connecting-ip", address)
        .body(Body::from(body.to_string()))
        .unwrap();
    read(site.send(request).await).await
}

/// A start for `email` from `address`, with `extra` in the body. The
/// request's id is empty when it was refused.
async fn start_at(site: &Site, address: &str, email: &str, extra: Value) -> (u16, Value, Started) {
    let (secret, hash) = secret();
    let mut body = json!({ "client_id": CLIENT, "email": email, "secret_hash": hash });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    let (status, answer) = post_json_at(site, address, "/auth/email/start", &body).await;
    let id = answer["request_id"].as_str().unwrap_or_default().to_owned();
    (status, answer, Started { id, secret })
}

async fn resend_at(site: &Site, address: &str, started: &Started) -> (u16, Value) {
    let body = json!({ "request_id": started.id, "secret": started.secret });
    post_json_at(site, address, "/auth/email/resend", &body).await
}

/// One network gets a share of the codes. Past it every address reads the
/// same, with an account or without, at start and at resend; another
/// network goes on.
#[sqlx::test(migrations = "./migrations")]
async fn a_network_gets_its_share_of_the_codes(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let mut asked = Vec::new();
    for n in 0..5 {
        let email = format!("new{n}@example.test");
        let (status, answer, started) = start_at(&site, &format!("203.0.113.{n}"), &email, json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
        asked.push(started);
    }
    for email in [ANA, "new5@example.test"] {
        let (status, answer, _) = start_at(&site, "203.0.113.77", email, json!({})).await;
        let wait = network_full(status, answer, "in an hour");
        assert!((3500..=3600).contains(&wait), "{wait}");
    }
    expire(&site, &asked[0]).await;
    let (status, answer) = resend_at(&site, "203.0.113.77", &asked[0]).await;
    network_full(status, answer, "in an hour");
    // Those three wrote and mailed nothing, and are counted for the hour's
    // line.
    assert_eq!(unchecked_codes(&site.db).await, 5);
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 5);
    assert_eq!(site.state.sign_in_guard.refusals_this_hour().codes_by_network, 3);
    assert_eq!(start_at(&site, "198.51.100.7", ANA, json!({})).await.0, 200);
    // A sign-in gives the network the place back.
    assert_eq!(verify(&site, &asked[1], &last_code(&site, "new1@example.test")).await.0, 200);
    assert_eq!(start_at(&site, "203.0.113.77", "new5@example.test", json!({})).await.0, 200);
    let (status, answer, _) = start_at(&site, "203.0.113.77", "new6@example.test", json!({})).await;
    network_full(status, answer, "in an hour");
}

/// The share is half of each of the four numbers, and of the unused in an
/// hour at most `APP_SIGN_IN_UNUSED_CODES_PER_NETWORK`.
#[sqlx::test(migrations = "./migrations")]
async fn a_networks_share_follows_the_settings(db: PgPool) {
    // The caps (every code in an hour and in a day, the unused in an hour
    // and in a day), the setting, whether each code is used, how many the
    // network gets, and when it is told to come back.
    for (caps, per_network, used, served, when) in [
        ((100, 100, 100, 100), 3, false, 3, "in an hour"),
        ((100, 100, 4, 100), 10, false, 2, "in an hour"),
        ((100, 100, 100, 6), 10, false, 3, "in 24 hours"),
        ((8, 100, 100, 100), 10, true, 4, "in an hour"),
        ((100, 8, 100, 100), 10, true, 4, "in 24 hours"),
    ] {
        for table in ["app_sign_ins", "email_codes"] {
            sqlx::query(&format!("DELETE FROM {table}")).execute(&db).await.unwrap();
        }
        let site = Site::with_config(db.clone(), |config| {
            let limits = &mut config.sign_in_limits;
            (limits.app_codes_per_hour, limits.app_codes_per_day) = (caps.0, caps.1);
            (limits.app_unused_codes_per_hour, limits.app_unused_codes_per_day) = (caps.2, caps.3);
            limits.app_unused_codes_per_network = per_network;
        });
        for n in 0..served {
            let email = format!("new{n}@example.test");
            let (status, answer, started) = start_at(&site, "203.0.113.5", &email, json!({})).await;
            assert_eq!(status, 200, "{caps:?} {n}: {answer}");
            if used {
                assert_eq!(verify(&site, &started, &last_code(&site, &email)).await.0, 200, "{caps:?} {n}");
            }
        }
        let (status, answer, _) = start_at(&site, "203.0.113.6", "next@example.test", json!({})).await;
        network_full(status, answer, when);
        assert_eq!(start_at(&site, "198.51.100.7", "next@example.test", json!({})).await.0, 200, "{caps:?}");
    }
}

/// A sign-in frees every code its network asked for to that address before,
/// the one that ran out too. A sign-in at the same address from another
/// network frees nothing here.
#[sqlx::test(migrations = "./migrations")]
async fn only_a_networks_own_sign_ins_free_its_places(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let (home, away) = ("203.0.113.5", "198.51.100.7");
    let (_, _, first) = start_at(&site, home, "new0@example.test", json!({})).await;
    expire(&site, &first).await;
    assert_eq!(resend_at(&site, home, &first).await.0, 200);
    for email in ["new1@example.test", "new2@example.test", ANA] {
        assert_eq!(start_at(&site, home, email, json!({})).await.0, 200, "{email}");
    }
    let (status, answer, _) = start_at(&site, home, "next@example.test", json!({})).await;
    network_full(status, answer, "in an hour");
    let (_, _, elsewhere) = start_at(&site, away, ANA, json!({})).await;
    assert_eq!(verify(&site, &elsewhere, &last_code(&site, ANA)).await.0, 200);
    let (status, answer, _) = start_at(&site, home, "next@example.test", json!({})).await;
    network_full(status, answer, "in an hour");

    assert_eq!(verify(&site, &first, &last_code(&site, "new0@example.test")).await.0, 200);
    for email in ["next@example.test", "next1@example.test"] {
        assert_eq!(start_at(&site, home, email, json!({})).await.0, 200, "{email}");
    }
    let (status, answer, _) = start_at(&site, home, "next2@example.test", json!({})).await;
    network_full(status, answer, "in an hour");
}

/// The share holds with an app check too, and never a test account with a
/// fixed code, which takes no place in it.
#[sqlx::test(migrations = "./migrations")]
async fn the_share_holds_with_an_app_check_and_not_for_a_fixed_code(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    reviewer(&site).await;
    let home = "203.0.113.5";
    let token = json!({ "turnstile": GOOD_TOKEN });
    assert_eq!(start_at(&site, home, REVIEWER, json!({})).await.0, 200);
    for (n, extra) in [json!({}), token.clone(), json!({}), token.clone(), json!({})].into_iter().enumerate() {
        let (status, answer, _) = start_at(&site, home, &format!("new{n}@example.test"), extra).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    for extra in [json!({}), token] {
        let (status, answer, _) = start_at(&site, home, "next@example.test", extra).await;
        network_full(status, answer, "in an hour");
    }
    let (status, _, started) = start_at(&site, home, REVIEWER, json!({})).await;
    assert_eq!(status, 200);
    expire(&site, &started).await;
    assert_eq!(resend_at(&site, home, &started).await.0, 200);
    assert_eq!(verify(&site, &started, "481516").await.0, 200);
}

/// With a cap and the network's share both reached, the answer is the one
/// that holds longer.
#[sqlx::test(migrations = "./migrations")]
async fn of_a_cap_and_a_networks_share_the_longer_wait_is_told(db: PgPool) {
    let home = "203.0.113.5";
    let site = Site::with_config(db, |config| {
        config.sign_in_limits.app_unused_codes_per_hour = 4;
        config.sign_in_limits.app_unused_codes_per_day = 12;
    });
    // The network's six codes of the day, half of twelve: two an hour, the
    // first two six hours ago.
    for n in 0..6 {
        let (status, answer, _) = start_at(&site, home, &format!("new{n}@example.test"), json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
        if n % 2 == 1 {
            sqlx::query("UPDATE email_codes SET created_at = created_at - interval '2 hours'")
                .execute(&site.db)
                .await
                .unwrap();
        }
    }
    // The four codes of the hour for everybody, from two other networks.
    for (n, address) in ["198.51.100.7", "198.51.100.7", "192.0.2.7", "192.0.2.7"].into_iter().enumerate() {
        let (status, answer, _) = start_at(&site, address, &format!("other{n}@example.test"), json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    let (status, answer, _) = start_at(&site, home, "next@example.test", json!({})).await;
    network_full(status, answer, "in 18 hours");
    let (status, answer, _) = start_at(&site, "203.0.114.5", "next@example.test", json!({})).await;
    cannot_send(status, answer, "in an hour");

    // The other way round: the network's one code of the hour, and the four
    // of the day for everybody.
    sqlx::query("DELETE FROM app_sign_ins").execute(&site.db).await.unwrap();
    sqlx::query("DELETE FROM email_codes").execute(&site.db).await.unwrap();
    let site = Site::with_config(site.db.clone(), |config| {
        config.sign_in_limits.app_unused_codes_per_network = 1;
        config.sign_in_limits.app_unused_codes_per_day = 4;
    });
    for (n, address) in [home, "198.51.100.7", "192.0.2.7", "203.0.114.5"].into_iter().enumerate() {
        let (status, answer, _) = start_at(&site, address, &format!("new{n}@example.test"), json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    let (status, answer, _) = start_at(&site, home, "next@example.test", json!({})).await;
    cannot_send(status, answer, "in 24 hours");
}

/// Several starts at once from one network with one place left in its
/// share: one is served.
#[sqlx::test(migrations = "./migrations")]
async fn starts_at_once_for_a_networks_last_place_mail_one(db: PgPool) {
    let site = Site::with_mailbox(db);
    for n in 0..4 {
        let (status, answer, _) = start_at(&site, "203.0.113.5", &format!("new{n}@example.test"), json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    let answers = futures_util::future::join_all(
        ["a@example.test", "b@example.test", "c@example.test", "d@example.test"]
            .map(|email| start_at(&site, "203.0.113.5", email, json!({}))),
    )
    .await;
    let (served, refused): (Vec<_>, Vec<_>) = answers.into_iter().partition(|(status, _, _)| *status == 200);
    assert_eq!((served.len(), refused.len()), (1, 3));
    for (status, answer, _) in refused {
        network_full(status, answer, "in an hour");
    }
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 5);
}

/// Refusals by a network's share count with the network limits' others:
/// once there are many, staff are mailed how many.
#[sqlx::test(migrations = "./migrations")]
async fn many_refusals_by_a_networks_share_mail_staff(db: PgPool) {
    let site = Site::with_config(db, |config| {
        config.sign_in_limits.app_unused_codes_per_network = 1;
        config.sign_in_limits.refusals_alert_at = 2;
    });
    assert_eq!(start_at(&site, "203.0.113.5", "new0@example.test", json!({})).await.0, 200);
    for n in 1..3 {
        let (status, answer, _) = start_at(&site, "203.0.113.5", &format!("new{n}@example.test"), json!({})).await;
        network_full(status, answer, "in an hour");
    }
    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!((notices[0].to.as_str(), notices[0].subject.as_str()), (STAFF, MANY_REFUSED));
    let text = &notices[0].text;
    assert!(text.contains("2 because their network had its share of the codes"), "{text}");
    assert!(text.contains("at most 1 unused an hour"), "{text}");
    assert!(!text.contains("203.0.113") && !text.contains("example.test"), "{text}");
}

#[sqlx::test(migrations = "./migrations")]
async fn unused_codes_without_an_app_check_have_a_budget_of_their_own(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    for n in 0..10 {
        let (status, answer, _) = start_with(&site, &format!("new{n}@example.test"), json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 10);
    // Over it: nothing is mailed, and the answer says so.
    let (status, answer, _) = start_with(&site, "new10@example.test", json!({})).await;
    let wait = cannot_send(status, answer, "in an hour");
    assert!((3500..=3600).contains(&wait), "{wait}");
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 10);
    // The web's own budget is untouched: the sign-in form mails a new
    // address, and so does the app with a good token.
    let form = format!("email=web%40example.test&cf-turnstile-response={WEB_TOKEN}");
    let sent = site.post("/auth/email/start", "", &form).await;
    assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
    assert_eq!(site.state.mailer.sign_in_codes().len(), 1);
    let (status, _, _) = start_with(&site, "checked@example.test", json!({ "turnstile": GOOD_TOKEN })).await;
    assert_eq!(status, 200);
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 11);
    let checked: bool = sqlx::query_scalar("SELECT unchecked FROM email_codes WHERE email = 'checked@example.test'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(!checked, "a checked request counts as the web's");
}

#[sqlx::test(migrations = "./migrations")]
async fn many_starts_at_once_for_one_address_mail_five(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let router = site.router.clone();
        let (_, hash) = secret();
        let body = json!({ "client_id": CLIENT, "email": ANA, "secret_hash": hash });
        let request = Request::post("/auth/email/start")
            .header(header::HOST, API_HOST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        tasks.push(tokio::spawn(async move { tower::ServiceExt::oneshot(router, request).await.unwrap().status() }));
    }
    let mut ok = 0;
    for task in tasks {
        if task.await.unwrap() == StatusCode::OK {
            ok += 1;
        }
    }
    assert_eq!(ok, 5);
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), 5);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes WHERE email = 'ana@example.test'").await, 5);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_install_is_held_only_while_its_code_can_be_used(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (_, _, first) = start_from(&site, ANA, PHONE).await;
    let wrong = if last_code(&site, ANA) == "000000" { "111111" } else { "000000" };
    for _ in 0..5 {
        verify(&site, &first, wrong).await;
    }
    // Its five tries are used: a new start from the install goes through.
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!(status, 200, "{answer}");

    // Refused at a cap, there is no code, so nothing holds the install:
    // the next start reads the same, not that a code was sent already.
    unchecked(&site.db, 20, "1 minute").await;
    let mails = site.state.mailer.app_sign_in_mails().len();
    for _ in 0..2 {
        let (status, answer, _) = start_from(&site, "bea@example.test", PHONE).await;
        cannot_send(status, answer, "in an hour");
    }
    assert_eq!(site.state.mailer.app_sign_in_mails().len(), mails);
}

#[sqlx::test(migrations = "./migrations")]
async fn and_fifty_a_day_with_one_alert_to_staff_at_twenty_five(db: PgPool) {
    let site = Site::with_mailbox(db);
    unchecked(&site.db, 23, "2 hours").await;
    start(&site, "a@example.test").await;
    assert!(site.state.mailer.notices().is_empty());
    start(&site, "b@example.test").await;
    let notices = site.state.mailer.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].to, STAFF);
    assert!(notices[0].text.contains("25 codes were mailed to the apps"), "{}", notices[0].text);
    start(&site, "c@example.test").await;
    assert_eq!(site.state.mailer.notices().len(), 1, "once a day");

    // At the cap, everybody waits until the oldest of the fifty is a day
    // old, and staff are told once more.
    unchecked(&site.db, 24, "3 hours").await;
    for _ in 0..2 {
        let (status, answer, _) = start_with(&site, "d@example.test", json!({})).await;
        let wait = cannot_send(status, answer, "in 21 hours");
        assert!((21 * 3600 - 100..=21 * 3600).contains(&wait), "{wait}");
    }
    let notices = notices_settle(&site, 2).await;
    assert_eq!(notices.len(), 2, "once a day: {notices:?}");
    assert_eq!(notices[1].to, STAFF);
    assert!(notices[1].subject.contains("the codes are at a limit"), "{}", notices[1].subject);
    for part in [
        "20 codes an hour and 50 a day",
        "10 an hour and 30 a day that nobody used",
        "APP_SIGN_IN_CODES_PER_DAY",
        "APP_SIGN_IN_UNUSED_CODES_PER_DAY",
    ] {
        assert!(notices[1].text.contains(part), "{part}: {}", notices[1].text);
    }
}

/// With more codes a day, staff are told at half of those, with the
/// deployment's own numbers.
#[sqlx::test(migrations = "./migrations")]
async fn staff_are_told_at_half_of_the_days_codes_whatever_they_are(db: PgPool) {
    let site = Site::with_config(db, |config| config.sign_in_limits.app_codes_per_day = 800);
    unchecked(&site.db, 398, "2 hours").await;
    start(&site, "a@example.test").await;
    assert!(site.state.mailer.notices().is_empty());
    start(&site, "b@example.test").await;
    let notices = site.state.mailer.notices();
    assert_eq!(notices.len(), 1);
    for part in [
        "400 codes were mailed to the apps",
        "20 codes an hour and 800 a day",
        "10 an hour and 30 a day that nobody used",
        "APP_SIGN_IN_UNUSED_CODES_PER_DAY",
    ] {
        assert!(notices[0].text.contains(part), "{part}: {}", notices[0].text);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_good_token_skips_the_cap_and_a_bad_one_is_refused(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    unchecked(&site.db, 20, "1 minute").await;
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    cannot_send(status, answer, "in an hour");
    let (status, answer, _) = start_with(&site, ANA, json!({ "turnstile": "a-script" })).await;
    assert_eq!((status, answer["error"].as_str()), (403, Some("turnstile_failed")));
    // A token from the sign-in form's widget, or from another host, is not
    // an app check.
    for token in [WEB_TOKEN, OTHER_HOST_TOKEN] {
        let (status, answer, _) = start_with(&site, ANA, json!({ "turnstile": token })).await;
        assert_eq!((status, answer["error"].as_str()), (403, Some("turnstile_failed")), "{token}");
    }
    let (status, answer, secret) = start_with(&site, ANA, json!({ "turnstile": GOOD_TOKEN })).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(unchecked_codes(&site.db).await, 20);

    // Resend too.
    let started = Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret };
    expire(&site, &started).await;
    let body = json!({ "request_id": started.id, "secret": started.secret, "turnstile": "a-script" });
    let (status, answer) = read(post_json(&site, "/auth/email/resend", &body).await).await;
    assert_eq!((status, answer["error"].as_str()), (403, Some("turnstile_failed")));
    let (status, answer) = resend(&site, &started).await;
    cannot_send(status, answer, "in an hour");
    // The refusal left the request as it was.
    let body = json!({ "request_id": started.id, "secret": started.secret, "turnstile": GOOD_TOKEN });
    let (status, _) = read(post_json(&site, "/auth/email/resend", &body).await).await;
    assert_eq!(status, 200);
    assert_eq!(verify(&site, &started, &last_code(&site, ANA)).await.0, 200);
}

/// With an app check a request is held to the web's limit. While that is
/// reached nobody is mailed a code, with an account or without; it is
/// counted as the web's, and staff read which limit it is.
#[sqlx::test(migrations = "./migrations")]
async fn with_an_app_check_the_webs_limit_refuses_alike_and_is_counted_as_the_webs(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    site.person(ANA).await;
    checked_unused(&site.db, 20, "1 minute").await;
    for email in [ANA, "new@example.test"] {
        let (status, answer, _) = start_with(&site, email, json!({ "turnstile": GOOD_TOKEN })).await;
        cannot_send(status, answer, "in an hour");
    }
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
    let counts = site.state.sign_in_guard.refusals_this_hour();
    assert_eq!((counts.starts_by_cap, counts.web_by_cap), (0, 2));
    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "once a day: {notices:?}");
    assert_eq!(notices[0].subject, "Web sign-in: the unused codes are at their limit, new addresses get none");
    assert!(notices[0].text.contains("An app that sends an app check"), "{}", notices[0].text);
    // Without one the apps' own caps count, which have room.
    assert_eq!(start_with(&site, ANA, json!({})).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn without_turnstile_keys_a_token_is_ignored_and_the_cap_holds(db: PgPool) {
    let site = Site::with_mailbox(db);
    unchecked(&site.db, 20, "1 minute").await;
    let (status, answer, _) = start_with(&site, ANA, json!({ "turnstile": GOOD_TOKEN })).await;
    cannot_send(status, answer, "in an hour");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_web_form_still_signs_in_on_the_same_paths(db: PgPool) {
    let site = Site::with_mailbox(db);
    let sent = site.post("/auth/email/start", "", "email=ana%40example.test").await;
    assert_eq!(sent.status(), StatusCode::SEE_OTHER);
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
    let signed_in = site.post("/auth/email/verify", "", &format!("email=ana%40example.test&code={code}")).await;
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    assert!(signed_in.headers().contains_key(header::SET_COOKIE));
}

/// The mail carries the code and no link; a body that still sends a link
/// token instead of the code is refused like any other malformed body.
#[sqlx::test(migrations = "./migrations")]
async fn the_mail_has_the_code_and_no_link(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let mail = site.state.mailer.app_sign_in_mails().pop().unwrap();
    assert!(mail.text.contains(&mail.code) && mail.html.contains(&mail.code));
    assert!(mail.text.contains("It expires in ten minutes"), "{}", mail.text);
    for part in [&mail.text, &mail.html] {
        assert!(!part.contains("app-sign-in") && !part.contains("Open in Buwiz Forms"), "{part}");
    }
    let stored: bool = sqlx::query_scalar("SELECT link_token_hash IS NULL FROM app_sign_ins WHERE id = $1::uuid")
        .bind(&started.id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(stored, "no link token is kept");

    let token = json!({ "request_id": started.id, "secret": started.secret, "link_token": "abc_-9" });
    let (status, answer) = read(post_json(&site, "/auth/email/verify", &token).await).await;
    assert_eq!(
        (status, answer["error"].as_str(), answer["message"].as_str()),
        (400, Some("invalid_request"), Some("The request is not the JSON expected.")),
        "{answer}"
    );
    assert_eq!(verify(&site, &started, &mail.code).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_link_page_says_to_type_the_code(db: PgPool) {
    let site = Site::new(db);
    let response = site.get("/app-sign-in", "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-robots-tag"], "noindex");
    let csp = response.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_owned();
    assert!(csp.contains("default-src 'none'") && csp.contains("script-src 'self'"), "{csp}");
    let page = text(response).await;
    assert!(page.contains(r#"<meta name="robots" content="noindex">"#));
    assert!(page.contains("Type the 6-digit code from the email into the app."), "{page}");
    assert_eq!(page.matches("6-digit code").count(), 1, "one sentence: {page}");
    assert!(!page.contains("Open Buwiz Forms") && !page.contains("open-app"), "{page}");
    assert!(!page.contains("ebirforms://") && !page.contains("app-sign-in.js"), "{page}");
    assert!(!page.contains("http-equiv=\"refresh\""));
    assert_eq!(site.get("/assets/app-sign-in.js", "").await.status(), StatusCode::NOT_FOUND);
    // Only on the account host.
    assert_eq!(site.on_host(FORMS_HOST, "/app-sign-in").await.status(), StatusCode::NOT_FOUND);
}

/// Mails already sent link to `/app-sign-in#r=…&t=…`: the fragment never
/// reaches the server, and the page still renders.
#[sqlx::test(migrations = "./migrations")]
async fn an_old_mails_link_still_renders_the_page(db: PgPool) {
    let site = Site::new(db);
    let response = site.get("/app-sign-in#r=8f0e&t=abc_-9", "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = text(response).await;
    assert!(page.contains("Type the 6-digit code from the email into the app."), "{page}");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_app_check_page_runs_the_widget_and_hands_the_token_to_the_app(db: PgPool) {
    let site = Site::with_turnstile(db, "http://127.0.0.1:9");
    let response = site.get("/app-check", "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-robots-tag"], "noindex");
    let page = text(response).await;
    assert!(page.contains(r#"<meta name="robots" content="noindex">"#));
    assert!(page.contains(&format!(r#"data-sitekey="{TURNSTILE_SITE_KEY}""#)), "{page}");
    assert!(page.contains(r#"data-callback="buwizTurnstileDone""#));
    assert!(page.contains(r#"data-error-callback="buwizTurnstileError""#));
    assert!(page.contains(r#"data-expired-callback="buwizTurnstileExpired""#));
    assert!(page.contains("challenges.cloudflare.com/turnstile/v0/api.js"));
    // Its functions are there before the widget calls them.
    assert!(page.find("/assets/app-check.js").unwrap() < page.find("challenges.cloudflare.com").unwrap());
    // No header: nothing on it leads off the account host.
    assert!(!page.contains("top-nav") && !page.contains(r#"href="/""#), "{page}");

    let done = site.get("/app-check/done", "").await;
    assert_eq!(done.status(), StatusCode::OK);
    assert!(done.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("script-src 'self'"));
    let done = text(done).await;
    assert!(done.contains("You can close this window"));
    assert!(!done.contains("<script src=\"/assets/app-check.js"));

    let script = text(site.get("/assets/app-check.js", "").await).await;
    let nsh = script.find("window.nsh.postMessage(JSON.stringify(message))").expect("the app's bridge");
    let done = script.find("window.location.assign(\"/app-check/done#\" + fragment)").expect("the /done page");
    assert!(nsh < done, "the bridge first, then /done");
    for part in [
        "{ turnstile: token }",
        "\"token=\" + encodeURIComponent(token)",
        "{ turnstile_error: code }",
        "\"error=\" + encodeURIComponent(code)",
        "fail(\"expired\")",
        "fail(\"not_configured\")",
    ] {
        assert!(script.contains(part), "{part}");
    }
    // Only the bridge: no other window is told, and the title stays.
    for gone in ["\"*\"", "'*'", "window.parent", "window.opener", "document.title", ".postMessage(typed"] {
        assert!(!script.contains(gone), "{gone}");
    }
    assert_eq!(script.matches("postMessage(").count(), 1);
    // No other window keeps a handle on either page.
    for path in ["/app-check", "/app-check/done"] {
        let response = site.get(path, "").await;
        assert_eq!(response.headers()["cross-origin-opener-policy"], "same-origin", "{path}");
    }
    // Only on the account host.
    assert_eq!(site.on_host(FORMS_HOST, "/app-check").await.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn without_turnstile_keys_the_app_check_page_says_so(db: PgPool) {
    let site = Site::new(db);
    let page = text(site.get("/app-check", "").await).await;
    assert!(page.contains("The app check is not set up on this server"), "{page}");
    assert!(page.contains(r#"data-state="not-configured""#));
    assert!(page.contains("/assets/app-check.js") && !page.contains("challenges.cloudflare.com"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_grant_keeps_the_install_and_platform_the_request_named(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (_, answer, secret) = start_with(&site, ANA, json!({ "install_id": PHONE, "platform": "android" })).await;
    let started = Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret };
    assert_eq!(verify(&site, &started, &last_code(&site, ANA)).await.0, 200);
    let (install, platform): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT install_id, platform FROM oauth_grants").fetch_one(&site.db).await.unwrap();
    assert_eq!((install.as_deref(), platform.as_deref()), (Some(PHONE), Some("android")));
}

/// A code that is surely not the request's: one whose hash differs from
/// the stored one.
async fn wrong_code(site: &Site, started: &Started) -> String {
    let (email, hash): (String, Vec<u8>) = sqlx::query_as(
        "SELECT c.email, c.code_hash FROM app_sign_ins r JOIN email_codes c ON c.id = r.code_id WHERE r.id = $1::uuid",
    )
    .bind(&started.id)
    .fetch_one(&site.db)
    .await
    .unwrap();
    (0..).map(|n| format!("{n:06}")).find(|code| crypto::hash(&format!("{email}:{code}")) != hash).unwrap()
}

/// `answer` without what differs between two requests by nature: the
/// request id, and the seconds a code's wait has left (about the five
/// minutes; the clock may tick between the two). Any other wait stays.
fn without_ids(mut answer: Value) -> Value {
    let object = answer.as_object_mut().unwrap();
    object.remove("request_id");
    if object.get("retry_after").and_then(Value::as_i64).is_some_and(|wait| (295..=300).contains(&wait)) {
        object.remove("retry_after");
    }
    answer
}

/// While either cap is reached, an address with an account and one without
/// are answered the same at a start and at a resend, the wait included, and
/// nothing is written or mailed for either.
#[sqlx::test(migrations = "./migrations")]
async fn a_reached_cap_answers_an_address_with_an_account_and_one_without_alike(db: PgPool) {
    let site = Site::with_mailbox(db);
    let both = ["known@example.test", "unknown@example.test"];
    site.person(both[0]).await;
    let mut asked = Vec::new();
    for email in both {
        let started = start(&site, email).await;
        expire(&site, &started).await;
        asked.push(started);
    }
    let written =
        "SELECT (SELECT count(*) FROM email_codes) + (SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL)";
    for unused in [false, true] {
        // The two codes above and these are as many as the cap allows.
        if unused {
            unchecked_unused(&site.db, 8, "1 minute").await;
        } else {
            unchecked(&site.db, 18, "1 minute").await;
        }
        let before = count(&site.db, written).await;
        let mut waits = Vec::new();
        for (email, started) in both.into_iter().zip(&asked) {
            let (status, answer, _) = start_with(&site, email, json!({})).await;
            waits.push(cannot_send(status, answer, "in an hour"));
            let (status, answer) = resend(&site, started).await;
            waits.push(cannot_send(status, answer, "in an hour"));
        }
        let (shortest, longest) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
        assert!(longest - shortest <= 5, "{waits:?}");
        assert_eq!(count(&site.db, written).await, before);
        assert_eq!(site.state.mailer.app_sign_in_mails().len(), 2);
        sqlx::query("DELETE FROM email_codes WHERE email LIKE 'filler%'").execute(&site.db).await.unwrap();
    }
    // With room again, both go on where they were.
    for started in &asked {
        assert_eq!(resend(&site, started).await.0, 200);
    }
}

/// An address with an account and one without are answered the same at
/// every step: the hold on the install, the wrong codes, a start again, the
/// sixth start in the hour.
#[sqlx::test(migrations = "./migrations")]
async fn an_address_without_an_account_is_answered_as_one_with_at_every_step(db: PgPool) {
    let site = Site::with_config(db, |config| config.sign_in_limits.app_unused_codes_per_hour = 20);
    let known = "known@example.test";
    let unknown = "unknown@example.test";
    site.person(known).await;
    let both = [(known, "install-known-00001"), (unknown, "install-unknown-0001")];

    // The start, and a second one from the same install.
    let mut first = Vec::new();
    let mut answers = Vec::new();
    for (email, install) in both {
        let (status, answer, started) = start_from(&site, email, install).await;
        answers.push((status, without_ids(answer)));
        first.push(started);
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, 200);
    let mut answers = Vec::new();
    for (email, install) in both {
        let (status, answer, _) = start_from(&site, email, install).await;
        answers.push((status, without_ids(answer)));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!((answers[0].0, answers[0].1["error"].as_str()), (429, Some("code_already_sent")));

    // Five wrong codes: the same tries left, then the same refusal.
    for try_ in 0..6i64 {
        let mut answers = Vec::new();
        for started in &first {
            answers.push(verify(&site, started, &wrong_code(&site, started).await).await);
        }
        assert_eq!(answers[0], answers[1], "try {try_}");
        if try_ < 4 {
            assert_eq!(answers[0].1["attempts_left"].as_i64(), Some(4 - try_), "try {try_}");
        } else {
            assert_eq!(answers[0], (400, refused("too_many_attempts")), "try {try_}");
        }
    }

    // Its tries spent, the install may start again; then the sixth start in
    // the hour (the hold aside: from other installs) is refused alike.
    for n in 2..=6 {
        let mut answers = Vec::new();
        for (email, install) in both {
            let install = if n == 2 { install.to_owned() } else { format!("{install}-{n}") };
            let (status, answer, _) = start_from(&site, email, &install).await;
            answers.push((status, without_ids(answer)));
        }
        assert_eq!(answers[0], answers[1], "start {n}");
        let expected = if n < 6 { 200 } else { 429 };
        assert_eq!(answers[0].0, expected, "start {n}: {:?}", answers[0]);
    }

    // Each was mailed its five codes.
    let mails = site.state.mailer.app_sign_in_mails();
    for email in [known, unknown] {
        assert_eq!(mails.iter().filter(|mail| mail.to == email).count(), 5, "{email}");
    }
}

/// The 201st try at start or resend from one network in an hour is refused,
/// even when every try before it was refused, and no Turnstile call is
/// made for it; the web form's count per network is untouched.
#[sqlx::test(migrations = "./migrations")]
async fn a_network_gets_two_hundred_tries_an_hour_whatever_comes_of_them(db: PgPool) {
    let (url, calls) = turnstile_counted().await;
    let site = Site::with_turnstile_mailbox(db, &url);
    for n in 0..10 {
        let (status, answer) =
            start_from_network(&site, &format!("p{n}@example.test"), n, json!({ "turnstile": "a-script" })).await;
        assert_eq!((status, answer["error"].as_str()), (403, Some("turnstile_failed")), "{n}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 10);
    for n in 10..200 {
        let (status, answer) = start_from_network(&site, "not an address", n, json!({})).await;
        assert_eq!((status, answer["error"].as_str()), (400, Some("invalid_email")), "{n}");
    }
    let (status, answer) = start_from_network(&site, ANA, 201, json!({ "turnstile": "a-script" })).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")), "{answer}");
    let wait = answer["retry_after"].as_i64().unwrap();
    assert!((3500..=3600).contains(&wait), "{wait}");
    assert_eq!(calls.load(Ordering::SeqCst), 10, "no Turnstile call past the budget");
    // A resend from the network counts the same.
    let resend = Request::post("/auth/email/resend")
        .header(header::HOST, API_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("cf-connecting-ip", "203.0.113.99")
        .body(Body::from(json!({ "request_id": Uuid::new_v4(), "secret": secret().0 }).to_string()))
        .unwrap();
    assert_eq!(site.send(resend).await.status(), StatusCode::TOO_MANY_REQUESTS);
    // Another network goes on.
    let (_, hash) = secret();
    let other = Request::post("/auth/email/start")
        .header(header::HOST, API_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("cf-connecting-ip", "198.51.100.7")
        .body(Body::from(json!({ "client_id": CLIENT, "email": ANA, "secret_hash": hash }).to_string()))
        .unwrap();
    assert_eq!(site.send(other).await.status(), StatusCode::OK);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 1);

    // The web form from the same network still has all of its ten.
    for n in 0..10 {
        let request = Request::post("/auth/email/start")
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("cf-connecting-ip", format!("203.0.113.{n}"))
            .body(Body::from(format!("email=web{n}%40example.test&cf-turnstile-response={WEB_TOKEN}")))
            .unwrap();
        let sent = site.send(request).await;
        assert!(location(&sent).starts_with("/login/verify"), "{n}: {}", location(&sent));
    }
    assert_eq!(site.state.mailer.sign_in_codes().len(), 10);
}

/// With every place for the database work taken, a start or resend is
/// `503 busy` after about two seconds, and takes no pool connection while
/// it waits: here every connection is held too, and it still answers.
#[sqlx::test(migrations = "./migrations")]
async fn with_every_place_taken_a_start_is_busy_and_holds_no_connection(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    expire(&site, &started).await;
    let places = site.state.app_sign_in_slots.acquire_many(4).await.unwrap();
    let mut connections = Vec::new();
    for _ in 0..site.db.options().get_max_connections() {
        connections.push(site.db.acquire().await.unwrap());
    }
    for (path, body) in [
        ("/auth/email/start", json!({ "client_id": CLIENT, "email": ANA, "secret_hash": secret().1 })),
        ("/auth/email/resend", json!({ "request_id": started.id, "secret": started.secret })),
    ] {
        let began = Instant::now();
        let response = post_json(&site, path, &body).await;
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(1900) && took < Duration::from_secs(5), "{path}: {took:?}");
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
        let (status, answer) = read(response).await;
        assert_eq!(
            answer,
            json!({ "error": "busy", "message": "Buwiz is busy. Nothing was sent; try again in a few seconds.", "retry_after": 5 })
        );
        assert_eq!(status, 503, "{path}");
    }
    drop(connections);
    drop(places);
    assert_eq!(resend(&site, &started).await.0, 200);
}

/// The advisory lock of the cap on codes without an app check
/// ([`UNCHECKED_LOCK`] in the code).
const UNCHECKED_LOCK: i64 = 0x6275_7769_7a02;

/// A cap that is reached refuses at once, without its lock: here another
/// connection holds it. A start that must take the lock waits at most
/// three seconds for it, then is `503 busy`.
#[sqlx::test(migrations = "./migrations")]
async fn a_reached_cap_refuses_without_waiting_for_its_lock(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person(ANA).await;
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(UNCHECKED_LOCK).execute(&mut *holder).await.unwrap();

    unchecked(&site.db, 20, "1 minute").await;
    let began = Instant::now();
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    cannot_send(status, answer, "in an hour");
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());

    // Room in the cap: the code must be added under the lock, which is not
    // had in time.
    sqlx::query("DELETE FROM email_codes WHERE email LIKE 'filler%'").execute(&site.db).await.unwrap();
    let began = Instant::now();
    let (status, answer, _) = start_with(&site, ANA, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("busy")), "{answer}");
    assert!(began.elapsed() >= Duration::from_millis(2900), "{:?}", began.elapsed());
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 0);
    holder.rollback().await.unwrap();
    assert_eq!(start_with(&site, ANA, json!({})).await.0, 200);
}

/// The apps post to the API host only (`api.buwiz.com`): start, resend and
/// verify work there; on the account host they are not found. The web's
/// form is the account host's only.
#[sqlx::test(migrations = "./migrations")]
async fn the_app_endpoints_are_the_api_hosts_and_the_form_the_account_hosts(db: PgPool) {
    let site = Site::with_mailbox(db);
    let (secret, hash) = secret();
    let body = json!({ "client_id": CLIENT, "email": ANA, "secret_hash": hash });
    let (status, answer) = read(post_json_to(&site, "api.buwiz.com", "/auth/email/start", &body).await).await;
    assert_eq!(status, 200, "{answer}");
    let started = Started { id: answer["request_id"].as_str().unwrap().to_owned(), secret };
    expire(&site, &started).await;
    let again = json!({ "request_id": started.id, "secret": started.secret });
    assert_eq!(read(post_json_to(&site, "api.buwiz.com", "/auth/email/resend", &again).await).await.0, 200);
    let code = json!({ "request_id": started.id, "secret": started.secret, "code": last_code(&site, ANA) });

    // Not on the account host, nor on any other.
    for host in ["account.buwiz.com", ACCOUNT_HOST, "buwiz.com", "forms.buwiz.com"] {
        for (path, body) in
            [("/auth/email/start", &body), ("/auth/email/resend", &again), ("/auth/email/verify", &code)]
        {
            let response = post_json_to(&site, host, path, body).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
    let (status, tokens) = read(post_json_to(&site, "api.buwiz.com", "/auth/email/verify", &code).await).await;
    assert_eq!((status, tokens["scope"].as_str()), (200, Some("app")), "{tokens}");

    // A developer's own machine (a loopback host, any port) takes both:
    // one address serves everything there.
    for (host, email) in [
        ("localhost:3018", "lo1@example.test"),
        ("127.0.0.1:3018", "lo2@example.test"),
        ("[::1]:3018", "lo3@example.test"),
    ] {
        let body = json!({ "client_id": CLIENT, "email": email, "secret_hash": hash });
        let (status, answer) = read(post_json_to(&site, host, "/auth/email/start", &body).await).await;
        assert_eq!(status, 200, "{host}: {answer}");
    }
    // A name that only looks like one is not: `localhost.example` is a host
    // of its own.
    for host in ["localhost.example.test", "notlocalhost:3018"] {
        let body = json!({ "client_id": CLIENT, "email": "lo4@example.test", "secret_hash": hash });
        assert_eq!(
            post_json_to(&site, host, "/auth/email/start", &body).await.status(),
            StatusCode::NOT_FOUND,
            "{host}"
        );
    }

    // The web's form: on the account host only.
    for host in ["api.buwiz.com", API_HOST, "buwiz.com", "forms.buwiz.com", "localhost.example.test"] {
        for (path, form) in [
            ("/auth/email/start", "email=bea%40example.test".to_owned()),
            ("/auth/email/verify", "email=bea%40example.test&code=123456".to_owned()),
            ("/auth/email/resend", "email=bea%40example.test".to_owned()),
        ] {
            let request = Request::post(path)
                .header(header::HOST, host)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap();
            assert_eq!(site.send(request).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
    assert!(site.state.mailer.sign_in_codes().is_empty());
    let sent = site.post("/auth/email/start", "", "email=bea%40example.test").await;
    assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
    let (_, web_code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let signed_in = site.post("/auth/email/verify", "", &format!("email=bea%40example.test&code={web_code}")).await;
    assert!(signed_in.headers().contains_key(header::SET_COOKIE));
}

/// Waits a moment for mail sent off the request (a spawned task).
async fn notices_settle(site: &Site, at_least: usize) -> Vec<buwiz_cloud::account::mail::Notice> {
    for _ in 0..40 {
        if site.state.mailer.notices().len() >= at_least {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    site.state.mailer.notices()
}

/// A Turnstile answer without the hostname or the action: the web's form
/// goes on as before these were checked, and staff are mailed once an
/// hour; an app's check is refused.
#[sqlx::test(migrations = "./migrations")]
async fn an_answer_without_hostname_or_action_passes_the_web_with_an_alert_and_fails_the_app(db: PgPool) {
    let site = Site::with_turnstile_mailbox(db, &turnstile().await);
    for (n, token) in ["web-no-hostname", "web-no-action", "web-no-hostname"].iter().enumerate() {
        let form = format!("email=web{n}%40example.test&cf-turnstile-response={token}");
        let sent = site.post("/auth/email/start", "", &form).await;
        assert!(location(&sent).starts_with("/login/verify"), "{token}: {}", location(&sent));
    }
    assert_eq!(site.state.mailer.sign_in_codes().len(), 3);
    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "once an hour: {notices:?}");
    assert_eq!(notices[0].to, STAFF);
    assert_eq!(notices[0].subject, "Sign-in: Turnstile's answers lack the hostname or action");

    for token in ["app-no-hostname", "app-no-action"] {
        let (status, answer, _) = start_with(&site, ANA, json!({ "turnstile": token })).await;
        assert_eq!((status, answer["error"].as_str()), (403, Some("turnstile_failed")), "{token}");
    }
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
    assert_eq!(notices_settle(&site, 2).await.len(), 1, "the app's refusals raise nothing");
}

/// On a public deployment (`secure_cookies`: an https account origin) a
/// loopback host is any other unknown host: the apps' JSON and the web's
/// form are `404` there, and the API host still takes the JSON.
#[sqlx::test(migrations = "./migrations")]
async fn on_a_public_deployment_a_loopback_host_takes_neither_kind(db: PgPool) {
    let site = Site::with_config(db, |config| config.secure_cookies = true);
    let (_, hash) = secret();
    for host in ["localhost:3018", "127.0.0.1:3018", "[::1]:3018", "localhost"] {
        let body = json!({ "client_id": CLIENT, "email": "lo@example.test", "secret_hash": hash });
        for path in ["/auth/email/start", "/auth/email/resend", "/auth/email/verify"] {
            assert_eq!(post_json_to(&site, host, path, &body).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
        for path in ["/auth/email/start", "/auth/email/verify"] {
            let request = Request::post(path)
                .header(header::HOST, host)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("email=bea%40example.test&code=123456"))
                .unwrap();
            assert_eq!(site.send(request).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
    assert!(site.state.mailer.app_sign_in_mails().is_empty());
    let body = json!({ "client_id": CLIENT, "email": "lo@example.test", "secret_hash": hash });
    assert_eq!(read(post_json(&site, "/auth/email/start", &body).await).await.0, 200);
}

/// A web form verify for `form` from `203.0.113.<n>`.
async fn web_verify_from(site: &Site, n: u32, form: &str) -> Response {
    let request = Request::post("/auth/email/verify")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("cf-connecting-ip", format!("203.0.113.{n}"))
        .body(Body::from(form.to_owned()))
        .unwrap();
    site.send(request).await
}

/// An app verify of `body` from `203.0.113.<n>`.
async fn app_verify_from(site: &Site, n: u32, body: &Value) -> Response {
    let request = Request::post("/auth/email/verify")
        .header(header::HOST, API_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("cf-connecting-ip", format!("203.0.113.{n}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    site.send(request).await
}

/// The 301st try at a code from one network in an hour is refused, the
/// app's and the web form's counted together, whatever came of the tries
/// before; another network goes on, and the network's tries at start are
/// apart.
#[sqlx::test(migrations = "./migrations")]
async fn the_three_hundred_and_first_verify_try_from_a_network_is_refused_for_the_app_and_the_web(db: PgPool) {
    let site = Site::with_mailbox(db);
    let unknown = json!({ "request_id": Uuid::new_v4(), "secret": secret().0, "code": "123456" });
    for n in 0..150 {
        let (status, answer) = read(app_verify_from(&site, n, &unknown).await).await;
        assert_eq!((status, answer), (400, refused("invalid_request")), "{n}");
        let wrong = web_verify_from(&site, n, "email=bea%40example.test&code=000000").await;
        assert!(location(&wrong).contains("notice=code_invalid"), "{n}: {}", location(&wrong));
    }
    let response = app_verify_from(&site, 201, &unknown).await;
    let header_wait: i64 = response.headers()[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
    let (status, answer) = read(response).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")), "{answer}");
    let wait = answer["retry_after"].as_i64().unwrap();
    assert!((3500..=3600).contains(&wait), "{wait}");
    assert_eq!(header_wait, wait);
    let refused_web =
        web_verify_from(&site, 202, "email=bea%40example.test&code=000000&next=%2Ftins&expires=1700000000000").await;
    assert_eq!(refused_web.status(), StatusCode::SEE_OTHER);
    let back = location(&refused_web);
    assert!(back.starts_with("/login/verify?"), "{back}");
    for part in ["notice=code_tries_too_many", "email=bea%40example.test", "expires=1700000000000"] {
        assert!(back.contains(part), "{part}: {back}");
    }
    let page = site.get(&back, "").await;
    assert!(text(page).await.contains("Too many sign-in codes are being checked right now."));

    // Another network goes on; the network's starts have their own count.
    let other = Request::post("/auth/email/verify")
        .header(header::HOST, API_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header("cf-connecting-ip", "198.51.100.7")
        .body(Body::from(unknown.to_string()))
        .unwrap();
    assert_eq!(site.send(other).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(start_from_network(&site, ANA, 203, json!({})).await.0, 200);
}

/// With every place for a verify's database work taken and every pool
/// connection held, an app's verify is `503 busy` and the web form's goes
/// back to its code page saying "try again in a moment", after about two
/// seconds and without a connection. Then both work.
#[sqlx::test(migrations = "./migrations")]
async fn with_every_verify_place_taken_a_verify_is_busy_and_holds_no_connection(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let code = last_code(&site, ANA);
    let sent = site.post("/auth/email/start", "", "email=bea%40example.test").await;
    assert_eq!(sent.status(), StatusCode::SEE_OTHER);
    let (_, web_code) = site.state.mailer.sign_in_codes().pop().unwrap();

    let places = site.state.verify_slots.acquire_many(3).await.unwrap();
    let mut connections = Vec::new();
    for _ in 0..site.db.options().get_max_connections() {
        connections.push(site.db.acquire().await.unwrap());
    }
    let began = Instant::now();
    let response = post_json(
        &site,
        "/auth/email/verify",
        &json!({ "request_id": started.id, "secret": started.secret, "code": code }),
    )
    .await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(1900) && took < Duration::from_secs(5), "{took:?}");
    assert_eq!(response.headers()[header::RETRY_AFTER], "5");
    let (status, answer) = read(response).await;
    assert_eq!((status, answer["error"].as_str(), answer["retry_after"].as_i64()), (503, Some("busy"), Some(5)));

    let began = Instant::now();
    let web = site.post("/auth/email/verify", "", &format!("email=bea%40example.test&code={web_code}")).await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(1900) && took < Duration::from_secs(5), "{took:?}");
    let back = location(&web);
    assert!(back.starts_with("/login/verify?") && back.contains("notice=sign_in_busy"), "{back}");
    assert!(back.contains("email=bea%40example.test"), "{back}");
    assert!(!web.headers().contains_key(header::SET_COOKIE));

    drop(connections);
    drop(places);
    let (status, tokens) = verify(&site, &started, &code).await;
    assert_eq!((status, tokens["scope"].as_str()), (200, Some("app")), "{tokens}");
    let web = site.post("/auth/email/verify", "", &format!("email=bea%40example.test&code={web_code}")).await;
    assert!(web.headers().contains_key(header::SET_COOKIE));
}

/// While every verify place is taken, verifies wait for one of theirs and
/// start's places stay free: a start goes through at once.
#[sqlx::test(migrations = "./migrations")]
async fn start_keeps_its_places_while_the_verify_places_are_full(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let places = site.state.verify_slots.acquire_many(3).await.unwrap();
    let body = json!({ "request_id": started.id, "secret": started.secret, "code": "000000" });
    let waiting = async {
        let (first, second) =
            tokio::join!(post_json(&site, "/auth/email/verify", &body), post_json(&site, "/auth/email/verify", &body));
        (first.status(), second.status())
    };
    let meanwhile = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(site.state.verify_slots.available_permits(), 0);
        assert_eq!(site.state.app_sign_in_slots.available_permits(), 4);
        let began = Instant::now();
        let (status, answer, _) = start_with(&site, "bea@example.test", json!({})).await;
        assert_eq!(status, 200, "{answer}");
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    };
    let (statuses, ()) = tokio::join!(waiting, meanwhile);
    assert_eq!(statuses, (StatusCode::SERVICE_UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE));
    drop(places);
    assert_eq!(verify(&site, &started, &last_code(&site, ANA)).await.0, 200);
}

/// A verify waits at most three seconds for a lock, then the app's is
/// `503 busy` and the web form's goes back to its code page.
#[sqlx::test(migrations = "./migrations")]
async fn a_verify_that_cannot_have_its_lock_in_time_is_busy(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM app_sign_ins WHERE id = $1::uuid FOR UPDATE")
        .bind(&started.id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let began = Instant::now();
    let (status, answer) = verify(&site, &started, &last_code(&site, ANA)).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("busy")), "{answer}");
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(2900) && took < Duration::from_secs(8), "{took:?}");
    holder.rollback().await.unwrap();

    let sent = site.post("/auth/email/start", "", "email=bea%40example.test").await;
    assert_eq!(sent.status(), StatusCode::SEE_OTHER);
    let (_, web_code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM email_codes WHERE email = 'bea@example.test' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let began = Instant::now();
    let web = site.post("/auth/email/verify", "", &format!("email=bea%40example.test&code={web_code}")).await;
    assert!(began.elapsed() >= Duration::from_millis(2900), "{:?}", began.elapsed());
    assert!(location(&web).contains("notice=sign_in_busy"), "{}", location(&web));
    holder.rollback().await.unwrap();
    let web = site.post("/auth/email/verify", "", &format!("email=bea%40example.test&code={web_code}")).await;
    assert!(web.headers().contains_key(header::SET_COOKIE));
    assert_eq!(verify(&site, &started, &last_code(&site, ANA)).await.0, 200);
}

/// After a mail that did not go out, at start or at resend, nothing is
/// left: no request, no code, and the same install starts again at once.
#[sqlx::test(migrations = "./migrations")]
async fn after_a_mail_failure_nothing_is_left_and_the_install_starts_again(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.state.mailer.fail_app_codes(true);
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")));
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 0);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes").await, 0);
    site.state.mailer.fail_app_codes(false);
    let (status, _, started) = start_from(&site, ANA, PHONE).await;
    assert_eq!(status, 200);

    expire(&site, &started).await;
    site.state.mailer.fail_app_codes(true);
    let (status, answer) = resend(&site, &started).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")));
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 0);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes").await, 1, "the first, expired code only");
    site.state.mailer.fail_app_codes(false);
    assert_eq!(start_from(&site, ANA, PHONE).await.0, 200);
}

/// The same with the mail service itself: Amazon SES refuses the code, a
/// second time too where it asks for patience, and takes the next one.
#[sqlx::test(migrations = "./migrations")]
async fn a_code_amazon_ses_refuses_is_an_honest_mail_failure(db: PgPool) {
    let ses = Ses::start().await;
    let site = Site::with_ses(db, &ses);
    for (status, name) in
        [(400, "SendingPausedException"), (429, "TooManyRequestsException"), (503, "ServiceUnavailable")]
    {
        ses.answers(SesAnswer::Takes, SesAnswer::Refuses(status, name));
        let (status, answer, _) = start_from(&site, ANA, PHONE).await;
        assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{name}");
        assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes").await, 0, "{name}");
    }
    ses.answers(SesAnswer::Takes, SesAnswer::Takes);
    assert_eq!(start_from(&site, ANA, PHONE).await.0, 200);
    let mails = ses.others();
    assert_eq!(mails.len(), 6);
    assert!(mails[1] == mails[2] && mails[3] == mails[4], "the second try has the same code");
    let (to, subject, text) = &mails[5];
    let code = text.strip_prefix("Your Buwiz verification code is ").and_then(|rest| rest.get(..6)).expect(text);
    assert_eq!((to.as_str(), subject), (ANA, &format!("{code} is your Buwiz Forms sign-in code")));
}

/// A mail service that does not answer is waited for 15 seconds, less than
/// the 20 an app waits: then the request and its code are taken back, as
/// after any mail that did not go out, and the install starts again.
#[sqlx::test(migrations = "./migrations")]
async fn a_mail_service_that_does_not_answer_in_fifteen_seconds_leaves_nothing(db: PgPool) {
    let site = Site::with_mailbox(db);
    // The code is held at its start, as a mail service that does not
    // answer; the clock is paused only once it is, so the database work
    // before it runs on real time.
    site.state.mailer.hold_app_codes(true);
    let starting = {
        let same = Site { db: site.db.clone(), router: site.router.clone(), state: site.state.clone() };
        tokio::spawn(async move {
            let (status, answer, _) = start_from(&same, ANA, PHONE).await;
            (status, answer)
        })
    };
    while site.state.mailer.app_codes_begun() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        count(&site.db, "SELECT count(*) FROM email_codes").await,
        1,
        "the code has its place while it is mailed"
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(14)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!starting.is_finished(), "start answered before its 15 seconds");
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let (status, answer) = starting.await.unwrap();
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{answer}");
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins").await, 0);
    assert_eq!(count(&site.db, "SELECT count(*) FROM email_codes").await, 0);

    site.state.mailer.hold_app_codes(false);
    assert_eq!(start_from(&site, ANA, PHONE).await.0, 200);
}

/// Makes every `op` (`DELETE`, `UPDATE`) on `app_sign_ins` fail.
async fn refuse_on_app_sign_ins(db: &PgPool, op: &str) {
    sqlx::query(
        "CREATE OR REPLACE FUNCTION test_refuse() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
    )
    .execute(db)
    .await
    .unwrap();
    sqlx::query(&format!(
        "CREATE TRIGGER test_refuse_{op} BEFORE {op} ON app_sign_ins FOR EACH ROW EXECUTE FUNCTION test_refuse()"
    ))
    .execute(db)
    .await
    .unwrap();
}

/// When the request and its code cannot be taken back after a mail
/// failure, the request is ended instead, so the install is not held; when
/// that fails too, the answer is still `mail_failed`.
#[sqlx::test(migrations = "./migrations")]
async fn when_taking_back_fails_the_request_is_ended_and_mail_failed_answered(db: PgPool) {
    let site = Site::with_mailbox(db);
    refuse_on_app_sign_ins(&site.db, "DELETE").await;
    site.state.mailer.fail_app_codes(true);
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{answer}");
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NOT NULL").await, 1);
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 0);
    site.state.mailer.fail_app_codes(false);
    let (status, answer, _) = start_from(&site, ANA, PHONE).await;
    assert_eq!(status, 200, "the install is not held: {answer}");

    refuse_on_app_sign_ins(&site.db, "UPDATE").await;
    site.state.mailer.fail_app_codes(true);
    let (status, answer, _) = start_from(&site, ANA, LAPTOP).await;
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{answer}");
}

/// Makes every `op` (`DELETE`, `UPDATE`) on `app_sign_ins` wait for the
/// advisory lock `key` (held by the test).
async fn wait_on_app_sign_ins(db: &PgPool, op: &str, key: i64) {
    sqlx::query(&format!(
        "CREATE OR REPLACE FUNCTION test_wait_{op}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM pg_advisory_xact_lock({key}); IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; RETURN NEW; END $$"
    ))
    .execute(db)
    .await
    .unwrap();
    sqlx::query(&format!(
        "CREATE TRIGGER test_wait_{op} BEFORE {op} ON app_sign_ins FOR EACH ROW EXECUTE FUNCTION test_wait_{op}()"
    ))
    .execute(db)
    .await
    .unwrap();
}

/// After a mail failure, taking back (and then ending) a request waits at
/// most three seconds for each lock, in one of start's places: a lock held
/// elsewhere makes it give up rather than wait, and the answer is still
/// `mail_failed`. Neither step done, staff are mailed once (no address).
#[sqlx::test(migrations = "./migrations")]
async fn taking_back_waits_for_a_lock_at_most_three_seconds_in_a_place(db: PgPool) {
    let site = Site::with_mailbox(db);
    const HELD: i64 = 0x7465_7374;
    wait_on_app_sign_ins(&site.db, "DELETE", HELD).await;
    wait_on_app_sign_ins(&site.db, "UPDATE", HELD).await;
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(HELD).execute(&mut *holder).await.unwrap();
    site.state.mailer.fail_app_codes(true);

    let began = Instant::now();
    let starting = start_from(&site, ANA, PHONE);
    let meanwhile = async {
        // In the take-back's first wait: it holds one of start's places.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        site.state.app_sign_in_slots.available_permits()
    };
    let ((status, answer, _), free) = tokio::join!(starting, meanwhile);
    let took = began.elapsed();
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{answer}");
    assert_eq!(free, 3, "the take-back runs in a place");
    assert!(took >= Duration::from_millis(5800) && took < Duration::from_secs(10), "{took:?}");
    assert_eq!(site.state.app_sign_in_slots.available_permits(), 4);
    holder.rollback().await.unwrap();
    // Neither step was done: the request is still there and open.
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 1);

    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].to, STAFF);
    assert_eq!(notices[0].subject, "In-app sign-in: a request could not be taken back");
    assert!(!notices[0].text.contains(ANA), "no address in the alert");

    // Once an hour: a second stuck request mails nothing more.
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(HELD).execute(&mut *holder).await.unwrap();
    let (status, _, _) = start_from(&site, ANA, LAPTOP).await;
    assert_eq!(status, 503);
    holder.rollback().await.unwrap();
    assert_eq!(notices_settle(&site, 2).await.len(), 1);
}

/// With every pool connection held (the places free), start, resend and
/// verify wait at most three seconds for one, then answer `503 busy`, and
/// their place is free again: a busy pool never holds a place for the
/// pool's own 30 s.
#[sqlx::test(migrations = "./migrations")]
async fn with_the_pool_taken_start_resend_and_verify_are_busy_in_three_seconds(db: PgPool) {
    let site = Site::with_mailbox(db);
    let started = start(&site, ANA).await;
    expire(&site, &started).await;
    let mut connections = Vec::new();
    for _ in 0..site.db.options().get_max_connections() {
        connections.push(site.db.acquire().await.unwrap());
    }
    for (path, body) in [
        ("/auth/email/start", json!({ "client_id": CLIENT, "email": ANA, "secret_hash": secret().1 })),
        ("/auth/email/resend", json!({ "request_id": started.id, "secret": started.secret })),
        ("/auth/email/verify", json!({ "request_id": started.id, "secret": started.secret, "code": "000000" })),
    ] {
        let began = Instant::now();
        let (status, answer) = read(post_json(&site, path, &body).await).await;
        let took = began.elapsed();
        assert_eq!((status, answer["error"].as_str()), (503, Some("busy")), "{path}: {answer}");
        assert!(took >= Duration::from_millis(2900) && took < Duration::from_secs(6), "{path}: {took:?}");
        assert_eq!(site.state.app_sign_in_slots.available_permits(), 4, "{path}");
        assert_eq!(site.state.verify_slots.available_permits(), 3, "{path}");
    }
    drop(connections);
    assert_eq!(resend(&site, &started).await.0, 200);
}

/// When the pool is taken while a request is being taken back, ending it
/// waits at most three seconds for a connection too: `mail_failed` comes
/// in about six seconds (the lock, then the connection), the place is
/// free again, and staff are told it could be neither taken back nor
/// ended.
#[sqlx::test(migrations = "./migrations")]
async fn taking_back_waits_for_a_connection_at_most_three_seconds(db: PgPool) {
    let site = Site::with_mailbox(db);
    const HELD: i64 = 0x7465_7375;
    wait_on_app_sign_ins(&site.db, "DELETE", HELD).await;
    let mut holder = site.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(HELD).execute(&mut *holder).await.unwrap();
    site.state.mailer.fail_app_codes(true);

    let max = site.db.options().get_max_connections() as usize;
    let began = Instant::now();
    let starting = start_from(&site, ANA, PHONE);
    let take_the_pool = async {
        // The take-back waits for its lock: take every other connection,
        // then the take-back's own as soon as it lets it go.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let mut connections = Vec::new();
        for _ in 0..max - 2 {
            connections.push(site.db.acquire().await.unwrap());
        }
        connections.push(site.db.acquire().await.unwrap());
        connections
    };
    let ((status, answer, _), connections) = tokio::join!(starting, take_the_pool);
    let took = began.elapsed();
    assert_eq!((status, answer["error"].as_str()), (503, Some("mail_failed")), "{answer}");
    assert!(took >= Duration::from_millis(5800) && took < Duration::from_secs(10), "{took:?}");
    assert_eq!(site.state.app_sign_in_slots.available_permits(), 4);
    drop(connections);
    holder.rollback().await.unwrap();
    assert_eq!(count(&site.db, "SELECT count(*) FROM app_sign_ins WHERE used_at IS NULL").await, 1);
    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].subject, "In-app sign-in: a request could not be taken back");
    assert!(notices[0].text.contains("could be neither taken back nor ended"), "{}", notices[0].text);
    assert!(!notices[0].text.contains(ANA));
}

/// The limits per network hold for a test account with a fixed code as for
/// everyone: starts, and tries at a code.
#[sqlx::test(migrations = "./migrations")]
async fn a_networks_limits_hold_for_a_fixed_code(db: PgPool) {
    let site = Site::with_config(db, |config| {
        config.sign_in_limits.starts_per_network = 7;
        config.sign_in_limits.verifies_per_network = 3;
    });
    reviewer(&site).await;
    for n in 0..7 {
        let (status, answer) = start_from_network(&site, REVIEWER, n, json!({})).await;
        assert_eq!(status, 200, "{n}: {answer}");
    }
    let (status, answer) = start_from_network(&site, REVIEWER, 7, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")), "{answer}");

    // Another network still gets one; its fourth try at the code does not
    // count as a try any more.
    let (status, _, started) = start_at(&site, "198.51.100.4", REVIEWER, json!({})).await;
    assert_eq!(status, 200);
    let tried = async |code: &str| {
        let body = json!({ "request_id": started.id, "secret": started.secret, "code": code });
        post_json_at(&site, "198.51.100.4", "/auth/email/verify", &body).await.0
    };
    for _ in 0..3 {
        assert_eq!(tried("000000").await, 400);
    }
    assert_eq!(tried("481516").await, 429);
}

/// The subject of the staff mail about many refusals by the network limits.
const MANY_REFUSED: &str = "Sign-in: many tries refused by the network limits this hour";

/// The limits come from the settings: with 2 starts and 3 verify tries a
/// network and an alert at 4 refusals, the third start is refused, and
/// staff are mailed once when the refusals, start's and verify's (the
/// app's and the web form's), reach 4.
#[sqlx::test(migrations = "./migrations")]
async fn set_limits_hold_and_many_refusals_mail_staff_once(db: PgPool) {
    let site = Site::with_config(db, |config| {
        config.sign_in_limits.starts_per_network = 2;
        config.sign_in_limits.verifies_per_network = 3;
        config.sign_in_limits.refusals_alert_at = 4;
    });
    for n in 0..2 {
        assert_eq!(start_from_network(&site, &format!("s{n}@example.test"), n, json!({})).await.0, 200);
    }
    let (status, answer) = start_from_network(&site, "s9@example.test", 9, json!({})).await;
    assert_eq!((status, answer["error"].as_str()), (429, Some("too_many_requests")), "{answer}");
    let unknown = json!({ "request_id": Uuid::new_v4(), "secret": secret().0, "code": "123456" });
    for n in 0..3 {
        assert_eq!(app_verify_from(&site, n, &unknown).await.status(), StatusCode::BAD_REQUEST, "{n}");
    }
    assert_eq!(app_verify_from(&site, 3, &unknown).await.status(), StatusCode::TOO_MANY_REQUESTS);
    let web = web_verify_from(&site, 4, "email=bea%40example.test&code=000000").await;
    assert!(location(&web).contains("notice=code_tries_too_many"), "{}", location(&web));
    assert!(notices_settle(&site, 1).await.is_empty(), "3 refusals are below 4");
    assert_eq!(start_from_network(&site, "s8@example.test", 8, json!({})).await.0, 429);
    let notices = notices_settle(&site, 1).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].to, STAFF);
    assert_eq!(notices[0].subject, MANY_REFUSED);
    assert!(notices[0].text.starts_with("4 sign-in tries were refused this hour."), "{}", notices[0].text);
    assert!(notices[0].text.contains("2 by their network's limit of 2 an hour"), "{}", notices[0].text);
    assert!(!notices[0].text.contains("203.0.113"), "no network in the mail");
    // Once an hour.
    assert_eq!(start_from_network(&site, "s7@example.test", 7, json!({})).await.0, 429);
    assert_eq!(notices_settle(&site, 2).await.len(), 1);
}
