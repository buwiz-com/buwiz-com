//! Returns sent to BIR through the relay.
//!
//! 1. `POST /api/submissions` with the plaintext IAF XML and its file name.
//!    The TIN, branch, form and period inside the XML must be the file
//!    name's, and the TIN must be active on the account. The XML is kept,
//!    encrypted, until it is sent or 24 hours pass.
//! 2. `GET /api/submissions/{id}/relay` opens the WebSocket pipe (see
//!    [`crate::relay`]). The server sends the return through it and answers
//!    with a `result` carrying a signed receipt.
//! 3. `GET /api/submissions/{id}` reads the outcome later.
//!
//! A send that may have reached BIR before failing ends as `unknown` and is
//! never retried automatically: sending again could file the return twice.

use std::time::Duration;

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Path, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::oauth::{BANNED_MESSAGE, Bearer};
use crate::account::tin::Tin;
use crate::base::config::{Config, ManagedTins};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::devices::{self, Signed};
use crate::filing::envelope::Envelope;
use crate::filing::gate;
use crate::filing::jws;
use crate::filing::tickets::{self, TicketError};
use crate::relay::{Control, Frame};
use crate::sender::{Job, identity};
use crate::uptime::classify::{Class, Mode};
use crate::uptime::keys::Network;
use crate::uptime::observe::{self, TryObserver};
use crate::uptime::public;
use crate::uptime::store::{self, RelayTry};

const MAX_XML_BYTES: usize = 2 * 1024 * 1024;
pub const BODY_LIMIT: usize = 3 * MAX_XML_BYTES;
const RETENTION_HOURS: i64 = 24;

/// The parts of an IAF file name: `{TIN}-{form}-{period}#{email}#.xml`,
/// where the TIN is 12 or 14 digits (9-digit root and branch code).
#[derive(Debug, PartialEq, Eq)]
pub struct IafName {
    pub tin: Tin,
    pub form_type: String,
    pub period: String,
    pub email: String,
}

/// Whether `text` can be the form in a file name: 1 to 24 ASCII letters,
/// digits or `_`.
pub fn form_part(text: &str) -> bool {
    (1..=24).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Whether `text` can be the period in a file name: 1 to 24 ASCII letters,
/// digits or `_`, or the period of 1606 and 1706, whose title number can
/// make it longer: `MMDDYYYY_` and a [`title_part`], with or without a
/// [`version_part`].
pub fn period_part(text: &str) -> bool {
    form_part(text) || titled_period(text)
}

fn titled_period(text: &str) -> bool {
    let Some((date, title)) = text.split_once('_') else { return false };
    date.len() == 8
        && date.bytes().all(|byte| byte.is_ascii_digit())
        && (title_part(title)
            || title.rfind('V').is_some_and(|at| title_part(&title[..at]) && version_part(&title[at..])))
}

/// Whether `text` can be the title number in a file name: 1 to 20 ASCII
/// letters or digits, the most the app's 1606 and 1706 take.
pub fn title_part(text: &str) -> bool {
    (1..=20).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Whether `text` is an amended return's version: `V1` to `V99`.
pub fn version_part(text: &str) -> bool {
    text.strip_prefix('V').is_some_and(|number| {
        matches!(number.len(), 1 | 2) && !number.starts_with('0') && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

pub fn parse_filename(name: &str) -> Result<IafName, &'static str> {
    let invalid = "the file name must look like 123456789000-1601Cv2018-062025#you@example.com#.xml";
    let stem = name.strip_suffix("#.xml").ok_or(invalid)?;
    let (head, email) = stem.split_once('#').ok_or(invalid)?;
    let mut parts = head.splitn(3, '-');
    let (Some(digits), Some(form_type), Some(period)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid);
    };
    if !matches!(digits.len(), 12 | 14) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid);
    }
    // A test TIN too: its send is a dry run.
    let tin = Tin::parse_any(&digits[..9], &digits[9..]).map_err(|_| invalid)?;
    if !form_part(form_type) || !period_part(period) {
        return Err(invalid);
    }
    let email_ok = email.len() <= 254
        && email.contains('@')
        && !email.chars().any(|ch| matches!(ch, '#' | '/' | '\\') || ch.is_whitespace() || ch.is_control());
    if !email_ok {
        return Err(invalid);
    }
    Ok(IafName { tin, form_type: form_type.to_owned(), period: period.to_owned(), email: email.to_owned() })
}

#[derive(Deserialize)]
pub struct NewSubmission {
    filename: String,
    xml: String,
    idempotency_key: Option<String>,
}

/// The refusal a public deployment answers a v1 send with (the
/// [`Config::public_deployment`] switch). No shipped app sends v1 — eBIRForms
/// 0.1.0, 0.2.0 and 1.0.0 use only `/api/tickets` and `/api/v2/submissions` —
/// so the open XML path is lab-only there. A whole sentence with no code in
/// it, as every HTTP refusal's message is; the relay `failed` text and the
/// upkeep add ` (v1_retired)` where the code is not a field of its own.
pub const V1_RETIRED_MESSAGE: &str =
    "This server no longer takes returns sent the old way. Send it again from Buwiz Forms, which seals it first";

/// Public or lab: how the deployment treats v1 sends and their leftover
/// rows. The one switch is [`Config::public_deployment`]; tests pick a side.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Deployment {
    Lab,
    Public,
}

impl Deployment {
    pub fn of(config: &Config) -> Self {
        if config.public_deployment() { Self::Public } else { Self::Lab }
    }
}

/// The stored view of the submission `key` already made for this account,
/// if any: the replay both create paths answer first.
async fn replayed(db: &PgPool, account_id: Uuid, key: Option<&str>) -> sqlx::Result<Option<SubmissionView>> {
    let Some(key) = key else { return Ok(None) };
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1 AND idempotency_key = $2")
            .bind(account_id)
            .bind(key)
            .fetch_optional(db)
            .await?;
    let Some(id) = existing else { return Ok(None) };
    find(db, account_id, id).await
}

