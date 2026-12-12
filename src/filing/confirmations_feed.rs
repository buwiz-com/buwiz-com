//! The app's confirmations feed (relay-protocol.md §12, D47, D48): one
//! feed for the whole account, read by cursor, the single item and its
//! raw mail. The items are not signed. `TIN_MAIL` decides who reads
//! (D47): while it holds the account back the feed answers an empty page
//! and the other two paths `404 not_found`. Every query joins the row
//! with `account_id` of the caller and the approved state in the same
//! statement (D9), so an ended row lists nothing even before the hourly
//! upkeep runs, and items older than 400 days never list (D46).

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse as _, Response};
use axum::{Json, http};
use base64::Engine as _;
use http::header;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::account::tin::Tin;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::{confirmations, tin_mail};

/// One page's size: 50 items at most (§12.1).
pub const PAGE: i64 = 50;

/// The cursor's codec: `<stored_at unix seconds>:<id>`, standard base64
/// with padding (§12.1).
fn cursor_encode(stored_at: OffsetDateTime, id: Uuid) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{}:{id}", stored_at.unix_timestamp()))
}

fn cursor_decode(raw: &str) -> Option<(OffsetDateTime, Uuid)> {
    let decoded = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (seconds, id) = text.split_once(':')?;
    let at = OffsetDateTime::from_unix_timestamp(seconds.parse().ok()?).ok()?;
    Some((at, Uuid::parse_str(id).ok()?))
}

/// A feed row as the query reads it.
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    tin_root: String,
    branch_code: String,
    claim_id: Uuid,
    file_name: String,
    form_type: Option<String>,
    period: Option<String>,
    bir_received_at: Option<OffsetDateTime>,
    received_at: OffsetDateTime,
    created_at: OffsetDateTime,
    size_bytes: i32,
    ticket_jti: Option<Uuid>,
    ticket_account: Option<Uuid>,
}

impl Row {
    /// The item in the feed's shape (§12.1): `ticket` is the jti only when
    /// the ticket was issued to the reading account, and a ticket of
    /// another account's — a grantee's send through a `file` grant —
    /// reads null with `sent_through_share` true (D48).
    fn json(&self, reader: Uuid) -> Value {
        let own_ticket = self.ticket_jti.filter(|_| self.ticket_account == Some(reader));
        json!({
            "id": self.id,
            "profile_id": self.claim_id,
            "tin": Tin::parse_any(&self.tin_root, &self.branch_code).map(|tin| tin.to_string()).unwrap_or_default(),
            "file_name": self.file_name,
            "form_type": self.form_type,
            "period": self.period,
            "bir_received_at": self.bir_received_at.map(OffsetDateTime::unix_timestamp),
            "received_at": self.received_at.unix_timestamp(),
            "stored_at": self.created_at.unix_timestamp(),
            "size_bytes": self.size_bytes,
            "ticket": own_ticket,
            "sent_through_share": self.ticket_jti.is_some() && own_ticket.is_none(),
        })
    }
}

/// The columns every query reads, in the row's shape.
const COLUMNS: &str = "c.id, c.claim_id, cl.tin_root, cl.branch_code, c.file_name, c.form_type, c.period,
       c.bir_received_at, c.received_at, c.created_at, c.size_bytes, c.ticket_jti,
       t.account_id AS ticket_account";

/// The join and the approved-row filter of every read (D9, §12.1): the
/// caller's own rows, approved now (paused included), nothing older than
/// the 400 days of D46.
const FROM: &str = "FROM tin_confirmations c
JOIN tin_claims cl ON cl.id = c.claim_id AND cl.account_id = $1 AND cl.status = 'approved'
LEFT JOIN tickets t ON t.jti = c.ticket_jti
WHERE c.created_at > now() - interval '400 days'";

