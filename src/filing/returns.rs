//! Whole returns kept online (relay-protocol.md, section 5.6): the app saves
//! its own returns, drafts and filed ones, so that every device signed in to
//! the account has them.
//!
//! A return is one JSON object of the app's, sealed here and never read but
//! for the fields that must stay on a device. Each save names the version it
//! read; a save on an older one is refused with the newer one beside it.
//! `RETURNS_ONLINE` says who may use it ([`ReturnsOnline`]). A return belongs
//! to the account that saved it: an account a TIN is shared with keeps its
//! own. It views the owner's only as far as the owner chose on the share
//! (`claim_grants.returns_view`), and never changes them.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::base::config::{Config, ReturnsOnline};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::sender::identity::ReturnKey;

/// The largest saved return, as JSON. The largest filled one the app has
/// made is 20 KB, 87 KB with the file it sent.
pub const MAX_BYTES: usize = 512 * 1024;
/// The body of a save: the return and what names it.
pub const BODY_LIMIT: usize = MAX_BYTES + 4 * 1024;
/// The returns kept for one TIN of an account.
const PER_TIN: i64 = 2_000;
/// One page of the list.
const PAGE: i64 = 200;

/// Fields of the app's saved return that only mean something on the device
/// that wrote them. A queue's state that came with a return could send it
/// from a second device.
const DEVICE_FIELDS: [&str; 5] = [
    "submission_claim_token",
    "submission_claimed_at",
    "submission_claim_lease_until",
    "queue_authorization",
    "payment_receipt_path",
];

fn refuse(status: StatusCode, code: &'static str, message: &str, fields: Map<String, Value>) -> ApiError {
    ApiError::WithFields { status, code, message: message.to_owned(), fields }
}

fn conflict(current: Option<Value>) -> ApiError {
    refuse(
        StatusCode::CONFLICT,
        "version_conflict",
        "This return changed on another device. Read it again before saving.",
        Map::from_iter([("current".to_owned(), json!(current))]),
    )
}

/// Whether returns are kept online for the account (`RETURNS_ONLINE`).
pub async fn kept_for(state: &AppState, account_id: Uuid) -> sqlx::Result<bool> {
    match state.config.returns_online {
        ReturnsOnline::Off => Ok(false),
        ReturnsOnline::Test => {
            sqlx::query_scalar("SELECT test_account FROM accounts WHERE id = $1")
                .bind(account_id)
                .fetch_one(&state.db)
                .await
        }
        ReturnsOnline::On => Ok(true),
    }
}

/// The app alone, and only where returns are kept online for the account.
async fn check(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    bearer.require_app()?;
    if kept_for(state, bearer.account.id).await? {
        Ok(())
    } else {
        Err(ApiError::forbidden("returns_off", "Returns are not kept online for this account."))
    }
}