/// `POST /api/submissions`.
pub async fn create(
    State(state): State<AppState>,
    bearer: Bearer,
    Json(request): Json<NewSubmission>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    if state.config.public_deployment() {
        // A replay first even here: a return stored before the retirement
        // keeps its answer, so the app never takes one the BIR may have back
        // to a draft. Then the refusal, ahead of every other check.
        if let Some(view) = replayed(&state.db, bearer.account.id, request.idempotency_key.as_deref()).await? {
            return Ok(Json(view).into_response());
        }
        return Err(ApiError::Refused {
            status: StatusCode::GONE,
            code: "v1_retired",
            message: V1_RETIRED_MESSAGE.to_owned(),
        });
    }
    let name = parse_filename(&request.filename).map_err(|message| ApiError::bad_request("bad_filename", message))?;
    let xml = request.xml.as_bytes();
    if xml.is_empty() || xml.len() > MAX_XML_BYTES {
        return Err(ApiError::bad_request("bad_xml", "the return must be 1 byte to 2 MB of XML"));
    }
    // The account may send for the file name's TIN only if the return
    // inside is for that TIN too: the same check the Sender makes on a
    // sealed return against its ticket.
    if let Err(reason) = identity::check_named(xml, &name) {
        return Err(ApiError::Refused {
            status: StatusCode::BAD_REQUEST,
            code: "return_mismatch",
            message: format!("The return does not match its file name: {reason}."),
        });
    }
    if let Some(key) = &request.idempotency_key
        && (key.is_empty() || key.len() > 100)
    {
        return Err(ApiError::bad_request("bad_idempotency_key", "idempotency_key must be 1 to 100 characters"));
    }
    // A replay first: a return stored before the account became a practice
    // one, or before its TIN changed, keeps its answer, so the app never
    // takes one the BIR may have back to a draft.
    if let Some(view) = replayed(&state.db, bearer.account.id, request.idempotency_key.as_deref()).await? {
        return Ok(Json(view).into_response());
    }
    gate::account_sends(&state.db, bearer.account.id).await?;
    let claim_id = gate::own(&state.db, bearer.account.id, &name.tin, state.config.managed_tins).await?.sendable()?;
    access::check_form(&state.db, claim_id, &name.form_type).await?;
    let id = Uuid::new_v4();
    let (nonce, ciphertext) = crypto::seal(&state.config.document_key, &xml_context(id), xml)?;
    // The return and its grant audit write in one transaction: neither
    // lands without the other.
    let mut tx = state.db.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO submissions (id, account_id, claim_id, idempotency_key, form_type, period, filename,
             xml_sha256, xml_nonce, xml_ciphertext, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'ready')",
    )
    .bind(id)
    .bind(bearer.account.id)
    .bind(claim_id)
    .bind(&request.idempotency_key)
    .bind(&name.form_type)
    .bind(&name.period)
    .bind(&request.filename)
    .bind(crypto::sha256(xml))
    .bind(nonce)
    .bind(ciphertext)
    .execute(&mut *tx)
    .await;
    if let Err(sqlx::Error::Database(error)) = &inserted
        && error.is_unique_violation()
    {
        return Err(ApiError::conflict("duplicate", "this idempotency_key is already in use; retry the request"));
    }
    inserted?;
    // A v1 return made under a grant (D34): the claim is the sender's own
    // row, so a grant made the send possible exactly when that row is not
    // itself approved.
    if let Some(grant) = crate::account::sharing::live_file_grant(&mut *tx, claim_id).await? {
        let own_row: Option<String> = sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1")
            .bind(claim_id)
            .fetch_optional(&mut *tx)
            .await?;
        if own_row.as_deref() != Some("approved") {
            let owner_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
                .bind(grant.owner_claim_id)
                .fetch_optional(&mut *tx)
                .await?;
            crate::account::sharing::audit(
                &mut *tx,
                "filed",
                crate::account::sharing::Audit {
                    owner_account_id: owner_account,
                    grantee_account_id: Some(bearer.account.id),
                    owner_claim_id: Some(grant.owner_claim_id),
                    grantee_claim_id: Some(claim_id),
                    grant_id: Some(grant.id),
                    submission_id: Some(id),
                    ..crate::account::sharing::Audit::default()
                },
            )
            .await?;
        }
    }
    tx.commit().await?;
    tracing::info!(submission = %id, account = %bearer.account.id, form = %name.form_type, "submission created");
    let view = find(&state.db, bearer.account.id, id).await?.ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

