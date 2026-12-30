//! In-app email sign-in for the Buwiz Forms apps (docs/accounts.md, "In-app
//! sign-in"): the app asks for a code by email, the person types it in the
//! app, and the app gets the same tokens the device flow gives.
//!
//! - `POST /auth/email/start` makes a request (`app_sign_ins`) and mails a
//!   code;
//! - `POST /auth/email/resend` mails a new one for the same request;
//! - `POST /auth/email/verify` checks it and answers the tokens.
//!
//! All three take JSON; the web's form posts to the first two paths stay
//! the web's ([`crate::account::web`] tells them apart by content type).
//! Each request has its own code ([`accounts::plan_code`], purpose
//! `app_sign_in`), which works with that request only, under the address's
//! five codes an hour, which the web shares, and the caps on codes to every
//! address together. A request belongs to the device that made it: the
//! app makes a secret, sends only its SHA-256 at the start, and must show
//! the secret itself to resend or verify. A code lasts
//! `APP_SIGN_IN_MINUTES` (10). `APP_SIGN_IN_RESEND_SECONDS` (60) after it
//! the next one may be asked for, for the request or for the address from
//! the same install, and then only the newest works.
//!
//! What a flood of requests can cost is bounded before any of it is done:
//! every try at start and resend counts against its network's hour
//! ([`SignInGuard::count_app_attempt`](crate::account::guard::SignInGuard::count_app_attempt),
//! 200, never given back), then the body is read, then Turnstile is asked
//! (when a token came), and only then is the database used, by at most
//! [`DATABASE_SLOTS`] requests at once, each waiting at most
//! [`SLOT_WAIT`] for a place and [`LOCK_WAIT`] for a lock (else `503
//! busy`). Verify, the app's and the web form's, is bounded the same way
//! with its own count
//! ([`SignInGuard::count_verify_try`](crate::account::guard::SignInGuard::count_verify_try),
//! 300 an hour, before the body) and its own [`VERIFY_SLOTS`] places, so a
//! flood of guesses cannot take start's.

use std::borrow::Cow;

use axum::Json;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::accounts::{self, CODE_ATTEMPTS, CodeError, IssuedCode, NewAddressBudget, Purpose, Tried};
use crate::account::firms;
use crate::account::guard::{Capped, SignInLimits};
use crate::account::mail::AppCodeWords;
use crate::account::oauth::{self, SCOPE_APP};
use crate::account::roles;
use crate::base::crypto;
use crate::base::state::AppState;

const CODE_LENGTH: usize = 6;
/// How long after its start a request may still be resent.
const RESEND_WITHIN: time::Duration = time::Duration::hours(1);
/// The largest body these endpoints read.
const BODY_LIMIT: usize = 16 * 1024;

/// The codes mailed without an app check (a Turnstile token), as
/// [`accounts::cap_wait`] picks them. How many every address together may
/// have in an hour and in a day are settings
/// ([`SignInLimits::app_codes_per_hour`], [`SignInLimits::app_codes_per_day`]).
const UNCHECKED_CODES: &str = "c.unchecked";
/// The advisory lock both caps are counted and added under, so two requests
/// at once cannot both take the last place.
const UNCHECKED_LOCK: i64 = 0x6275_7769_7a02;
/// How long a refusal by a per-hour limit asks to wait, when the wait is
/// not known: the hour.
const HOUR_S: i64 = 3600;

/// How many start and resend requests may use the database at once: below
/// the pool's 10 connections, so the rest of the site always has some.
pub const DATABASE_SLOTS: usize = 4;
/// How many verifies (the apps' and the web form's together) may use the
/// database at once: their own places, so a flood of guesses cannot take
/// start's. [`DATABASE_SLOTS`], these and the code exchange's
/// ([`crate::account::agents::TOKEN_SLOTS`]) stay below the pool's 10.
pub const VERIFY_SLOTS: usize = 3;
/// How long a request waits for one of those places before `503 busy`.
/// While it waits it holds no connection.
pub const SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a start, resend, verify or take-back waits for a lock
/// (`lock_timeout`), and for a connection from the pool, before `503 busy`.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// What `503 busy` asks to wait.
const BUSY_RETRY_S: i64 = 5;
/// How long the mail service may take to answer for a code: less than the
/// 20 s the apps wait for the whole answer. So a code it did not take in
/// time is taken back with its request while the app still waits, and the
/// app is answered `mail_failed`.
pub const MAIL_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Reserved: the refusal of a request without a Turnstile token from a
/// platform that requires one (`403`). Not used yet: every platform may
/// still go without, under the caps of docs/accounts.md, "The app check and
/// the caps".
pub const TURNSTILE_REQUIRED: &str = "turnstile_required";

/// Whether a request is for these endpoints rather than the web's forms.
pub fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

/// A refusal: `{"error": code, "message": sentence}`, with `retry_after`
/// (also as `Retry-After`) or `attempts_left` where they apply.
#[derive(Debug)]
pub struct Refusal {
    status: StatusCode,
    code: &'static str,
    message: Cow<'static, str>,
    retry_after: Option<i64>,
    attempts_left: Option<i32>,
}

impl Refusal {
    const fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self { status, code, message: Cow::Borrowed(message), retry_after: None, attempts_left: None }
    }

    const fn bad(code: &'static str, message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    fn too_many(retry_after: i64) -> Self {
        Self {
            retry_after: Some(retry_after.max(1)),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "Too many codes were asked for. Wait, then try again.",
            )
        }
    }

    /// `429 too_many_requests` for the network's tries at a code.
    fn too_many_tries(retry_after: i64) -> Self {
        Self {
            message: Cow::Borrowed("Too many sign-in codes are being checked right now. Wait, then try again."),
            ..Self::too_many(retry_after)
        }
    }

    /// `503 mail_failed`: a limit on the codes of many addresses together is
    /// reached for `wait` more seconds. Nothing was mailed, and `sentence`
    /// says so, given when to try again; it is the same for every address,
    /// with an account or without. `mail_failed`, because every version of
    /// the app shows the sentence that comes with that code (for
    /// `too_many_requests` it says one of its own, as if the person had
    /// asked too often).
    fn not_mailed(wait: i64, sentence: impl FnOnce(&str) -> String) -> Self {
        let wait = wait.max(1);
        // Rounded up: never sooner than there is room.
        let when = match (wait + HOUR_S - 1) / HOUR_S {
            1 => "in an hour".to_owned(),
            hours => format!("in {hours} hours"),
        };
        Self {
            message: Cow::Owned(sentence(&when)),
            retry_after: Some(wait),
            ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "mail_failed", "")
        }
    }

    /// A cap on codes to every address together is reached ([`caps_wait`]).
    fn cannot_send(wait: i64) -> Self {
        Self::not_mailed(wait, |when| format!("We can't send a code right now. Please try again {when}."))
    }

    /// The caller's network had its share of the codes ([`network_wait`]).
    fn network_full(wait: i64) -> Self {
        Self::not_mailed(wait, |when| {
            format!(
                "Too many codes were asked for from your network. Please try again {when}, or use another internet \
                 connection."
            )
        })
    }

    fn internal(error: impl Into<anyhow::Error>) -> Self {
        tracing::error!(error = ?error.into(), "in-app sign-in failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something went wrong. Try again.")
    }

    /// `503 busy`: too many requests at once (no place for the database
    /// work, or a lock not had in time). Nothing was done.
    fn busy() -> Self {
        Self {
            retry_after: Some(BUSY_RETRY_S),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "Buwiz is busy. Nothing was sent; try again in a few seconds.",
            )
        }
    }
}

