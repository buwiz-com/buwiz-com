//! Sign-in for the Buwiz desktop apps: RFC 8628 device authorization, the
//! token endpoint (device code and rotating refresh tokens), `/me`, and
//! sign-out.

use axum::extract::{FromRequestParts, State};
use axum::{Form, Json};
use http::request::Parts;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::accounts::Account;
use crate::base::crypto;
use crate::base::error::{ApiError, OAuthError, OAuthFailure};
use crate::base::state::AppState;

/// Public clients allowed to sign in with the device flow, with the scope
/// each gets. They hold no secret. Only the BIR apps (`app`) may file and
/// see full TINs: the Buwiz Forms app and its mini app in Buwiz Bot. A
/// person tells two sign-ins apart by the name, so no two are the same.
pub const CLIENTS: &[(&str, &str, &str)] = &[
    ("buwiz-desktop", "Buwiz Forms", SCOPE_APP),
    ("buwiz-ebirforms", "Buwiz Forms in Buwiz Bot", SCOPE_APP),
    ("buwiz-books", "Buwiz Books", SCOPE_BOOKS),
    (TIN_CHECK_CLIENT, "TIN check helper", SCOPE_TIN_CHECK),
];

/// The staff's helper for checking a waiting TIN with the BIR
/// ([`crate::account::tin_check`]). Staff approve it on a page of its own.
pub const TIN_CHECK_CLIENT: &str = "buwiz-tin-check";
/// How many codes the helper may be given in an hour, everyone together.
const TIN_CHECK_CODES_PER_HOUR: i64 = 60;

const DEVICE_TTL: Duration = Duration::minutes(15);
const DEVICE_INTERVAL: i32 = 5;
const ACCESS_TTL: Duration = Duration::minutes(15);
const REFRESH_TTL: Duration = Duration::days(90);
/// No vowels, so a code never spells a word; no 0/O or 1/I lookalikes.
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

pub fn client_name(client_id: &str) -> Option<&'static str> {
    CLIENTS.iter().find(|(id, ..)| *id == client_id).map(|(_, name, _)| *name)
}

/// The scope of a client in [`CLIENTS`], or `None` for any other.
pub fn client_scope_of(client_id: &str) -> Option<&'static str> {
    CLIENTS.iter().find(|(id, ..)| *id == client_id).map(|(.., scope)| *scope)
}

fn client_scope(client_id: &str) -> &'static str {
    CLIENTS.iter().find(|(id, ..)| *id == client_id).map_or(SCOPE_MCP, |(.., scope)| *scope)
}

fn known_client(client_id: &str) -> Result<(), OAuthError> {
    match client_name(client_id) {
        Some(_) => Ok(()),
        None => Err(OAuthError {
            status: http::StatusCode::UNAUTHORIZED,
            error: "invalid_client",
            description: "unknown client_id",
        }),
    }
}

/// `ABCD-EFGH` from the user-code alphabet.
fn new_user_code() -> String {
    let mut rng = rand::rng();
    let mut code = String::with_capacity(9);
    for index in 0..8 {
        if index == 4 {
            code.push('-');
        }
        code.push(USER_CODE_ALPHABET[rng.random_range(0..USER_CODE_ALPHABET.len())] as char);
    }
    code
}

/// What a person typed, as stored: uppercase, `ABCD-EFGH`.
pub fn normalize_user_code(raw: &str) -> Option<String> {
    let letters: String = raw.chars().filter(char::is_ascii_alphanumeric).map(|ch| ch.to_ascii_uppercase()).collect();
    (letters.len() == 8).then(|| format!("{}-{}", &letters[..4], &letters[4..]))
}

#[derive(Deserialize)]
pub struct DeviceStart {
    client_id: String,
    /// The app's own id for its install (docs/accounts.md, "Devices"),
    /// stamped on the grant the sign-in makes.
    #[serde(default)]
    install_id: Option<String>,
}