async fn check_read(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    check(state, bearer).await?;
    state.profile_limits.returns.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

async fn check_write(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    check(state, bearer).await?;
    state.profile_limits.return_saves.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// The key returns are sealed with: made from the document key, so that
/// neither opens what the other sealed.
fn sealing_key(config: &Config) -> [u8; 32] {
    let made = crypto::sha256(&[b"buwiz saved returns v1".as_slice(), &config.document_key].concat());
    made.as_slice().try_into().expect("a SHA-256 is 32 bytes")
}

/// What a sealed return is bound to: nothing else opens it.
fn context(account_id: Uuid, id: Uuid, version: i32) -> Vec<u8> {
    format!("saved-return/{account_id}/{id}/{version}").into_bytes()
}

#[derive(sqlx::FromRow)]
struct Saved {
    id: Uuid,
    /// The account's live row of the TIN; none once the TIN is gone.
    profile_id: Option<Uuid>,
    form_type: String,
    period: String,
    state: String,
    version: i32,
    size_bytes: i32,
    deleted: bool,
    changed_at: OffsetDateTime,
}

impl Saved {
    fn json(&self) -> Value {
        if self.deleted {
            return json!({ "id": self.id, "deleted": true, "version": self.version,
                "changed_at": self.changed_at.unix_timestamp() });
        }
        json!({
            "id": self.id,
            "deleted": false,
            "tax_profile_id": self.profile_id,
            "form": self.form_type,
            "period": self.period,
            "state": self.state,
            "version": self.version,
            "size": self.size_bytes,
            "changed_at": self.changed_at.unix_timestamp(),
        })
    }
}

/// The saved returns `s` of the account `$1`, each with its live row of the
/// TIN; those of a TIN that is no longer on the account are left out.
fn saved_sql(columns: &str) -> String {
    format!(
        "SELECT s.id, c.id AS profile_id, s.form_type, s.period, s.state, s.version, s.size_bytes,
                s.deleted_at IS NOT NULL AS deleted, s.changed_at{columns}
         FROM saved_returns s
         JOIN LATERAL (SELECT c.id FROM tin_claims c
                       WHERE c.account_id = s.account_id AND c.tin_root = s.tin_root
                         AND c.branch_code = s.branch_code AND c.{}
                       ORDER BY (c.status = 'approved') DESC, c.created_at DESC LIMIT 1) c ON true
         WHERE s.account_id = $1",
        gate::LIVE_SQL
    )
}

/// One return with its content.
async fn open(
    db: impl sqlx::PgExecutor<'_>,
    config: &Config,
    account_id: Uuid,
    id: Uuid,
) -> anyhow::Result<Option<Value>> {
    #[derive(sqlx::FromRow)]
    struct Whole {
        #[sqlx(flatten)]
        saved: Saved,
        nonce: Option<Vec<u8>>,
        ciphertext: Option<Vec<u8>>,
    }
    let whole: Option<Whole> = sqlx::query_as(&format!("{} AND s.id = $2", saved_sql(", s.nonce, s.ciphertext")))
        .bind(account_id)
        .bind(id)
        .fetch_optional(db)
        .await?;
    let Some(whole) = whole else { return Ok(None) };
    let mut answer = whole.saved.json();
    if let (Some(nonce), Some(ciphertext)) = (whole.nonce, whole.ciphertext) {
        let context = context(account_id, id, whole.saved.version);
        let content = crypto::open(&sealing_key(config), &context, &nonce, &ciphertext)?;
        answer["content"] = serde_json::from_slice(&content)?;
    }
    Ok(Some(answer))
}

#[derive(Deserialize)]
pub struct Since {
    since: Option<String>,
}

fn parse_since(query: &Since) -> Result<Option<cursor::Cursor>, ApiError> {
    let decode = |raw: &String| {
        cursor::decode(raw).ok_or(ApiError::bad_request("bad_request", "This page marker is not one Buwiz gave."))
    };
    query.since.as_ref().map(decode).transpose()
}

/// A page of the rows read, one more than fits when there is more.
fn page(mut saved: Vec<Saved>, since: Option<cursor::Cursor>) -> Response {
    let more = saved.len() as i64 > PAGE;
    saved.truncate(PAGE as usize);
    let last = saved.last().map(|saved| (saved.changed_at, saved.id));
    let next = cursor::encode(cursor::next(last, since, more, OffsetDateTime::now_utc()));
    let returns: Vec<Value> = saved.iter().map(Saved::json).collect();
    no_store_json(json!({ "returns": returns, "next": next, "more": more }))
}

/// `GET /api/returns`: what changed after `since`, without the content.
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check_read(&state, &bearer).await?;
    let since = parse_since(&query)?;
    let saved: Vec<Saved> = sqlx::query_as(&format!(
        "{} AND ($2::timestamptz IS NULL OR (s.changed_at, s.id) > ($2, $3))
         ORDER BY s.changed_at, s.id LIMIT $4",
        saved_sql("")
    ))
    .bind(bearer.account.id)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    Ok(page(saved, since))
}

/// `GET /api/returns/{id}`: one return with its content.
pub async fn show(State(state): State<AppState>, Path(id): Path<Uuid>, bearer: Bearer) -> Result<Response, ApiError> {
    check_read(&state, &bearer).await?;
    let found = open(&state.db, &state.config, bearer.account.id, id).await?.ok_or_else(ApiError::not_found)?;
    Ok(no_store_json(json!({ "return": found })))
}

/// What the owner of the TIN of the reader's own row lets the reader view,
/// while the share lives: the owner's account and the forms, none for all.
/// The same `404` for a row that is not the reader's, one that is not
/// shared, and one whose owner shows no returns.
async fn shown_to(state: &AppState, reader: Uuid, profile_id: Uuid) -> Result<(Uuid, Option<Vec<String>>), ApiError> {
    let shown: Option<(Uuid, String, Vec<String>)> = sqlx::query_as(&format!(
        "SELECT oc.account_id, g.returns_view, g.returns_forms
         FROM claim_grants g
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = $1 AND gc.{live}
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         WHERE g.grantee_claim_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL AND g.returns_view <> 'none'
         ORDER BY g.created_at DESC LIMIT 1",
        live = gate::LIVE_SQL
    ))
    .bind(reader)
    .bind(profile_id)
    .fetch_optional(&state.db)
    .await?;
    let (owner, view, forms) = shown.ok_or_else(ApiError::not_found)?;
    Ok((owner, (view == "forms").then_some(forms)))
}

/// The owner's returns `$1` of the TIN of the reader's row `$2`, of the
/// forms `$3` or all: added to [`saved_sql`].
const SHOWN: &str = "AND EXISTS (SELECT 1 FROM tin_claims rc WHERE rc.id = $2 AND rc.tin_root = s.tin_root
                                   AND rc.branch_code = s.branch_code)
         AND ($3::text[] IS NULL OR s.form_family = ANY($3))";

