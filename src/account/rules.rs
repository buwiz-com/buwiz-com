//! A person's yes to the rules for sharing (`forms.buwiz.com/rules`), by their
//! version. Where sharing by form or giving returns to an owner is offered, nobody
//! shares, asks or suggests before it.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgExecutor;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::oauth::Bearer;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::hand_over;

/// Raised with every change of the page that a person must read again.
pub const VERSION: i32 = 1;
pub const URL: &str = "https://forms.buwiz.com/rules";

/// Whether the account is offered anything the rules are about.
pub async fn offered(state: &AppState, account_id: Uuid) -> sqlx::Result<bool> {
    Ok(access::offered(state, account_id).await? || hand_over::offered(&state.db, &state.config, account_id).await?)
}

pub(crate) async fn check_offered(state: &AppState, account_id: Uuid) -> Result<(), ApiError> {
    if offered(state, account_id).await? {
        return Ok(());
    }
    Err(ApiError::forbidden("rules_off", "There is nothing to accept or to block for this account."))
}

pub(crate) async fn accepted(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT coalesce(rules_version >= $2, false) FROM accounts WHERE id = $1")
        .bind(account_id)
        .bind(VERSION)
        .fetch_one(db)
        .await
}

/// The `403` of a call that gives something to another account, before the yes.
pub(crate) async fn check(db: impl PgExecutor<'_>, account_id: Uuid) -> Result<(), ApiError> {
    if accepted(db, account_id).await? {
        return Ok(());
    }
    Err(ApiError::forbidden("rules_not_accepted", "Read and accept the rules for sharing first."))
}

/// Keeps the yes to the rules of today; the date of the first yes to them stays.
pub(crate) async fn accept(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE accounts SET rules_version = $2, rules_accepted_at = now()
         WHERE id = $1 AND rules_version IS DISTINCT FROM $2",
    )
    .bind(account_id)
    .bind(VERSION)
    .execute(db)
    .await?;
    Ok(())
}

async fn json_of(state: &AppState, account_id: Uuid) -> Result<Json<Value>, ApiError> {
    let (version, at): (Option<i32>, Option<OffsetDateTime>) =
        sqlx::query_as("SELECT rules_version, rules_accepted_at FROM accounts WHERE id = $1")
            .bind(account_id)
            .fetch_one(&state.db)
            .await?;
    let accepted = version.zip(at).map(|(version, at)| json!({ "version": version, "at": at.unix_timestamp() }));
    Ok(Json(json!({ "version": VERSION, "url": URL, "accepted": accepted })))
}

/// `GET /api/rules`.
pub async fn read(State(state): State<AppState>, bearer: Bearer) -> Result<Json<Value>, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    check_offered(&state, bearer.account.id).await?;
    json_of(&state, bearer.account.id).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Yes {
    version: i32,
}

/// `PUT /api/rules`: the person accepts the version they read.
pub async fn put(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Json<Value>, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    check_offered(&state, bearer.account.id).await?;
    let Yes { version } = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send the version of the rules that was read."))?;
    if version != VERSION {
        return Err(ApiError::conflict("rules_changed", "The rules have a new text. Read them again."));
    }
    accept(&state.db, bearer.account.id).await?;
    json_of(&state, bearer.account.id).await
}