/// `POST /auth/device/start` (also `/oauth/device/code`).
pub async fn device_start(
    State(state): State<AppState>,
    headers: http::HeaderMap,
    Json(request): Json<DeviceStart>,
) -> Result<Json<Value>, OAuthFailure> {
    known_client(&request.client_id)?;
    let tin_check = request.client_id == TIN_CHECK_CLIENT;
    if tin_check {
        tin_check_code_allowed(&state, &headers).await?;
    }
    if request.install_id.as_deref().is_some_and(|id| !crate::account::app_sign_in::is_install_id(id)) {
        return Err(OAuthError::new(
            "bad_install_id",
            "install_id must be 16 to 64 characters of A-Z, a-z, 0-9, - and _",
        )
        .into());
    }
    let device_code = crypto::new_token("bwd_");
    let user_code = new_user_code();
    let expires_at = OffsetDateTime::now_utc() + DEVICE_TTL;
    sqlx::query(
        "INSERT INTO device_authorizations
             (client_id, device_code_hash, user_code, interval_seconds, expires_at, install_id)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&request.client_id)
    .bind(crypto::hash(&device_code))
    .bind(&user_code)
    .bind(DEVICE_INTERVAL)
    .bind(expires_at)
    .bind(request.install_id.as_deref())
    .execute(&state.db)
    .await?;
    if tin_check {
        state.sign_in_guard.note_helper(&headers, &device_code, &user_code, expires_at);
    }
    // No link carries the code: the person types the one the app shows,
    // so a link sent by someone else cannot be approved with one click.
    // `verification_uri_complete` stays, without the code, for clients
    // that expect it.
    let page = if tin_check { crate::account::tin_check::APPROVE_PAGE } else { "/device" };
    let verification_uri = format!("{}{page}", state.config.account_origin);
    Ok(Json(json!({
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "verification_uri_complete": verification_uri,
        "expires_in": DEVICE_TTL.whole_seconds(),
        "interval": DEVICE_INTERVAL,
    })))
}

/// The TIN check helper's codes have limits of their own: its network's hour,
/// counted with the apps' tries at a sign-in, and
/// [`TIN_CHECK_CODES_PER_HOUR`]. `429` past either.
async fn tin_check_code_allowed(state: &AppState, headers: &http::HeaderMap) -> Result<(), OAuthFailure> {
    let too_many = || OAuthError {
        status: http::StatusCode::TOO_MANY_REQUESTS,
        error: "too_many_requests",
        description: "too many sign-in codes were asked for; try again in an hour",
    };
    if state.sign_in_guard.count_app_attempt(headers).is_err() {
        return Err(too_many().into());
    }
    let given: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM device_authorizations WHERE client_id = $1 AND created_at > now() - interval '1 hour'",
    )
    .bind(TIN_CHECK_CLIENT)
    .fetch_one(&state.db)
    .await?;
    if given >= TIN_CHECK_CODES_PER_HOUR { Err(too_many().into()) } else { Ok(()) }
}

#[derive(Deserialize)]
pub struct DevicePoll {
    client_id: String,
    device_code: String,
}

/// `POST /auth/device/poll`: the JSON form of the device-code grant,
/// counted as `/oauth/token` is ([`counted`]).
pub async fn device_poll(
    State(state): State<AppState>,
    headers: http::HeaderMap,
    Json(request): Json<DevicePoll>,
) -> Result<Json<TokenResponse>, OAuthFailure> {
    if request.client_id == TIN_CHECK_CLIENT {
        state.sign_in_guard.note_helper_poll(&headers, &request.device_code);
    }
    counted(&state, &headers, redeem_device_code(&state, &request.client_id, &request.device_code)).await.map(Json)
}

#[derive(sqlx::FromRow)]
struct DeviceRow {
    id: Uuid,
    client_id: String,
    interval_seconds: i32,
    expires_at: OffsetDateTime,
    last_polled_at: Option<OffsetDateTime>,
    account_id: Option<Uuid>,
    decision: Option<String>,
    consumed_at: Option<OffsetDateTime>,
    install_id: Option<String>,
}