/// `GET /api/tax-profiles/{id}/owner-returns`: the owner's returns that the
/// reader may view, on the reader's own row, as [`list`] lists one's own.
pub async fn list_shown(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check_read(&state, &bearer).await?;
    let since = parse_since(&query)?;
    let (owner, forms) = shown_to(&state, bearer.account.id, profile_id).await?;
    let saved: Vec<Saved> = sqlx::query_as(&format!(
        "{} {SHOWN} AND ($4::timestamptz IS NULL OR (s.changed_at, s.id) > ($4, $5))
         ORDER BY s.changed_at, s.id LIMIT $6",
        saved_sql("")
    ))
    .bind(owner)
    .bind(profile_id)
    .bind(&forms)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    let saved = saved.into_iter().map(|saved| Saved { profile_id: Some(profile_id), ..saved }).collect();
    Ok(page(saved, since))
}

/// `GET /api/tax-profiles/{id}/owner-returns/{return_id}`: one of them with
/// its content. There is no way to change or delete it.
pub async fn show_shown(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check_read(&state, &bearer).await?;
    let (owner, forms) = shown_to(&state, bearer.account.id, profile_id).await?;
    let shown: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM saved_returns s WHERE s.account_id = $1 AND s.id = $4 {SHOWN})"
    ))
    .bind(owner)
    .bind(profile_id)
    .bind(&forms)
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    if !shown {
        return Err(ApiError::not_found());
    }
    let mut found = open(&state.db, &state.config, owner, id).await?.ok_or_else(ApiError::not_found)?;
    if found["deleted"] == false {
        found["tax_profile_id"] = json!(profile_id);
    }
    Ok(no_store_json(json!({ "return": found })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    tax_profile_id: Uuid,
    form: String,
    period: String,
    state: String,
    /// The version this one was made from; 0 for a new return.
    version: i32,
    content: Map<String, Value>,
}

/// The first field anywhere in `value` that must stay on its device and
/// holds something.
fn device_field(value: &Value) -> Option<&'static str> {
    match value {
        Value::Object(fields) => fields.iter().find_map(|(name, value)| {
            let named = DEVICE_FIELDS.into_iter().find(|field| field == name && !value.is_null());
            named.or_else(|| device_field(value))
        }),
        Value::Array(items) => items.iter().find_map(device_field),
        _ => None,
    }
}

/// The form's code and the period as the app may name them. Drafts and
/// certificates too, so no form's own spelling is asked for.
fn names_return(form: &str, period: &str) -> bool {
    let plain = |text: &str, most: usize, more: &[u8]| {
        !text.is_empty() && text.len() <= most && text.bytes().all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
    };
    plain(form, 20, b"") && form.as_bytes()[0].is_ascii_digit() && plain(period, 60, b"_-")
}