fn xml_context(id: Uuid) -> Vec<u8> {
    format!("submission/{id}").into_bytes()
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SubmissionView {
    id: Uuid,
    status: String,
    filename: String,
    form_type: String,
    period: String,
    mode: Option<String>,
    attempts: i32,
    error: Option<String>,
    remote_path: Option<String>,
    receipt_jws: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    sent_at: Option<OffsetDateTime>,
    #[sqlx(skip)]
    relay_path: String,
    /// The submission's claim is a test TIN: its send is a dry run. Only
    /// then in the JSON, so other sends read as before.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    test_only: bool,
}

impl SubmissionView {
    /// What a token that may not see full TINs gets (`Bearer::sees_full_tins`):
    /// the file name with the TIN masked and no email, and no remote path or
    /// receipt, which carry the full TIN. The receipt stays in the BIR apps.
    pub fn for_bearer(mut self, bearer: &Bearer) -> Self {
        if !bearer.sees_full_tins() {
            self.filename = match parse_filename(&self.filename) {
                Ok(name) => format!("{}-{}-{}.xml", name.tin.masked(), name.form_type, name.period),
                Err(_) => String::new(),
            };
            self.remote_path = None;
            self.receipt_jws = None;
        }
        self
    }
}

/// The columns of a [`SubmissionView`] on `submissions`, `test_only` from
/// its claim's TIN.
fn view_columns() -> String {
    format!(
        "id, status, filename, form_type, period, mode, attempts, error, remote_path, receipt_jws, created_at, sent_at,
         EXISTS (SELECT 1 FROM tin_claims c WHERE c.id = submissions.claim_id AND c.tin_root IN ({})) AS test_only",
        crate::account::tin::test_roots_sql()
    )
}

pub async fn find(db: &PgPool, account_id: Uuid, id: Uuid) -> sqlx::Result<Option<SubmissionView>> {
    let view: Option<SubmissionView> =
        sqlx::query_as(&format!("SELECT {} FROM submissions WHERE id = $1 AND account_id = $2", view_columns()))
            .bind(id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
    Ok(view.map(|mut view| {
        view.relay_path = format!("/api/submissions/{}/relay", view.id);
        view
    }))
}

/// `GET /api/submissions/{id}`.
pub async fn show(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(id): Path<Uuid>,
) -> Result<Json<SubmissionView>, ApiError> {
    let view = find(&state.db, bearer.account.id, id).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(view.for_bearer(&bearer)))
}

/// `GET /api/submissions`: the 50 newest.
pub async fn list(State(state): State<AppState>, bearer: Bearer) -> Result<Json<Value>, ApiError> {
    let views: Vec<SubmissionView> =
        recent(&state.db, bearer.account.id).await?.into_iter().map(|view| view.for_bearer(&bearer)).collect();
    Ok(Json(json!({ "submissions": views })))
}

pub async fn recent(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<SubmissionView>> {
    let views: Vec<SubmissionView> = sqlx::query_as(&format!(
        "SELECT {} FROM submissions WHERE account_id = $1 ORDER BY created_at DESC LIMIT 50",
        view_columns()
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    Ok(views
        .into_iter()
        .map(|mut view| {
            view.relay_path = format!("/api/submissions/{}/relay", view.id);
            view
        })
        .collect())
}

#[derive(Deserialize)]
pub struct NewSubmissionV2 {
    ticket: String,
    envelope: Envelope,
}

#[derive(sqlx::FromRow)]
struct SpentTicket {
    claim_id: Uuid,
    form_type: String,
    period: String,
    payload_sha256: Vec<u8>,
}

/// `POST /api/v2/submissions`: a ticket and the return sealed for the
/// Sender. The envelope is stored as it came; this server cannot open it.
pub async fn create_v2(State(state): State<AppState>, signed: Signed<NewSubmissionV2>) -> Result<Response, ApiError> {
    let Signed { bearer, device, body: request } = signed;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let claims = match tickets::verify(&[state.ticket_key.verifying_key()], &request.ticket, now) {
        Ok(claims) => claims,
        Err(TicketError::Expired) => {
            return Err(ApiError::forbidden("ticket_expired", "the ticket expired; ask for a new one"));
        }
        Err(TicketError::Invalid(_)) => return Err(ApiError::forbidden("ticket_invalid", "the ticket is not valid")),
    };
    if claims.account_id != bearer.account.id || claims.device_id != device.id {
        return Err(ApiError::forbidden("ticket_mismatch", "the ticket was issued to another device"));
    }
    let envelope = serde_json::to_string(&request.envelope).map_err(anyhow::Error::from)?;
    // The account may have become a practice one, or the TIN stopped being
    // active, since the ticket: checked before the ticket is spent, and the
    // relay checks again at send time (its lock is grant-aware, D31).
    gate::account_sends(&state.db, bearer.account.id).await?;
    let mut tx = state.db.begin().await?;
    let spent: Option<SpentTicket> = sqlx::query_as(
        "UPDATE tickets SET used_at = now()
         WHERE jti = $1 AND account_id = $2 AND device_id = $3 AND used_at IS NULL AND expires_at > now()
         RETURNING claim_id, form_type, period, payload_sha256",
    )
    .bind(claims.jti)
    .bind(bearer.account.id)
    .bind(device.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(spent) = spent else {
        return Err(ApiError::conflict("ticket_used", "this ticket was already used; ask for a new one"));
    };
    // The claim the ticket names, re-validated inside the spend's own
    // transaction: a grant revoked since the ticket was made refuses here
    // as `tin_share_ended`, and the refusal rolls the spend back, so the
    // ticket is not used up by a send that never happens.
    gate::of_claim_tx(&mut tx, bearer.account.id, spent.claim_id, state.config.managed_tins).await?.sendable()?;
    // The grant's row is locked by now, and a change of its forms locks it too.
    access::check_form(&mut *tx, spent.claim_id, &spent.form_type).await?;
    let id = Uuid::new_v4();
    let filename = claims.filename();
    sqlx::query(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status,
             ticket_jti, device_id, envelope)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'ready', $8, $9, $10)",
    )
    .bind(id)
    .bind(bearer.account.id)
    .bind(spent.claim_id)
    .bind(&spent.form_type)
    .bind(&spent.period)
    .bind(&filename)
    .bind(&spent.payload_sha256)
    .bind(claims.jti)
    .bind(device.id)
    .bind(&envelope)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE tickets SET submission_id = $2 WHERE jti = $1")
        .bind(claims.jti)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(submission = %id, jti = %claims.jti, account = %bearer.account.id, "sealed submission stored");
    let view = find(&state.db, bearer.account.id, id).await?.ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

/// `GET /api/submissions/{id}/relay`: upgrades to the relay pipe. A v2
/// submission also needs its device's signature on this request.
pub async fn relay(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(id): Path<Uuid>,
    request: axum::extract::Request,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let device_id: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT device_id FROM submissions WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(bearer.account.id)
            .fetch_optional(&state.db)
            .await?;
    let Some(device_id) = device_id else {
        return Err(ApiError::not_found());
    };
    let (mut parts, _body) = request.into_parts();
    if let Some(expected) = device_id {
        let device = devices::verify(&state.db, &parts, &bearer, b"").await?;
        if device.id != expected {
            return Err(ApiError::forbidden("ticket_mismatch", "this return was sealed on another device"));
        }
    }
    // Where the try comes from, for its uptime record: the network and the
    // app's version, in memory only.
    let context = state.uptime.level.records().then(|| TryContext {
        network: state.uptime.networks.network(&parts.headers, OffsetDateTime::now_utc()),
        client: crate::uptime::client_label(&parts.headers),
    });
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ApiError::bad_request("websocket_required", "open this path as a WebSocket"))?;
    let account_id = bearer.account.id;
    Ok(upgrade.on_upgrade(move |socket| async move {
        if let Err(error) = run_relay(state, socket, account_id, id, context).await {
            tracing::error!(submission = %id, error = ?error, "relay failed");
        }
    }))
}

/// A submission locked for sending, with what the Sender needs.
#[derive(sqlx::FromRow)]
pub struct Locked {
    form_type: String,
    period: String,
    filename: String,
    xml_nonce: Option<Vec<u8>>,
    xml_ciphertext: Option<Vec<u8>>,
    envelope: Option<String>,
    ticket: Option<String>,
    tin_root: String,
    branch_code: String,
    /// The ticket's admission (`tickets.bir_admission`), if any.
    admission: Option<String>,
}

/// What the uptime record of a relay try knows from its request.
struct TryContext {
    network: Network,
    client: Option<String>,
}

/// What the relay does with a submission when the app connects.
pub enum RelayStart {
    /// It was locked (`sending`): hand it to the Sender.
    Send(Box<Locked>),
    /// It cannot be sent now: tell the app why and close.
    Answer(Control),
}

/// The condition on a claim `c` that may send through the relay: its own
/// approved, unpaused row, or a live `file` grant joining it to the
/// owner's approved, unpaused row (D31), or a client of the account `a`. The
/// grantee's row keeps its own claim id, so the join `c.account_id =
/// s.account_id` still holds.
fn sendable_sql(managed: ManagedTins) -> String {
    format!(
        "({} OR {} OR {})",
        gate::SENDABLE_SQL,
        crate::account::sharing::grant_sendable_sql(),
        crate::account::clients::sendable_sql(managed)
    )
}

/// Locks a submission for one send, or says why it cannot go now. Runs once
/// the relay's socket is open, so a ban or a change to the TIN after the
/// request's token check still stops the send. On a public deployment
/// (`public`) v1 sends are retired: a leftover row that still holds open XML
/// is never locked, and opening its relay fails it with `v1_retired` instead.
pub async fn claim_for_relay(
    db: &PgPool,
    account_id: Uuid,
    id: Uuid,
    deployment: Deployment,
    managed: ManagedTins,
) -> anyhow::Result<RelayStart> {
    // Only one send at a time, and never after `sent` or `unknown`. A v2
    // submission gets one attempt: its ticket works once. The claim must be
    // this account's and sendable, and the account neither banned nor a
    // practice one.
    let payload = if deployment == Deployment::Public {
        "(s.envelope IS NOT NULL AND s.status = 'ready')".to_owned()
    } else {
        "((s.xml_ciphertext IS NOT NULL AND s.status IN ('ready', 'failed'))
             OR (s.envelope IS NOT NULL AND s.status = 'ready'))"
            .to_owned()
    };
    let locked: Option<Locked> = sqlx::query_as(&format!(
        "UPDATE submissions s SET status = 'sending', sending_since = now(), attempts = attempts + 1
         FROM tin_claims c, accounts a
         WHERE s.id = $1 AND s.account_id = $2 AND c.id = s.claim_id AND c.account_id = s.account_id AND {}
           AND a.id = s.account_id AND a.banned_at IS NULL AND NOT ({})
           AND {}
           AND (s.device_id IS NULL OR EXISTS (SELECT 1 FROM devices d WHERE d.id = s.device_id AND d.revoked_at IS NULL))
         RETURNING s.form_type, s.period, s.filename, s.xml_nonce, s.xml_ciphertext, s.envelope,
                   (SELECT t.jws FROM tickets t WHERE t.jti = s.ticket_jti) AS ticket,
                   c.tin_root, c.branch_code,
                   (SELECT t.bir_admission FROM tickets t WHERE t.jti = s.ticket_jti) AS admission",
        sendable_sql(managed),
        gate::PRACTICE_SQL,
        payload
    ))
    .bind(id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    if let Some(locked) = locked {
        return Ok(RelayStart::Send(Box::new(locked)));
    }
    // A return still waiting whose account was banned or became a practice
    // one, or whose TIN stopped being active since: it is failed with the
    // reason, so the app takes it back to a draft. Only a return still
    // waiting: one `sending` on another connection keeps its own outcome. On
    // a public deployment a leftover v1 row is failed the same way, so the
    // app takes it back to a draft instead of polling forever.
    let waiting: Option<(Uuid, String, bool, bool, bool)> = sqlx::query_as(&format!(
        "SELECT s.claim_id, s.form_type, a.banned_at IS NOT NULL, {},
                (s.envelope IS NULL AND s.ticket_jti IS NULL AND s.status IN ('ready', 'failed'))
         FROM submissions s JOIN accounts a ON a.id = s.account_id
         WHERE s.id = $1 AND s.account_id = $2",
        gate::PRACTICE_SQL
    ))
    .bind(id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    if let Some((claim_id, form_type, banned, practice, v1_leftover)) = waiting {
        let refusal = if deployment == Deployment::Public && v1_leftover {
            Some(("v1_retired", format!("{V1_RETIRED_MESSAGE} (v1_retired)")))
        } else if banned {
            Some(("account_banned", format!("{BANNED_MESSAGE} (account_banned)")))
        } else if practice {
            Some((gate::PRACTICE_CODE, format!("{} ({})", gate::PRACTICE_MESSAGE, gate::PRACTICE_CODE)))
        } else {
            let standing = gate::of_claim(db, account_id, claim_id, managed).await?;
            if !standing.can_send() {
                Some((standing.code(), standing.failure()))
            } else if !access::may_file(db, claim_id, &form_type).await? {
                let code = access::FORM_NOT_SHARED_CODE;
                Some((code, format!("{} ({code})", access::FORM_NOT_SHARED_MESSAGE)))
            } else {
                None
            }
        };
        if let Some((code, error)) = refusal {
            let failed = sqlx::query(
                "UPDATE submissions SET status = 'failed', error = $3, envelope = NULL,
                     purged_at = CASE WHEN envelope IS NOT NULL THEN now() ELSE purged_at END
                 WHERE id = $1 AND account_id = $2 AND status IN ('ready', 'failed')
                   AND ($4 OR xml_ciphertext IS NOT NULL OR envelope IS NOT NULL)",
            )
            .bind(id)
            .bind(account_id)
            .bind(&error)
            .bind(code == "v1_retired")
            .execute(db)
            .await?;
            if failed.rows_affected() == 1 {
                tracing::warn!(submission = %id, code, "submission not sent: its account or TIN cannot send");
                let result = Control::Result { status: "failed".to_owned(), error: Some(error), receipt: None };
                return Ok(RelayStart::Answer(result));
            }
        }
    }
    let view = find(db, account_id, id).await?;
    let (status, error, receipt) = match view {
        Some(view) if matches!(view.status.as_str(), "sent" | "dry_run") => {
            (view.status, None, view.receipt_jws.map(Value::String))
        }
        Some(view) => {
            let reason = format!("this submission cannot be sent now (status {})", view.status);
            (view.status, Some(reason), None)
        }
        None => ("missing".to_owned(), Some("not found".to_owned()), None),
    };
    Ok(RelayStart::Answer(Control::Result { status, error, receipt }))
}

async fn run_relay(
    state: AppState,
    mut socket: WebSocket,
    account_id: Uuid,
    id: Uuid,
    context: Option<TryContext>,
) -> anyhow::Result<()> {
    let locked =
        match claim_for_relay(&state.db, account_id, id, Deployment::of(&state.config), state.config.managed_tins)
            .await?
        {
            RelayStart::Send(locked) => locked,
            RelayStart::Answer(result) => {
                let _ = socket.send(Message::Text(serde_json::to_string(&result)?.into())).await;
                let _ = socket.send(Message::Close(None)).await;
                return Ok(());
            }
        };

    let v2 = locked.envelope.is_some();
    let job = match (&locked.envelope, &locked.ticket, &locked.xml_nonce, &locked.xml_ciphertext) {
        (Some(envelope), Some(ticket), _, _) => {
            Job::V2 { submission_id: id, account_id, ticket: ticket.clone(), envelope: serde_json::from_str(envelope)? }
        }
        (None, _, Some(nonce), Some(ciphertext)) => {
            let xml = crypto::open(&state.config.document_key, &xml_context(id), nonce, ciphertext)?;
            Job::V1 {
                submission_id: id,
                account_id,
                tin_root: locked.tin_root.clone(),
                branch_code: locked.branch_code.clone(),
                form_type: locked.form_type.clone(),
                period: locked.period.clone(),
                filename: locked.filename.clone(),
                xml: base64::engine::general_purpose::STANDARD.encode(xml),
            }
        }
        _ => anyhow::bail!("submission {id} has nothing to send"),
    };
    // A test TIN's send is a dry run (the Sender forces it) and never
    // touches the BIR: it gets no uptime record, so it is never counted and
    // never moves the sign or the host-key sightings.
    let test_tin = crate::account::tin::is_test_root(&locked.tin_root);
    let recording = context.filter(|_| !test_tin).map(|context| RelayTry {
        account_id,
        network: context.network,
        client: context.client,
        admission: locked.admission.clone().unwrap_or_else(|| "open".to_owned()),
        started_at: OffsetDateTime::now_utc(),
    });
    bridge(&state, socket, &job, id, v2, test_tin, recording).await?;
    Ok(())
}

/// Stores the outcome of one send.
/// `mode` (from `BIR_UPTIME=public`): the Sender's mode, kept on a failed
/// or unknown send too.
async fn record(
    db: &PgPool,
    id: Uuid,
    v2: bool,
    status: &str,
    error: Option<&str>,
    receipt: Option<&str>,
    mode: Option<&str>,
) -> anyhow::Result<()> {
    match (status, receipt) {
        ("sent" | "dry_run", Some(receipt)) => {
            let claims = jws::claims_unverified(receipt).unwrap_or_default();
            let mut tx = db.begin().await?;
            sqlx::query(
                "UPDATE submissions SET status = $2, sent_at = now(), remote_path = $3, payload_sha256 = $4,
                     receipt_jws = $5, mode = $6, error = NULL, xml_nonce = NULL, xml_ciphertext = NULL,
                     envelope = NULL, purged_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .bind(status)
            .bind(claims["remote_path"].as_str())
            .bind(claims["payload_sha256"].as_str())
            .bind(receipt)
            .bind(claims["mode"].as_str())
            .execute(&mut *tx)
            .await?;
            // What the return says of itself, over what the app said. After the
            // send, as the upkeep and the trigger take the two rows.
            if let Some(amended) = claims["amended"].as_bool() {
                sqlx::query("UPDATE filed_returns SET amended = $2 WHERE submission_id = $1")
                    .bind(id)
                    .bind(amended)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            tracing::info!(submission = %id, status, "submission sent");
        }
        // A v1 submission may be tried again; a v2 one needs a new ticket.
        ("failed", _) => {
            sqlx::query(
                "UPDATE submissions SET status = 'failed', error = $2, mode = coalesce($4, mode),
                     envelope = NULL, purged_at = CASE WHEN $3 THEN now() ELSE purged_at END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(error)
            .bind(v2)
            .bind(mode)
            .execute(db)
            .await?;
            tracing::warn!(submission = %id, reason = error.unwrap_or_default(), "submission not sent");
        }
        _ => {
            sqlx::query(
                "UPDATE submissions SET status = 'unknown', error = $2, mode = coalesce($3, mode),
                     xml_nonce = NULL, xml_ciphertext = NULL, envelope = NULL, purged_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .bind(error.unwrap_or("the send ended without an outcome"))
            .bind(mode)
            .execute(db)
            .await?;
            tracing::error!(submission = %id, "submission may have reached BIR; not retrying");
        }
    }
    Ok(())
}

/// How long to wait for the Sender's outcome after the app is gone.
const OUTCOME_WAIT: Duration = Duration::from_secs(60);

/// What the app is told of a try beyond the `Control` (from
/// `BIR_UPTIME=public`), and the mode the submission keeps.
#[derive(Default)]
struct Told {
    class: Option<Class>,
    mode: Option<Mode>,
    /// The public sign as it is when the app is told (this try's record is
    /// written after, off the send's path).
    bir: Option<Value>,
    /// The claim is a test TIN: the result says `test_only`.
    test_only: bool,
}

/// Records `result`; the app hears it only after that, so the submission
/// reads the same when it asks. The text is `result` as the `Control`
/// serializes it, byte for byte, with the added fields after its own:
/// `class`, `bir`, then `"test_only": true` for a test TIN's send (v1 and
/// v2 alike), absent for any other.
async fn conclude(db: &PgPool, id: Uuid, v2: bool, result: &Control, told: &Told) -> anyhow::Result<String> {
    let Control::Result { status, error, receipt } = result else {
        anyhow::bail!("not a result");
    };
    let receipt = receipt.as_ref().and_then(Value::as_str);
    let mode = told.mode.filter(|mode| *mode != Mode::Unknown).map(Mode::as_str);
    record(db, id, v2, status, error.as_deref(), receipt, mode).await?;
    let mut added = Vec::new();
    if let Some(class) = told.class {
        added.push(("class", Value::from(class.as_str())));
    }
    if let Some(bir) = &told.bir {
        added.push(("bir", bir.clone()));
    }
    if told.test_only {
        added.push(("test_only", Value::Bool(true)));
    }
    Ok(with_fields(serde_json::to_string(result)?, &added))
}

/// `object` (a serialized JSON object) with `fields` added at its end, so
/// what was there before reads byte for byte the same.
fn with_fields(mut object: String, fields: &[(&str, Value)]) -> String {
    if fields.is_empty() || !object.ends_with('}') {
        return object;
    }
    object.pop();
    for (name, value) in fields {
        if !object.ends_with('{') {
            object.push(',');
        }
        object.push_str(&Value::from(*name).to_string());
        object.push(':');
        object.push_str(&value.to_string());
    }
    object.push('}');
    object
}

/// Concludes the try: records `result`, tells the app (unless it is gone)
/// and closes its socket, then writes the try's uptime row in a task of its
/// own ([`store::Recorder`]), which never delays or fails the send. The
/// record's place is taken only once the app was told, so an app that
/// stops reading holds none (and no stop waits for it). With `test_tin`,
/// the app is told the result is a test TIN's ([`conclude`]).
#[allow(clippy::too_many_arguments)]
async fn settle(
    state: &AppState,
    app_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    id: Uuid,
    v2: bool,
    test_tin: bool,
    result: &Control,
    observer: Option<TryObserver>,
    recording: Option<RelayTry>,
    app_gone: bool,
) -> anyhow::Result<()> {
    let ended_at = OffsetDateTime::now_utc();
    let observed = match (observer, result) {
        (Some(observer), Control::Result { status, error, .. }) => Some(observer.finish(status, error.as_deref())),
        _ => None,
    };
    let told = match &observed {
        Some(observed) if state.uptime.level.is_public() => {
            let class = observed.class();
            // The sign goes with every result the app is told about: a live
            // try's, or one with a class. A lab try, or one whose mode is
            // unknown, is told nothing.
            let bir = (observed.mode == Mode::Live || class.is_some()).then(|| {
                let sign = state.uptime.live.sign();
                let document = public::document(&sign, &state.config.forms_origin, public::Times::Public);
                serde_json::to_value(document).unwrap_or(Value::Null)
            });
            Told { class, mode: Some(observed.mode), bir, test_only: test_tin }
        }
        _ => Told { test_only: test_tin, ..Told::default() },
    };
    let text = conclude(&state.db, id, v2, result, &told).await?;
    if !app_gone {
        let _ = app_tx.send(Message::Text(text.into())).await;
    }
    let _ = app_tx.send(Message::Close(None)).await;
    if let (Some(observed), Some(recording)) = (observed, recording)
        && let Some(slot) = store::Recorder::slot(&state.uptime)
    {
        slot.record(state.db.clone(), recording, observed, ended_at);
    }
    Ok(())
}

/// What a test TIN's v1 try ends with when its Sender would not make it a
/// dry run ([`dry_run_frame_passes`]). Its XML is kept, so it can be tried
/// again.
const NOT_A_DRY_RUN: &str = "the sending service would not make this test send a dry run; try again later";

/// The same for a v2 try. Its ticket is spent and its sealed return is
/// deleted, so it needs a new ticket.
const NOT_A_DRY_RUN_V2: &str =
    "the sending service would not make this test send a dry run; ask for a new ticket and send again later";

/// For a test TIN's send, whether the Sender's text frame may pass. An
/// allow-list: the first must be its `sender` frame, saying `dry_run`;
/// every later one must be the `result`, and nothing else (a dry run opens
/// no stream). That result must be `dry_run` or `failed`. A `dry_run`
/// result must carry a receipt whose `mode` and `status` both say
/// `dry_run`; a receipt on a `failed` one must say mode `dry_run`. Each is
/// read unverified, as [`record`] reads it. Neither frame is forwarded as
/// it came: the `sender` frame stops here, and the app hears the result as
/// [`conclude`] writes it. An older Sender, which knows fewer reserved
/// roots, says `live` for the others: this is the Gatekeeper's guard
/// against it.
fn dry_run_frame_passes(text: &str, first: bool) -> bool {
    let Ok(frame) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if first {
        return frame["type"] == "sender" && frame["mode"] == Mode::DryRun.as_str();
    }
    // Both readings must say `result`: serde_json keeps the last of two
    // `type` keys, so a frame that names another type too is refused.
    if frame["type"] != "result" {
        return false;
    }
    let Some(Frame::Control(Control::Result { status, receipt, .. })) = Frame::decode_text(text) else {
        return false;
    };
    let claims = receipt.as_ref().map(|receipt| receipt.as_str().and_then(jws::claims_unverified));
    let dry_run = Mode::DryRun.as_str();
    match (status.as_str(), claims) {
        // A dry run with no receipt would be stored `unknown` by `record`.
        ("dry_run", Some(Some(claims))) => claims["mode"] == dry_run && claims["status"] == dry_run,
        ("failed", None) => true,
        ("failed", Some(Some(claims))) => claims["mode"] == dry_run,
        _ => false,
    }
}

/// Hands `job` to the Sender and forwards frames between it and the app
/// until the Sender's `result`, which it records, then passes on. The
/// Sender's `sender` frame stops here. With `recording`, the try's frames
/// are watched for its uptime record ([`crate::uptime::observe`]). With
/// `test_tin`, the job goes to the Sender's reserved route
/// ([`crate::sender::RESERVED_RELAY_ROUTE`]), no frame of the Sender's is
/// forwarded as it came, and the try ends `failed` at the first frame that
/// is not a dry run's ([`dry_run_frame_passes`]), or at any binary frame.
async fn bridge(
    state: &AppState,
    socket: WebSocket,
    job: &Job,
    id: Uuid,
    v2: bool,
    test_tin: bool,
    recording: Option<RelayTry>,
) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::Message as Up;

    let (mut app_tx, mut app_rx) = socket.split();
    let mut observer = recording.as_ref().map(|_| TryObserver::new(&state.uptime.upload_ports));
    let finish =
        |status: &str, error: String| Control::Result { status: status.to_owned(), error: Some(error), receipt: None };
    // A test TIN's job goes only to the Sender's reserved route, which an
    // older Sender does not have: the open fails and the job never leaves.
    let upstream = match state.sender.open(test_tin).await {
        Ok(upstream) => upstream,
        Err(error) => {
            tracing::error!(error = ?error, "the Sender is not reachable");
            if let Some(observer) = observer.as_mut() {
                observer.sender_down();
            }
            let result = finish("failed", "the sending service is not reachable; try again later".into());
            return settle(state, &mut app_tx, id, v2, test_tin, &result, observer, recording, false).await;
        }
    };
    let (mut up_tx, mut up_rx) = upstream.split();
    if up_tx.send(Up::Text(serde_json::to_string(job).expect("json").into())).await.is_err() {
        if let Some(observer) = observer.as_mut() {
            observer.sender_down();
        }
        let result = finish("failed", "the sending service is not reachable; try again later".into());
        return settle(state, &mut app_tx, id, v2, test_tin, &result, observer, recording, false).await;
    }
    // Streams the Sender asked the app to open, so they can be ended if the
    // app goes away.
    let mut streams: Vec<u8> = Vec::new();
    let mut app_gone = false;
    let mut result = None;
    let mut deadline_passed = false;
    let mut first_text = true;
    let mut not_a_dry_run = false;
    let deadline = tokio::time::sleep(Duration::from_secs(24 * 3600));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            message = app_rx.next(), if !app_gone => {
                let forward = match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Some(observer) = observer.as_mut() {
                            observer.app_text(text.as_str());
                        }
                        Some(Up::Text(text.as_str().into()))
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if let Some(observer) = observer.as_mut() {
                            observer.app_binary(&bytes);
                        }
                        Some(Up::Binary(bytes))
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => None,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => {
                        // Tell the Sender every stream is gone, then wait
                        // for its own verdict.
                        app_gone = true;
                        if let Some(observer) = observer.as_mut() {
                            observer.app_gone();
                        }
                        for &stream in &streams {
                            let refused = Control::Refused { stream, reason: "the app disconnected".into() };
                            for control in [refused, Control::Close { stream }] {
                                let _ = up_tx.send(Up::Text(serde_json::to_string(&control).expect("json").into())).await;
                            }
                        }
                        deadline.as_mut().reset(tokio::time::Instant::now() + OUTCOME_WAIT);
                        None
                    }
                };
                if let Some(forward) = forward && up_tx.send(forward).await.is_err() {
                    break;
                }
            }
            message = up_rx.next() => match message {
                Some(Ok(Up::Text(text))) => {
                    if test_tin && !dry_run_frame_passes(&text, first_text) {
                        not_a_dry_run = true;
                        break;
                    }
                    first_text = false;
                    // The `sender` frame (its mode) is for this side only.
                    let forward = match observer.as_mut() {
                        Some(observer) => observer.sender_text(&text),
                        None => !observe::is_sender_frame(&text),
                    };
                    match Frame::decode_text(&text) {
                        Some(Frame::Control(Control::Open { stream, .. })) => streams.push(stream),
                        Some(Frame::Control(outcome @ Control::Result { .. })) => {
                            result = Some(outcome);
                            break;
                        }
                        _ => {}
                    }
                    if forward && !app_gone {
                        let _ = app_tx.send(Message::Text(text.as_str().into())).await;
                    }
                }
                Some(Ok(Up::Binary(bytes))) => {
                    if test_tin {
                        not_a_dry_run = true;
                        break;
                    }
                    if !app_gone {
                        let _ = app_tx.send(Message::Binary(bytes)).await;
                    }
                }
                Some(Ok(Up::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = &mut deadline => {
                deadline_passed = true;
                break;
            }
        }
    }
    let _ = up_tx.send(Up::Close(None)).await;
    if not_a_dry_run {
        tracing::error!(submission = %id, "the Sender did not make a test TIN's send a dry run; stopped it");
        let result = finish("failed", if v2 { NOT_A_DRY_RUN_V2 } else { NOT_A_DRY_RUN }.into());
        return settle(state, &mut app_tx, id, v2, test_tin, &result, observer, recording, app_gone).await;
    }
    if result.is_none()
        && let Some(observer) = observer.as_mut()
    {
        // After the app went away the deadline is the 60 s outcome wait.
        if deadline_passed && app_gone { observer.wait_expired() } else { observer.sender_lost() }
    }
    let result = result.unwrap_or_else(|| {
        let opened = !streams.is_empty();
        if opened && test_tin {
            tracing::error!(submission = %id, "a test TIN's send opened a stream and ended without an outcome");
        }
        without_outcome(opened, test_tin, v2)
    });
    settle(state, &mut app_tx, id, v2, test_tin, &result, observer, recording, app_gone).await
}

/// What a send that ended without an outcome stores, when it opened a
/// stream: BIR may have the return.
pub const ENDED_WITHOUT_OUTCOME: &str = "the send ended without an outcome; BIR may have received this return";

/// The result of a try the Sender ended without one: `failed` when it
/// opened no stream (nothing reached the BIR), else `unknown` with
/// [`ENDED_WITHOUT_OUTCOME`]. A test TIN's send that opened a stream is
/// not a dry run, whatever came of it: it fails as the bridge fails one
/// ([`NOT_A_DRY_RUN`], [`NOT_A_DRY_RUN_V2`]), and never says what reached
/// the BIR. (The bridge stops a test send at its first `open`, so this is a
/// second guard; the caller logs it at error level.)
fn without_outcome(opened: bool, test_tin: bool, v2: bool) -> Control {
    let (status, error) = match (opened, test_tin) {
        (false, _) => ("failed", "the sending service stopped before connecting to BIR"),
        (true, true) => ("failed", if v2 { NOT_A_DRY_RUN_V2 } else { NOT_A_DRY_RUN }),
        (true, false) => ("unknown", ENDED_WITHOUT_OUTCOME),
    };
    Control::Result { status: status.to_owned(), error: Some(error.to_owned()), receipt: None }
}

/// Key id of a receipt key. See [`jws::key_id`].
pub fn key_id(key: &SigningKey) -> String {
    jws::key_id(&key.verifying_key())
}

/// A compact JWS (EdDSA) receipt over `claims`.
pub fn sign_receipt(key: &SigningKey, claims: &Value) -> String {
    jws::sign(key, crate::sender::RECEIPT_TYP, claims)
}

/// `GET /.well-known/jwks.json`: the keys that verify receipts.
pub async fn jwks(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let public = state.sender.public().await?;
    Ok(Json(json!({ "keys": public["receipt_keys"] })))
}

/// `GET /.well-known/buwiz-hpke.json`: the key apps seal returns to.
pub async fn hpke_key(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let public = state.sender.public().await?;
    Ok(Json(public["hpke"].clone()))
}

/// What the upkeep stores for a test TIN's send stuck in `sending`. A test
/// TIN's send is a dry run and opens no stream, so nothing of it reached
/// the BIR.
pub const STOPPED_TEST_SEND: &str =
    "the server stopped during this test send; it was a dry run, so nothing was sent to the BIR";

/// What the upkeep stores for any other send stuck in `sending`.
const STOPPED_SEND: &str = "the server stopped while sending";

/// A send still `sending` 10 minutes after it started becomes `unknown`,
/// its XML and envelope dropped; a test TIN's gets [`STOPPED_TEST_SEND`] as
/// its error. The hourly upkeep sweeps every such row (`ticket` `None`); a
/// stored BIR confirmation marks the one send of `ticket` (D45), by the
/// same 10-minute rule on the database's clock.
/// Returns how many rows changed: 0 when the send was no longer `sending`.
pub async fn mark_stale_unknown<'e>(executor: impl sqlx::PgExecutor<'e>, ticket: Option<Uuid>) -> sqlx::Result<u64> {
    let done = sqlx::query(&format!(
        "UPDATE submissions s SET status = 'unknown',
             error = CASE WHEN EXISTS (SELECT 1 FROM tin_claims c WHERE c.id = s.claim_id AND c.tin_root IN ({}))
                          THEN $1 ELSE $3 END,
             xml_nonce = NULL, xml_ciphertext = NULL, envelope = NULL, purged_at = now()
         WHERE status = 'sending' AND s.sending_since < now() - interval '10 minutes'
           AND ($2::uuid IS NULL OR EXISTS (SELECT 1 FROM tickets t WHERE t.submission_id = s.id AND t.jti = $2))",
        crate::account::tin::test_roots_sql()
    ))
    .bind(STOPPED_TEST_SEND)
    .bind(ticket)
    .bind(STOPPED_SEND)
    .execute(executor)
    .await?;
    Ok(done.rows_affected())
}

/// Whether the send of `ticket` is `unknown` as [`mark_stale_unknown`]
/// leaves it: stopped while sending, by the upkeep or a confirmation.
pub async fn stopped_while_sending<'e>(executor: impl sqlx::PgExecutor<'e>, ticket: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM submissions s JOIN tickets t ON t.submission_id = s.id
                        WHERE t.jti = $1 AND s.status = 'unknown' AND s.error IN ($2, $3))",
    )
    .bind(ticket)
    .bind(STOPPED_TEST_SEND)
    .bind(STOPPED_SEND)
    .fetch_one(executor)
    .await
}

/// Startup and hourly upkeep: a send stuck in `sending` for 10 minutes
/// ended with its server, so its outcome is unknown; XML older than 24 hours
/// is deleted, and so is a sealed return whose ticket ran out unsent. (BIR
/// uptime's retention runs beside it, [`crate::uptime::hourly`].) A test
/// TIN's send stuck in `sending` gets [`STOPPED_TEST_SEND`], not the words
/// of a send that may have reached the BIR. On a public deployment
/// (`public`) v1 sends are retired, so the open XML of a leftover v1 row can
/// never be sent again: the next upkeep drops it whatever its age.
pub async fn upkeep(db: &PgPool, deployment: Deployment) -> sqlx::Result<()> {
    mark_stale_unknown(db, None).await?;
    if deployment == Deployment::Public {
        // A leftover v1 row can never be sent here: its XML drops, and a row
        // still waiting to send fails with the reason, so the next relay
        // opening answers failed with v1_retired instead of sitting 'ready'
        // with nothing to send.
        sqlx::query(
            "UPDATE submissions SET xml_nonce = NULL, xml_ciphertext = NULL, purged_at = now(),
                 status = CASE WHEN status IN ('ready', 'failed') THEN 'failed' ELSE status END,
                 error = CASE WHEN status IN ('ready', 'failed') THEN $1 ELSE error END
             WHERE xml_ciphertext IS NOT NULL AND envelope IS NULL AND status <> 'sending'",
        )
        .bind(format!("{V1_RETIRED_MESSAGE} (v1_retired)"))
        .execute(db)
        .await?;
    }
    sqlx::query(
        "UPDATE submissions SET status = 'expired', envelope = NULL, purged_at = now()
         WHERE envelope IS NOT NULL AND status = 'ready' AND created_at < now() - interval '10 minutes'",
    )
    .execute(db)
    .await?;
    sqlx::query(&format!(
        "UPDATE submissions SET status = CASE WHEN status IN ('ready', 'failed') THEN 'expired' ELSE status END,
             xml_nonce = NULL, xml_ciphertext = NULL, purged_at = now()
         WHERE xml_ciphertext IS NOT NULL AND status <> 'sending'
           AND created_at < now() - interval '{RETENTION_HOURS} hours'"
    ))
    .execute(db)
    .await?;
    crate::filing::devices::upkeep(db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signature, Verifier};

    #[test]
    fn parses_official_file_names() {
        let name = parse_filename("12345678900000-1601Cv2018-062025#juan@example.ph#.xml").unwrap();
        assert_eq!(name.tin.to_string(), "123-456-789-00000");
        assert_eq!((name.form_type.as_str(), name.period.as_str()), ("1601Cv2018", "062025"));
        assert_eq!(name.email, "juan@example.ph");
        let old = parse_filename("123456789001-2551Qv2018-122025Q1#a@b.ph#.xml").unwrap();
        assert_eq!(old.tin.branch(), "00001");
        // A test TIN reads; its send is a dry run.
        assert!(parse_filename("00000000000000-1601Cv2018-062025#a@b.ph#.xml").unwrap().tin.is_test());
    }

    /// 1606 and 1706 end in the title number, up to 20 characters, and an
    /// amended return's version may follow any period.
    #[test]
    fn takes_the_longest_title_and_a_version() {
        let name = |period: &str| format!("12345678800000-1706-{period}#a@b.ph#.xml");
        for good in [
            "06152025_T",
            "06152025_TCT1234567890123",
            "06152025_ABCDEFGHIJ1234567890",
            "06152025_ABCDEFGHIJ1234567890V1",
            "06152025_ABCDEFGHIJ1234567890V99",
            "06152025_T12345V1",
            "122025Q1V1",
            "2025V2",
        ] {
            assert_eq!(parse_filename(&name(good)).unwrap().period, good);
        }
        for bad in [
            "06152025_ABCDEFGHIJ12345678901",
            "06152025_ABCDEFGHIJ1234567890V0",
            "06152025_ABCDEFGHIJ1234567890V100",
            "06152025_ABCDEFGHIJ-123456789",
            "06152025_ABCDEFGHIJ_1234567890",
            "0615202X_ABCDEFGHIJ1234567890",
            "062025_ABCDEFGHIJ123456789012",
            "1234567890123456789012345",
        ] {
            assert!(parse_filename(&name(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_names_that_could_escape_or_lie() {
        for bad in [
            "12345678900000-1601Cv2018-062025.xml",
            "12345678900000-../x-062025#a@b.ph#.xml",
            "1234567890000-1601Cv2018-062025#a@b.ph#.xml",
            "12345678900000-1601Cv2018-062025#a b@c.ph#.xml",
            "12345678900000-1601Cv2018-062025#a/b@c.ph#.xml",
            "12345678900000-1601Cv2018-062025#nobody#.xml",
        ] {
            assert!(parse_filename(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn added_fields_go_after_the_controls_own() {
        let result = Control::Result { status: "failed".into(), error: Some("x".into()), receipt: None };
        let plain = serde_json::to_string(&result).unwrap();
        assert_eq!(with_fields(plain.clone(), &[]), plain);
        let added = with_fields(plain.clone(), &[("class", json!("bir")), ("bir", json!({"v": 1}))]);
        assert_eq!(added, format!("{},\"class\":\"bir\",\"bir\":{{\"v\":1}}}}", &plain[..plain.len() - 1]));
        // Still the same Control to every reader.
        assert_eq!(Frame::decode_text(&added), Some(Frame::Control(result)));
        assert_eq!(with_fields("{}".into(), &[("a", json!(1))]), r#"{"a":1}"#);
    }

    #[test]
    fn a_send_without_an_outcome_never_reassures_about_a_test_send() {
        let error = |control: Control| match control {
            Control::Result { status, error, receipt: None } => (status, error.unwrap()),
            other => panic!("{other:?}"),
        };
        for v2 in [false, true] {
            let unknown = ("unknown".to_owned(), ENDED_WITHOUT_OUTCOME.to_owned());
            assert_eq!(error(without_outcome(true, false, v2)), unknown);
            // A test send that opened a stream is not a dry run: it fails as
            // one, and says nothing about what reached the BIR.
            let not_a_dry_run = if v2 { NOT_A_DRY_RUN_V2 } else { NOT_A_DRY_RUN };
            assert_eq!(error(without_outcome(true, true, v2)), ("failed".to_owned(), not_a_dry_run.to_owned()));
            for test_tin in [false, true] {
                let stopped = ("failed".to_owned(), "the sending service stopped before connecting to BIR".to_owned());
                assert_eq!(error(without_outcome(false, test_tin, v2)), stopped);
            }
        }
    }

    #[test]
    fn receipts_verify_with_the_published_key() {
        let key = SigningKey::from_bytes(&[9; 32]);
        let jws = sign_receipt(&key, &json!({ "sub": "x", "status": "sent" }));
        let parts: Vec<&str> = jws.split('.').collect();
        assert_eq!(parts.len(), 3);
        let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        let input = format!("{}.{}", parts[0], parts[1]);
        assert!(key.verifying_key().verify(input.as_bytes(), &signature).is_ok());
        let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["kid"], key_id(&key));
    }
}