/// The device-code grant. An app's sign-in that named its install is
/// mailed as a new device as Sign in with Buwiz's is
/// ([`crate::account::agents::mail_new_device`]): the same approval in a
/// browser, so the same risk.
async fn redeem_device_code(
    state: &AppState,
    client_id: &str,
    device_code: &str,
) -> Result<TokenResponse, OAuthFailure> {
    known_client(client_id)?;
    // A device code of another shape was never given out.
    if !crypto::is_token(device_code, "bwd_") {
        return Err(OAuthError::new("invalid_grant", "unknown device code").into());
    }
    let mut tx = state.db.begin().await?;
    // The account before the code row, in the order a ban takes them (it
    // locks the account, then ends the code rows): read who approved it
    // without a lock, lock that account, then the row.
    let approved_by: Option<Uuid> =
        sqlx::query_scalar("SELECT account_id FROM device_authorizations WHERE device_code_hash = $1")
            .bind(crypto::hash(device_code))
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    let banned = match approved_by {
        Some(account_id) => Some(banned_now(&mut tx, account_id).await?),
        None => None,
    };
    let row: Option<DeviceRow> = sqlx::query_as(
        "SELECT id, client_id, interval_seconds, expires_at, last_polled_at, account_id, decision, consumed_at,
                install_id
         FROM device_authorizations WHERE device_code_hash = $1 FOR UPDATE",
    )
    .bind(crypto::hash(device_code))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(OAuthError::new("invalid_grant", "unknown device code").into());
    };
    if row.client_id != client_id {
        return Err(OAuthError::new("invalid_grant", "this device code belongs to another client").into());
    }
    if row.consumed_at.is_some() {
        return Err(OAuthError::new("invalid_grant", "this device code was already used").into());
    }
    let now = OffsetDateTime::now_utc();
    if row.expires_at <= now {
        return Err(OAuthError::new("expired_token", "the sign-in request expired; start again").into());
    }
    match (row.decision.as_deref(), row.account_id) {
        (Some("denied"), _) => {
            return Err(OAuthError::new("access_denied", "the sign-in was declined").into());
        }
        (Some("approved"), Some(account_id)) => {
            // Approved after the first read: that account is not locked.
            // Nothing was written; the app asks again at its next poll.
            let Some(banned) = banned.filter(|_| approved_by == Some(account_id)) else {
                tx.rollback().await?;
                return Err(OAuthError::new("authorization_pending", "waiting for the person to approve").into());
            };
            sqlx::query("UPDATE device_authorizations SET consumed_at = now() WHERE id = $1")
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            // No new sign-in for a banned account, whatever was approved.
            if banned {
                tx.commit().await?;
                return Err(OAuthError::new("access_denied", "this account is banned").into());
            }
            let from = GrantFrom { install_id: row.install_id.as_deref(), platform: None };
            let scope = client_scope(client_id);
            if scope == SCOPE_TIN_CHECK {
                // One at a time: a new one ends the last.
                sqlx::query(
                    "UPDATE oauth_grants SET revoked_at = now(), revoke_reason = 'replaced'
                     WHERE account_id = $1 AND scope = $2 AND revoked_at IS NULL",
                )
                .bind(account_id)
                .bind(scope)
                .execute(&mut *tx)
                .await?;
            }
            let (grant_id, tokens) = issue_grant_with_id(&mut tx, account_id, client_id, scope, from).await?;
            let app = match (scope, row.install_id.as_deref()) {
                (SCOPE_APP, Some(install_id)) => Some(crate::account::agents::SignedInApp {
                    account_id,
                    grant_id,
                    platform: None,
                    new_device_to: crate::account::agents::new_device_to(
                        &mut tx,
                        account_id,
                        grant_id,
                        install_id,
                        &state.config.admin_emails,
                    )
                    .await
                    .map_err(|error| {
                        // Its lock not had within three seconds: busy, and
                        // the device code stays unspent for the next poll.
                        if crate::account::app_sign_in::is_lock_timeout(&error) {
                            crate::account::agents::token_busy()
                        } else {
                            error.into()
                        }
                    })?,
                }),
                _ => None,
            };
            tx.commit().await?;
            if let Some(app) = app {
                crate::account::agents::mail_new_device(state, app);
            }
            return Ok(tokens);
        }
        _ => {}
    }
    let too_soon =
        row.last_polled_at.is_some_and(|last| now - last < Duration::seconds(i64::from(row.interval_seconds)));
    if too_soon {
        // RFC 8628 §3.5: a client that polls too fast waits 5 s longer.
        sqlx::query(
            "UPDATE device_authorizations SET last_polled_at = now(), interval_seconds = interval_seconds + 5 WHERE id = $1",
        )
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(OAuthError::new("slow_down", "poll less often").into());
    }
    sqlx::query("UPDATE device_authorizations SET last_polled_at = now() WHERE id = $1")
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Err(OAuthError::new("authorization_pending", "waiting for the person to approve").into())
}