const INVALID_REQUEST: Refusal =
    Refusal::bad("invalid_request", "This sign-in request is not valid any more. Start again.");

/// Whether `error` is [`LOCK_WAIT`] running out: for a lock
/// (`lock_timeout`), or for a connection from the pool.
pub(crate) fn is_lock_timeout(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::PoolTimedOut)
        || matches!(error, sqlx::Error::Database(database) if database.code().as_deref() == Some("55P03"))
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        if is_lock_timeout(&error) {
            tracing::warn!("in-app sign-in: a lock or a connection was not had in time; answered busy");
            return Self::busy();
        }
        Self::internal(error)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.code, "message": self.message });
        if let Some(retry_after) = self.retry_after {
            body["retry_after"] = json!(retry_after);
        }
        if let Some(attempts_left) = self.attempts_left {
            body["attempts_left"] = json!(attempts_left);
        }
        let mut response = (self.status, Json(body)).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(retry_after) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
        }
        response
    }
}

/// A JSON answer that is not kept.
fn answer(body: impl serde::Serialize) -> Response {
    let mut response = Json(body).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The device an app says it runs on, for the mail's words only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Ios,
    Ipados,
    Android,
    Macos,
    Windows,
    Linux,
}

impl Platform {
    const ALL: [Self; 6] = [Self::Ios, Self::Ipados, Self::Android, Self::Macos, Self::Windows, Self::Linux];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Ipados => "ipados",
            Self::Android => "android",
            Self::Macos => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    /// A known value, or `None` for anything else (never an error).
    pub fn parse(value: Option<&Value>) -> Option<Self> {
        let value = value?.as_str()?;
        Self::ALL.into_iter().find(|platform| platform.as_str() == value)
    }

    /// A stored value (`app_sign_ins`, `oauth_grants`, `devices`).
    pub fn from_stored(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|platform| platform.as_str() == value)
    }

    /// The device's kind as the Devices lists name it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ios => "iPhone",
            Self::Ipados => "iPad",
            Self::Android => "Android",
            Self::Macos => "Mac",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }

    /// What the mail calls the app on this device: fixed words only.
    pub fn device(platform: Option<Self>) -> &'static str {
        match platform {
            Some(Self::Ios) => "Buwiz Forms on iPhone",
            Some(Self::Ipados) => "Buwiz Forms on iPad",
            Some(Self::Android) => "Buwiz Forms on Android",
            Some(Self::Macos) => "Buwiz Forms on Mac",
            Some(Self::Windows) => "Buwiz Forms on Windows",
            Some(Self::Linux) => "Buwiz Forms on Linux",
            None => "Buwiz Forms",
        }
    }
}

/// Reads the JSON body, or refuses it as `invalid_request`.
async fn body<T: DeserializeOwned>(request: Request) -> Result<T, Refusal> {
    let bytes = axum::body::to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| Refusal::bad("invalid_request", "The request body is too large."))?;
    serde_json::from_slice(&bytes).map_err(|_| Refusal::bad("invalid_request", "The request is not the JSON expected."))
}

/// While the server is stopping: `503 restarting`, before anything starts.
fn refuse_while_stopping(state: &AppState) -> Result<(), Refusal> {
    if state.stopping.is_on() {
        return Err(Refusal {
            retry_after: Some(i64::from(crate::account::web::STOPPING_RETRY_S)),
            ..Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "restarting",
                "Buwiz is restarting. Nothing was sent; try again in a moment.",
            )
        });
    }
    Ok(())
}

/// SHA-256 of `secret`, if it is a secret as the app makes one: 32
/// random bytes, base64url without padding.
fn secret_hash(secret: &str) -> Option<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD.decode(secret).ok()?;
    (bytes.len() == 32).then(|| Sha256::digest(secret.as_bytes()).to_vec())
}

/// How long an in-app code works.
fn ttl(state: &AppState) -> time::Duration {
    time::Duration::minutes(state.config.app_sign_in_minutes)
}

/// How many seconds are left before a new code may be asked for, when the
/// last one is `age` seconds old. `None` once it may.
fn next_code_wait(state: &AppState, age: f64) -> Option<i64> {
    let left = (state.config.app_sign_in_resend_seconds as f64 - age).ceil() as i64;
    (left > 0).then_some(left)
}

/// Whether `id` is an `install_id` as the app makes one: 16 to 64 of
/// `[A-Za-z0-9_-]`. An identifier, not a secret.
pub fn is_install_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// [`is_install_id`], or `bad_install_id`.
fn install_id(raw: Option<&str>) -> Result<Option<&str>, Refusal> {
    match raw {
        None => Ok(None),
        Some(id) if is_install_id(id) => Ok(Some(id)),
        Some(_) => {
            Err(Refusal::bad("bad_install_id", "install_id must be 16 to 64 characters of A-Z, a-z, 0-9, - and _."))
        }
    }
}

#[derive(Deserialize)]
pub struct Start {
    client_id: String,
    email: String,
    #[serde(default)]
    intent: Option<Value>,
    secret_hash: String,
    #[serde(default)]
    platform: Option<Value>,
    #[serde(default)]
    install_id: Option<String>,
    #[serde(default)]
    turnstile: Option<String>,
    /// Reserved for a platform attestation; not read yet.
    #[serde(default)]
    #[allow(dead_code)]
    attestation: Option<Value>,
}

/// `POST /auth/email/start` (JSON).
pub async fn start(state: AppState, request: Request) -> Response {
    let headers = request.headers().clone();
    match start_inner(&state, &headers, request).await {
        Ok(response) => response,
        Err(refusal) => refusal.into_response(),
    }
}

