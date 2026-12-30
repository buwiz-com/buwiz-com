//! Shared by the site tests: a [`Site`] built on its own database, and the
//! helpers more than one test file uses.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::http::{Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use buwiz_cloud::account::accounts;
use buwiz_cloud::account::verify::Verification;
use buwiz_cloud::base::config::{
    ChangesMail, Config, FilingRecord, HandOver, MailConfig, ManagedTins, ReturnsOnline, SesConfig, SharingForms,
    TurnstileConfig, YearFacts,
};
use buwiz_cloud::base::crypto;
use buwiz_cloud::base::state::AppState;
use buwiz_cloud::base::storage::{DocumentStore, ObjectStore};
use buwiz_cloud::filing::link::SenderLink;
use buwiz_cloud::uptime::Uptime;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const ORIGIN: &str = "http://localhost:3008";
pub const STAFF: &str = "staff@example.test";
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\nphoto";
/// The details of the person behind a personal TIN, as the forms send them.
pub const PERSON: [(&str, &str); 6] = [
    ("first_name", "Ana Marie"),
    ("middle_name", "Reyes"),
    ("last_name", "Santos"),
    ("name_suffix", "none"),
    ("gender", "female"),
    ("birth_date", "1990-01-15"),
];
pub const PDF: &[u8] = b"%PDF-1.7\nscan";
/// Nothing listens on the discard port: the downloads bucket is unreachable,
/// so nothing is released.
pub const NO_DOWNLOADS: &str = "http://127.0.0.1:9";
/// The filing site's own host.
pub const FORMS: &str = "https://forms.buwiz.com";
/// The filing site's host, as in [`FORMS`].
pub const FORMS_HOST: &str = "forms.buwiz.com";
/// The account host that hostless test requests go to. Not [`ORIGIN`]'s own
/// host: `localhost:3008` is the Bot site.
pub const ACCOUNT_HOST: &str = "account.localhost:3008";
/// The Turnstile keys of [`Site::with_turnstile`].
pub const TURNSTILE_SITE_KEY: &str = "test-site-key";
pub const TURNSTILE_SECRET_KEY: &str = "test-secret-key";

pub struct Site {
    pub db: PgPool,
    pub router: axum::Router,
    pub state: AppState,
}

impl Site {
    pub fn new(db: PgPool) -> Self {
        Self::with_store(db, DocumentStore::Database)
    }

    /// A site whose `ADMIN_EMAILS` is `admins` instead of [`STAFF`].
    pub fn with_admins(db: PgPool, admins: &[&str]) -> Self {
        Self::configured(
            db,
            DocumentStore::Database,
            NO_DOWNLOADS,
            admins.iter().map(|admin| (*admin).to_owned()).collect(),
        )
    }

    pub fn with_store(db: PgPool, store: DocumentStore) -> Self {
        Self::build(db, store, NO_DOWNLOADS)
    }