/// What deciding an app's sign-in came to.
#[derive(Debug, PartialEq, Eq)]
pub enum DeviceDecided {
    Done,
    /// The code is wrong, expired or already decided.
    Gone,
    /// The account was banned meanwhile.
    Banned,
}

/// The person on the account site approves or declines a code. The account
/// is locked and checked at the moment of writing, so a ban that commits
/// meanwhile wins (and a ban after this ends the sign-in it approved).
/// `tin_check` says which page asks: a code of the TIN check helper is
/// decided on its own page only, and every other code on `/device` only.
pub async fn decide_device(
    db: &PgPool,
    user_code: &str,
    account_id: Uuid,
    approve: bool,
    tin_check: bool,
) -> sqlx::Result<DeviceDecided> {
    let mut tx = db.begin().await?;
    if banned_now(&mut tx, account_id).await? {
        return Ok(DeviceDecided::Banned);
    }
    let decision = if approve { "approved" } else { "denied" };
    let updated = sqlx::query(
        "UPDATE device_authorizations SET decision = $1, account_id = $2
         WHERE user_code = $3 AND decision IS NULL AND consumed_at IS NULL AND expires_at > now()
           AND (client_id = $4) = $5",
    )
    .bind(decision)
    .bind(account_id)
    .bind(user_code)
    .bind(TIN_CHECK_CLIENT)
    .bind(tin_check)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(if updated.rows_affected() == 1 { DeviceDecided::Done } else { DeviceDecided::Gone })
}

/// Whether the account is banned, read with a share lock so a ban under
/// way is waited for and seen.
pub(crate) async fn banned_now(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, account_id: Uuid) -> sqlx::Result<bool> {
    let banned: Option<bool> = sqlx::query_scalar("SELECT banned_at IS NOT NULL FROM accounts WHERE id = $1 FOR SHARE")
        .bind(account_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(banned.unwrap_or(true))
}

/// What a token may do. The Buwiz apps get `app`; AI agents get `mcp`,
/// which reads but never files.
pub const SCOPE_APP: &str = "app";
pub const SCOPE_MCP: &str = "mcp";
/// Buwiz Books: reads profiles by opaque id; never files or sees TINs.
pub const SCOPE_BOOKS: &str = "books";
/// The staff's TIN check helper: reads one waiting claim a call
/// ([`crate::account::tin_check`]) and nothing else, for 15 minutes.
pub const SCOPE_TIN_CHECK: &str = "tin_check";

#[derive(Serialize)]
pub struct TokenResponse {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    /// None for the TIN check helper, whose sign-in ends with its token.
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    scope: String,
}

/// What an app said about itself when it signed in, kept on the grant:
/// its install (one device row per install, [`crate::filing::devices`])
/// and, from in-app sign-in, its platform.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GrantFrom<'a> {
    pub install_id: Option<&'a str>,
    pub platform: Option<&'a str>,
}