async fn start_inner(state: &AppState, headers: &HeaderMap, request: Request) -> Result<Response, Refusal> {
    refuse_while_stopping(state)?;
    // The cheap refusals first, none of which takes a connection: the
    // network's tries, the body, Turnstile.
    count_attempt(state, headers)?;
    let asked: Start = body(request).await?;
    if oauth::client_scope_of(&asked.client_id) != Some(SCOPE_APP) {
        return Err(Refusal::bad("unknown_client", "This app is not one that can sign in here."));
    }
    let email = accounts::normalize_email(&asked.email)
        .map_err(|_| Refusal::bad("invalid_email", "That is not an email address."))?;
    let stored_hash = URL_SAFE_NO_PAD
        .decode(&asked.secret_hash)
        .ok()
        .filter(|hash| hash.len() == 32)
        .ok_or(Refusal::bad("invalid_request", "secret_hash must be the base64url SHA-256 of the secret."))?;
    let install = install_id(asked.install_id.as_deref())?;
    let create = asked.intent.as_ref().and_then(Value::as_str) == Some("create");
    let platform = Platform::parse(asked.platform.as_ref());
    let words = AppCodeWords { device: Platform::device(platform), create, minutes: state.config.app_sign_in_minutes };
    let checked = app_check(state, headers, asked.turnstile.as_deref()).await?;

    // Then the database, in one transaction under the address's lock:
    // every refusal comes before anything is written, and the request is
    // added with its code, or not at all.
    let slot = database_slot(state).await?;
    let mut tx = begin(state).await?;
    accounts::lock_address(&mut tx, &email).await?;
    let fixed = accounts::has_fixed_code(&mut *tx, &email, &state.config.admin_emails).await?;
    if let Some(install) = install {
        // Nothing is mailed to a test account with a fixed code, so it is
        // never held.
        if !fixed
            && let Some(age) = usable_code_age(&mut tx, &email, install).await?
            && let Some(wait) = next_code_wait(state, age)
        {
            return Err(already_sent(wait));
        }
        // The newest request from an install is its only one: the earlier
        // one ends, and its code with it.
        sqlx::query(
            "UPDATE app_sign_ins SET used_at = now()
             WHERE email = $1 AND install_id = $2 AND used_at IS NULL AND expires_at > now()",
        )
        .bind(&email)
        .bind(install)
        .execute(&mut *tx)
        .await?;
    }
    let ((code_id, code), alert) = code_in(&mut tx, state, headers, &email, checked, fixed).await?;
    let request_id: Uuid = sqlx::query_scalar(
        "INSERT INTO app_sign_ins
             (email, client_id, secret_hash, intent, platform, install_id, code_id, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
    )
    .bind(&email)
    .bind(&asked.client_id)
    .bind(&stored_hash)
    .bind(if create { "create" } else { "sign_in" })
    .bind(platform.map(Platform::as_str))
    .bind(install)
    .bind(code_id)
    .bind(OffsetDateTime::now_utc() + ttl(state))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    drop(slot);
    if let Some(count) = alert {
        alert_staff(state, count).await;
    }
    if let Err(refusal) = mail(state, &email, &code, words).await {
        take_back(state, request_id, code_id, None).await;
        return Err(refusal);
    }
    Ok(sent(state, request_id))
}

/// Counts the try against its network's hour, or refuses it.
fn count_attempt(state: &AppState, headers: &HeaderMap) -> Result<(), Refusal> {
    let counted = state.sign_in_guard.count_app_attempt(headers);
    alert_if_refused_many(state);
    counted.map_err(Refusal::too_many)
}

/// Mails staff, at most once an hour, when the hour's refusals by the
/// per-network limits and the shared budgets reached the threshold
/// ([`crate::account::guard::SignInGuard::take_refusal_alert`]). Called
/// after every count, start's and verify's, and after a refusal by a
/// network's share of the codes ([`share_used`]).
pub(crate) fn alert_if_refused_many(state: &AppState) {
    if let Some(counts) = state.sign_in_guard.take_refusal_alert() {
        tokio::spawn(refusal_alert(state.clone(), counts));
    }
}

async fn refusal_alert(state: AppState, counts: crate::account::guard::RefusalCounts) {
    let (subject, text) = refusal_alert_words(&counts, &state.config.sign_in_limits);
    mail_staff(&state, &subject, &text).await;
}

/// The staff alert's subject and text. Sign-in tries past a limit were
/// refused; tries at a token past their count were not (they are counted
/// only), so each part says which, and the subject names what the hour
/// had: refusals, counted failures, or both.
fn refusal_alert_words(
    counts: &crate::account::guard::RefusalCounts,
    limits: &crate::account::guard::SignInLimits,
) -> (String, String) {
    let refused = counts.starts_by_network
        + counts.starts_by_budget
        + counts.codes_by_network
        + counts.verifies_by_network
        + counts.verifies_by_budget;
    let failed = counts.tokens_by_network + counts.tokens_by_budget;
    let subject = match (refused > 0, failed > 0) {
        (true, true) => "Sign-in: many tries refused, and many failed tries at a token counted, this hour",
        (false, true) => "Sign-in: many failed tries at a token counted this hour (none refused)",
        _ => "Sign-in: many tries refused by the network limits this hour",
    };
    let mut parts = Vec::new();
    if refused > 0 {
        parts.push(format!(
            "{refused} sign-in tries were refused this hour.\n\n\
             Starts and resends (the apps'): {} by their network's limit of {} an hour, {} by the shared budget of \
             {} for new networks once 100,000 are counted, {} because their network had its share of the codes (half \
             of each number for every address together, and at most {} unused an hour).\n\
             Tries at a code (the apps' and the web form's): {} by their network's limit of {} an hour, {} by the \
             shared budget of {}.\n\n\
             Refusals by a network's limit can be a flood from one network, or many people behind one carrier's \
             or office's network (near a filing deadline). Look at Cloudflare's analytics for the sign-in paths. \
             To let more through, raise APP_SIGN_IN_STARTS_PER_NETWORK, SIGN_IN_VERIFIES_PER_NETWORK, the budgets or, \
             for the codes, APP_SIGN_IN_UNUSED_CODES_PER_NETWORK and the four numbers for every address together, and \
             restart (docs/deploy.md). Refusals by the shared budget mean a flood from many networks.",
            counts.starts_by_network,
            limits.starts_per_network,
            counts.starts_by_budget,
            limits.starts_past_full,
            counts.codes_by_network,
            limits.of_a_network().app_unused_codes_per_hour,
            counts.verifies_by_network,
            limits.verifies_per_network,
            counts.verifies_by_budget,
            limits.verifies_past_full,
        ));
    }
    if failed > 0 {
        parts.push(format!(
            "{failed} failed tries at a token (/oauth/token and /auth/device/poll) were counted this hour past the \
             counts. None was refused: each was answered as any other.\n\
             {} past their network's count of {} failures an hour, {} past the shared budget of {} for new \
             networks.\n\n\
             Many can be a stuck app retrying, or someone trying made-up codes or tokens. Look at Cloudflare's \
             analytics for /oauth/token and /auth/device/poll.",
            counts.tokens_by_network,
            limits.token_failures_per_network,
            counts.tokens_by_budget,
            limits.token_failures_past_full,
        ));
    }
    parts.push(format!(
        "This is mailed at most once an hour (at {} in the hour). The log has one line an hour with the counts.",
        limits.refusals_alert_at
    ));
    (subject.to_owned(), parts.join("\n\n"))
}

/// One of the [`DATABASE_SLOTS`] places for the database work, waited for
/// at most [`SLOT_WAIT`]; `503 busy` when none came.
async fn database_slot(state: &AppState) -> Result<tokio::sync::SemaphorePermit<'_>, Refusal> {
    slot(&state.app_sign_in_slots).await.ok_or_else(Refusal::busy)
}