/// One account's reads checked against the limit, as the TIN list's
/// (D17, §12.3).
fn check_limit(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    state.profile_limits.confirmations.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// No-store JSON, as the tax-profiles answers carry (§12.3).
fn no_store_json(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    response
}

/// `GET /api/bir-confirmations` (§12.1): the first page, or the page
/// after `cursor`. An account the setting holds back reads an empty
/// page.
pub async fn feed(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let cursor = match query.get("cursor") {
        None => None,
        Some(raw) => {
            let Some(cursor) = cursor_decode(raw) else {
                return Err(ApiError::bad_request("bad_request", "the cursor does not read"));
            };
            Some(cursor)
        }
    };
    if !tin_mail::visible(&state.db, &state.config, bearer.account.id).await? {
        return Ok(no_store_json(json!({ "confirmations": [], "next_cursor": null })));
    }
    let rows: Vec<Row> = match cursor {
        None => {
            sqlx::query_as(&format!("SELECT {COLUMNS} {FROM} ORDER BY c.created_at DESC, c.id DESC LIMIT $2"))
                .bind(bearer.account.id)
                .bind(PAGE + 1)
                .fetch_all(&state.db)
                .await?
        }
        Some((at, id)) => sqlx::query_as(&format!(
            "SELECT {COLUMNS} {FROM} AND (c.created_at, c.id) < ($2, $3) ORDER BY c.created_at DESC, c.id DESC LIMIT $4"
        ))
        .bind(bearer.account.id)
        .bind(at)
        .bind(id)
        .bind(PAGE + 1)
        .fetch_all(&state.db)
        .await?,
    };
    page(bearer.account.id, rows)
}

/// The page's JSON: PAGE items at most, `next_cursor` of the last shown
/// when more wait.
fn page(reader: Uuid, mut rows: Vec<Row>) -> Result<Response, ApiError> {
    let more = rows.len() as i64 > PAGE;
    rows.truncate(PAGE as usize);
    let next_cursor = if more { rows.last().map(|row| cursor_encode(row.created_at, row.id)) } else { None };
    let items: Vec<Value> = rows.iter().map(|row| row.json(reader)).collect();
    Ok(no_store_json(json!({ "confirmations": items, "next_cursor": next_cursor })))
}

/// The id as a UUID, or the one 404 of every id that is not the
/// account's own row (D9, §12.1): a malformed id reads the same.
fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

/// The account's own confirmation, joined to its approved row in the
/// same query, or nothing for anyone else's.
async fn owned(db: &PgPool, account_id: Uuid, id: Uuid) -> Result<Option<Row>, sqlx::Error> {
    sqlx::query_as(&format!("SELECT {COLUMNS} {FROM} AND c.id = $2")).bind(account_id).bind(id).fetch_optional(db).await
}

/// `GET /api/bir-confirmations/{id}` (§12.1): one item in the feed's
/// shape.
pub async fn one(State(state): State<AppState>, Path(id): Path<String>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let id = parse_id(&id)?;
    if !tin_mail::visible(&state.db, &state.config, bearer.account.id).await? {
        return Err(ApiError::not_found());
    }
    let Some(row) = owned(&state.db, bearer.account.id, id).await? else {
        return Err(ApiError::not_found());
    };
    Ok(no_store_json(json!({ "confirmation": row.json(bearer.account.id) })))
}

/// `GET /api/bir-confirmations/{id}/raw` (§12.2): the mail as the BIR's
/// server sent it, unsealed, `message/rfc822`.
pub async fn raw(State(state): State<AppState>, Path(id): Path<String>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let id = parse_id(&id)?;
    if !tin_mail::visible(&state.db, &state.config, bearer.account.id).await? {
        return Err(ApiError::not_found());
    }
    let Some(row) = owned(&state.db, bearer.account.id, id).await? else {
        return Err(ApiError::not_found());
    };
    let sealed: (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT raw_nonce, raw_ciphertext FROM tin_confirmations WHERE id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    let mail =
        crypto::open(&state.config.document_key, &confirmations::context(id, row.claim_id), &sealed.0, &sealed.1)
            .map_err(ApiError::from)?;
    Ok(([(header::CONTENT_TYPE, "message/rfc822"), (header::CACHE_CONTROL, "no-store")], mail).into_response())
}