/// A new grant for `account_id` and its first tokens, keeping `from` on
/// the grant.
pub(crate) async fn issue_grant_from(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    client_id: &str,
    scope: &str,
    from: GrantFrom<'_>,
) -> sqlx::Result<TokenResponse> {
    Ok(issue_grant_with_id(tx, account_id, client_id, scope, from).await?.1)
}

/// [`issue_grant_from`], with the new grant's id.
pub(crate) async fn issue_grant_with_id(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    client_id: &str,
    scope: &str,
    from: GrantFrom<'_>,
) -> sqlx::Result<(Uuid, TokenResponse)> {
    let grant_id: Uuid = sqlx::query_scalar(
        "INSERT INTO oauth_grants (account_id, client_id, scope, install_id, platform) VALUES ($1, $2, $3, $4, $5)
         RETURNING id",
    )
    .bind(account_id)
    .bind(client_id)
    .bind(scope)
    .bind(from.install_id)
    .bind(from.platform)
    .fetch_one(&mut **tx)
    .await?;
    Ok((grant_id, issue_tokens(tx, grant_id, scope).await?))
}

async fn issue_tokens(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant_id: Uuid,
    scope: &str,
) -> sqlx::Result<TokenResponse> {
    let now = OffsetDateTime::now_utc();
    let access_token = crypto::new_token("bwa_");
    let refresh_token = (scope != SCOPE_TIN_CHECK).then(|| crypto::new_token("bwr_"));
    sqlx::query("INSERT INTO oauth_access_tokens (grant_id, token_hash, expires_at) VALUES ($1, $2, $3)")
        .bind(grant_id)
        .bind(crypto::hash(&access_token))
        .bind(now + ACCESS_TTL)
        .execute(&mut **tx)
        .await?;
    if let Some(refresh_token) = &refresh_token {
        sqlx::query("INSERT INTO oauth_refresh_tokens (grant_id, token_hash, expires_at) VALUES ($1, $2, $3)")
            .bind(grant_id)
            .bind(crypto::hash(refresh_token))
            .bind(now + REFRESH_TTL)
            .execute(&mut **tx)
            .await?;
    }
    Ok(TokenResponse {
        access_token,
        token_type: "Bearer",
        expires_in: ACCESS_TTL.whole_seconds(),
        refresh_token,
        scope: scope.to_owned(),
    })
}

#[derive(Deserialize)]
pub struct TokenRequest {
    grant_type: String,
    client_id: String,
    refresh_token: Option<String>,
    device_code: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
}

/// Runs a try at a token, counted against its network's failures
/// ([`crate::account::guard::SignInGuard::count_token_try`]) for the
/// hourly log line and the staff alert. Counted and alerted, never
/// refused: a network far over the count is served as main serves it. The
/// try is given back unless it failed with `invalid_grant` (an unknown or
/// wrong code or token).
async fn counted<T>(
    state: &AppState,
    headers: &http::HeaderMap,
    attempt: impl Future<Output = Result<T, OAuthFailure>>,
) -> Result<T, OAuthFailure> {
    let tried = state.sign_in_guard.count_token_try(headers);
    crate::account::app_sign_in::alert_if_refused_many(state);
    let outcome = attempt.await;
    let failed = matches!(&outcome, Err(OAuthFailure::OAuth(error)) if error.error == "invalid_grant");
    if !failed {
        state.sign_in_guard.forgive_token_try(&tried);
    }
    outcome
}