/// One of the [`VERIFY_SLOTS`] places for a verify's database work (the
/// app's or the web form's), waited for at most [`SLOT_WAIT`]; `None` when
/// none came. While it waits it holds no connection.
pub(crate) async fn verify_slot(state: &AppState) -> Option<tokio::sync::SemaphorePermit<'_>> {
    slot(&state.verify_slots).await
}

/// One of `places`, waited for at most [`SLOT_WAIT`]; `None` when none
/// came. While it waits it holds no connection.
pub(crate) async fn slot(places: &tokio::sync::Semaphore) -> Option<tokio::sync::SemaphorePermit<'_>> {
    match tokio::time::timeout(SLOT_WAIT, places.acquire()).await {
        Ok(Ok(permit)) => Some(permit),
        Ok(Err(_)) | Err(_) => {
            tracing::warn!("sign-in: every place for the database work is taken; answered busy");
            None
        }
    }
}

/// The transaction of a start, resend or verify, whose locks are waited
/// for at most [`LOCK_WAIT`].
async fn begin(state: &AppState) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Refusal> {
    Ok(begin_waiting(&state.db).await?)
}

/// [`begin`], with the error as it came ([`is_lock_timeout`] tells it).
/// A connection is waited for at most [`LOCK_WAIT`] too (else
/// `PoolTimedOut`), so a busy pool never holds a place for the pool's own
/// 30 s.
pub(crate) async fn begin_waiting(db: &sqlx::PgPool) -> sqlx::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = tokio::time::timeout(LOCK_WAIT, db.begin()).await.map_err(|_| sqlx::Error::PoolTimedOut)??;
    sqlx::query(&format!("SET LOCAL lock_timeout = '{}ms'", LOCK_WAIT.as_millis())).execute(&mut *tx).await?;
    Ok(tx)
}

/// How many seconds ago `email` got the code that still works for
/// `install`: open, unexpired, with tries left, on a live request. `None`
/// when there is no such code (its tries are used up).
async fn usable_code_age(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    install: &str,
) -> sqlx::Result<Option<f64>> {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM clock_timestamp() - max(c.created_at))::float8
         FROM app_sign_ins r JOIN email_codes c ON c.id = r.code_id
         WHERE r.email = $1 AND r.install_id = $2 AND r.used_at IS NULL AND r.expires_at > now()
           AND c.consumed_at IS NULL AND c.expires_at > now() AND c.attempts < $3",
    )
    .bind(email)
    .bind(install)
    .bind(CODE_ATTEMPTS)
    .fetch_one(&mut **tx)
    .await
}

/// After a mail that did not go out: the request and its code are taken
/// back, in one transaction, and with them their place in every count and
/// their hold on the install. A resend's request whose `last` code still
/// works (its id, and until when) gets that one back instead. If this fails,
/// the request is at least ended (`used_at`), so it holds the install no more
/// ([`usable_code_age`]). Both run in one of start's and resend's places
/// ([`database_slot`]), and each waits at most [`LOCK_WAIT`] for a lock, so a
/// mail outage in a flood cannot leave them waiting without end. If no place
/// comes, or both fail ([`Stuck`]), only the ids are logged and staff are
/// told, at most once an hour (the request then holds the install as if its
/// code had been mailed). Answers whether it was taken back; the caller
/// answers a refusal either way.
async fn take_back(state: &AppState, request_id: Uuid, code_id: Uuid, last: Option<(Uuid, OffsetDateTime)>) -> bool {
    let Some(_slot) = slot(&state.app_sign_in_slots).await else {
        stuck(state, request_id, code_id, Stuck::NoPlace);
        return false;
    };
    let taken = async {
        let mut tx = begin_waiting(&state.db).await?;
        let request = match last {
            Some((last, until)) => sqlx::query("UPDATE app_sign_ins SET code_id = $2, expires_at = $3 WHERE id = $1")
                .bind(request_id)
                .bind(last)
                .bind(until),
            None => sqlx::query("DELETE FROM app_sign_ins WHERE id = $1").bind(request_id),
        };
        request.execute(&mut *tx).await?;
        sqlx::query("DELETE FROM email_codes WHERE id = $1").bind(code_id).execute(&mut *tx).await?;
        tx.commit().await
    }
    .await;
    if taken.is_ok() {
        return true;
    }
    tracing::warn!(%request_id, %code_id, "in-app sign-in: an unmailed request could not be taken back; ending it");
    if end(state, request_id).await.is_err() {
        stuck(state, request_id, code_id, Stuck::Failed);
    }
    false
}

/// Why an unmailed request was left open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stuck {
    /// No place for the take-back came in time: nothing was tried.
    NoPlace,
    /// Both the take-back and the ending were tried, and failed.
    Failed,
}

impl Stuck {
    /// The log line, and the staff mail's subject and first sentence.
    fn words(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::NoPlace => (
                "in-app sign-in: an unmailed request was left open: no place to take it back in",
                "In-app sign-in: no place to take a request back in",
                "A code for an app's sign-in could not be mailed, and there was no place to take its request back \
                 in: every place for the database work stayed taken, so nothing was tried.",
            ),
            Self::Failed => (
                "in-app sign-in: an unmailed request could be neither taken back nor ended",
                "In-app sign-in: a request could not be taken back",
                "A code for an app's sign-in could not be mailed, and its request could be neither taken back nor \
                 ended in the database.",
            ),
        }
    }
}

/// An unmailed request left open: its ids are logged (no address), and
/// staff are mailed at most once an hour.
fn stuck(state: &AppState, request_id: Uuid, code_id: Uuid, why: Stuck) {
    let (line, _, _) = why.words();
    tracing::error!(%request_id, %code_id, "{line}");
    state.sign_in_guard.raise_stuck();
    if state.sign_in_guard.take_stuck_alert() {
        tokio::spawn(stuck_alert(state.clone(), why));
    }
}

/// Mails staff that a request was left open. A failure is logged.
async fn stuck_alert(state: AppState, why: Stuck) {
    let (line, subject, first) = why.words();
    let text = format!(
        "{first} That install must wait {} seconds before it can ask for a new code for that address, as after a \
         code that was mailed. The logs have the request's and code's ids (\"{line}\"); look at the database and the \
         mail service.\n\n\
         This is mailed at most once an hour. See docs/accounts.md, \"What a flood can cost\".",
        state.config.app_sign_in_resend_seconds
    );
    mail_staff(&state, subject, &text).await;
}

/// `429 code_already_sent`: this install was mailed a code for this address,
/// which works, and may ask for the next one in `seconds`.
fn already_sent(seconds: i64) -> Refusal {
    let minutes = (seconds.max(1) + 59) / 60;
    Refusal {
        status: StatusCode::TOO_MANY_REQUESTS,
        code: "code_already_sent",
        message: Cow::Owned(format!(
            "A sign-in code was already sent to this address. Use it, or try again in {} minute{}.",
            minutes,
            if minutes == 1 { "" } else { "s" }
        )),
        retry_after: Some(seconds.max(1)),
        attempts_left: None,
    }
}