    /// A site with the object store whose mail is kept, as [`Site::with_mailbox`].
    pub fn with_store_mailbox(db: PgPool, store: DocumentStore) -> Self {
        let config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let mailer = buwiz_cloud::account::mail::Mailer::recording(ORIGIN);
        let state = AppState::new(config, db.clone(), store, key, sender).with_mailer(mailer);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site whose installers are at `downloads_url`.
    pub fn with_downloads(db: PgPool, downloads_url: &str) -> Self {
        Self::build(db, DocumentStore::Database, downloads_url)
    }

    /// The filing site is on [`FORMS`], as `FORMS_ORIGIN` puts it.
    pub fn build(db: PgPool, store: DocumentStore, downloads_url: &str) -> Self {
        Self::configured(db, store, downloads_url, vec![STAFF.into()])
    }

    /// A site with automatic activation on (`AUTO_VERIFY=on`).
    pub fn with_auto(db: PgPool) -> Self {
        Self::configured_with(db, DocumentStore::Database, NO_DOWNLOADS, vec![STAFF.into()], Verification::On)
    }

    fn configured(db: PgPool, store: DocumentStore, downloads_url: &str, admin_emails: Vec<String>) -> Self {
        // As in production: from `AUTO_VERIFY`, which the test runner never
        // sets, so off.
        Self::configured_with(db, store, downloads_url, admin_emails, Verification::from_env())
    }

    /// A site as in production, with `Secure` on its cookies: the cookie
    /// flags a test proves are the ones production browsers get.
    pub fn secure(db: PgPool) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        config.secure_cookies = true;
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site whose Sender is at `sender_url` (a test's own fake, or
    /// nothing) with `secret`, and BIR uptime as `uptime` says.
    pub fn with_sender(db: PgPool, sender_url: &str, secret: &str, uptime: Uptime) -> Self {
        Self::with_sender_config(db, sender_url, secret, uptime, |_| {})
    }

    /// [`Site::with_sender`] with the config changed as `change` says (a
    /// public deployment's `secure_cookies`, say).
    pub fn with_sender_config(
        db: PgPool,
        sender_url: &str,
        secret: &str,
        uptime: Uptime,
        change: impl FnOnce(&mut Config),
    ) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        change(&mut config);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new(sender_url, Zeroizing::new(secret.into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender).with_uptime(uptime);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site with Turnstile on its sign-in forms ([`TURNSTILE_SITE_KEY`],
    /// [`TURNSTILE_SECRET_KEY`]), which checks tokens at `verify_url`: a
    /// test's own fake.
    pub fn with_turnstile(db: PgPool, verify_url: &str) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        config.turnstile = Some(TurnstileConfig {
            site_key: TURNSTILE_SITE_KEY.into(),
            secret_key: TURNSTILE_SECRET_KEY.into(),
            verify_url: verify_url.into(),
        });
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// [`Site::with_downloads`] with its settings changed by `change`.
    pub fn with_downloads_config(db: PgPool, downloads_url: &str, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = test_config(downloads_url, vec![STAFF.into()]);
        change(&mut config);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// [`Site::with_mailbox`] with its settings changed by `change`.
    pub fn with_config(db: PgPool, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        change(&mut config);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let mailer = buwiz_cloud::account::mail::Mailer::recording(ORIGIN);
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender).with_mailer(mailer);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// [`Site::with_config`] that keeps certificates of registration in `cor`.
    pub fn with_cor(db: PgPool, cor: DocumentStore, change: impl FnOnce(&mut Config)) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        change(&mut config);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender).with_cor(Some(cor));
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site that mails through `ses`, with the confirmations on.
    pub fn with_ses(db: PgPool, ses: &Ses) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        config.tin_mail = buwiz_cloud::base::config::TinMail::On;
        config.mail = MailConfig::Ses(SesConfig {
            region: "ap-southeast-1".into(),
            access_key_id: "made-up-id".into(),
            secret_access_key: Zeroizing::new("made-up-key".into()),
            from: "Buwiz <signin@example.test>".into(),
            endpoint: ses.endpoint.clone(),
        });
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site ready for the BIR-confirmation push (relay-protocol.md §11):
    /// the secret set in the config, the checker on the fixed key source
    /// `keys` with no name servers, and mail kept as [`Site::with_mailbox`].
    /// Nothing read from the environment can select the fixed source.
    pub fn with_bir_mail(
        db: PgPool,
        keys: std::collections::HashMap<String, buwiz_cloud::filing::bir_mail::KeyAnswer>,
    ) -> Self {
        Self::with_bir_mail_config(db, keys, |_| {})
    }

    /// [`Site::with_bir_mail`] with its settings changed by `change`.
    pub fn with_bir_mail_config(
        db: PgPool,
        keys: std::collections::HashMap<String, buwiz_cloud::filing::bir_mail::KeyAnswer>,
        change: impl FnOnce(&mut Config),
    ) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        config.tin_push_secret = Some(zeroize::Zeroizing::new(PUSH_SECRET.to_owned()));
        change(&mut config);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let mailer = buwiz_cloud::account::mail::Mailer::recording(ORIGIN);
        let checker = buwiz_cloud::filing::bir_mail::Checker::for_tests(keys);
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender)
            .with_mailer(mailer)
            .with_bir_mail(checker);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// [`Site::with_turnstile`] whose mail is kept, as [`Site::with_mailbox`].
    pub fn with_turnstile_mailbox(db: PgPool, verify_url: &str) -> Self {
        let mut config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        config.turnstile = Some(TurnstileConfig {
            site_key: TURNSTILE_SITE_KEY.into(),
            secret_key: TURNSTILE_SECRET_KEY.into(),
            verify_url: verify_url.into(),
        });
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let mailer = buwiz_cloud::account::mail::Mailer::recording(ORIGIN);
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender).with_mailer(mailer);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A site whose mail is kept, not sent: the sign-in codes it mails are
    /// `site.state.mailer.sign_in_codes()`.
    pub fn with_mailbox(db: PgPool) -> Self {
        let config = test_config(NO_DOWNLOADS, vec![STAFF.into()]);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let mailer = buwiz_cloud::account::mail::Mailer::recording(ORIGIN);
        let state = AppState::new(config, db.clone(), DocumentStore::Database, key, sender).with_mailer(mailer);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    fn configured_with(
        db: PgPool,
        store: DocumentStore,
        downloads_url: &str,
        admin_emails: Vec<String>,
        verification: Verification,
    ) -> Self {
        let config = test_config(downloads_url, admin_emails);
        let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        // The account site never reaches the Sender in these tests.
        let sender = SenderLink::new("http://127.0.0.1:9", Zeroizing::new("unused".into()));
        let state = AppState::new(config, db.clone(), store, key, sender).with_verification(verification);
        Self { db, router: buwiz_cloud::app(state.clone()), state }
    }

    /// A request without a `Host` goes to the account host, [`ACCOUNT_HOST`].
    pub async fn send(&self, mut request: Request<Body>) -> Response {
        request.headers_mut().entry(header::HOST).or_insert(header::HeaderValue::from_static(ACCOUNT_HOST));
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// A signed-in account: (id, cookie header value).
    pub async fn person(&self, email: &str) -> (Uuid, String) {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO accounts (email, rules_version, rules_accepted_at) VALUES ($1, 1, now()) RETURNING id",
        )
        .bind(email)
        .fetch_one(&self.db)
        .await
        .unwrap();
        let token = accounts::start_session(&self.db, id).await.unwrap();
        (id, format!("buwiz_session={token}"))
    }

    /// A new website session for an existing account: its cookie.
    pub async fn person_session(&self, id: Uuid) -> String {
        let token = accounts::start_session(&self.db, id).await.unwrap();
        format!("buwiz_session={token}")
    }

    /// A signed-in account with the stored staff role `role` (`admin`,
    /// `support`).
    pub async fn staff_with_role(&self, email: &str, role: &str) -> (Uuid, String) {
        let (id, cookie) = self.person(email).await;
        sqlx::query("UPDATE accounts SET role = $2 WHERE id = $1").bind(id).bind(role).execute(&self.db).await.unwrap();
        (id, cookie)
    }

    pub async fn get(&self, path: &str, cookie: &str) -> Response {
        self.send(Request::get(path).header(header::COOKIE, cookie).body(Body::empty()).unwrap()).await
    }

    pub async fn on_host(&self, host: &str, path: &str) -> Response {
        self.send(Request::get(path).header(header::HOST, host).body(Body::empty()).unwrap()).await
    }

    pub async fn post(&self, path: &str, cookie: &str, form: &str) -> Response {
        let request = Request::post(path)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.send(request).await
    }

    /// Posts a form with files. A claim's form that names no part of the
    /// person gets [`PERSON`], as the site asks for it on a personal TIN;
    /// [`Site::upload_as_is`] adds nothing.
    pub async fn upload(&self, path: &str, cookie: &str, parts: &[(&str, Part)]) -> Response {
        let typed = parts.iter().any(|(name, _)| PERSON.iter().any(|(field, _)| field == name));
        let claim_form = path.starts_with("/tins/claims") && !path.ends_with("/replace");
        if typed || !claim_form {
            return self.upload_as_is(path, cookie, parts).await;
        }
        let person = PERSON.iter().map(|(name, value)| (*name, Part::Text(value)));
        let all: Vec<(&str, Part)> = parts.iter().map(|(name, part)| (*name, *part)).chain(person).collect();
        self.upload_as_is(path, cookie, &all).await
    }

    pub async fn upload_as_is(&self, path: &str, cookie: &str, parts: &[(&str, Part)]) -> Response {
        let boundary = "buwiz-test-boundary";
        let mut body = Vec::new();
        for (name, part) in parts {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match part {
                Part::Text(value) => {
                    body.extend_from_slice(
                        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                    );
                    body.extend_from_slice(value.as_bytes());
                }
                Part::File(filename, bytes) => {
                    body.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n\
                             Content-Type: application/octet-stream\r\n\r\n"
                        )
                        .as_bytes(),
                    );
                    body.extend_from_slice(bytes);
                }
            }
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let request = Request::post(path)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }

    pub async fn claim_status(&self, claim_id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1")
            .bind(claim_id)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    pub async fn newest_claim(&self, account_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT id FROM tin_claims WHERE account_id = $1 ORDER BY created_at DESC LIMIT 1")
            .bind(account_id)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    /// The claim's document readings once none is still running: (file,
    /// status, error).
    pub async fn readings(&self, claim_id: Uuid) -> Vec<(String, String, Option<String>)> {
        for _ in 0..100 {
            let readings: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT d.filename, r.status, r.error FROM document_readings r
                 JOIN claim_documents d ON d.id = r.document_id WHERE d.claim_id = $1 ORDER BY d.created_at",
            )
            .bind(claim_id)
            .fetch_all(&self.db)
            .await
            .unwrap();
            if readings.iter().all(|(_, status, _)| status != "reading") {
                return readings;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("document readings did not finish");
    }
}

/// A stand-in for Amazon SES on this machine: it keeps what it is asked to
/// mail, and answers as the test says.
pub struct Ses {
    endpoint: String,
    state: Arc<Mutex<SesState>>,
}

struct SesState {
    copies: SesAnswer,
    others: SesAnswer,
    asked: Vec<Value>,
}

/// What a [`Ses`] answers.
#[derive(Clone, Copy)]
pub enum SesAnswer {
    Takes,
    /// An error's status and name.
    Refuses(u16, &'static str),
    /// It never answers.
    Hangs,
}

impl Ses {
    pub async fn start() -> Self {
        let state =
            Arc::new(Mutex::new(SesState { copies: SesAnswer::Takes, others: SesAnswer::Takes, asked: Vec::new() }));
        let asked = state.clone();
        let mail = move |axum::Json(mail): axum::Json<Value>| {
            let answer = {
                let mut state = asked.lock().unwrap();
                state.asked.push(mail.clone());
                if is_copy(&mail) { state.copies } else { state.others }
            };
            async move {
                match answer {
                    SesAnswer::Takes => axum::Json(serde_json::json!({ "MessageId": "1" })).into_response(),
                    SesAnswer::Refuses(status, name) => {
                        (StatusCode::from_u16(status).unwrap(), [("x-amzn-errortype", name)]).into_response()
                    }
                    SesAnswer::Hangs => std::future::pending().await,
                }
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new().route("/v2/email/outbound-emails", axum::routing::post(mail));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { endpoint, state }
    }

    /// What it answers from now on, for confirmation copies and other mails.
    pub fn answers(&self, copies: SesAnswer, others: SesAnswer) {
        let mut state = self.state.lock().unwrap();
        (state.copies, state.others) = (copies, others);
    }

    /// The confirmation copies it was asked to mail, whole, oldest first.
    pub fn copies(&self) -> Vec<String> {
        use base64::Engine as _;
        let state = self.state.lock().unwrap();
        let whole = |mail: &Value| {
            let data = mail["Content"]["Raw"]["Data"].as_str().unwrap();
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(data).unwrap()).unwrap()
        };
        state.asked.iter().filter(|mail| is_copy(mail)).map(whole).collect()
    }

    /// The other mails it was asked for, as (to, subject, text), oldest first.
    pub fn others(&self) -> Vec<(String, String, String)> {
        let state = self.state.lock().unwrap();
        let words = |mail: &Value| {
            let simple = &mail["Content"]["Simple"];
            let word = |value: &Value| value.as_str().unwrap().to_owned();
            (
                word(&mail["Destination"]["ToAddresses"][0]),
                word(&simple["Subject"]["Data"]),
                word(&simple["Body"]["Text"]["Data"]),
            )
        };
        state.asked.iter().filter(|mail| !is_copy(mail)).map(words).collect()
    }
}

/// Whether a mail [`Ses`] was asked for has another one attached.
fn is_copy(mail: &Value) -> bool {
    mail["Content"].get("Raw").is_some()
}

/// The settings of every test site. With `TEST_SWITCHES=test` in the
/// environment, each switch a test does not set itself is on for accounts with
/// the test label (CI's `switches` job); without it, every one is off.
fn test_config(downloads_url: &str, admin_emails: Vec<String>) -> Config {
    let on_test = std::env::var("TEST_SWITCHES").is_ok_and(|value| value == "test");
    Config {
        host: "127.0.0.1".into(),
        port: 0,
        database_url: String::new(),
        account_origin: ORIGIN.into(),
        extra_origins: Vec::new(),
        secure_cookies: false,
        document_key: [7; 32],
        admin_emails,
        mail: MailConfig::Log,
        turnstile: None,
        trust_list: None,
        downloads_url: downloads_url.into(),
        forms_origin: FORMS.into(),
        // Nothing listens there: the star count is unknown.
        github_api_url: "http://127.0.0.1:9".into(),
        app_sign_in_minutes: 10,
        app_sign_in_resend_seconds: 60,
        sign_in_limits: Default::default(),
        stores: Default::default(),
        tin_push_secret: None,
        tin_mail: Default::default(),
        tin_test_sender: None,
        filing_record: if on_test { FilingRecord::Warn } else { FilingRecord::Off },
        filing_record_firms: false,
        returns_online: if on_test { ReturnsOnline::Test } else { ReturnsOnline::Off },
        returns_online_start: false,
        covers_end: false,
        sharing_forms: if on_test { SharingForms::Test } else { SharingForms::Off },
        managed_tins: if on_test { ManagedTins::Test } else { ManagedTins::Off },
        year_facts: if on_test { YearFacts::Test } else { YearFacts::Off },
        // Its own tests say what is asked while it is off.
        claim_person: true,
        sharing_words: true,
        hand_over: if on_test { HandOver::Test } else { HandOver::Off },
        changes_mail: if on_test { ChangesMail::Test } else { ChangesMail::Off },
    }
}

/// The `User-Agent` of a Buwiz Forms app that has Mail.
pub const APP_AGENT: &str = "buwiz-forms/1.0.3 (macos)";

/// The shared secret of a test site's push (`TIN_PUSH_SECRET`).
pub const PUSH_SECRET: &str = "a test push secret, 32 characters long at least";

#[derive(Clone, Copy)]
pub enum Part {
    Text(&'static str),
    File(&'static str, &'static [u8]),
}

pub fn location(response: &Response) -> String {
    response.headers().get(header::LOCATION).map(|value| value.to_str().unwrap().to_owned()).unwrap_or_default()
}

pub async fn bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()
}

pub async fn text(response: Response) -> String {
    String::from_utf8(bytes(response).await).unwrap()
}

/// A staff list page (the queue, the users list) up to its inspector: the
/// sidebar and the list's rows. The inspector repeats the first row's
/// checks, so a flag found here is on a row.
pub fn list_part(page: &str) -> &str {
    &page[..page.find("id=\"inspector\"").unwrap_or(page.len())]
}

/// An app sign-in for `account_id` with the BIR app's scope.
pub async fn app_token(db: &PgPool, account_id: Uuid) -> String {
    token(db, account_id, "buwiz-desktop", "app").await
}

/// A sign-in for `account_id` by `client_id`, with `scope`.
pub async fn token(db: &PgPool, account_id: Uuid, client_id: &str, scope: &str) -> String {
    let grant: Uuid =
        sqlx::query_scalar("INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ($1, $2, $3) RETURNING id")
            .bind(account_id)
            .bind(client_id)
            .bind(scope)
            .fetch_one(db)
            .await
            .unwrap();
    let token = crypto::new_token("bwa_");
    sqlx::query("INSERT INTO oauth_access_tokens (grant_id, token_hash, expires_at) VALUES ($1, $2, now() + interval '15 minutes')")
        .bind(grant)
        .bind(crypto::hash(&token))
        .execute(db)
        .await
        .unwrap();
    token
}

pub async fn add_claim(db: &PgPool, account_id: Uuid, root: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, '00000', 'Juan', $3,
                 CASE WHEN $3 IN ('approved', 'rejected', 'removed', 'revoked') THEN now() END,
                 CASE WHEN $3 IN ('approved', 'removed', 'revoked') THEN 'staff' END)
         RETURNING id",
    )
    .bind(account_id)
    .bind(root)
    .bind(status)
    .fetch_one(db)
    .await
    .unwrap()
}

/// An approved row of a reserved test root, as an Admin adds one.
pub async fn add_test_tin(db: &PgPool, account_id: Uuid, root: &str, branch: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, 'Test Taxpayer', 'approved', now(), 'admin') RETURNING id",
    )
    .bind(account_id)
    .bind(root)
    .bind(branch)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Makes the account a practice account: the test label and a fixed
/// sign-in code.
pub async fn make_practice(db: &PgPool, account_id: Uuid) {
    sqlx::query(
        "UPDATE accounts SET test_account = true, fixed_code_hash = sha256('practice'::bytea),
             fixed_code_set_by = id, fixed_code_set_at = now() WHERE id = $1",
    )
    .bind(account_id)
    .execute(db)
    .await
    .unwrap();
}

/// A GET with a bearer token, by an app that names itself `agent`.
pub async fn app_get_as(site: &Site, token: &str, path: &str, agent: Option<&str>) -> Response {
    let mut request = Request::get(path).header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(agent) = agent {
        request = request.header(header::USER_AGENT, agent);
    }
    site.send(request.body(Body::empty()).unwrap()).await
}

/// A GET with a bearer token, by [`APP_AGENT`].
pub async fn app_get(site: &Site, token: &str, path: &str) -> Response {
    app_get_as(site, token, path, Some(APP_AGENT)).await
}

pub async fn profiles(site: &Site, token: &str, path: &str) -> Value {
    serde_json::from_str::<Value>(&text(app_get(site, token, path).await).await).unwrap()["profiles"].clone()
}

pub fn content_type(response: &Response) -> &str {
    response.headers().get(header::CONTENT_TYPE).unwrap().to_str().unwrap()
}

/// A BIR app signed in for an account, with a registered device key: what
/// the v2 calls (tickets, sealed returns) need.
pub struct TestDevice {
    pub token: String,
    pub device_id: Uuid,
    key: ed25519_dalek::SigningKey,
}

impl TestDevice {
    pub async fn new(db: &PgPool, account_id: Uuid) -> Self {
        let token = app_token(db, account_id).await;
        let grant: Uuid = sqlx::query_scalar(
            "SELECT g.id FROM oauth_grants g JOIN oauth_access_tokens t ON t.grant_id = g.id WHERE t.token_hash = $1",
        )
        .bind(crypto::hash(&token))
        .fetch_one(db)
        .await
        .unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&rand::random());
        let device_id: Uuid = sqlx::query_scalar(
            "INSERT INTO devices (account_id, grant_id, public_key, name) VALUES ($1, $2, $3, 'Test Mac') RETURNING id",
        )
        .bind(account_id)
        .bind(grant)
        .bind(key.verifying_key().as_bytes().as_slice())
        .fetch_one(db)
        .await
        .unwrap();
        Self { token, device_id, key }
    }

    /// The device headers of a request signed with the device key, a fresh
    /// nonce and the time now.
    pub fn signature(&self, method: &str, path: &str, body: &[u8]) -> Vec<(&'static str, String)> {
        use base64::Engine;
        use ed25519_dalek::Signer;
        let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
        let nonce = Uuid::new_v4().simple().to_string();
        let input = buwiz_cloud::filing::devices::signing_input(
            method,
            path,
            &crypto::hex(&crypto::sha256(body)),
            timestamp,
            &nonce,
        );
        let signature =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.key.sign(input.as_bytes()).to_bytes());
        vec![
            ("buwiz-device", self.device_id.to_string()),
            ("buwiz-timestamp", timestamp.to_string()),
            ("buwiz-nonce", nonce),
            ("buwiz-signature", signature),
        ]
    }

    /// A request signed with the device key, a fresh nonce and the time now.
    pub async fn post(&self, site: &Site, path: &str, body: &Value) -> Response {
        let body = body.to_string();
        let mut request = Request::post(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in self.signature("POST", path, body.as_bytes()) {
            request = request.header(name, value);
        }
        site.send(request.body(Body::from(body)).unwrap()).await
    }
}

/// A plaintext eBIRForms return as its file name describes it: the form's
/// field prefix (`frm1701q` for `1701Qv2018`), the 14-digit TIN (root and
/// branch) and the year, for June (`062025`) or the first quarter
/// (`2026Q1`). Synthetic, with only the fields the checks read.
pub fn iaf_return(form_prefix: &str, tin: &str, year: &str) -> String {
    let line = |key: &str, value: &str| format!("<div>{form_prefix}:{key}={value}{form_prefix}:{key}=</div>\r\n");
    let mut xml = String::from("<?xml version='1.0'?>\r\n");
    for (key, value) in [
        ("txtMonth", "06"),
        ("txtYear", year),
        ("DateQuarter_1", "true"),
        ("DateQuarter_2", "false"),
        ("DateQuarter_3", "false"),
        ("txtTIN1", &tin[0..3]),
        ("txtTIN2", &tin[3..6]),
        ("txtTIN3", &tin[6..9]),
        ("txtBranchCode", &tin[9..]),
    ] {
        xml += &line(key, value);
    }
    xml
}

/// The status and `{"error":{"code","message"}}` of a JSON refusal.
pub async fn refusal(response: Response) -> (u16, String, String) {
    let status = response.status().as_u16();
    let body: Value = serde_json::from_str(&text(response).await).unwrap_or_default();
    let error = &body["error"];
    (
        status,
        error["code"].as_str().unwrap_or_default().to_owned(),
        error["message"].as_str().unwrap_or_default().to_owned(),
    )
}

/// A line of `account_audit`: (action, old value, new value, actor email,
/// source, reason).
pub type AccountLine = (String, Option<String>, Option<String>, String, String, Option<String>);

/// An account's `account_audit` lines, oldest first.
pub async fn account_audit_lines(db: &PgPool, account_id: Uuid) -> Vec<AccountLine> {
    sqlx::query_as(
        "SELECT action, old_value, new_value, actor_email, source, reason FROM account_audit
         WHERE account_id = $1 ORDER BY created_at, id",
    )
    .bind(account_id)
    .fetch_all(db)
    .await
    .unwrap()
}

/// An account's `claim_audit` lines, oldest first: (action, claim status,
/// actor email, source, reason).
pub async fn claim_audit_lines(db: &PgPool, account_id: Uuid) -> Vec<(String, String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT action, claim_status, actor_email, source, reason FROM claim_audit
         WHERE account_id = $1 ORDER BY created_at, id",
    )
    .bind(account_id)
    .fetch_all(db)
    .await
    .unwrap()
}

/// Live website sessions of an account.
pub async fn live_sessions(db: &PgPool, account_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM web_sessions WHERE account_id = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(account_id)
    .fetch_one(db)
    .await
    .unwrap()
}

/// A stand-in for R2: objects kept in memory by path.
#[derive(Clone, Default)]
pub struct FakeObjects(
    Arc<Mutex<HashMap<String, Vec<u8>>>>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<Mutex<std::collections::HashSet<String>>>,
    Arc<std::sync::atomic::AtomicBool>,
);

impl FakeObjects {
    /// Makes every DELETE answer 500 (`on` true) or work again: the retry
    /// tests' lever.
    pub fn fail_deletes(&self, on: bool) {
        self.1.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Serves the store on a free port; returns it and a [`DocumentStore`]
    /// that talks to it.
    /// Makes every PUT store the object and then answer 500 (`on` true):
    /// an answer lost on the wire, for the key-before-the-PUT proof.
    pub fn lose_put_answers(&self, on: bool) {
        self.3.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Makes DELETEs of exactly these keys answer 500, however the global
    /// switch stands: the rotation test's lever.
    pub fn fail_keys(&self, keys: &[&str]) {
        let mut failing = self.2.lock().unwrap();
        for key in keys {
            failing.insert(format!("/buwiz-test/{key}"));
        }
    }

    pub async fn start() -> (Self, DocumentStore) {
        let objects = Self::default();
        let shared = objects.0.clone();
        let failing = objects.1.clone();
        let failing_keys = objects.2.clone();
        let put_lost = objects.3.clone();
        let app = axum::Router::new().route(
            "/{*key}",
            axum::routing::any(move |method: Method, uri: Uri, body: Bytes| {
                let shared = shared.clone();
                async move {
                    let mut objects = shared.lock().unwrap();
                    let path = uri.path().to_owned();
                    match method {
                        Method::PUT => {
                            objects.insert(path.clone(), body.to_vec());
                            if put_lost.load(std::sync::atomic::Ordering::Relaxed) {
                                // Stored, but the answer never reaches the
                                // client: an answer lost on the wire.
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            StatusCode::OK.into_response()
                        }
                        Method::GET => match objects.get(&path) {
                            Some(bytes) => bytes.clone().into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        },
                        Method::DELETE => {
                            if failing.load(std::sync::atomic::Ordering::Relaxed)
                                || failing_keys.lock().unwrap().contains(&path)
                            {
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            match objects.remove(&path) {
                                Some(_) => StatusCode::NO_CONTENT.into_response(),
                                None => StatusCode::NOT_FOUND.into_response(),
                            }
                        }
                        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let store = ObjectStore::new(&endpoint, "auto", "buwiz-test", "key", "secret").unwrap();
        (objects, DocumentStore::Objects(Box::new(store)))
    }

    /// Puts an object directly, for tests that need one in place.
    pub fn put(&self, key: &str) {
        self.0.lock().unwrap().insert(format!("/buwiz-test/{key}"), b"object".to_vec());
    }

    /// Whether the object is there.
    pub fn has(&self, key: &str) -> bool {
        self.0.lock().unwrap().contains_key(&format!("/buwiz-test/{key}"))
    }

    /// Every stored object, whatever the claim.
    pub fn of_claim_all(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }

    /// Stored objects of one claim.
    pub fn of_claim(&self, claim_id: Uuid) -> Vec<String> {
        let prefix = format!("/buwiz-test/claims/{claim_id}/");
        self.0.lock().unwrap().keys().filter(|key| key.starts_with(&prefix)).cloned().collect()
    }
}