/// `POST /oauth/token` (form-encoded): `refresh_token`, the RFC 8628
/// `device_code` grant, and `authorization_code` with PKCE for agents and
/// the eBIRForms apps. Every grant is counted by [`counted`].
pub async fn token(
    State(state): State<AppState>,
    headers: http::HeaderMap,
    Form(request): Form<TokenRequest>,
) -> Result<Json<TokenResponse>, OAuthFailure> {
    counted(&state, &headers, token_grant(&state, request)).await
}

async fn token_grant(state: &AppState, request: TokenRequest) -> Result<Json<TokenResponse>, OAuthFailure> {
    match request.grant_type.as_str() {
        "refresh_token" => {
            let Some(refresh_token) = request.refresh_token else {
                return Err(OAuthError::new("invalid_request", "refresh_token is required").into());
            };
            refresh(&state.db, &request.client_id, &refresh_token).await.map(Json)
        }
        "urn:ietf:params:oauth:grant-type:device_code" => {
            let Some(device_code) = request.device_code else {
                return Err(OAuthError::new("invalid_request", "device_code is required").into());
            };
            redeem_device_code(state, &request.client_id, &device_code).await.map(Json)
        }
        "authorization_code" => {
            let (Some(code), Some(redirect_uri), Some(verifier)) =
                (request.code, request.redirect_uri, request.code_verifier)
            else {
                return Err(
                    OAuthError::new("invalid_request", "code, redirect_uri and code_verifier are required").into()
                );
            };
            crate::account::agents::exchange(state, &request.client_id, &code, &redirect_uri, &verifier).await.map(Json)
        }
        _ => {
            Err(OAuthError::new("unsupported_grant_type", "use authorization_code, refresh_token or device_code")
                .into())
        }
    }
}

async fn refresh(db: &PgPool, client_id: &str, refresh_token: &str) -> Result<TokenResponse, OAuthFailure> {
    // A refresh token of another shape was never given out.
    if !crypto::is_token(refresh_token, "bwr_") {
        return Err(OAuthError::new("invalid_grant", "sign in again").into());
    }
    let mut tx = db.begin().await?;
    #[derive(sqlx::FromRow)]
    struct Stored {
        token_id: Uuid,
        grant_id: Uuid,
        grant_client: String,
        scope: String,
        expires_at: OffsetDateTime,
        used_at: Option<OffsetDateTime>,
        revoked_at: Option<OffsetDateTime>,
    }
    let row: Option<Stored> = sqlx::query_as(
        "SELECT r.id AS token_id, g.id AS grant_id, g.client_id AS grant_client, g.scope, r.expires_at, r.used_at,
                g.revoked_at
         FROM oauth_refresh_tokens r JOIN oauth_grants g ON g.id = r.grant_id
         WHERE r.token_hash = $1 FOR UPDATE OF r, g",
    )
    .bind(crypto::hash(refresh_token))
    .fetch_optional(&mut *tx)
    .await?;
    let invalid = || OAuthError::new("invalid_grant", "sign in again").into();
    let Some(Stored { token_id, grant_id, grant_client, scope, expires_at, used_at, revoked_at }) = row else {
        return Err(invalid());
    };
    if grant_client != client_id || revoked_at.is_some() || expires_at <= OffsetDateTime::now_utc() {
        return Err(invalid());
    }
    if used_at.is_some() {
        // A rotated-out token came back: someone else may hold a copy. End
        // the whole sign-in.
        revoke_grant(&mut tx, grant_id, "refresh_token_reuse").await?;
        tx.commit().await?;
        tracing::warn!(%grant_id, "refresh token reuse; grant revoked");
        return Err(invalid());
    }
    sqlx::query("UPDATE oauth_refresh_tokens SET used_at = now() WHERE id = $1")
        .bind(token_id)
        .execute(&mut *tx)
        .await?;
    let tokens = issue_tokens(&mut tx, grant_id, &scope).await?;
    tx.commit().await?;
    Ok(tokens)
}