/// What a resend answers that could not be mailed while the request's last
/// code still works. At `mail_failed` the apps drop the request and leave
/// the code page; at `code_already_sent` they stay there, and the last code
/// can still be typed.
fn last_code_stays(state: &AppState, refusal: Refusal) -> Refusal {
    match refusal.code {
        "mail_failed" => already_sent(refusal.retry_after.unwrap_or(state.config.app_sign_in_resend_seconds)),
        _ => refusal,
    }
}

/// Ends a request that can no longer be used, waiting at most
/// [`LOCK_WAIT`] for its row.
async fn end(state: &AppState, request_id: Uuid) -> sqlx::Result<()> {
    let mut tx = begin_waiting(&state.db).await?;
    sqlx::query("UPDATE app_sign_ins SET used_at = now() WHERE id = $1").bind(request_id).execute(&mut *tx).await?;
    tx.commit().await
}

/// What start and resend answer, whether or not the address has an
/// account.
fn sent(state: &AppState, request_id: Uuid) -> Response {
    answer(json!({
        "request_id": request_id,
        "expires_in": ttl(state).whole_seconds(),
        "resend_after": state.config.app_sign_in_resend_seconds,
        "code_length": CODE_LENGTH,
    }))
}

/// The app check: whether a Turnstile token came and passed. A token
/// that fails is refused; none (or Turnstile off) is `false`, and the
/// request then counts towards the cap on codes without one.
async fn app_check(state: &AppState, headers: &HeaderMap, turnstile: Option<&str>) -> Result<bool, Refusal> {
    match state.sign_in_guard.app_check(headers, turnstile).await {
        Some(true) => Ok(true),
        Some(false) => {
            Err(Refusal::new(StatusCode::FORBIDDEN, "turnstile_failed", "The app check did not pass. Try again."))
        }
        None => Ok(false),
    }
}

/// A code [`code_in`] stored: its row, and the code to mail, or that it is a
/// test account's fixed one and nothing is mailed.
type Issued = (Uuid, IssuedCode);

/// The code, in the caller's transaction under the address's lock: the
/// limits on the codes of many addresses together ([`check_room`]), then
/// the address's own ([`accounts::plan_code`]). A refusal writes nothing.
///
/// A limit that is reached refuses every address alike, and nobody looks
/// whether the address has an account. So the answer is true for everyone,
/// and tells nothing about who has one. Nothing is mailed to a test account
/// with a fixed code (`fixed`), so no such limit holds it and it takes no
/// place in one.
///
/// With the code, the day's count of codes without an app check when staff
/// are to be told now ([`half_used`]).
async fn code_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &AppState,
    headers: &HeaderMap,
    email: &str,
    checked: bool,
    fixed: bool,
) -> Result<(Issued, Option<i64>), Refusal> {
    // A look first, so a limit that is reached refuses before any lock but
    // the address's.
    if !fixed {
        check_room(tx, state, headers, checked).await?;
    }
    let (hash, code) = match accounts::plan_code(tx, email, &state.config.admin_emails).await {
        Ok(planned) => planned,
        Err(CodeError::TooMany) => return Err(Refusal::too_many(HOUR_S)),
        Err(error) => return Err(Refusal::internal(anyhow::anyhow!(error))),
    };
    let mailed = matches!(code, IssuedCode::Mail(_));
    if mailed {
        // The limits again, under the caps' lock, for the code that takes a
        // place: the last one may have gone since the look.
        if checked {
            NewAddressBudget::Web.lock(tx).await?;
        } else {
            sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(UNCHECKED_LOCK).execute(&mut **tx).await?;
        }
        check_room(tx, state, headers, checked).await?;
    }
    let id = accounts::add_code(tx, email, hash, Purpose::AppSignIn, ttl(state), !checked, mailed).await?;
    if mailed {
        // Still under the lock, so whoever waits for it finds the code among
        // its network's.
        state.sign_in_guard.note_code(headers, id);
    }
    let alert = if mailed && !checked { half_used(tx, &state.config.sign_in_limits).await? } else { None };
    Ok(((id, code), alert))
}

/// Refuses a code while a limit on the codes of many addresses together is
/// reached: a cap on every address ([`caps_wait`]) or the share of the
/// caller's network ([`network_wait`]). When both are, the one that holds
/// longer answers, so that nobody is told to come back while the other still
/// holds.
async fn check_room(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &AppState,
    headers: &HeaderMap,
    checked: bool,
) -> Result<(), Refusal> {
    let limits = &state.config.sign_in_limits;
    let caps = caps_wait(tx, limits, checked).await?;
    let share = network_wait(tx, limits, &state.sign_in_guard.codes_asked_from(headers)).await?;
    match (caps, share) {
        // `None` is less than any wait.
        (_, Some(wait)) if share > caps => Err(share_used(state, wait)),
        (Some(wait), _) => Err(capped(state, checked, wait)),
        _ => Ok(()),
    }
}

/// How long the caps on codes to every address together hold a request, or
/// `None` while they have room: the web's budget when it came with an app
/// check (`checked`), else the apps' two, and of those the longer wait, so
/// that nobody is told to come back while the other still holds.
///
/// The apps' second cap ([`SignInLimits::app_unused_codes_per_hour`],
/// [`SignInLimits::app_unused_codes_per_day`]) counts the unused codes
/// ([`accounts::UNUSED`]) of every address, with an account or without: so
/// what the next request is answered tells nothing about the last one's
/// address.
async fn caps_wait(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    limits: &SignInLimits,
    checked: bool,
) -> sqlx::Result<Option<i64>> {
    if checked {
        return accounts::new_address_wait(tx, NewAddressBudget::Web).await;
    }
    let every =
        accounts::cap_wait(tx, None, UNCHECKED_CODES, limits.app_codes_per_hour, limits.app_codes_per_day).await?;
    let unused_codes = format!("{UNCHECKED_CODES} AND {}", accounts::UNUSED);
    let unused =
        accounts::cap_wait(tx, None, &unused_codes, limits.app_unused_codes_per_hour, limits.app_unused_codes_per_day)
            .await?;
    Ok(every.max(unused))
}

/// How long the caller's network has its share of the apps' codes
/// ([`SignInLimits::of_a_network`]), or `None` while it may have more;
/// with an app check or without, the same. `asked` are the codes it asked
/// for ([`crate::account::guard::SignInGuard::codes_asked_from`]). Among the
/// unused ones only a sign-in with one of them frees places, so the answer
/// tells nothing about who signs in from elsewhere.
async fn network_wait(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    limits: &SignInLimits,
    asked: &[Uuid],
) -> sqlx::Result<Option<i64>> {
    if asked.is_empty() {
        return Ok(None);
    }
    let share = limits.of_a_network();
    let every = accounts::cap_wait(tx, Some(asked), "true", share.app_codes_per_hour, share.app_codes_per_day).await?;
    let unused = accounts::cap_wait(
        tx,
        Some(asked),
        accounts::UNUSED,
        share.app_unused_codes_per_hour,
        share.app_unused_codes_per_day,
    )
    .await?;
    Ok(every.max(unused))
}

