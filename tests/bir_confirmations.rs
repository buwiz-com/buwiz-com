//! The BIR-confirmation push (relay-protocol.md §11, D44 to D46): its
//! checks in order, the DKIM-verified mail, the lines, the routing, the
//! ticket matching, the repeats, the cap and the retention. Every mail is
//! synthetic, built and signed at run time; no key is committed and no
//! test reaches a DNS server. A tester's mail to a test TIN goes the same
//! way (D53).
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in
//! (`docker compose up -d`, then the URL from `.env.example`).

mod common;

use std::collections::HashMap;
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use mail_auth::crypto::{Ed25519Key, RsaKey};
use mail_auth::dkim::DkimSigner;
use mail_auth::dkim::generate::DkimKeyPair;
use mail_auth::headers::HeaderWriter;
use rustls_pki_types::PrivateKeyDer;
use serde_json::json;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::bir_mail::KeyAnswer;
use buwiz_cloud::filing::confirmations;
use buwiz_cloud::filing::submissions::{self, Deployment};
use buwiz_cloud::uptime::keys::hmac_sha256;
use common::*;

const SELECTOR: &str = "buwiz-test";
const ROOT: &str = "123456789";
const TO: &str = "123456789@buwiz.com";
const FROM: &str = "ebirforms-noreply@bir.gov.ph";
const NAME: &str = "123456789001-1601Cv2018-102026.xml";

/// The test keys, generated once per binary: no key is committed.
struct Keys {
    rsa2048: DkimKeyPair,
    rsa1024: DkimKeyPair,
    ed25519: DkimKeyPair,
}

fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| Keys {
        rsa2048: DkimKeyPair::generate_rsa(2048).unwrap(),
        rsa1024: DkimKeyPair::generate_rsa(1024).unwrap(),
        ed25519: DkimKeyPair::generate_ed25519().unwrap(),
    })
}

fn txt(pair: &DkimKeyPair, kind: &str) -> Vec<u8> {
    format!("v=DKIM1; k={kind}; p={}", pair.encoded_public_key()).into_bytes()
}

fn key_name(domain: &str) -> String {
    format!("{SELECTOR}._domainkey.{domain}.")
}

/// The fixed key source: the RSA-2048 record under the test selector.
fn key_source() -> HashMap<String, KeyAnswer> {
    HashMap::from([(key_name("bir.gov.ph"), KeyAnswer::Found(vec![txt(&keys().rsa2048, "rsa")]))])
}

fn ed_key_source() -> HashMap<String, KeyAnswer> {
    HashMap::from([(key_name("bir.gov.ph"), KeyAnswer::Found(vec![txt(&keys().ed25519, "ed25519")]))])
}

fn rsa_key(pair: &DkimKeyPair) -> RsaKey<mail_auth::crypto::Sha256> {
    RsaKey::<mail_auth::crypto::Sha256>::from_key_der(PrivateKeyDer::Pkcs1(pair.private_key().to_vec().into())).unwrap()
}

/// An RFC 2822 date line.
fn rfc2822(at: OffsetDateTime) -> String {
    let weekdays = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} +0000",
        weekdays[at.weekday().number_from_monday() as usize - 1],
        at.day(),
        months[at.month() as usize - 1],
        at.year(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// The confirmation body's BIR lines.
fn bir_lines(file_name: &str, date: &str, time: &str) -> String {
    format!("File name: {file_name}\nDate received by BIR: {date}\nTime received by BIR: {time}\n")
}

fn good_body() -> String {
    bir_lines(NAME, "3 November 2026", "10:43 AM")
}

/// A raw unsigned mail. `headers` are written in order (duplicates
/// included); the body follows with CRLF lines.
fn mail_of(headers: &[(&str, String)], body: &str) -> Vec<u8> {
    let mut raw = String::new();
    for (name, value) in headers {
        raw.push_str(name);
        raw.push_str(": ");
        raw.push_str(value);
        raw.push_str("\r\n");
    }
    raw.push_str("\r\n");
    raw.push_str(&body.replace('\n', "\r\n"));
    raw.into_bytes()
}

/// The base headers of a well-formed mail, in order.
fn base_headers(date: OffsetDateTime) -> Vec<(&'static str, String)> {
    vec![
        ("From", FROM.to_owned()),
        ("To", TO.to_owned()),
        ("Date", rfc2822(date)),
        ("Content-Type", "text/plain; charset=utf-8".to_owned()),
        ("Content-Transfer-Encoding", "7bit".to_owned()),
        ("MIME-Version", "1.0".to_owned()),
        // One per mail built: two builds are never the same signed mail.
        ("Message-ID", format!("<{}@bir.gov.ph>", Uuid::new_v4().simple())),
        ("Subject", "eBIRForms Confirmation".to_owned()),
    ]
}

fn plain_mail(body: &str) -> Vec<u8> {
    mail_of(&base_headers(OffsetDateTime::now_utc()), body)
}

const SIGNED: [&str; 8] =
    ["From", "To", "Date", "Subject", "Content-Type", "Content-Transfer-Encoding", "MIME-Version", "Message-ID"];

fn sign_rsa(raw: &[u8], domain: &str, headers: &[&str], body_length: bool) -> Vec<u8> {
    sign_rsa_with(raw, &keys().rsa2048, domain, headers, body_length)
}

fn sign_rsa_with(raw: &[u8], pair: &DkimKeyPair, domain: &str, headers: &[&str], body_length: bool) -> Vec<u8> {
    let key = rsa_key(pair);
    let signer = DkimSigner::from_key(key)
        .domain(domain)
        .selector(SELECTOR)
        .headers(headers.iter().copied())
        .body_length(body_length);
    let signature = signer.sign(raw).unwrap().to_header();
    let mut signed = signature.into_bytes();
    signed.extend_from_slice(raw);
    signed
}

fn sign_ed(raw: &[u8], headers: &[&str]) -> Vec<u8> {
    let key = Ed25519Key::from_pkcs8_der(keys().ed25519.private_key()).unwrap();
    let signer = DkimSigner::from_key(key).domain("bir.gov.ph").selector(SELECTOR).headers(headers.iter().copied());
    let signature = signer.sign(raw).unwrap().to_header();
    let mut signed = signature.into_bytes();
    signed.extend_from_slice(raw);
    signed
}

fn good_mail() -> Vec<u8> {
    sign_rsa(&plain_mail(&good_body()), "bir.gov.ph", &SIGNED, false)
}

/// The push's JSON body.
fn push_body(delivery_id: &str, envelope_to: &str, received_at: i64, raw: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "delivery_id": delivery_id,
        "envelope_to": envelope_to,
        "received_at": received_at,
        "raw": base64::engine::general_purpose::STANDARD.encode(raw),
    }))
    .unwrap()
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn delivery(test: &str) -> String {
    format!("d-{test}-{}", Uuid::new_v4().simple())
}

async fn push(site: &Site, body: &[u8]) -> axum::response::Response {
    push_signed(site, "api.localhost:3008", body, PUSH_SECRET, now()).await
}

async fn push_signed(site: &Site, host: &str, body: &[u8], secret: &str, timestamp: i64) -> axum::response::Response {
    let mut message = timestamp.to_string().into_bytes();
    message.push(b'.');
    message.extend_from_slice(body);
    let signature = crypto::hex(&hmac_sha256(secret.as_bytes(), &message));
    let request = Request::post("/hooks/bir-confirmations")
        .header("host", host)
        .header("buwiz-timestamp", timestamp.to_string())
        .header("buwiz-signature", format!("sha256={signature}"))
        .body(Body::from(body.to_vec()))
        .unwrap();
    site.send(request).await
}

async fn error_code(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let body: serde_json::Value = serde_json::from_str(&text(response).await).unwrap();
    (status, body["error"]["code"].as_str().unwrap().to_owned())
}

async fn confirmation_id(response: axum::response::Response) -> Uuid {
    let body: serde_json::Value = serde_json::from_str(&text(response).await).unwrap();
    Uuid::parse_str(body["confirmation"]["id"].as_str().unwrap()).unwrap()
}

/// A site with the push on and one approved claim of the envelope's root.
async fn ready(db: &PgPool) -> (Site, Uuid, Uuid) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_branch(&site.db, ana, ROOT, "00001").await;
    (site, ana, claim)
}

/// Backdate every claim's approval an hour, so `decided_at < received_at`
/// holds for a push of now (the check is strict).
async fn age(db: &PgPool) {
    sqlx::query("UPDATE tin_claims SET decided_at = now() - interval '1 hour'").execute(db).await.unwrap();
}