async fn revoke_grant(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant_id: Uuid,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE oauth_grants SET revoked_at = now(), revoke_reason = $2 WHERE id = $1 AND revoked_at IS NULL")
        .bind(grant_id)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The account behind a valid `Authorization: Bearer` access token.
pub struct Bearer {
    pub account: Account,
    pub grant_id: Uuid,
    pub scope: String,
    /// The Buwiz Forms app's version, when the request names one.
    pub app_version: Option<AppVersion>,
}

/// A version of the Buwiz Forms app: major, minor, patch.
pub type AppVersion = (u32, u32, u32);

/// The version in `User-Agent: buwiz-forms/1.0.3 (macos)`, which the app
/// sends since 1.0.2. Only a plain version of the app's own name reads, so
/// anything else is an app that says nothing about itself. It says what an
/// app can show, never what an account may do.
fn app_version(headers: &http::HeaderMap) -> Option<AppVersion> {
    let agent = headers.get(http::header::USER_AGENT)?.to_str().ok()?;
    let version = agent.split(' ').next()?.strip_prefix("buwiz-forms/")?;
    let number = |part: Option<&str>| {
        let part = part?;
        part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let mut parts = version.split('.');
    let found = (number(parts.next())?, number(parts.next())?, number(parts.next())?);
    parts.next().is_none().then_some(found)
}

impl Bearer {
    /// Only the BIR apps see full TINs. Books and AI agents get them masked.
    pub fn sees_full_tins(&self) -> bool {
        self.scope == SCOPE_APP
    }

    /// Refuses every token but the BIR app's: Books and AI agents never file.
    pub fn require_app(&self) -> Result<(), ApiError> {
        if self.scope == SCOPE_APP {
            Ok(())
        } else {
            Err(ApiError::forbidden("insufficient_scope", "only the Buwiz BIR app can file returns"))
        }
    }
}

/// What a banned account's app hears on every call but signing out.
pub const BANNED_MESSAGE: &str = "This Buwiz account is banned: it can't send returns. Write to support@buwiz.com.";

impl FromRequestParts<AppState> for Bearer {
    type Rejection = ApiError;

    /// A banned account's token is valid but refused with `403
    /// account_banned`, so the app can say why. Its refresh keeps working
    /// (`/oauth/token` is not a bearer call), and so does signing out.
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let SigningOut { bearer, banned } = SigningOut::from_request_parts(parts, state).await?;
        if banned {
            return Err(ApiError::forbidden("account_banned", BANNED_MESSAGE));
        }
        // Its one read takes the token itself (`tin_check::waiting`).
        if bearer.scope == SCOPE_TIN_CHECK {
            return Err(ApiError::forbidden(
                "insufficient_scope",
                "This sign-in only reads the TINs waiting for review.",
            ));
        }
        Ok(bearer)
    }
}

/// The bearer of a valid token, banned or not, of any scope: only for
/// signing out, and for the TIN check helper's read, which checks both.
pub struct SigningOut {
    pub bearer: Bearer,
    pub banned: bool,
}

impl FromRequestParts<AppState> for SigningOut {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let token = parts
            .headers
            .get(http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::InvalidToken)?;
        let row: Option<(Uuid, String, Uuid, String, bool)> = sqlx::query_as(
            "SELECT g.id, g.scope, a.id, a.email, a.banned_at IS NOT NULL
             FROM oauth_access_tokens t
             JOIN oauth_grants g ON g.id = t.grant_id
             JOIN accounts a ON a.id = g.account_id
             WHERE t.token_hash = $1 AND t.expires_at > now() AND g.revoked_at IS NULL",
        )
        .bind(crypto::hash(token.trim()))
        .fetch_optional(&state.db)
        .await?;
        let (grant_id, scope, id, email, banned) = row.ok_or(ApiError::InvalidToken)?;
        let app_version = app_version(&parts.headers);
        Ok(Self { bearer: Bearer { account: Account { id, email }, grant_id, scope, app_version }, banned })
    }
}