/// The day's count of codes without an app check, the one just added among
/// them, once it has reached half of the day's cap: for the staff mail,
/// once a (Manila) day.
async fn half_used(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, limits: &SignInLimits) -> sqlx::Result<Option<i64>> {
    let day: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM email_codes c
         WHERE c.created_at > now() - interval '1 day' AND c.mailed AND {UNCHECKED_CODES}"
    ))
    .fetch_one(&mut **tx)
    .await?;
    if day < i64::from(limits.app_codes_per_day / 2).max(1) {
        return Ok(None);
    }
    let first = sqlx::query(
        "INSERT INTO app_sign_in_alerts (day) VALUES ((now() AT TIME ZONE 'Asia/Manila')::date)
         ON CONFLICT DO NOTHING",
    )
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    Ok(first.then_some(day))
}

/// Refuses a start or resend because a cap on codes to every address
/// together is reached, for `wait` more seconds: the web's budget when it
/// came with an app check (`checked`), else one of the apps' own. Counted,
/// and staff are told ([`note_capped`]).
fn capped(state: &AppState, checked: bool, wait: i64) -> Refusal {
    tracing::warn!(
        wait,
        checked,
        "in-app sign-in: the codes to every address together are at a cap; nothing is mailed"
    );
    note_capped(state, if checked { Capped::Web } else { Capped::App });
    Refusal::cannot_send(wait)
}

/// Refuses a start or resend because its network had its share of the codes,
/// for `wait` more seconds. Counted with the other refusals by a network's
/// limit, for the hourly log line and the staff alert; the network is named
/// nowhere.
fn share_used(state: &AppState, wait: i64) -> Refusal {
    tracing::warn!(wait, "in-app sign-in: a network had its share of the codes; nothing is mailed");
    state.sign_in_guard.note_share_used();
    alert_if_refused_many(state);
    Refusal::network_full(wait)
}

/// Counts a code that a cap on codes to every address together stopped, for
/// the hourly log line, and mails staff about it, at most once a day for the
/// apps' caps and once for the web's.
pub(crate) fn note_capped(state: &AppState, by: Capped) {
    state.sign_in_guard.note_capped(by);
    if state.sign_in_guard.take_capped_alert(by) {
        tokio::spawn(capped_alert(state.clone(), by));
    }
}

async fn capped_alert(state: AppState, by: Capped) {
    let (subject, text) = capped_alert_words(by, &state.config.sign_in_limits);
    mail_staff(&state, subject, &text).await;
}

/// The subject and text of the staff mail that a cap is reached.
fn capped_alert_words(by: Capped, limits: &SignInLimits) -> (&'static str, String) {
    let (subject, first) = match by {
        Capped::App => (
            "In-app sign-in: the codes are at a limit, and people are told to try again later",
            format!(
                "The codes mailed to the apps are at a limit for all people together, so nobody is mailed one until \
                 there is room. The app says so, and when to try again. Test accounts with a fixed code still sign \
                 in.\n\n\
                 The limits are {} codes an hour and {} a day; of those, {} an hour and {} a day that nobody used. Once \
                 somebody signs in, the codes their address was sent before are not counted among the second any \
                 more.\n\n\
                 If these are people signing up, raise APP_SIGN_IN_CODES_PER_HOUR, APP_SIGN_IN_CODES_PER_DAY, \
                 APP_SIGN_IN_UNUSED_CODES_PER_HOUR and APP_SIGN_IN_UNUSED_CODES_PER_DAY, as far as the mail \
                 service's plan goes, and restart (docs/deploy.md). If nobody finishes, it is a flood: leave them.",
                limits.app_codes_per_hour,
                limits.app_codes_per_day,
                limits.app_unused_codes_per_hour,
                limits.app_unused_codes_per_day,
            ),
        ),
        Capped::Web => (
            "Web sign-in: the unused codes are at their limit, new addresses get none",
            format!(
                "The website's codes that nobody used are at their limit ({} an hour, {} a day), so an address \
                 without an account is mailed none until there is room. The code page says so. People who have an \
                 account are mailed theirs as ever.\n\n\
                 An app that sends an app check (Turnstile) is held to the same limit: while it is reached the app \
                 says that no code can be sent right now, whoever asks.",
                accounts::NEW_ADDRESS_CODES_PER_HOUR,
                accounts::NEW_ADDRESS_CODES_PER_DAY,
            ),
        ),
    };
    let last = "This is mailed at most once a day, unless the server restarts. The log has one line an hour with how \
                many codes were stopped.";
    (subject, format!("{first}\n\n{last}"))
}

/// Mails what [`code_in`] made: the code only, no link. The mail service
/// is waited for at most [`MAIL_WAIT`]. A fixed code (a test account) is not
/// mailed: its holder has it.
async fn mail(state: &AppState, email: &str, code: &IssuedCode, words: AppCodeWords) -> Result<(), Refusal> {
    match code {
        IssuedCode::Mail(code) => {
            tokio::time::timeout(MAIL_WAIT, state.mailer.send_app_sign_in_code(email, code, words))
                .await
                .map_err(|_| anyhow::anyhow!("the mail service did not answer in {MAIL_WAIT:?}"))
                .and_then(|sent| sent)
                .map_err(|error| {
                    tracing::error!(error = ?error, "an app's sign-in code could not be mailed");
                    // Not 502: Cloudflare answers a 502 with a page of its own, and
                    // the app would never see this sentence.
                    Refusal::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "mail_failed",
                        "The code could not be mailed. Try again.",
                    )
                })
        }
        IssuedCode::Fixed => {
            tracing::info!("an app asked a code for a test account with a fixed code: nothing is mailed");
            Ok(())
        }
    }
}

/// Mails Admins and Support (as BIR uptime's alerts do) `subject` and
/// `text`. A failure is logged.
pub(crate) async fn mail_staff(state: &AppState, subject: &str, text: &str) {
    mail_staff_but(state, subject, text, None).await;
}

/// [`mail_staff`] without the one of them whom it is about.
pub(crate) async fn mail_staff_but(state: &AppState, subject: &str, text: &str, about: Option<&str>) {
    let to = match roles::staff_emails(&state.db, &state.config.admin_emails).await {
        Ok(to) => to,
        Err(error) => {
            tracing::error!(%error, "sign-in: staff to alert could not be read");
            return;
        }
    };
    for address in to.iter().filter(|address| Some(address.as_str()) != about) {
        if let Err(error) = state.mailer.send_notice(address, subject, text).await {
            tracing::error!(error = ?error, "sign-in: a staff alert could not be sent to one address");
        }
    }
}

