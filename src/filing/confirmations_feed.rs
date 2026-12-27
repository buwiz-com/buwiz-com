//! The app's confirmations feed (relay-protocol.md §12, D47, D48): one
//! feed for the whole account, read by cursor, the single item and its
//! raw mail. The items are not signed. Whose letters an account reads is
//! [`mail_box`]'s to say, in the statement that reads them (D9), so an
//! ended row lists nothing even before the hourly upkeep runs, and items
//! older than 400 days never list (D46). With `mail=1` the feed is Mail's
//! (§14.2): lent letters and test letters too. Without it, the reader's
//! own from the BIR alone, for an app from before Mail.

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse as _, Response};
use base64::Engine as _;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::mail_box::{self, Order, Page, no_store_json};
use crate::filing::tin_mail;

/// One page's size: 50 items at most (§12.1).
pub const PAGE: i64 = 50;

/// The cursor's codec: `<stored_at unix microseconds>:<id>`, standard
/// base64 with padding (§12.1). Microseconds, as `created_at` carries
/// them: two confirmations stored in the same second must still page.
pub(super) fn cursor_encode(stored_at: OffsetDateTime, id: Uuid) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{}:{id}", stored_at.unix_timestamp_nanos() / 1_000))
}

pub(super) fn cursor_decode(raw: &str) -> Option<(OffsetDateTime, Uuid)> {
    let decoded = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (micros, id) = text.split_once(':')?;
    let nanos = micros.parse::<i128>().ok()?.checked_mul(1_000)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).ok()?;
    // Outside what a Postgres timestamptz holds a cursor can never match
    // a row, so it is no cursor of ours: bad_request. Postgres starts at
    // 4714-11-24 BC — most of year -4713 fails to bind it, so only -4712
    // on is safe; the time crate's own end at 9999 caps the other side.
    if at.year() < -4712 {
        return None;
    }
    Some((at, Uuid::parse_str(id).ok()?))
}

/// One account's reads checked against the limit, as the TIN list's
/// (D17, §12.3).
fn check_limit(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    state.profile_limits.confirmations.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// `GET /api/bir-confirmations` (§12.1, §14.2): the first page, or the
/// page after `cursor`; with `profile_id`, of that row alone. An account
/// the setting holds back reads an empty page.
pub async fn feed(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let after = match query.get("cursor") {
        None => None,
        Some(raw) => {
            let Some(cursor) = cursor_decode(raw) else {
                return Err(ApiError::bad_request("bad_request", "This page marker is not one Buwiz gave."));
            };
            Some(cursor)
        }
    };
    let profiles = match query.get("profile_id").map(|raw| Uuid::parse_str(raw)) {
        None => None,
        Some(Ok(profile_id)) => Some(vec![profile_id]),
        Some(Err(_)) => return Err(ApiError::bad_request("bad_request", "This is not a profile's id.")),
    };
    let reader = bearer.account.id;
    let mail = query.get("mail").is_some_and(|mail| mail == "1");
    if !mail && !tin_mail::visible(&state.db, &state.config, reader).await? {
        return Ok(no_store_json(json!({ "confirmations": [], "next_cursor": null })));
    }
    let page = Page { profiles, own_only: !mail, order: Order::Stored, after, limit: PAGE + 1 };
    let mut letters = mail_box::letters(&state.db, &state.config, reader, &page).await?;
    let more = letters.len() as i64 > PAGE;
    letters.truncate(PAGE as usize);
    let next_cursor = letters.last().filter(|_| more).map(|last| cursor_encode(last.created_at, last.id));
    let items: Vec<Value> =
        letters.iter().map(|letter| if mail { letter.mail_json(reader) } else { letter.json(reader) }).collect();
    Ok(no_store_json(json!({ "confirmations": items, "next_cursor": next_cursor })))
}

/// The id as a UUID, or the one 404 of every id that is not the
/// account's to read (D9, §12.1): a malformed id reads the same.
fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

/// `GET /api/bir-confirmations/{id}` (§12.1): one item in the feed's
/// shape, with what Mail adds.
pub async fn one(State(state): State<AppState>, Path(id): Path<String>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let id = parse_id(&id)?;
    let reader = bearer.account.id;
    let letter = mail_box::letter(&state.db, &state.config, reader, id).await?.ok_or_else(ApiError::not_found)?;
    Ok(no_store_json(json!({ "confirmation": letter.mail_json(reader) })))
}

/// `GET /api/bir-confirmations/{id}/raw` (§12.2): the mail as it is kept,
/// unsealed, `message/rfc822`.
pub async fn raw(State(state): State<AppState>, Path(id): Path<String>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let id = parse_id(&id)?;
    let mail = mail_box::original(&state.db, &state.config, bearer.account.id, id)
        .await
        .map_err(ApiError::Internal)?
        .ok_or_else(ApiError::not_found)?;
    Ok(([(header::CONTENT_TYPE, "message/rfc822"), (header::CACHE_CONTROL, "no-store")], mail).into_response())
}