/// `PUT /api/returns/{id}`: saves a return at the version it was made from.
pub async fn save(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    check_write(&state, &bearer).await?;
    let asked: Save = serde_json::from_slice(&body).map_err(|_| {
        ApiError::bad_request("bad_request", "Send tax_profile_id, form, period, state, version and content.")
    })?;
    if !matches!(asked.state.as_str(), "draft" | "queued" | "filed") {
        return Err(ApiError::bad_request("bad_state", "state must be draft, queued or filed"));
    }
    if !names_return(&asked.form, &asked.period) {
        return Err(ApiError::bad_request("bad_return", "form or period is not valid"));
    }
    if asked.version < 0 {
        return Err(ApiError::bad_request("bad_version", "version must be a whole number from 0 up"));
    }
    let content = Value::Object(asked.content);
    if let Some(field) = device_field(&content) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "device_field",
            "This part of a return stays on its device.",
            Map::from_iter([("field".to_owned(), json!(field))]),
        ));
    }
    let content = serde_json::to_vec(&content).map_err(anyhow::Error::from)?;
    if content.len() > MAX_BYTES {
        return Err(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "return_too_large",
            "This return is too large to keep online.",
            Map::from_iter([("limit".to_owned(), json!(MAX_BYTES))]),
        ));
    }
    let account_id = bearer.account.id;
    let mut tx = state.db.begin().await?;
    // One save of an account at a time, so that the count and the version
    // below hold until the write.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 37))")
        .bind(account_id.to_string())
        .execute(&mut *tx)
        .await?;
    let tin: Option<(String, String)> = sqlx::query_as(&format!(
        "SELECT tin_root, branch_code FROM tin_claims WHERE id = $1 AND account_id = $2 AND {}",
        gate::LIVE_SQL
    ))
    .bind(asked.tax_profile_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((tin_root, branch_code)) = tin else { return Err(ApiError::not_found()) };
    let stored: Option<i32> = sqlx::query_scalar("SELECT version FROM saved_returns WHERE account_id = $1 AND id = $2")
        .bind(account_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    // A version of a return that is not here any more: it was deleted and
    // its mark is gone too.
    if stored.unwrap_or(0) != asked.version {
        return Err(conflict(open(&mut *tx, &state.config, account_id, id).await?));
    }
    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM saved_returns
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND deleted_at IS NULL AND id <> $4",
    )
    .bind(account_id)
    .bind(&tin_root)
    .bind(&branch_code)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if others >= PER_TIN {
        return Err(ApiError::conflict("too_many_returns", "This TIN has as many returns as Buwiz keeps online."));
    }

    let (family, period_key) = match ReturnKey::of(&asked.form, &asked.period) {
        Some(key) => (key.family.to_owned(), key.period),
        None => (asked.form.split('v').next().unwrap_or_default().to_owned(), asked.period.clone()),
    };
    let version = asked.version + 1;
    let (nonce, ciphertext) = crypto::seal(&sealing_key(&state.config), &context(account_id, id, version), &content)?;
    sqlx::query(
        "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family, period_key,
             state, version, size_bytes, nonce, ciphertext, written_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
         ON CONFLICT (account_id, id) DO UPDATE SET tin_root = $3, branch_code = $4, form_type = $5, period = $6,
             form_family = $7, period_key = $8, state = $9, version = $10, size_bytes = $11, nonce = $12,
             ciphertext = $13, written_by = $14, deleted_at = NULL, changed_at = clock_timestamp()",
    )
    .bind(account_id)
    .bind(id)
    .bind(&tin_root)
    .bind(&branch_code)
    .bind(&asked.form)
    .bind(&asked.period)
    .bind(&family)
    .bind(&period_key)
    .bind(&asked.state)
    .bind(version)
    .bind(i32::try_from(content.len()).expect("checked against MAX_BYTES"))
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(bearer.grant_id)
    .execute(&mut *tx)
    .await?;
    // Two devices may each have made this return before they met: both stay,
    // and the app asks the person.
    let same: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM saved_returns
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND form_family = $4 AND period_key = $5
           AND deleted_at IS NULL AND id <> $6 ORDER BY created_at, id",
    )
    .bind(account_id)
    .bind(&tin_root)
    .bind(&branch_code)
    .bind(&family)
    .bind(&period_key)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let saved: Saved = sqlx::query_as(&format!("{} AND s.id = $2", saved_sql("")))
        .bind(account_id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(no_store_json(json!({ "return": saved.json(), "same_return": same })))
}

#[derive(Deserialize)]
pub struct Version {
    version: i32,
}