/// Mails staff that half of the day's codes without an app check are used.
/// A failure is logged; it is not tried again that day.
async fn alert_staff(state: &AppState, count: i64) {
    let limits = &state.config.sign_in_limits;
    let subject = "In-app sign-in: half of the day's codes are used";
    let text = format!(
        "{count} codes were mailed to the apps without an app check (Turnstile) in the last day.\n\n\
         Requests without one get at most {} codes an hour and {} a day, every address together, and of those at \
         most {} an hour and {} a day that nobody used. Past either the app says that no code can be sent right now, \
         and when to try again. If these are people signing up, raise APP_SIGN_IN_CODES_PER_HOUR, \
         APP_SIGN_IN_CODES_PER_DAY, APP_SIGN_IN_UNUSED_CODES_PER_HOUR and APP_SIGN_IN_UNUSED_CODES_PER_DAY, as far \
         as the mail service's plan goes, and restart (docs/deploy.md). This is mailed at most once a day.\n\n\
         See docs/accounts.md, \"The app check and the caps\".",
        limits.app_codes_per_hour,
        limits.app_codes_per_day,
        limits.app_unused_codes_per_hour,
        limits.app_unused_codes_per_day,
    );
    mail_staff(state, subject, &text).await;
}

/// A request as stored.
#[derive(sqlx::FromRow)]
struct Stored {
    email: String,
    client_id: String,
    secret_hash: Vec<u8>,
    intent: String,
    platform: Option<String>,
    install_id: Option<String>,
    code_id: Option<Uuid>,
    /// How many seconds old its code is.
    code_age: Option<f64>,
    created_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    used_at: Option<OffsetDateTime>,
}

impl Stored {
    /// Whether `secret` is the one this request was started with.
    fn belongs_to(&self, secret: &str) -> bool {
        secret_hash(secret).is_some_and(|hash| crypto::same(&hash, &self.secret_hash))
    }

    fn words(&self, minutes: i64) -> AppCodeWords {
        let platform = self.platform.as_ref().map(|platform| Value::String(platform.clone()));
        AppCodeWords {
            device: Platform::device(Platform::parse(platform.as_ref())),
            create: self.intent == "create",
            minutes,
        }
    }
}

const STORED: &str = "SELECT email, client_id, secret_hash, intent, platform, install_id, code_id,
        (SELECT extract(epoch FROM clock_timestamp() - c.created_at)::float8 FROM email_codes c
         WHERE c.id = code_id) AS code_age,
        created_at, expires_at, used_at
     FROM app_sign_ins WHERE id = $1";

#[derive(Deserialize)]
pub struct Resend {
    request_id: Uuid,
    secret: String,
    #[serde(default)]
    turnstile: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    attestation: Option<Value>,
}

/// `POST /auth/email/resend`.
pub async fn resend(state: AppState, request: Request) -> Response {
    let headers = request.headers().clone();
    match resend_inner(&state, &headers, request).await {
        Ok(response) => response,
        Err(refusal) => refusal.into_response(),
    }
}

/// The request `asked` is for, read with `lock`, or why it gets no new code:
/// it is used, an hour old or not this secret's, or its last code is too new
/// ([`next_code_wait`]).
async fn may_resend(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &AppState,
    asked: &Resend,
    lock: &str,
) -> Result<Stored, Refusal> {
    let stored: Option<Stored> =
        sqlx::query_as(&format!("{STORED} {lock}")).bind(asked.request_id).fetch_optional(&mut **tx).await?;
    let stored = stored
        .filter(|stored| {
            stored.used_at.is_none()
                && stored.created_at + RESEND_WITHIN > OffsetDateTime::now_utc()
                && stored.belongs_to(&asked.secret)
        })
        .ok_or(INVALID_REQUEST)?;
    match stored.code_age.and_then(|age| next_code_wait(state, age)) {
        Some(wait) => Err(Refusal::too_many(wait)),
        None => Ok(stored),
    }
}

async fn resend_inner(state: &AppState, headers: &HeaderMap, request: Request) -> Result<Response, Refusal> {
    refuse_while_stopping(state)?;
    // As at the start: the network's tries, the body and Turnstile before
    // the database.
    count_attempt(state, headers)?;
    let asked: Resend = body(request).await?;
    let checked = app_check(state, headers, asked.turnstile.as_deref()).await?;
    let slot = database_slot(state).await?;
    // Every read in the transaction, so the pool is waited for at most
    // [`LOCK_WAIT`].
    let mut tx = begin(state).await?;
    // Every refusal before anything is written, and the request's new code
    // and time in one transaction. It is read once more under the locks, so
    // two resends at once give one code.
    let stored = may_resend(&mut tx, state, &asked, "").await?;
    accounts::lock_address(&mut tx, &stored.email).await?;
    let stored = may_resend(&mut tx, state, &asked, "FOR UPDATE").await?;
    let fixed = accounts::has_fixed_code(&mut *tx, &stored.email, &state.config.admin_emails).await?;
    // The last code while it still works, and until when.
    let last =
        stored.code_id.filter(|_| stored.expires_at > OffsetDateTime::now_utc()).map(|last| (last, stored.expires_at));
    let ((code_id, code), alert) = match code_in(&mut tx, state, headers, &stored.email, checked, fixed).await {
        Err(refusal) if last.is_some() => return Err(last_code_stays(state, refusal)),
        issued => issued?,
    };
    // A new code: the last one ends, and the request's time starts again
    // from now.
    sqlx::query("UPDATE app_sign_ins SET code_id = $2, expires_at = $3 WHERE id = $1")
        .bind(asked.request_id)
        .bind(code_id)
        .bind(OffsetDateTime::now_utc() + ttl(state))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    drop(slot);
    if let Some(count) = alert {
        alert_staff(state, count).await;
    }
    let words = stored.words(state.config.app_sign_in_minutes);
    if let Err(refusal) = mail(state, &stored.email, &code, words).await {
        let taken = take_back(state, asked.request_id, code_id, last).await;
        return Err(if taken && last.is_some() { last_code_stays(state, refusal) } else { refusal });
    }
    Ok(sent(state, asked.request_id))
}

#[derive(Deserialize)]
pub struct Verify {
    request_id: Uuid,
    secret: String,
    /// The code typed in the app.
    code: String,
}

const CODE_EXPIRED: Refusal = Refusal::bad("code_expired", "This code expired. Ask for a new one.");

/// `POST /auth/email/verify`: the tokens, as the device flow gives them.
pub async fn verify(state: AppState, request: Request) -> Response {
    match verify_inner(&state, request).await {
        Ok(response) => response,
        Err(refusal) => refusal.into_response(),
    }
}