/// A good mail, pushed with `delivery_id` over a body of `body` lines.
async fn push_mail(site: &Site, test: &str, mail: &[u8]) -> axum::response::Response {
    let body = push_body(&delivery(test), TO, now(), mail);
    push(site, &body).await
}

// The push

#[sqlx::test(migrations = "./migrations")]
async fn without_the_secret_the_push_is_dark(db: PgPool) {
    let site = Site::new(db);
    let body = push_body(&delivery("dark"), TO, now(), &good_mail());
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "not_ready"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_body_over_the_limit_is_413_even_with_a_bad_signature(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mut body = push_body(&delivery("big"), TO, now(), &good_mail());
    body.extend(std::iter::repeat_n(b' ', confirmations::MAX_BODY));
    let response = push_signed(&site, "api.localhost:3008", &body, "the wrong secret entirely", now()).await;
    let (status, code) = error_code(response).await;
    assert_eq!((status, code.as_str()), (StatusCode::PAYLOAD_TOO_LARGE, "file_too_big"));
}

#[sqlx::test(migrations = "./migrations")]
async fn signature_and_timestamp_are_checked(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body = push_body(&delivery("sig"), TO, now(), &good_mail());
    // A wrong HMAC, missing headers, a timestamp 301 s off: 401.
    for response in [
        push_signed(&site, "api.localhost:3008", &body, "the wrong secret entirely", now()).await,
        push_signed(&site, "api.localhost:3008", &body, PUSH_SECRET, now() - 301).await,
    ] {
        let (status, code) = error_code(response).await;
        assert_eq!((status, code.as_str()), (StatusCode::UNAUTHORIZED, "bad_signature"));
    }
    let unsigned = Request::post("/hooks/bir-confirmations")
        .header("host", "api.localhost:3008")
        .body(Body::from(body.clone()))
        .unwrap();
    let (status, code) = error_code(site.send(unsigned).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNAUTHORIZED, "bad_signature"));
    // The same body signed with the current time is accepted.
    let response = push_signed(&site, "api.localhost:3008", &body, PUSH_SECRET, now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_json_shape_is_checked(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let raw64 = base64::engine::general_purpose::STANDARD.encode(good_mail());
    let cases: Vec<Vec<u8>> = vec![
        b"not json".to_vec(),
        serde_json::to_vec(&json!({"delivery_id": delivery("j"), "envelope_to": TO, "received_at": now()})).unwrap(),
        serde_json::to_vec(&json!({
            "delivery_id": delivery("j"), "envelope_to": TO, "received_at": now(),
            "raw": format!("{}\n{}", &raw64[..8], &raw64[8..]),
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "delivery_id": "has spaces", "envelope_to": TO, "received_at": now(), "raw": raw64,
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "delivery_id": "", "envelope_to": TO, "received_at": now(), "raw": raw64,
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "delivery_id": delivery("j"), "envelope_to": "12345678@buwiz.com", "received_at": now(), "raw": raw64,
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "delivery_id": delivery("j"), "envelope_to": "123456789@elsewhere.com", "received_at": now(), "raw": raw64,
        }))
        .unwrap(),
    ];
    for body in cases {
        let (status, code) = error_code(push(&site, &body).await).await;
        assert_eq!((status, code.as_str()), (StatusCode::BAD_REQUEST, "bad_request"));
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn another_host_gets_a_plain_404(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body = push_body(&delivery("host"), TO, now(), &good_mail());
    for host in ["account.localhost:3008", "ebirforms.localhost:3008", "elsewhere.example.com"] {
        let response = push_signed(&site, host, &body, PUSH_SECRET, now()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{host}");
        assert_eq!(text(response).await, "not found");
    }
    let response = push_signed(&site, "api.localhost:3008", &body, PUSH_SECRET, now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

// D44

#[sqlx::test(migrations = "./migrations")]
async fn a_good_rsa_mail_is_stored_and_opens_with_its_context(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let response = push_mail(&site, "rsa", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (Vec<u8>, Vec<u8>, Uuid) =
        sqlx::query_as("SELECT raw_nonce, raw_ciphertext, claim_id FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    let opened =
        crypto::open(&site.state.config.document_key, &confirmations::context(id, row.2), &row.0, &row.1).unwrap();
    assert_eq!(opened, mail);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_good_ed25519_mail_is_stored(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), ed_key_source());
    let (ana, _) = site.person("ana@example.test").await;
    add_branch(&site.db, ana, ROOT, "00001").await;
    let mail = sign_ed(&plain_mail(&good_body()), &SIGNED);
    let response = push_mail(&site, "ed", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

/// Sign and push one mail built from `headers` and the good body.
async fn push_signed_mail(
    site: &Site,
    test: &str,
    headers: &[(&str, String)],
    signed: &[&str],
) -> axum::response::Response {
    let mail = sign_rsa(&mail_of(headers, &good_body()), "bir.gov.ph", signed, false);
    push_mail(site, test, &mail).await
}

#[sqlx::test(migrations = "./migrations")]
async fn the_header_checks_refuse_other_mails(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let at = OffsetDateTime::now_utc();
    let base = base_headers(at);
    let set = |name: &str, value: &str| -> Vec<(&'static str, String)> {
        base.iter().map(|(n, v)| if *n == name { (*n, value.to_owned()) } else { (*n, v.clone()) }).collect()
    };
    // Exactly one From/To/Date, the To the envelope's, the Date in window.
    type Case = (&'static str, Vec<(&'static str, String)>, Vec<&'static str>);
    let mut cases: Vec<Case> = vec![
        ("from-other", set("From", "other@bir.gov.ph"), SIGNED.to_vec()),
        ("to-other", set("To", "999999999@buwiz.com"), SIGNED.to_vec()),
        ("date-old", set("Date", &rfc2822(at - Duration::days(7) - Duration::minutes(1))), SIGNED.to_vec()),
        ("date-ahead", set("Date", &rfc2822(at + Duration::minutes(70))), SIGNED.to_vec()),
    ];
    // Two From, two To, a To with two addresses, two Content-Type.
    let mut two_from = base.clone();
    two_from.push(("From", "second@bir.gov.ph".to_owned()));
    cases.push(("two-from", two_from, SIGNED.to_vec()));
    let mut two_to = base.clone();
    two_to.push(("To", TO.to_owned()));
    cases.push(("two-to", two_to, SIGNED.to_vec()));
    cases.push(("to-two-addresses", set("To", &format!("{TO}, other@buwiz.com")), SIGNED.to_vec()));
    let mut two_ct = base.clone();
    two_ct.push(("Content-Type", "text/plain".to_owned()));
    cases.push(("two-ct", two_ct, SIGNED.to_vec()));
    for (test, headers, signed) in &cases {
        let (status, code) = error_code(push_signed_mail(&site, test, headers, signed).await).await;
        assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"), "{test}");
    }
    // The oldest and the newest Date that count.
    for (test, date) in
        [("date-oldest", at - Duration::days(7) + Duration::minutes(5)), ("date-newest", at + Duration::minutes(55))]
    {
        let response = push_signed_mail(&site, test, &set("Date", &rfc2822(date)), &SIGNED).await;
        assert_eq!(response.status(), StatusCode::CREATED, "{test}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_subdomain_signature_does_not_count(db: PgPool) {
    // Signed for mail.bir.gov.ph and served there: a subdomain never counts.
    let mut source = key_source();
    source.insert(key_name("mail.bir.gov.ph"), KeyAnswer::Found(vec![txt(&keys().rsa2048, "rsa")]));
    let site = Site::with_bir_mail(db.clone(), source);
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&site.db, ana, ROOT, "approved").await;
    let mail = sign_rsa(&plain_mail(&good_body()), "mail.bir.gov.ph", &SIGNED, false);
    let (status, code) = error_code(push_mail(&site, "sub", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_body_length_tag_does_not_count(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = sign_rsa(&plain_mail(&good_body()), "bir.gov.ph", &SIGNED, true);
    let (status, code) = error_code(push_mail(&site, "len", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_h_without_to_does_not_count(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let signed: Vec<&str> = SIGNED.iter().copied().filter(|name| *name != "To").collect();
    let mail = sign_rsa(&plain_mail(&good_body()), "bir.gov.ph", &signed, false);
    let (status, code) = error_code(push_mail(&site, "h-no-to", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_1024_bit_key_does_not_count(db: PgPool) {
    let mut source = key_source();
    source.insert(key_name("bir.gov.ph"), KeyAnswer::Found(vec![txt(&keys().rsa1024, "rsa")]));
    let site = Site::with_bir_mail(db.clone(), source);
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&site.db, ana, ROOT, "approved").await;
    let mail = sign_rsa_with(&plain_mail(&good_body()), &keys().rsa1024, "bir.gov.ph", &SIGNED, false);
    let (status, code) = error_code(push_mail(&site, "weak", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_changed_body_fails_the_signature(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mut mail = good_mail();
    // Change the body after signing: the hash fails.
    let at = mail.windows(4).position(|window| window == b"\r\n\r\n").unwrap() + 4;
    mail[at] = b'X';
    let (status, code) = error_code(push_mail(&site, "changed", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_content_type_added_after_signing_does_not_count(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // Signed with an h= that lacks Content-Type, the header present in the
    // mail (as added after signing): the signature itself verifies, yet
    // h= does not cover a header the mail has.
    let signed: Vec<&str> = SIGNED.iter().copied().filter(|name| *name != "Content-Type").collect();
    let mail = sign_rsa(&plain_mail(&good_body()), "bir.gov.ph", &signed, false);
    let (status, code) = error_code(push_mail(&site, "ct-added", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_authentication_results_header_counts_for_nothing(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // `Authentication-Results: dkim=pass` on a mail whose signature fails:
    // a header that reports a check counts for nothing (D44).
    let mut headers = base_headers(OffsetDateTime::now_utc());
    headers.push(("Authentication-Results", "mx.example.com; dkim=pass".to_owned()));
    let mut mail = sign_rsa(&mail_of(&headers, &good_body()), "bir.gov.ph", &SIGNED, false);
    let at = mail.windows(4).position(|window| window == b"\r\n\r\n").unwrap() + 4;
    mail[at] = b'X';
    let (status, code) = error_code(push_mail(&site, "authres", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_missing_content_type_passes(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // Neither Content-Type nor Content-Transfer-Encoding on the mail: RFC
    // 2045's defaults, and h= need not name them.
    let headers: Vec<(&'static str, String)> = base_headers(OffsetDateTime::now_utc())
        .into_iter()
        .filter(|(name, _)| *name != "Content-Type" && *name != "Content-Transfer-Encoding")
        .collect();
    let mail = sign_rsa(&mail_of(&headers, &good_body()), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "no-ct", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[sqlx::test(migrations = "./migrations")]
async fn no_key_record_is_not_bir_a_failed_lookup_is_try_later(db: PgPool) {
    // No record at all: a final refusal.
    let site = Site::with_bir_mail(db.clone(), HashMap::new());
    let (ana, _) = site.person("ana@example.test").await;
    add_branch(&site.db, ana, ROOT, "00001").await;
    let mail = good_mail();
    let body = push_body(&delivery("nokey"), TO, now(), &mail);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));

    // A failed lookup: 503, nothing stored. Once the key is there, 201.
    let mut failing = HashMap::new();
    failing.insert(key_name("bir.gov.ph"), KeyAnswer::Failed);
    let site = Site::with_bir_mail(db.clone(), failing);
    let delivery_id = delivery("failkey");
    let body = push_body(&delivery_id, TO, now(), &mail);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "try_later"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&db).await.unwrap();
    assert_eq!(count, 0);

    let site = Site::with_bir_mail(db.clone(), key_source());
    let response = push(&site, &body).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

// Lines

#[sqlx::test(migrations = "./migrations")]
async fn no_file_name_line_is_not_confirmation(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body_text = "Date received by BIR: 3 November 2026\nTime received by BIR: 10:43 AM\n";
    let mail = sign_rsa(&plain_mail(body_text), "bir.gov.ph", &SIGNED, false);
    let (status, code) = error_code(push_mail(&site, "nofile", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_confirmation"));
}

#[sqlx::test(migrations = "./migrations")]
async fn another_root_is_file_tin_mismatch(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = sign_rsa(
        &plain_mail(&bir_lines("999999999001-1601Cv2018-102026.xml", "3 November 2026", "10:43 AM")),
        "bir.gov.ph",
        &SIGNED,
        false,
    );
    let (status, code) = error_code(push_mail(&site, "mismatch", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "file_tin_mismatch"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_name_reads_the_same_with_and_without_the_hash_part(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    for (test, name) in [("hash", "123456789001-1601Cv2018-102026#you@example.com#.xml"), ("plain", NAME)] {
        let mail = sign_rsa(&plain_mail(&bir_lines(name, "3 November 2026", "10:43 AM")), "bir.gov.ph", &SIGNED, false);
        let response = push_mail(&site, test, &mail).await;
        assert_eq!(response.status(), StatusCode::CREATED, "{test}");
        let id = confirmation_id(response).await;
        let row: (String, String) = sqlx::query_as("SELECT form_type, period FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
        assert_eq!(row, ("1601Cv2018".to_owned(), "102026".to_owned()), "{test}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn two_file_name_lines_store_the_first_without_a_form(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body_text = format!(
        "File name: {NAME}\nFile name: 123456789001-2550Q-102026.xml\nDate received by BIR: 3 November 2026\nTime received by BIR: 10:43 AM\n"
    );
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "twofiles", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (String, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT file_name, form_type, ticket_jti FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(row.0, NAME);
    assert_eq!(row.1, None);
    assert_eq!(row.2, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_multipart_mail_reads_the_plain_part_and_names_its_ticket(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    // The lines in both parts, the plain part's own differ: the text/plain
    // part only is read.
    let boundary = "test-boundary-42";
    let plain_lines = bir_lines(NAME, "3 November 2026", "10:43 AM").replace('\n', "\r\n");
    let html_lines = bir_lines("123456789001-2550Q-999999.xml", "1 January 2020", "1:00 AM").replace('\n', "\r\n");
    let body_text = format!(
        "--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{plain_lines}\r\n--{boundary}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body>{html_lines}</body></html>\r\n--{boundary}--\r\n"
    );
    let headers: Vec<(&'static str, String)> = base_headers(OffsetDateTime::now_utc())
        .into_iter()
        .map(|(name, value)| {
            if name == "Content-Type" {
                (name, format!("multipart/alternative; boundary={boundary}"))
            } else {
                (name, value)
            }
        })
        .collect();
    let mail = sign_rsa(&mail_of(&headers, &body_text), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "multipart", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (String, String) = sqlx::query_as("SELECT form_type, period FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(row, ("1601Cv2018".to_owned(), "102026".to_owned()));
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
}

// Routing

/// A claim with a chosen branch, approved now.
async fn add_branch(db: &PgPool, account_id: Uuid, root: &str, branch: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, 'Juan', 'approved', now() - interval '1 hour', 'staff') RETURNING id",
    )
    .bind(account_id)
    .bind(root)
    .bind(branch)
    .fetch_one(db)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn routing_answers(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    let mail = good_mail();
    // No approved row: no_address.
    let (status, code) = error_code(push_mail(&site, "none", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_address"));

    // A row approved after the mail's received_at: no_address.
    add_claim(&site.db, ana, ROOT, "approved").await;
    let body = push_body(&delivery("late"), TO, now() - 3600, &mail);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_address"));

    // A branch nobody holds, and no head office either: no_owner. The one
    // row is branch 00002, the file name names branch 00001.
    age(&site.db).await;
    sqlx::query("UPDATE tin_claims SET branch_code = '00002'").execute(&site.db).await.unwrap();
    let body = push_body(&delivery("branch"), TO, now(), &mail);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_owner"));

    // A test root's address takes no mail of the BIR's, with a row too.
    add_test_tin(&site.db, ana, TEST_ROOT, "00000").await;
    let (status, code) = error_code(push_to(&site, TEST_ROOT, &bir_mail_to_a_test_tin()).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_for_a_branch_on_no_account_goes_to_the_head_office_without_a_ticket(db: PgPool) {
    let site = Site::with_bir_mail_config(db.clone(), key_source(), |config| config.tin_mail = TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    add_branch(&site.db, ana, ROOT, "00002").await;
    let head_office = add_branch(&site.db, ana, ROOT, "00000").await;
    // The head office sent the same form for the same month in that minute.
    let device = TestDevice::new(&site.db, ana).await;
    add_send(
        &site.db,
        ana,
        device.device_id,
        head_office,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    // The file name names branch 00001.
    let response = push_mail(&site, "head-office", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let answer = text(app_get(&site, &device.token, &format!("/api/bir-confirmations/{id}")).await).await;
    let item = serde_json::from_str::<serde_json::Value>(&answer).unwrap()["confirmation"].clone();
    assert_eq!(item["profile_id"], head_office.to_string());
    assert_eq!(item["tin"], "123-456-789-00001");
    assert!(item["ticket"].is_null(), "{item}");
    assert_eq!(item["sent_through_share"], false);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_for_a_branch_approved_after_it_came_never_goes_to_another_accounts_head_office(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    add_branch(&site.db, ana, ROOT, "00000").await;
    let branch = add_branch(&site.db, bea, ROOT, "00001").await;
    sqlx::query("UPDATE tin_claims SET decided_at = now() + interval '1 hour' WHERE id = $1")
        .bind(branch)
        .execute(&site.db)
        .await
        .unwrap();
    let (status, code) = error_code(push_mail(&site, "later-branch", &good_mail()).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_owner"));
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(stored, 0);
}

// The test TINs' letters

const TEST_ROOT: &str = "000000000";
const TESTER: &str = "tester@example.test";

/// The keys of the BIR and of the tester's domain.
fn both_keys() -> HashMap<String, KeyAnswer> {
    let mut source = key_source();
    source.insert(key_name("example.test"), KeyAnswer::Found(vec![txt(&keys().rsa2048, "rsa")]));
    source
}

/// A site that takes [`TESTER`]'s mail.
fn site_with_tester(db: &PgPool) -> Site {
    Site::with_bir_mail_config(db.clone(), both_keys(), |config| {
        config.tin_mail = TinMail::Test;
        config.tin_test_sender = Some(TESTER.into());
    })
}

/// A mail from `from` to the address of `root`, signed for example.test as
/// everyday mail services sign: the content headers are not covered.
fn typed_mail(from: &str, root: &str) -> Vec<u8> {
    typed_words(from, root, "Hello box", "Does this letter arrive?\n")
}

/// [`typed_mail`] with its own subject and text.
fn typed_words(from: &str, root: &str, subject: &str, body: &str) -> Vec<u8> {
    let headers = [
        ("From", format!("Tess Santos <{from}>")),
        ("To", format!("{root}@buwiz.com")),
        ("Date", rfc2822(OffsetDateTime::now_utc())),
        ("Message-ID", format!("<{}@example.test>", Uuid::new_v4().simple())),
        ("Subject", subject.to_owned()),
        ("X-Mailer", "Pocket Mail".to_owned()),
        ("MIME-Version", "1.0".to_owned()),
        ("Content-Type", "text/plain; charset=utf-8".to_owned()),
    ];
    let signed = ["To", "Subject", "Message-ID", "Date", "From", "MIME-Version"];
    sign_rsa(&mail_of(&headers, body), "example.test", &signed, false)
}

/// A mail of the BIR's, all in order but for its address: a test TIN's.
fn bir_mail_to_a_test_tin() -> Vec<u8> {
    let headers: Vec<(&'static str, String)> = base_headers(OffsetDateTime::now_utc())
        .into_iter()
        .map(|(name, value)| if name == "To" { (name, format!("{TEST_ROOT}@buwiz.com")) } else { (name, value) })
        .collect();
    let body_text = bir_lines("000000000001-1601Cv2018-102026.xml", "3 November 2026", "10:43 AM");
    sign_rsa(&mail_of(&headers, &body_text), "bir.gov.ph", &SIGNED, false)
}

/// `mail`, pushed for the address of `root`.
async fn push_to(site: &Site, root: &str, mail: &[u8]) -> axum::response::Response {
    push(site, &push_body(&delivery("to"), &format!("{root}@buwiz.com"), now(), mail)).await
}

#[sqlx::test(migrations = "./migrations")]
async fn a_testers_mail_is_a_test_letter_in_the_practice_accounts_box(db: PgPool) {
    let site = site_with_tester(&db);
    // Another account holds the head office of the same test TIN.
    let (ana, _) = site.person("ana@example.test").await;
    add_test_tin(&site.db, ana, TEST_ROOT, "00000").await;
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    let row = add_test_tin(&site.db, pia, TEST_ROOT, "00001").await;
    let response = push_to(&site, TEST_ROOT, &typed_mail(TESTER, TEST_ROOT)).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let stored: (Uuid, bool, String, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT claim_id, test, file_name, form_type, ticket_jti FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(stored, (row, true, String::new(), None, None));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_testers_mail_keeps_their_words_and_nothing_else_of_theirs(db: PgPool) {
    let site = site_with_tester(&db);
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    let response = push_to(&site, TEST_ROOT, &typed_mail(TESTER, TEST_ROOT)).await;
    let id = confirmation_id(response).await;
    let app = app_token(&site.db, pia).await;
    let raw = text(app_get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await).await;
    let mail = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
    let words = mail.body_text(0).unwrap();
    assert_eq!(words.lines().next(), Some("Hello box"), "the subject is the first line");
    assert!(words.contains("Does this letter arrive?"), "{words}");
    for theirs in ["example.test", "Tess Santos", "Pocket Mail", "From:", "X-Mailer", "Message-ID", "DKIM"] {
        assert!(!raw.contains(theirs) && !words.contains(theirs), "{theirs}: {raw}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_testers_own_address_is_in_none_of_the_words_that_are_kept(db: PgPool) {
    let site = site_with_tester(&db);
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    let mail = typed_words(
        TESTER,
        TEST_ROOT,
        "Re: Tester@Example.test",
        "Yes, it did.\n\nOn Monday <TESTER@EXAMPLE.TEST> wrote:\n> Does this letter arrive?\n--\ntester@example.test\n",
    );
    let response = push_to(&site, TEST_ROOT, &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let app = app_token(&site.db, pia).await;
    let raw = text(app_get(&site, &app, &format!("/api/bir-confirmations/{id}/raw")).await).await;
    let mail = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
    let words = mail.body_text(0).unwrap().replace("\r\n", "\n");
    assert_eq!(
        words.trim_end(),
        "Re: your own address\n\nYes, it did.\n\nOn Monday <your own address> wrote:\n\
         > Does this letter arrive?\n--\nyour own address"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_testers_mail_pushed_again_is_200(db: PgPool) {
    let site = site_with_tester(&db);
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    let mail = typed_mail(TESTER, TEST_ROOT);
    let first = push_to(&site, TEST_ROOT, &mail).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let again = push_to(&site, TEST_ROOT, &mail).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn without_a_tester_a_test_tin_takes_no_mail(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), both_keys());
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    let (status, code) = error_code(push_to(&site, TEST_ROOT, &typed_mail(TESTER, TEST_ROOT)).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_tin_takes_only_the_testers_mail_and_only_a_test_tin_does(db: PgPool) {
    let site = site_with_tester(&db);
    let (pia, _) = site.person("pia@example.test").await;
    make_practice(&site.db, pia).await;
    add_test_tin(&site.db, pia, TEST_ROOT, "00000").await;
    let (ana, _) = site.person("ana@example.test").await;
    add_branch(&site.db, ana, ROOT, "00000").await;
    for (what, root, mail) in [
        ("another address at the tester's domain", TEST_ROOT, typed_mail("other@example.test", TEST_ROOT)),
        ("the BIR's own mail to a test TIN", TEST_ROOT, bir_mail_to_a_test_tin()),
        ("the tester's mail to an ordinary TIN", ROOT, typed_mail(TESTER, ROOT)),
    ] {
        let (status, code) = error_code(push_to(&site, root, &mail).await).await;
        assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"), "{what}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_testers_mail_to_a_test_tin_on_no_account_is_no_address(db: PgPool) {
    let site = site_with_tester(&db);
    let (status, code) = error_code(push_to(&site, TEST_ROOT, &typed_mail(TESTER, TEST_ROOT)).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_address"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_banned_owners_row_stores(db: PgPool) {
    let (site, ana, _) = ready(&db).await;
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = $2, ban_reason = 'test' WHERE id = $1")
        .bind(ana)
        .bind(ana)
        .execute(&site.db)
        .await
        .unwrap();
    let response = push_mail(&site, "banned", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branchless_name_routes(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    // Nine digits: unreadable as a send's name, so no branch. To the head
    // office first, whoever holds it: bea's 00000 wins over ana's lower
    // branch, and without the head-office step two accounts would be
    // no_owner.
    let body_text = bir_lines("123456789-1601Cv2018-102026.xml", "3 November 2026", "10:43 AM");
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);

    add_branch(&site.db, ana, ROOT, "00002").await;
    add_branch(&site.db, bea, ROOT, "00000").await;
    let response = push_mail(&site, "head", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let branch: String = sqlx::query_scalar(
        "SELECT t.branch_code FROM tin_confirmations c JOIN tin_claims t ON t.id = c.claim_id WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(branch, "00000");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branchless_name_falls_to_the_one_accounts_lowest_branch(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    // No head office; one account holds every row: its lowest branch.
    add_branch(&site.db, ana, ROOT, "00003").await;
    add_branch(&site.db, ana, ROOT, "00002").await;
    let body_text = bir_lines("123456789-1601Cv2018-102026.xml", "3 November 2026", "10:43 AM");
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "lowest", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let branch: String = sqlx::query_scalar(
        "SELECT t.branch_code FROM tin_confirmations c JOIN tin_claims t ON t.id = c.claim_id WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert_eq!(branch, "00002");
    // A name without form or period names no ticket.
    let form: Option<String> = sqlx::query_scalar("SELECT form_type FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(form, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branchless_name_with_two_accounts_is_no_owner(db: PgPool) {
    let site = Site::with_bir_mail(db.clone(), key_source());
    let (ana, _) = site.person("ana@example.test").await;
    let (bea, _) = site.person("bea@example.test").await;
    add_branch(&site.db, ana, ROOT, "00002").await;
    add_branch(&site.db, bea, ROOT, "00003").await;
    let body_text = bir_lines("123456789-1601Cv2018-102026.xml", "3 November 2026", "10:43 AM");
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    let (status, code) = error_code(push_mail(&site, "twoacct", &mail).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::NOT_FOUND, "no_owner"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_date_without_a_time_names_no_ticket(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    // A send that would be named were the minute readable: the unreadable
    // time is the only reason nothing is.
    let device = TestDevice::new(&site.db, ana).await;
    add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    // Both lines there, the time unreadable: stored, no receipt minute.
    let body_text = bir_lines(NAME, "3 November 2026", "noonish");
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "notime", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (Option<OffsetDateTime>, Option<Uuid>) =
        sqlx::query_as("SELECT bir_received_at, ticket_jti FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(row, (None, None));
}

// Tickets

/// Manila 3 November 2026, 10:43 AM, the good body's receipt minute.
fn receipt() -> OffsetDateTime {
    use time::{Date, Month, Time};
    Date::from_calendar_date(2026, Month::November, 3)
        .unwrap()
        .with_time(Time::from_hms(10, 43, 0).unwrap())
        .assume_offset(buwiz_cloud::uptime::keys::MANILA)
}

/// A ticket and its submission, a send of `status` started `sending_since`.
#[allow(clippy::too_many_arguments)]
async fn add_send(
    db: &PgPool,
    account_id: Uuid,
    device_id: Uuid,
    claim_id: Uuid,
    form: &str,
    period: &str,
    status: &str,
    sending_since: OffsetDateTime,
    sent_at: Option<OffsetDateTime>,
) -> Uuid {
    let jti = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status, sending_since, sent_at, ticket_jti, device_id)
         VALUES ($1, $2, $3, $4, $5, 'f#you@example.com#.xml', decode('aa', 'hex'), $6, $7, $8, $1, $9)",
    )
    .bind(jti)
    .bind(account_id)
    .bind(claim_id)
    .bind(form)
    .bind(period)
    .bind(status)
    .bind(sending_since)
    .bind(sent_at)
    .bind(device_id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
             idempotency_key, jws, expires_at, submission_id, used_at)
         VALUES ($1, $2, $3, $4, $5, $6, decode('aa', 'hex'), 'you@example.com', $7, 'h.c.s',
             now() + interval '5 minutes', $1, now())",
    )
    .bind(jti)
    .bind(account_id)
    .bind(device_id)
    .bind(claim_id)
    .bind(form)
    .bind(period)
    .bind(format!("k-{jti}"))
    .execute(db)
    .await
    .unwrap();
    jti
}

async fn named_ticket(db: &PgPool, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT ticket_jti FROM tin_confirmations WHERE id = $1").bind(id).fetch_one(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_sent_send_covering_the_minute_is_named_and_other_periods_are_not(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // Covers the receipt minute (02:42-02:44 UTC spans it).
    let sent = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    // Another period: not named.
    add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "092026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    let response = push_mail(&site, "sent", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(sent));
}

#[sqlx::test(migrations = "./migrations")]
async fn two_sends_in_the_same_minute_name_none(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    for _ in 0..2 {
        add_send(
            &site.db,
            ana,
            device.device_id,
            claim,
            "1601Cv2018",
            "102026",
            "sent",
            receipt() - Duration::minutes(1),
            Some(receipt() + Duration::minutes(1)),
        )
        .await;
    }
    let response = push_mail(&site, "tie", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_unknown_send_covering_the_minute_wins_over_a_later_resend(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // The unknown send's span (sending_since..+10min) covers the minute:
    // distance 0. The resend starts after the minute, so it is farther.
    let unknown = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "unknown",
        receipt() - Duration::minutes(5),
        None,
    )
    .await;
    add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() + Duration::minutes(2),
        Some(receipt() + Duration::minutes(3)),
    )
    .await;
    let response = push_mail(&site, "unknown", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(unknown));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_grantees_send_through_a_file_grant_is_named(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let (bea, _) = site.person("bea@example.test").await;
    let bea_claim = add_claim(&site.db, bea, "987654321", "approved").await;
    let device = TestDevice::new(&site.db, bea).await;
    // Bea's ticket names her own row; the grant audit links it to Ana's.
    let jti = add_send(
        &site.db,
        bea,
        device.device_id,
        bea_claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    sqlx::query(
        "INSERT INTO grant_audit (action, owner_account_id, grantee_account_id, owner_claim_id, grantee_claim_id, ticket_jti)
         VALUES ('filed', $1, $2, $3, $4, $5)",
    )
    .bind(ana)
    .bind(bea)
    .bind(claim)
    .bind(bea_claim)
    .bind(jti)
    .execute(&site.db)
    .await
    .unwrap();
    let response = push_mail(&site, "grant", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_ticket_named_once_is_not_named_again(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    let first = push_mail(&site, "first", &good_mail()).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(named_ticket(&site.db, confirmation_id(first).await).await, Some(jti));
    // A second confirmation of the same minute names nothing.
    let second = push_mail(&site, "second", &good_mail()).await;
    assert_eq!(second.status(), StatusCode::CREATED);
    assert_eq!(named_ticket(&site.db, confirmation_id(second).await).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_matching_send_still_in_flight_is_try_later_then_named(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // `sending` for 2 minutes: the receipt minute is in its span and the
    // send is young, so the push waits for its outcome.
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(2),
        None,
    )
    .await;
    // The receipt minute must be within the young send's span: put the
    // body's date and time now-ish in Manila.
    let now_manila = OffsetDateTime::now_utc().to_offset(buwiz_cloud::uptime::keys::MANILA);
    let months = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let date_line = format!("{} {} {}", now_manila.day(), months[now_manila.month() as usize - 1], now_manila.year());
    let hour12 = match now_manila.hour() % 12 {
        0 => 12,
        h => h,
    };
    let time_line =
        format!("{}:{:02} {}", hour12, now_manila.minute(), if now_manila.hour() < 12 { "AM" } else { "PM" });
    let mail = sign_rsa(&plain_mail(&bir_lines(NAME, &date_line, &time_line)), "bir.gov.ph", &SIGNED, false);
    let body = push_body(&delivery("inflight"), TO, now(), &mail);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "try_later"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 0);
    // Once it is `sent`, the push is 201 and the ticket is named.
    sqlx::query("UPDATE submissions SET status = 'sent', sent_at = now() WHERE ticket_jti = $1")
        .bind(jti)
        .execute(&site.db)
        .await
        .unwrap();
    let response = push(&site, &body).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
}

/// A signed mail whose receipt minute is now, Manila time.
fn mail_for_now() -> Vec<u8> {
    let now_manila = OffsetDateTime::now_utc().to_offset(buwiz_cloud::uptime::keys::MANILA);
    let months = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let date_line = format!("{} {} {}", now_manila.day(), months[now_manila.month() as usize - 1], now_manila.year());
    let hour12 = match now_manila.hour() % 12 {
        0 => 12,
        h => h,
    };
    let time_line =
        format!("{}:{:02} {}", hour12, now_manila.minute(), if now_manila.hour() < 12 { "AM" } else { "PM" });
    sign_rsa(&plain_mail(&bir_lines(NAME, &date_line, &time_line)), "bir.gov.ph", &SIGNED, false)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stale_sending_counts_as_unknown_and_staff_are_mailed(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // `sending` for 11 minutes: its span ended within a minute before the
    // receipt minute, inside the 10-minute window, so it fits; it counts as
    // `unknown`, and staff are mailed after the commit.
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(11),
        None,
    )
    .await;
    let mail = mail_for_now();
    let response = push_mail(&site, "stale", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
    assert_marked_unknown(&site.db, jti).await;
    let alerts = stale_alerts(&site);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains(&format!("Confirmation {id} names ticket {jti} on claim {claim}.")), "{alerts:?}");
}

/// The staff alerts about stale sends, by their text.
fn stale_alerts(site: &Site) -> Vec<String> {
    site.state
        .mailer
        .notices()
        .into_iter()
        .filter(|notice| notice.subject.contains("never finished"))
        .map(|notice| notice.text.clone())
        .collect()
}

async fn send_state(db: &PgPool, jti: Uuid) -> (String, Option<String>, Option<OffsetDateTime>) {
    sqlx::query_as("SELECT status, error, purged_at FROM submissions WHERE id = $1")
        .bind(jti)
        .fetch_one(db)
        .await
        .unwrap()
}

/// The stale send is `unknown` as the confirmation is stored, as the hourly
/// upkeep marks it.
async fn assert_marked_unknown(db: &PgPool, jti: Uuid) {
    let (status, error, purged_at) = send_state(db, jti).await;
    assert_eq!(status, "unknown");
    assert_eq!(error.as_deref(), Some("the server stopped while sending"));
    assert!(purged_at.is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stale_sending_tied_with_a_sent_one_names_nothing_and_mails_staff(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // Both spans end at the same instant a minute ago, so both distances
    // to the receipt minute are equal: the tie names nothing, but the
    // stale send still raises its alert.
    let seeded = OffsetDateTime::now_utc();
    add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        seeded - Duration::minutes(15),
        Some(seeded - Duration::minutes(1)),
    )
    .await;
    let stale = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        seeded - Duration::minutes(11),
        None,
    )
    .await;
    let response = push_mail(&site, "stale-tie", &mail_for_now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, None);
    assert_marked_unknown(&site.db, stale).await;
    let alerts = stale_alerts(&site);
    assert_eq!(alerts.len(), 1, "the tie still mails staff: {alerts:?}");
    assert!(alerts[0].contains(&format!("Confirmation {id} fits ticket {stale} on claim {claim} but names no ticket")));
    assert!(!alerts[0].contains("names ticket"), "{alerts:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stale_sending_behind_a_nearer_sent_one_mails_staff(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    // The sent send overlaps the minute, the stale one's span ended a
    // minute before it: the sent one is nearer and is named, and the
    // stale one still mails staff.
    let near = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        OffsetDateTime::now_utc() - Duration::minutes(2),
        Some(OffsetDateTime::now_utc() + Duration::minutes(5)),
    )
    .await;
    let stale = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(12),
        None,
    )
    .await;
    let response = push_mail(&site, "stale-near", &mail_for_now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(near));
    assert_marked_unknown(&site.db, stale).await;
    let alerts = stale_alerts(&site);
    assert_eq!(alerts.len(), 1, "the nearer send wins, the stale one still mails staff: {alerts:?}");
    assert!(
        alerts[0].contains(&format!("Confirmation {id} fits ticket {stale} on claim {claim} but names ticket {near},")),
        "{alerts:?}"
    );

    // A second confirmation that fits the stale send finds it `unknown`:
    // it names it, and staff hear of it once only.
    let again = push_mail(&site, "stale-near-again", &mail_for_now()).await;
    assert_eq!(again.status(), StatusCode::CREATED);
    let second = confirmation_id(again).await;
    assert_eq!(named_ticket(&site.db, second).await, Some(stale));
    assert_eq!(stale_alerts(&site).len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_send_marked_unknown_by_a_confirmation_is_left_alone_by_the_upkeep(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(11),
        None,
    )
    .await;
    // Another stale send the confirmation does not fit (another period):
    // the upkeep still marks it, so the upkeep did run.
    let other = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "092026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(11),
        None,
    )
    .await;
    let response = push_mail(&site, "stale-upkeep", &mail_for_now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_marked_unknown(&site.db, jti).await;
    assert_eq!(send_state(&site.db, other).await.0, "sending");
    let marked = send_state(&site.db, jti).await;

    for deployment in [Deployment::Lab, Deployment::Public] {
        submissions::upkeep(&site.db, deployment).await.unwrap();
        // Not re-marked, not purged again: the row is as the confirmation
        // left it, its purge time included.
        assert_eq!(send_state(&site.db, jti).await, marked);
    }
    assert_marked_unknown(&site.db, other).await;
    assert_eq!(stale_alerts(&site).len(), 1);
}

// Repeats

#[sqlx::test(migrations = "./migrations")]
async fn the_same_push_twice_is_201_then_200(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body = push_body(&delivery("twice"), TO, now(), &good_mail());
    let first = push(&site, &body).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let second = push(&site, &body).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(confirmation_id(second).await, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_mail_under_another_delivery_id_is_200(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let first = push_mail(&site, "one", &mail).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let second = push_mail(&site, "two", &mail).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(confirmation_id(second).await, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_added_received_header_and_a_refolded_b_is_200(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let first = push_mail(&site, "orig", &mail).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    // The same signed mail with a Received header prepended and its b=
    // refolded: the signature still verifies (Received is not signed, and
    // mail-auth drops the b= value, folds included, before hashing) and
    // the decoded b= bytes are the same.
    let text = String::from_utf8(mail.clone()).unwrap();
    let start = text.find("; b=").expect("b= tag") + 4;
    // b= is the last tag mail-auth writes: its value runs to the end of
    // the header, the first CRLF not followed by whitespace.
    let bytes = text.as_bytes();
    let mut end = start;
    loop {
        match bytes[end..].windows(2).position(|window| window == b"\r\n") {
            Some(at) if !matches!(bytes.get(end + at + 2), Some(b' ' | b'\t')) => {
                end += at;
                break;
            }
            Some(at) => end += at + 2,
            None => panic!("the DKIM header never ends"),
        }
    }
    let flat: String = text[start..end].split_whitespace().collect();
    assert!(flat.len() > 32, "a real signature, not a fragment");
    let refolded: String = flat
        .as_bytes()
        .chunks(16)
        .map(|chunk| std::str::from_utf8(chunk).unwrap().to_owned())
        .collect::<Vec<_>>()
        .join("\r\n\t");
    let refolded_mail = format!("{}{}{}", &text[..start], refolded, &text[end..]);
    assert_ne!(refolded_mail, text, "the folding changed");
    let mut changed = b"Received: from mail.bir.gov.ph by mx.example.com; then\r\n".to_vec();
    changed.extend_from_slice(refolded_mail.as_bytes());
    let second = push_mail(&site, "refold", &changed).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(confirmation_id(second).await, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_delivery_id_with_another_mail_is_a_conflict(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let delivery_id = delivery("conflict");
    let first = push(&site, &push_body(&delivery_id, TO, now(), &good_mail())).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    // Another mail under the same delivery id: its own valid signature.
    let other = sign_rsa(
        &plain_mail(&bir_lines("123456789001-2550Q-102026.xml", "3 November 2026", "10:43 AM")),
        "bir.gov.ph",
        &SIGNED,
        false,
    );
    let (status, code) = error_code(push(&site, &push_body(&delivery_id, TO, now(), &other)).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "delivery_conflict"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stored_mail_pushed_again_while_its_lookup_fails_is_503(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let body = push_body(&delivery("retry"), TO, now(), &mail);
    let first = push(&site, &body).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    // DNS failing for now: a retry gets 503 and comes back later.
    let mut failing = HashMap::new();
    failing.insert(key_name("bir.gov.ph"), KeyAnswer::Failed);
    let site = Site::with_bir_mail(db.clone(), failing);
    let (status, code) = error_code(push(&site, &body).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::SERVICE_UNAVAILABLE, "try_later"));
}

#[sqlx::test(migrations = "./migrations")]
async fn two_pushes_of_one_mail_end_one_201_one_200(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let body_one = push_body(&delivery("race-one"), TO, now(), &mail);
    let body_two = push_body(&delivery("race-two"), TO, now(), &mail);
    let (first, second) = tokio::join!(push(&site, &body_one), push(&site, &body_two));
    let mut statuses = [first.status(), second.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CREATED], "one 201, one 200");
    let ids = [confirmation_id(first).await, confirmation_id(second).await];
    assert_eq!(ids[0], ids[1]);
}

// Cap and retention

#[sqlx::test(migrations = "./migrations")]
async fn past_a_thousand_staff_are_mailed_once_and_the_answer_is_201(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let _ = ana;
    // 1,000 stored rows on the claim, none of them this mail's.
    sqlx::query(
        "INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, received_at, signing_domain, size_bytes)
         SELECT gen_random_uuid(), $1, 'seed-' || g, decode(md5(g::text), 'hex'), decode('00', 'hex'), decode('01', 'hex'), 'seed.xml', now(), 'bir.gov.ph', 10
         FROM generate_series(1, 1000) g",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();
    let response = push_mail(&site, "cap", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    // The insert past it answers 201 too, but the alert fires once, on the
    // insert that first passes the cap.
    let other = sign_rsa(
        &plain_mail(&bir_lines("123456789001-2550Q-102026.xml", "3 November 2026", "10:43 AM")),
        "bir.gov.ph",
        &SIGNED,
        false,
    );
    let second = push_mail(&site, "cap2", &other).await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let notices = site.state.mailer.notices();
    let alerts: Vec<_> = notices.iter().filter(|notice| notice.subject.contains("1,000")).collect();
    assert_eq!(alerts.len(), 1, "one alert for two pushes past the cap: {notices:?}");
    assert!(alerts[0].text.contains(&claim.to_string()) && alerts[0].text.contains(&id.to_string()));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_upkeep_deletes_a_removed_rows_and_old_confirmations(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let _ = ana;
    let response = push_mail(&site, "keep", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    // Old: over 400 days.
    sqlx::query("UPDATE tin_confirmations SET received_at = now() - interval '401 days' WHERE id = $1")
        .bind(id)
        .execute(&site.db)
        .await
        .unwrap();
    confirmations::upkeep(&site.db).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    // Removed: the row is no longer approved.
    let response = push_mail(&site, "removed", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let second = confirmation_id(response).await;
    sqlx::query("UPDATE tin_claims SET status = 'removed' WHERE id = $1").bind(claim).execute(&site.db).await.unwrap();
    confirmations::upkeep(&site.db).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE id = $1")
        .bind(second)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_upkeep_keeps_a_paused_rows_confirmations(db: PgPool) {
    let (site, _, claim) = ready(&db).await;
    let response = push_mail(&site, "paused", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    sqlx::query("UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'test' WHERE id = $1")
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    confirmations::upkeep(&site.db).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_the_grantee_clears_the_link_deleting_the_owner_the_row(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let (bea, bea_cookie) = site.person("bea@example.test").await;
    let bea_claim = add_claim(&site.db, bea, "987654321", "approved").await;
    let device = TestDevice::new(&site.db, bea).await;
    let jti = add_send(
        &site.db,
        bea,
        device.device_id,
        bea_claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    sqlx::query(
        "INSERT INTO grant_audit (action, owner_account_id, grantee_account_id, owner_claim_id, grantee_claim_id, ticket_jti)
         VALUES ('filed', $1, $2, $3, $4, $5)",
    )
    .bind(ana)
    .bind(bea)
    .bind(claim)
    .bind(bea_claim)
    .bind(jti)
    .execute(&site.db)
    .await
    .unwrap();
    let response = push_mail(&site, "links", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
    // Deleting the grantee's account takes its tickets and clears the
    // link; the confirmation stays.
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(bea).execute(&site.db).await.unwrap();
    let _ = bea_cookie;
    let row: (i64, Option<Uuid>) =
        sqlx::query_as("SELECT count(*) OVER (), ticket_jti FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(row.1, None);
    // Deleting the owner's account deletes it with the row.
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(ana).execute(&site.db).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

// Round 2 additions

#[sqlx::test(migrations = "./migrations")]
async fn the_upkeep_deletes_a_revoked_rows_confirmations(db: PgPool) {
    let (site, _, claim) = ready(&db).await;
    let response = push_mail(&site, "revoked", &good_mail()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    sqlx::query("UPDATE tin_claims SET status = 'revoked' WHERE id = $1").bind(claim).execute(&site.db).await.unwrap();
    confirmations::upkeep(&site.db).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_push_of_64_to_256_kib_is_read(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // Padding lines after the good ones keep the mail valid; the whole
    // push body lands inside 64 to 256 KiB.
    let mut body_text = good_body();
    while body_text.len() < 100 * 1024 {
        body_text.push_str("The quick brown fox jumps over the lazy dog, again and again.\n");
    }
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    let body = push_body(&delivery("big"), TO, now(), &mail);
    assert!(body.len() > 64 * 1024 && body.len() < 256 * 1024, "push of {} bytes", body.len());
    let response = push(&site, &body).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_content_length_over_the_limit_is_413_before_the_body_is_read(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body = push_body(&delivery("cl"), TO, now(), &good_mail());
    let timestamp = now();
    let mut message = timestamp.to_string().into_bytes();
    message.push(b'.');
    message.extend_from_slice(&body);
    let signature = crypto::hex(&hmac_sha256(PUSH_SECRET.as_bytes(), &message));
    // The header claims more than the limit; the body itself is small and
    // never read.
    let request = Request::post("/hooks/bir-confirmations")
        .header("host", "api.localhost:3008")
        .header("content-length", (confirmations::MAX_BODY + 1).to_string())
        .header("buwiz-timestamp", timestamp.to_string())
        .header("buwiz-signature", format!("sha256={signature}"))
        .body(Body::from(body))
        .unwrap();
    let response = site.send(request).await;
    let (status, code) = error_code(response).await;
    assert_eq!((status, code.as_str()), (StatusCode::PAYLOAD_TOO_LARGE, "file_too_big"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_multipart_mixed_mail_reads_the_plain_part_even_after_the_html_part(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sent",
        receipt() - Duration::minutes(1),
        Some(receipt() + Duration::minutes(1)),
    )
    .await;
    // multipart/mixed, the HTML part first: the first text/plain part is
    // read, not the HTML.
    let boundary = "test-mixed-boundary";
    let plain_lines = bir_lines(NAME, "3 November 2026", "10:43 AM").replace('\n', "\r\n");
    let html = "<html><body><p>No usable lines here.</p></body></html>";
    let body_text = format!(
        "--{boundary}\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{plain_lines}\r\n--{boundary}--\r\n"
    );
    let headers: Vec<(&'static str, String)> = base_headers(OffsetDateTime::now_utc())
        .into_iter()
        .map(|(name, value)| {
            if name == "Content-Type" { (name, format!("multipart/mixed; boundary={boundary}")) } else { (name, value) }
        })
        .collect();
    let mail = sign_rsa(&mail_of(&headers, &body_text), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "mixed", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_mail_with_an_html_part_alone_is_read_as_its_text(db: PgPool) {
    let site = Site::with_bir_mail_config(db.clone(), key_source(), |config| config.tin_mail = TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    add_branch(&site.db, ana, ROOT, "00001").await;
    let paragraphs: String = good_body().lines().map(|line| format!("<p>{line}</p>")).collect();
    let headers: Vec<(&'static str, String)> = base_headers(OffsetDateTime::now_utc())
        .into_iter()
        .map(
            |(name, value)| {
                if name == "Content-Type" { (name, "text/html; charset=utf-8".to_owned()) } else { (name, value) }
            },
        )
        .collect();
    let body = format!("<html><body>{paragraphs}</body></html>");
    let mail = sign_rsa(&mail_of(&headers, &body), "bir.gov.ph", &SIGNED, false);
    let response = push_mail(&site, "html", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (Option<String>, Option<String>, Option<OffsetDateTime>) =
        sqlx::query_as("SELECT form_type, period, bir_received_at FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(row, (Some("1601Cv2018".to_owned()), Some("102026".to_owned()), Some(receipt())));
    // Its page shows the lines, and no tag of the mail's.
    let page = text(site.get(&format!("/mail?letter={id}&original=1"), &cookie).await).await;
    for line in good_body().lines() {
        assert!(page.contains(line), "{line}");
    }
    assert!(!page.contains("&lt;p"), "a tag");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_file_name_ending_in_multibyte_text_gets_an_answer_not_a_panic(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let body_text = bir_lines("x#\u{fc}\u{20ac}\u{e9}#", "3 November 2026", "10:43 AM");
    let mail = sign_rsa(&plain_mail(&body_text), "bir.gov.ph", &SIGNED, false);
    // An answer, not a panic: the name reads as unreadable, and an
    // unreadable name still stores, without form, period or ticket.
    let response = push_mail(&site, "multibyte", &mail).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    let row: (Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT form_type, ticket_jti FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(row, (None, None));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stored_mail_pushed_again_after_its_key_is_gone_is_200(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let delivery_id = delivery("gone");
    let body = push_body(&delivery_id, TO, now(), &mail);
    let first = push(&site, &body).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    // The key record gone: the mail can no longer verify, but the repeat
    // is the same mail — the stored signature is its decoded b=.
    let mut empty = HashMap::new();
    empty.insert(key_name("bir.gov.ph"), KeyAnswer::NotFound);
    let site = Site::with_bir_mail(db.clone(), empty);
    let second = push(&site, &body).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(confirmation_id(second).await, id);
    // A different mail under the same delivery id is still a conflict.
    let other = sign_rsa(
        &plain_mail(&bir_lines("123456789001-2550Q-102026.xml", "3 November 2026", "10:43 AM")),
        "bir.gov.ph",
        &SIGNED,
        false,
    );
    let (status, code) = error_code(push(&site, &push_body(&delivery_id, TO, now(), &other)).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "delivery_conflict"));
}

/// `raw` signed for bir.gov.ph with an `x=` `seconds` after its `t=`.
fn sign_expiring(raw: &[u8], seconds: u64) -> Vec<u8> {
    let signer = DkimSigner::from_key(rsa_key(&keys().rsa2048))
        .domain("bir.gov.ph")
        .selector(SELECTOR)
        .headers(SIGNED.iter().copied())
        .expiration(std::time::Duration::from_secs(seconds));
    let mut mail = signer.sign(raw).unwrap().to_header().into_bytes();
    mail.extend_from_slice(raw);
    mail
}

#[sqlx::test(migrations = "./migrations")]
async fn after_its_x_has_passed_a_stored_mail_is_200_and_a_new_one_is_not_bir(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // Both signed now with fifteen seconds of life: the first push comes
    // well inside them, and the wait runs to three seconds past them,
    // counted from the signing, however slow the first push was.
    let signed = std::time::Instant::now();
    let stored = sign_expiring(&plain_mail(&good_body()), 15);
    let fresh = sign_expiring(&plain_mail(&good_body()), 15);
    let delivery_id = delivery("expired");
    let first = push(&site, &push_body(&delivery_id, TO, now(), &stored)).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    tokio::time::sleep(std::time::Duration::from_secs(18).saturating_sub(signed.elapsed())).await;
    // The stored mail, pushed again under its delivery id: known by its
    // signature bytes, no key needed.
    let again = push(&site, &push_body(&delivery_id, TO, now(), &stored)).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
    // A mail never stored, its `x=` passed: it counts for nothing.
    let (status, code) = error_code(push(&site, &push_body(&delivery("expired-new"), TO, now(), &fresh)).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::UNPROCESSABLE_ENTITY, "not_bir"));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 1);
}

/// A mail signed twice for bir.gov.ph: the outer signature covers fewer
/// headers, so its `b=` differs from the inner one's.
fn dual_signed() -> (Vec<u8>, Vec<u8>) {
    let inner = sign_rsa(&plain_mail(&good_body()), "bir.gov.ph", &SIGNED, false);
    let outer =
        sign_rsa(&inner, "bir.gov.ph", &["From", "To", "Date", "Content-Type", "Content-Transfer-Encoding"], false);
    (inner, outer)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_mail_signed_twice_repeats_under_either_signature(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let (inner, outer) = dual_signed();
    // Stored under the outer signature, the first that counts.
    let first = push_mail(&site, "dual", &outer).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    // Pushed again without the outer signature, under a new delivery id:
    // the inner one alone still finds it.
    let again = push_mail(&site, "dual-inner", &inner).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_mail_stored_with_one_signature_repeats_when_a_second_comes_first(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let (inner, outer) = dual_signed();
    let first = push_mail(&site, "single", &inner).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let again = push_mail(&site, "single-outer", &outer).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_signature_header_given_twice_is_stored_once_and_repeats(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // The same signature header twice verifies twice: its bytes are one
    // signature, stored once.
    let raw = plain_mail(&good_body());
    let signer = DkimSigner::from_key(rsa_key(&keys().rsa2048))
        .domain("bir.gov.ph")
        .selector(SELECTOR)
        .headers(SIGNED.iter().copied());
    let header = signer.sign(&raw).unwrap().to_header();
    let mut mail = format!("{header}{header}").into_bytes();
    mail.extend_from_slice(&raw);
    let first = push_mail(&site, "twice", &mail).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let again = push_mail(&site, "twice-again", &mail).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stale_sending_the_upkeep_marks_meanwhile_still_mails_staff(db: PgPool) {
    let (site, ana, claim) = ready(&db).await;
    let device = TestDevice::new(&site.db, ana).await;
    let jti = add_send(
        &site.db,
        ana,
        device.device_id,
        claim,
        "1601Cv2018",
        "102026",
        "sending",
        OffsetDateTime::now_utc() - Duration::minutes(11),
        None,
    )
    .await;
    // The hourly upkeep's statement, run between the push's read of the
    // send and its own marking: the confirmation's insert fires it.
    sqlx::raw_sql(
        "CREATE FUNCTION upkeep_meanwhile() RETURNS trigger AS $$
         BEGIN
             UPDATE submissions SET status = 'unknown', error = 'the server stopped while sending',
                 xml_nonce = NULL, xml_ciphertext = NULL, envelope = NULL, purged_at = now()
             WHERE status = 'sending' AND sending_since < now() - interval '10 minutes';
             RETURN NEW;
         END $$ LANGUAGE plpgsql;
         CREATE TRIGGER upkeep_meanwhile AFTER INSERT ON tin_confirmations
             FOR EACH ROW EXECUTE FUNCTION upkeep_meanwhile();",
    )
    .execute(&site.db)
    .await
    .unwrap();
    let response = push_mail(&site, "stale-meanwhile", &mail_for_now()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = confirmation_id(response).await;
    assert_eq!(named_ticket(&site.db, id).await, Some(jti));
    assert_marked_unknown(&site.db, jti).await;
    let alerts = stale_alerts(&site);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains(&format!("Confirmation {id} names ticket {jti} on claim {claim}.")), "{alerts:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_confirmation_without_signature_rows_is_known_by_its_own_signature(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    let mail = good_mail();
    let delivery_id = delivery("no-rows");
    let body = push_body(&delivery_id, TO, now(), &mail);
    let first = push(&site, &body).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    // As a release before migration 31 stores it: the confirmation alone.
    sqlx::query("DELETE FROM tin_confirmation_signatures").execute(&site.db).await.unwrap();
    // The same push, the same mail under another delivery id, and the same
    // push once the key is gone: each is the stored mail.
    let again = push(&site, &body).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
    let other = push_mail(&site, "no-rows-other", &mail).await;
    assert_eq!(other.status(), StatusCode::OK);
    assert_eq!(confirmation_id(other).await, id);
    let mut empty = HashMap::new();
    empty.insert(key_name("bir.gov.ph"), KeyAnswer::NotFound);
    let gone = Site::with_bir_mail(db.clone(), empty);
    let refused = push(&gone, &body).await;
    assert_eq!(refused.status(), StatusCode::OK);
    assert_eq!(confirmation_id(refused).await, id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_header_no_counted_signature_covers_does_not_make_another_mail(db: PgPool) {
    let (site, _, _) = ready(&db).await;
    // The outer signature covers no Subject. The same mail with another
    // Subject breaks the inner signature, not the outer one: what D44
    // trusts of it is unchanged, so it is the stored mail, not a new one.
    let (_, outer) = dual_signed();
    let first = push_mail(&site, "subject", &outer).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let id = confirmation_id(first).await;
    let text = String::from_utf8(outer).unwrap();
    assert!(text.contains("\r\nSubject: eBIRForms Confirmation\r\n"));
    let edited = text.replace("\r\nSubject: eBIRForms Confirmation\r\n", "\r\nSubject: Another subject\r\n");
    let again = push_mail(&site, "subject-edited", edited.as_bytes()).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(confirmation_id(again).await, id);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations").fetch_one(&site.db).await.unwrap();
    assert_eq!(count, 1);
}