/// `DELETE /api/returns/{id}?version=`: drops the content at once and leaves
/// the mark. Deleting a deleted return again is done already.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(read): Query<Version>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    // Deleting works while returns are off too: it only ever takes away.
    bearer.require_app()?;
    state
        .profile_limits
        .return_saves
        .check(bearer.grant_id, OffsetDateTime::now_utc())
        .map_err(ApiError::rate_limited)?;
    let account_id = bearer.account.id;
    let mut tx = state.db.begin().await?;
    let stored: Option<(i32, bool)> = sqlx::query_as(
        "SELECT version, deleted_at IS NOT NULL FROM saved_returns WHERE account_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let version = match stored {
        None => return Err(ApiError::not_found()),
        Some((version, true)) => version,
        Some((version, false)) if version != read.version => {
            return Err(conflict(open(&mut *tx, &state.config, account_id, id).await?));
        }
        Some((version, false)) => {
            sqlx::query(
                "UPDATE saved_returns SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
                     deleted_at = now(), written_by = $3, changed_at = clock_timestamp()
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(account_id)
            .bind(id)
            .bind(bearer.grant_id)
            .execute(&mut *tx)
            .await?;
            version + 1
        }
    };
    tx.commit().await?;
    Ok(no_store_json(json!({ "return": { "id": id, "deleted": true, "version": version } })))
}

/// `DELETE /api/returns`: every return of the account, as when the person
/// stops keeping them online. Marks stay, as for one.
pub async fn delete_all(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let deleted = sqlx::query(
        "UPDATE saved_returns SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
             deleted_at = now(), written_by = $2, changed_at = clock_timestamp()
         WHERE account_id = $1 AND deleted_at IS NULL",
    )
    .bind(bearer.account.id)
    .bind(bearer.grant_id)
    .execute(&state.db)
    .await?
    .rows_affected();
    tracing::info!(account = %bearer.account.id, deleted, "the returns kept online were deleted");
    Ok(no_store_json(json!({ "deleted": deleted })))
}

/// The hourly upkeep: marks go after 90 days, and the returns of a TIN 30
/// days after it left the account, so that a TIN removed by mistake and
/// added again has them. An account's go with the account at once.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM saved_returns WHERE deleted_at < now() - interval '90 days'").execute(db).await?;
    let live = format!(
        "EXISTS (SELECT 1 FROM tin_claims c WHERE c.account_id = s.account_id AND c.tin_root = s.tin_root
                   AND c.branch_code = s.branch_code AND c.{})",
        gate::LIVE_SQL
    );
    sqlx::query(&format!(
        "UPDATE saved_returns s SET tin_gone_at = CASE WHEN {live} THEN NULL ELSE now() END
         WHERE (s.tin_gone_at IS NULL) <> {live}"
    ))
    .execute(db)
    .await?;
    let gone = sqlx::query("DELETE FROM saved_returns WHERE tin_gone_at < now() - interval '30 days'")
        .execute(db)
        .await?
        .rows_affected();
    let (kept, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*), coalesce(sum(size_bytes), 0)::bigint FROM saved_returns WHERE deleted_at IS NULL",
    )
    .fetch_one(db)
    .await?;
    if kept > 0 || gone > 0 {
        tracing::info!(kept, bytes, gone, "returns kept online");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_belongs_to_one_device_is_found_wherever_it_stands() {
        assert_eq!(device_field(&json!({ "state": "draft", "rows": [{ "amount": 1 }] })), None);
        assert_eq!(device_field(&json!({ "queue_authorization": null })), None);
        assert_eq!(device_field(&json!({ "submission_claim_token": "x" })), Some("submission_claim_token"));
        assert_eq!(device_field(&json!({ "rows": [{ "payment_receipt_path": "/x" }] })), Some("payment_receipt_path"));
    }

    #[test]
    fn a_return_is_named_by_plain_words() {
        for (form, period) in
            [("1701Qv2018", "2026Q1"), ("2307", "122026"), ("1606", "06152025_T0001"), ("1701A", "draft-1")]
        {
            assert!(names_return(form, period), "{form} {period}");
        }
        for (form, period) in [("", "2026"), ("1701Q", ""), ("v2018", "2026"), ("1701 Q", "2026"), ("1701Q", "20/26")] {
            assert!(!names_return(form, period), "{form} {period}");
        }
    }
}