async fn verify_inner(state: &AppState, request: Request) -> Result<Response, Refusal> {
    refuse_while_stopping(state)?;
    // The cheap refusals first: the network's tries at a code (shared with
    // the web form's), then the body; then one of verify's own places for
    // the database work, held to the end.
    let counted = state.sign_in_guard.count_verify_try(request.headers());
    alert_if_refused_many(state);
    counted.map_err(Refusal::too_many_tries)?;
    let asked: Verify = body(request).await?;
    let _slot = verify_slot(state).await.ok_or_else(Refusal::busy)?;
    let mut tx = begin(state).await?;
    // The account before the request, in the order a deletion takes them
    // (it locks the account, then deletes the requests): read whose it is
    // without a lock, lock that account if there is one, then the row.
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM app_sign_ins WHERE id = $1")
        .bind(asked.request_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(email) = email else {
        return Err(INVALID_REQUEST);
    };
    sqlx::query("SELECT 1 FROM accounts WHERE email = $1 FOR SHARE").bind(&email).execute(&mut *tx).await?;
    let stored: Option<Stored> =
        sqlx::query_as(&format!("{STORED} FOR UPDATE")).bind(asked.request_id).fetch_optional(&mut *tx).await?;
    let Some(stored) = stored.filter(|stored| stored.used_at.is_none() && stored.email == email) else {
        return Err(INVALID_REQUEST);
    };
    if !stored.belongs_to(&asked.secret) {
        return Err(INVALID_REQUEST);
    }
    if stored.expires_at <= OffsetDateTime::now_utc() {
        return Err(CODE_EXPIRED);
    }
    // Only the request's own code: the same digits from another request,
    // or a code from the web, are wrong here.
    let tried = match stored.code_id {
        Some(code_id) => accounts::try_code_row(&mut tx, code_id, &email, Purpose::AppSignIn, &asked.code).await?,
        None => Tried::NoCode,
    };
    let attempts_left = match tried {
        Tried::Taken => None,
        Tried::Wrong { attempts_left } => Some(attempts_left),
        // The code ended a moment before its request (or was deleted).
        Tried::NoCode => return Err(CODE_EXPIRED),
    };
    if let Some(attempts_left) = attempts_left {
        tx.commit().await?;
        if attempts_left == 0 {
            return Err(Refusal::bad("too_many_attempts", "That code was tried too many times. Ask for a new one."));
        }
        return Err(Refusal {
            attempts_left: Some(attempts_left),
            ..Refusal::bad("invalid_code", "That code is wrong. Check it and try again.")
        });
    }
    let (account, stopped) = accounts::account_for(&mut tx, &state.config.document_key, &email).await?;
    sqlx::query("UPDATE app_sign_ins SET used_at = now() WHERE id = $1")
        .bind(asked.request_id)
        .execute(&mut *tx)
        .await?;
    if oauth::banned_now(&mut tx, account.id).await? {
        tx.commit().await?;
        return Err(Refusal::new(StatusCode::FORBIDDEN, "account_banned", oauth::BANNED_MESSAGE));
    }
    // The grant keeps the install and platform the request named.
    let from = oauth::GrantFrom { install_id: stored.install_id.as_deref(), platform: stored.platform.as_deref() };
    let tokens = oauth::issue_grant_from(&mut tx, account.id, &stored.client_id, SCOPE_APP, from).await?;
    tx.commit().await?;
    if stopped {
        firms::mail_returned(state, account.id);
    }
    Ok(answer(tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_staff_alert_says_refused_or_counted_as_each_was() {
        use crate::account::guard::{RefusalCounts, SignInLimits};
        let limits = SignInLimits::default();
        let tokens = RefusalCounts { tokens_by_network: 120, ..RefusalCounts::default() };
        let (subject, text) = refusal_alert_words(&tokens, &limits);
        assert_eq!(subject, "Sign-in: many failed tries at a token counted this hour (none refused)");
        assert!(text.starts_with("120 failed tries at a token"), "{text}");
        assert!(text.contains("None was refused"), "{text}");
        assert!(!text.contains("were refused") && !text.contains("refused by"), "{text}");

        let sign_ins = RefusalCounts { verifies_by_network: 100, ..RefusalCounts::default() };
        let (subject, text) = refusal_alert_words(&sign_ins, &limits);
        assert_eq!(subject, "Sign-in: many tries refused by the network limits this hour");
        assert!(text.starts_with("100 sign-in tries were refused this hour."), "{text}");
        assert!(!text.contains("at a token"), "{text}");

        let codes = RefusalCounts { codes_by_network: 100, ..RefusalCounts::default() };
        let (subject, text) = refusal_alert_words(&codes, &limits);
        assert_eq!(subject, "Sign-in: many tries refused by the network limits this hour");
        assert!(text.starts_with("100 sign-in tries were refused this hour."), "{text}");
        assert!(text.contains("100 because their network had its share of the codes"), "{text}");
        assert!(text.contains("at most 5 unused an hour"), "{text}");

        let both = RefusalCounts { verifies_by_network: 60, tokens_by_budget: 40, ..RefusalCounts::default() };
        let (subject, text) = refusal_alert_words(&both, &limits);
        assert_eq!(subject, "Sign-in: many tries refused, and many failed tries at a token counted, this hour");
        assert!(
            text.contains("60 sign-in tries were refused") && text.contains("40 failed tries at a token"),
            "{text}"
        );
    }

    #[test]
    fn a_request_left_open_says_why_without_an_address() {
        let (line, subject, first) = Stuck::NoPlace.words();
        assert!(line.ends_with("no place to take it back in"), "{line}");
        assert_eq!(subject, "In-app sign-in: no place to take a request back in");
        assert!(first.contains("nothing was tried"), "{first}");
        let (line, subject, first) = Stuck::Failed.words();
        assert!(line.ends_with("could be neither taken back nor ended"), "{line}");
        assert_eq!(subject, "In-app sign-in: a request could not be taken back");
        assert!(first.contains("neither taken back nor ended"), "{first}");
        for words in [Stuck::NoPlace.words(), Stuck::Failed.words()] {
            assert!(!format!("{words:?}").contains('@'));
        }
    }

    #[test]
    fn only_known_platforms_name_a_device() {
        for (value, device) in [
            ("ios", "Buwiz Forms on iPhone"),
            ("ipados", "Buwiz Forms on iPad"),
            ("android", "Buwiz Forms on Android"),
            ("macos", "Buwiz Forms on Mac"),
            ("windows", "Buwiz Forms on Windows"),
            ("linux", "Buwiz Forms on Linux"),
        ] {
            assert_eq!(Platform::device(Platform::parse(Some(&json!(value)))), device);
        }
        for odd in [json!("iOS"), json!("<b>Windows</b>"), json!(7), json!(null)] {
            assert_eq!(Platform::device(Platform::parse(Some(&odd))), "Buwiz Forms");
        }
        assert_eq!(Platform::device(Platform::parse(None)), "Buwiz Forms");
    }

    #[test]
    fn install_ids_are_16_to_64_url_safe_characters() {
        assert_eq!(install_id(None).unwrap(), None);
        for good in ["abcdefghijklmnop", "A1_-A1_-A1_-A1_-", &"x".repeat(64)] {
            assert_eq!(install_id(Some(good)).unwrap(), Some(good));
        }
        for bad in ["short", &"x".repeat(65), "abcdefghijklmnop!", "abcdefgh ijklmnop"] {
            assert!(install_id(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_secret_is_32_bytes_in_base64url() {
        let secret = URL_SAFE_NO_PAD.encode([7u8; 32]);
        assert_eq!(secret_hash(&secret).unwrap(), Sha256::digest(secret.as_bytes()).to_vec());
        assert!(secret_hash(&URL_SAFE_NO_PAD.encode([7u8; 31])).is_none());
        assert!(secret_hash("not base64!").is_none());
        assert!(crypto::same(&[1, 2], &[1, 2]) && !crypto::same(&[1, 2], &[1, 3]) && !crypto::same(&[1], &[1, 2]));
    }
}