/// `GET /me`. `practice` is true exactly while the account signs in with a
/// fixed code ([`crate::account::roles::fixed_code_sql`]): an app signed
/// in to it simulates every send, so a store reviewer trying the app files
/// nothing by pressing a button. The test label alone does not set it: a
/// test account's sends work as usual.
pub async fn me(State(state): State<AppState>, bearer: Bearer) -> Result<Json<Value>, ApiError> {
    let practice: bool = sqlx::query_scalar(&format!(
        "SELECT {} FROM accounts a WHERE a.id = $1",
        crate::account::roles::fixed_code_sql("a", "$2")
    ))
    .bind(bearer.account.id)
    .bind(&state.config.admin_emails)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(json!({ "user_id": bearer.account.id, "email": bearer.account.email, "practice": practice })))
}

/// `POST /api/auth/logout`: ends this app's sign-in.
pub async fn logout(
    State(state): State<AppState>,
    SigningOut { bearer, .. }: SigningOut,
) -> Result<Json<Value>, ApiError> {
    let mut tx = state.db.begin().await?;
    revoke_grant(&mut tx, bearer.grant_id, "signed_out").await?;
    tx.commit().await?;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_codes_are_two_groups_of_four_from_the_alphabet() {
        for _ in 0..100 {
            let code = new_user_code();
            assert_eq!(code.len(), 9);
            assert_eq!(&code[4..5], "-");
            assert!(code.bytes().filter(|byte| *byte != b'-').all(|byte| USER_CODE_ALPHABET.contains(&byte)));
        }
    }

    #[test]
    fn the_ebirforms_mini_app_signs_in_as_a_bir_app() {
        assert_eq!(client_name("buwiz-ebirforms"), Some("Buwiz Forms in Buwiz Bot"));
        assert_eq!(client_scope("buwiz-ebirforms"), SCOPE_APP);
        assert_eq!(client_scope("buwiz-books"), SCOPE_BOOKS);
        assert_eq!(client_scope("an-unknown-agent"), SCOPE_MCP);
        assert!(known_client("buwiz-ebirforms").is_ok());
    }

    #[test]
    fn the_apps_version_is_read_from_its_user_agent() {
        let read = |agent: &'static str| {
            let mut headers = http::HeaderMap::new();
            headers.insert(http::header::USER_AGENT, http::HeaderValue::from_static(agent));
            app_version(&headers)
        };
        assert_eq!(read("buwiz-forms/1.0.2 (macos)"), Some((1, 0, 2)));
        assert_eq!(read("buwiz-forms/1.0.3"), Some((1, 0, 3)));
        assert!(read("buwiz-forms/1.0.10 (android)") > read("buwiz-forms/1.0.3 (android)"));
        assert!(read("buwiz-forms/1.1.0 (ios)") > read("buwiz-forms/1.0.10 (ios)"));
        for other in [
            "",
            "buwiz-forms",
            "buwiz-forms/",
            "buwiz-forms/1.0 (macos)",
            "buwiz-forms/1.0.3.1 (macos)",
            "buwiz-forms/1.0.3-beta (macos)",
            "buwiz-forms/+1.0.3 (macos)",
            "buwiz-forms/1.0.99999999999 (macos)",
            "buwiz-forms-mini/1.0.3",
            "Buwiz-Forms/1.0.3",
            "Mozilla/5.0 buwiz-forms/1.0.3",
            "reqwest/0.12",
        ] {
            assert_eq!(read(other), None, "{other}");
        }
        assert_eq!(app_version(&http::HeaderMap::new()), None);
    }

    #[test]
    fn typed_user_codes_normalize() {
        assert_eq!(normalize_user_code("bcdf ghjk").as_deref(), Some("BCDF-GHJK"));
        assert_eq!(normalize_user_code("BCDF-GHJK").as_deref(), Some("BCDF-GHJK"));
        assert_eq!(normalize_user_code("BCD"), None);
    }
}
