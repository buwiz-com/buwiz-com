//! Whole returns kept online (relay-protocol.md, section 5.6): the app saves
//! its own returns, drafts and filed ones, so that every device signed in to
//! the account has them.
//!
//! A return is one JSON object of the app's, sealed here and never read but
//! for the fields that must stay on a device. Each save names the version it
//! read; a save on an older one is refused with the newer one beside it.
//! `RETURNS_ONLINE` says who may use it ([`ReturnsOnline`]). A return belongs
//! to the account that saved it: an account a TIN is shared with keeps its
//! own. It views the owner's of the forms that the owner allowed it
//! ([`crate::account::access`]), and never changes them. What it filed for
//! the owner it can hand over whole ([`super::hand_over`]).

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::covers;
use crate::account::oauth::Bearer;
use crate::account::profile_forms;
use crate::account::year_facts;
use crate::base::config::{Config, ReturnsOnline};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::firm_drafts;
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::sender::identity::ReturnKey;

/// The largest saved return, as JSON. The largest filled one the app has
/// made is 20 KB, 87 KB with the file it sent.
pub const MAX_BYTES: usize = 512 * 1024;
/// The body of a save: the return, however its JSON is spaced and escaped,
/// and what names it. [`MAX_BYTES`] is counted without that.
pub const BODY_LIMIT: usize = 2 * MAX_BYTES;
/// The returns kept for one TIN of an account.
const PER_TIN: i64 = 2_000;
/// One page of the list.
const PAGE: i64 = 200;
/// How long a change waits for the account's others, and how often it asks.
const TURN_WAIT: Duration = Duration::from_secs(5);
const TURN_RETRY: Duration = Duration::from_millis(100);

/// The rows for one TIN, marks of deleted returns too.
const ROWS_PER_TIN: i64 = 3 * PER_TIN;
/// What one account may keep, all TINs together.
pub const MAX_ACCOUNT_BYTES: i64 = 256 * 1024 * 1024;

/// What the app may send of a return's own record.
const RECORD_FIELDS: [&str; 10] = [
    "created_at",
    "updated_at",
    "filing_generation",
    "profile_edits",
    "profile_baseline",
    "kept",
    "auto_stops",
    "trigger_date_entered",
    "trigger_parts_typed",
    "trigger_date_model",
];

/// What it may send of a filed return's send.
const FILED_FIELDS: [&str; 4] = ["submitted_at", "confirmed_at", "submission_filename", "submitted_payload"];

/// Beside them, the person's own mark that the tax was paid:
/// `{"paid": bool, "changed_at": "…"}`. It proves no payment.
const PAID: &str = "paid";

/// Names that never stand among a form's boxes: they only mean something on
/// the device that wrote them, and a queue's state that came with a return
/// could send it from a second device.
const DEVICE_FIELDS: [&str; 24] = [
    "submitted_dry_run",
    "submitted_via_relay",
    "confirmation_owner_only",
    "confirmation_owner_unknown",
    "relay_receipt",
    "relay_ticket_jti",
    "relay_pending",
    "restored_send_hold",
    "receipt_id",
    "queued_submission_fingerprint",
    "queue_authorization",
    "submission_claim_token",
    "submission_claimed_at",
    "submission_claim_lease_until",
    "submission_put_started_at",
    "submission_attempts",
    "submission_error",
    "last_error",
    "next_retry_at",
    "payment_receipt_path",
    "effective_profile_version_id",
    "profile_snapshot_stale",
    "profile_snapshot_stale_reason",
    "profile_resolution_error",
];

pub(super) fn refuse(status: StatusCode, code: &'static str, message: &str, fields: Map<String, Value>) -> ApiError {
    ApiError::WithFields { status, code, message: message.to_owned(), fields }
}

pub(super) fn conflict(current: Option<Value>) -> ApiError {
    refuse(
        StatusCode::CONFLICT,
        "version_conflict",
        "This return changed on another device. Read it again before saving.",
        Map::from_iter([("current".to_owned(), json!(current))]),
    )
}

fn too_large() -> ApiError {
    refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        "return_too_large",
        "This return is too large to keep online.",
        Map::from_iter([("limit".to_owned(), json!(MAX_BYTES))]),
    )
}

/// The body of a call that carries a return: one past [`BODY_LIMIT`] gets
/// the same answer as a return past [`MAX_BYTES`].
pub(super) fn body_of(body: Result<Bytes, BytesRejection>) -> Result<Bytes, ApiError> {
    body.map_err(|refused| match refused.status() {
        StatusCode::PAYLOAD_TOO_LARGE => too_large(),
        _ => ApiError::bad_request("bad_request", "The request did not arrive whole."),
    })
}

/// Whether returns are kept online for the account: `RETURNS_ONLINE` and,
/// where that is on, its cover.
pub async fn kept_for(state: &AppState, account_id: Uuid) -> sqlx::Result<bool> {
    kept(&state.db, &state.config, account_id).await
}

/// [`kept_for`] for who holds a connection already.
pub(super) async fn kept(db: impl PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    match config.returns_online {
        ReturnsOnline::Off => Ok(false),
        ReturnsOnline::Test => {
            // Not a practice account, whose code store reviewers use.
            sqlx::query_scalar("SELECT test_account AND fixed_code_hash IS NULL FROM accounts WHERE id = $1")
                .bind(account_id)
                .fetch_one(db)
                .await
        }
        ReturnsOnline::On => covers::covered(db, config, account_id).await,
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

pub(super) async fn check_read(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    check(state, bearer).await?;
    state.profile_limits.returns.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// [`check_read`] for what is kept in the reader's own account. Where returns
/// are on but the account's cover ended, what is stored can still be read,
/// until the person deletes it. Whether the account is covered.
pub(super) async fn check_own_read(state: &AppState, bearer: &Bearer) -> Result<bool, ApiError> {
    let covered = kept_for(state, bearer.account.id).await?;
    if covered || state.config.returns_online != ReturnsOnline::On || stored(&state.db, bearer.account.id).await? == 0 {
        check_read(state, bearer).await?;
        return Ok(covered);
    }
    bearer.require_app()?;
    state.profile_limits.returns.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    Ok(false)
}

/// How many returns are kept in the account, the drafts of others too. The
/// marks of deleted ones do not count.
pub async fn stored(db: &PgPool, account_id: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM saved_returns WHERE account_id = $1 AND deleted_at IS NULL)
              + (SELECT count(*) FROM firm_drafts WHERE account_id = $1 AND removed_at IS NULL)",
    )
    .bind(account_id)
    .fetch_one(db)
    .await
}

async fn check_write(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    check(state, bearer).await?;
    // The account's sign-ins together. Deletes count for themselves: what a
    // first upload used up never holds one back.
    let limit = &state.profile_limits.return_saves;
    limit.check(bearer.account.id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// One change of an account's returns at a time, saves and deletes alike,
/// until the transaction ends: what a save read of them holds until it
/// writes, so it never brings back what a delete took meanwhile. Whoever
/// waits holds no connection of the pool, so the changes of one account
/// never keep the others waiting; after [`TURN_WAIT`] it is `503 busy`.
pub(crate) async fn turn(
    db: &PgPool,
    account_id: Uuid,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApiError> {
    let end = tokio::time::Instant::now() + TURN_WAIT;
    loop {
        let mut tx = db.begin().await?;
        let mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 37))")
            .bind(account_id.to_string())
            .fetch_one(&mut *tx)
            .await?;
        if mine {
            return Ok(tx);
        }
        tx.rollback().await?;
        if tokio::time::Instant::now() >= end {
            return Err(ApiError::Client {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "busy",
                message: "Other changes of this account are still being saved. Try again in a few seconds.",
            });
        }
        tokio::time::sleep(TURN_RETRY).await;
    }
}

/// Whether the person keeps returns online now: what they chose, and before
/// that `RETURNS_ONLINE_START`.
pub async fn turned_on(db: impl sqlx::PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT coalesce(returns_online, $2) FROM accounts WHERE id = $1")
        .bind(account_id)
        .bind(config.returns_online_start)
        .fetch_one(db)
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    on: bool,
    /// The person's word on the tax facts of each year, which the app names beside the
    /// question. None of an app that did not.
    facts: Option<bool>,
}

/// `PUT /api/returns`: the person starts keeping returns online, or stops
/// and leaves what is stored. No device saves one before this said so. Who
/// stops shows them to nobody either until a new start. The forms and tax facts of the
/// years are not left without the word on them, unless sharing by form keeps them.
pub async fn choose(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    let asked: Choice = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with on, true or false."))?;
    if asked.on {
        check(&state, &bearer).await?;
    } else {
        // Stopping works while returns are off too.
        bearer.require_app()?;
    }
    let by_form = access::offered(&state, bearer.account.id).await?;
    let mut tx = turn(&state.db, bearer.account.id).await?;
    // Who stops takes that word back too.
    sqlx::query(
        "UPDATE accounts SET returns_online = $2, year_facts_online = $2 AND coalesce($3, year_facts_online) WHERE id = $1",
    )
    .bind(bearer.account.id)
    .bind(asked.on)
    .bind(asked.facts)
    .execute(&mut *tx)
    .await?;
    if !by_form {
        profile_forms::drop_unkept(&mut *tx, bearer.account.id).await?;
    }
    year_facts::drop_unkept(&mut *tx, Some(bearer.account.id)).await?;
    tx.commit().await?;
    Ok(no_store_json(json!({ "on": asked.on })))
}

/// The key returns are sealed with: made from the document key, so that
/// neither opens what the other sealed.
pub(super) fn sealing_key(config: &Config) -> [u8; 32] {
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
    handed_over: bool,
    deleted: bool,
    /// Its content went because the person stopped keeping returns online,
    /// not because the return was deleted.
    stopped: bool,
    changed_at: OffsetDateTime,
}

impl Saved {
    fn json(&self) -> Value {
        if self.deleted {
            return json!({ "id": self.id, "deleted": true, "stopped": self.stopped, "version": self.version,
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
            "handed_over": self.handed_over,
            "changed_at": self.changed_at.unix_timestamp(),
        })
    }
}

/// The saved returns `s` of the account `$1`, each with its live row of the
/// TIN; those of a TIN that is no longer on the account are left out.
fn saved_sql(columns: &str) -> String {
    format!(
        "SELECT s.id, c.id AS profile_id, s.form_type, s.period, s.state, s.version, s.size_bytes, s.handed_over,
                s.deleted_at IS NOT NULL AS deleted, s.stopped,
                s.changed_at{columns}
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

/// Where the reader was, and what decided which returns it could see then.
pub(crate) fn parse_since(query: &Since) -> Result<(Option<cursor::Cursor>, &str), ApiError> {
    let Some(raw) = &query.since else { return Ok((None, "")) };
    let (place, seen) = cursor::decode_with(raw)
        .ok_or(ApiError::bad_request("bad_request", "This page marker is not one Buwiz gave."))?;
    Ok((Some(place), seen))
}

/// A page of the rows read, one more than fits when there is more.
fn page(mut saved: Vec<Saved>, since: Option<cursor::Cursor>, sight: &str) -> Value {
    let more = saved.len() as i64 > PAGE;
    saved.truncate(PAGE as usize);
    let last = saved.last().map(|saved| (saved.changed_at, saved.id));
    let next = cursor::encode_with(cursor::next(last, since, more, OffsetDateTime::now_utc()), sight);
    let returns: Vec<Value> = saved.iter().map(Saved::json).collect();
    json!({ "returns": returns, "next": next, "more": more })
}

/// The live TINs of the account, as a short text that changes with them: the
/// returns of a TIN that is added again come back unchanged
/// ([`cursor::encode_with`]).
async fn sight(db: &PgPool, account_id: Uuid) -> sqlx::Result<String> {
    sqlx::query_scalar(&format!(
        "SELECT left(md5(coalesce(string_agg(c.id::text, ' ' ORDER BY c.id), '')), 12)
         FROM tin_claims c WHERE c.account_id = $1 AND c.{}",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .fetch_one(db)
    .await
}

/// `GET /api/returns`: what changed after `since`, without the content; from
/// the start again once the account's TINs changed.
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let covered = check_own_read(&state, &bearer).await?;
    let (place, seen) = parse_since(&query)?;
    let sight = sight(&state.db, bearer.account.id).await?;
    let since = place.filter(|_| seen == sight);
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
    let mut answer = page(saved, since, &sight);
    answer["on"] = json!(covered && turned_on(&state.db, &state.config, bearer.account.id).await?);
    if let Some(facts) = year_facts::said(&state, bearer.account.id).await? {
        answer["facts"] = json!(facts);
    }
    if !covered {
        answer["can_start"] = json!(false);
    }
    Ok(no_store_json(answer))
}

/// `GET /api/returns/{id}`: one return with its content.
pub async fn show(State(state): State<AppState>, Path(id): Path<Uuid>, bearer: Bearer) -> Result<Response, ApiError> {
    check_own_read(&state, &bearer).await?;
    let found = open(&state.db, &state.config, bearer.account.id, id).await?.ok_or_else(ApiError::not_found)?;
    Ok(no_store_json(json!({ "return": found })))
}

/// What the owner of the TIN of the reader's own row lets the reader view,
/// while the share lives: the owner's account and the forms, none for all.
/// The same `404` for a row that is not the reader's, one that is not
/// shared, one shared without a form or as the whole TIN, whose owner was
/// never asked about viewing, and one whose owner keeps none online.
async fn shown_to(state: &AppState, reader: Uuid, profile_id: Uuid) -> Result<(Uuid, Option<Vec<String>>), ApiError> {
    let shown: Option<(Uuid, String, Vec<String>)> = sqlx::query_as(&format!(
        "SELECT oc.account_id, g.access,
                ARRAY(SELECT gf.form_family FROM grant_forms gf WHERE gf.grant_id = g.id ORDER BY 1)
         FROM claim_grants g
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = $1 AND gc.{live}
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         WHERE g.grantee_claim_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL
         ORDER BY g.created_at DESC LIMIT 1",
        live = gate::LIVE_SQL
    ))
    .bind(reader)
    .bind(profile_id)
    .fetch_optional(&state.db)
    .await?;
    let (owner, access, forms) = shown.ok_or_else(ApiError::not_found)?;
    let forms = (access != "managed").then_some(forms);
    if forms.as_ref().is_some_and(Vec::is_empty)
        || !kept_for(state, owner).await?
        || !turned_on(&state.db, &state.config, owner).await?
    {
        return Err(ApiError::not_found());
    }
    Ok((owner, forms))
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
    let (place, seen) = parse_since(&query)?;
    let (owner, forms) = shown_to(&state, bearer.account.id, profile_id).await?;
    // Returns of a form that the owner adds come into sight unchanged.
    let sight = crypto::hex(&crypto::sha256(format!("{owner} {forms:?}").as_bytes())[..6]);
    let since = place.filter(|_| seen == sight);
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
    Ok(no_store_json(page(saved, since, &sight)))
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
    content: Value,
}

/// The return as the app sends it. The three parts are all there is.
#[derive(Deserialize)]
struct Content {
    record: Map<String, Value>,
    filed: Option<Map<String, Value>>,
    form: Map<String, Value>,
    #[serde(flatten)]
    more: Map<String, Value>,
}

/// The first field of a return that is not one the server keeps: anything
/// but the named ones beside the form, and a device's own ones anywhere.
fn device_field(content: &Content, state: &str) -> Option<String> {
    let beside = |part: &str, fields: &Map<String, Value>, known: &[&str]| {
        fields.keys().find(|name| !known.contains(&name.as_str())).map(|name| format!("{part}{name}"))
    };
    if content.filed.is_some() && state != "filed" {
        return Some("filed".to_owned());
    }
    let inside = |part: &str, fields: &Map<String, Value>| {
        fields.iter().find_map(|(name, value)| device_name(name, value)).map(|name| format!("{part}{name}"))
    };
    beside("", &content.more, &[])
        .or_else(|| beside("record.", &content.record, &RECORD_FIELDS))
        .or_else(|| inside("record.", &content.record))
        .or_else(|| {
            let filed = content.filed.as_ref()?;
            beside("filed.", filed, &[&FILED_FIELDS[..], &[PAID]].concat()).or_else(|| inside("filed.", filed))
        })
        .or_else(|| {
            // The parts that have a place of their own, and the row's.
            let own = ["id", "status"].iter().chain(&FILED_FIELDS).find(|name| content.form.contains_key(**name));
            own.copied()
                .or_else(|| content.form.iter().find_map(|(name, value)| device_name(name, value)))
                .map(|name| format!("form.{name}"))
        })
}

/// A device's own name, at `name` or anywhere in its value.
fn device_name(name: &str, value: &Value) -> Option<&'static str> {
    DEVICE_FIELDS.into_iter().find(|field| *field == name).or_else(|| match value {
        Value::Object(fields) => fields.iter().find_map(|(name, value)| device_name(name, value)),
        Value::Array(items) => items.iter().find_map(|item| device_name("", item)),
        _ => None,
    })
}

/// Whether a mark is one: the answer, when it was given, and nothing else.
fn is_paid_mark(mark: &Value) -> bool {
    mark.as_object().is_some_and(|mark| {
        mark.len() == 2
            && mark.get(PAID).is_some_and(Value::is_boolean)
            && mark.get("changed_at").and_then(Value::as_str).is_some_and(|at| (1..=40).contains(&at.len()))
    })
}

/// The content as it is stored, once nothing in it has to stay on a device.
pub(super) fn checked(content: &Value, state: &str) -> Result<Vec<u8>, ApiError> {
    let parts = Content::deserialize(content).map_err(|_| {
        ApiError::bad_request("bad_request", "content must hold record and form, and filed once filed.")
    })?;
    if let Some(field) = device_field(&parts, state) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "device_field",
            "This part of a return stays on its device.",
            Map::from_iter([("field".to_owned(), json!(field))]),
        ));
    }
    if !parts.filed.as_ref().and_then(|filed| filed.get(PAID)).is_none_or(is_paid_mark) {
        return Err(ApiError::bad_request("bad_paid", "filed.paid must hold paid, true or false, and changed_at."));
    }
    let content = serde_json::to_vec(content).map_err(anyhow::Error::from)?;
    if content.len() > MAX_BYTES {
        return Err(too_large());
    }
    Ok(content)
}

/// Which end of what an account keeps this return would pass, if one.
pub(super) enum Full {
    Returns,
    Bytes,
}

pub(super) async fn full(
    db: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    (tin_root, branch_code): (&str, &str),
    id: Uuid,
    size: usize,
) -> sqlx::Result<Option<Full>> {
    let (kept, rows, bytes): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE deleted_at IS NULL AND tin_root = $2 AND branch_code = $3),
                count(*) FILTER (WHERE tin_root = $2 AND branch_code = $3),
                coalesce(sum(size_bytes), 0)::bigint
         FROM saved_returns WHERE account_id = $1 AND id <> $4",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .bind(id)
    .fetch_one(db)
    .await?;
    Ok(if kept >= PER_TIN || rows >= ROWS_PER_TIN {
        Some(Full::Returns)
    } else if bytes + size as i64 > MAX_ACCOUNT_BYTES {
        Some(Full::Bytes)
    } else {
        None
    })
}

/// [`full`] for a return of any size, over the returns `k` of the account
/// that has the TIN `o`.
pub(super) fn no_room_sql() -> String {
    let of_tin = "k.tin_root = o.tin_root AND k.branch_code = o.branch_code";
    format!(
        "count(*) FILTER (WHERE k.deleted_at IS NULL AND {of_tin}) >= {PER_TIN}
         OR count(*) FILTER (WHERE {of_tin}) >= {ROWS_PER_TIN}
         OR sum(k.size_bytes) > {}",
        MAX_ACCOUNT_BYTES - MAX_BYTES as i64
    )
}

/// One version of a return, to be sealed and stored.
pub(super) struct Version<'a> {
    pub account_id: Uuid,
    pub id: Uuid,
    pub version: i32,
    pub tin_root: &'a str,
    pub branch_code: &'a str,
    pub form: &'a str,
    pub period: &'a str,
    pub family: &'a str,
    pub period_key: &'a str,
    pub state: &'a str,
    pub content: &'a [u8],
    pub written_by: Uuid,
    /// Whether another account hands it over; it stays what the first
    /// version said.
    pub handed_over: bool,
}

/// Stores it over the version before, if there is one. The caller holds the
/// account's [`turn`] and has compared the versions.
pub(super) async fn write(db: impl sqlx::PgExecutor<'_>, config: &Config, new: &Version<'_>) -> anyhow::Result<()> {
    let context = context(new.account_id, new.id, new.version);
    let (nonce, ciphertext) = crypto::seal(&sealing_key(config), &context, new.content)?;
    sqlx::query(
        "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family, period_key,
             state, version, size_bytes, nonce, ciphertext, written_by, handed_over)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (account_id, id) DO UPDATE SET tin_root = $3, branch_code = $4, form_type = $5, period = $6,
             form_family = $7, period_key = $8, state = $9, version = $10, size_bytes = $11, nonce = $12,
             ciphertext = $13, written_by = $14, deleted_at = NULL, stopped = false,
             changed_at = clock_timestamp()",
    )
    .bind(new.account_id)
    .bind(new.id)
    .bind(new.tin_root)
    .bind(new.branch_code)
    .bind(new.form)
    .bind(new.period)
    .bind(new.family)
    .bind(new.period_key)
    .bind(new.state)
    .bind(new.version)
    .bind(i32::try_from(new.content.len())?)
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(new.written_by)
    .bind(new.handed_over)
    .execute(db)
    .await?;
    Ok(())
}

/// The form's code and the period as the app may name them. Drafts and
/// certificates too, so no form's own spelling is asked for.
pub(super) fn names_return(form: &str, period: &str) -> bool {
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
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    check_write(&state, &bearer).await?;
    let body = body_of(body)?;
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
    let content = checked(&asked.content, &asked.state)?;
    let account_id = bearer.account.id;
    let mut tx = turn(&state.db, account_id).await?;
    if !turned_on(&mut *tx, &state.config, account_id).await? {
        return Err(ApiError::forbidden("returns_not_on", "Returns are kept online once you turn that on."));
    }
    let tin: Option<(String, String, bool)> = sqlx::query_as(&format!(
        "SELECT c.tin_root, c.branch_code, c.status = 'approved' OR EXISTS (
                    SELECT 1 FROM claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id
                    WHERE g.grantee_claim_id = c.id AND g.revoked_at IS NULL AND g.left_at IS NULL
                      AND oc.status = 'approved')
                OR EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = c.id AND m.ended_at IS NULL)
         FROM tin_claims c WHERE c.id = $1 AND c.account_id = $2 AND c.{}",
        gate::LIVE_SQL
    ))
    .bind(asked.tax_profile_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((tin_root, branch_code, active)) = tin else { return Err(ApiError::not_found()) };
    if !active {
        return Err(ApiError::forbidden("tin_not_verified", "Returns are kept online once their TIN is verified."));
    }
    #[derive(sqlx::FromRow)]
    struct Stored {
        version: i32,
        tin_root: String,
        branch_code: String,
        form_family: String,
    }
    let stored: Option<Stored> = sqlx::query_as(
        "SELECT version, tin_root, branch_code, form_family FROM saved_returns WHERE account_id = $1 AND id = $2",
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let family = ReturnKey::family_of(&asked.form);
    // One moved to another TIN or form would vanish from a list read by
    // them, without a mark; a deleted one's mark too.
    if let Some(stored) = &stored
        && (stored.tin_root != tin_root || stored.branch_code != branch_code || stored.form_family != family)
    {
        return Err(ApiError::conflict(
            "another_return",
            "A saved return keeps its TIN and form; save this one as new.",
        ));
    }
    // A version of a return that is not here any more: its mark is gone too,
    // or its TIN was away for 30 days. The device may hold the only copy.
    if stored.is_none() && asked.version > 0 {
        return Err(ApiError::conflict(
            "not_stored",
            "This return is not kept online any more. Save it as new, with version 0, to keep it.",
        ));
    }
    if stored.as_ref().map_or(0, |stored| stored.version) != asked.version {
        return Err(conflict(open(&mut *tx, &state.config, account_id, id).await?));
    }
    match full(&mut *tx, account_id, (&tin_root, &branch_code), id, content.len()).await? {
        Some(Full::Returns) => {
            return Err(ApiError::conflict("too_many_returns", "This TIN has as many returns as Buwiz keeps online."));
        }
        Some(Full::Bytes) => {
            return Err(ApiError::conflict("storage_full", "This account keeps as much online as Buwiz allows."));
        }
        None => {}
    }

    let period_key = ReturnKey::of(&asked.form, &asked.period).map_or_else(|| asked.period.clone(), |key| key.period);
    let new = Version {
        account_id,
        id,
        version: asked.version + 1,
        tin_root: &tin_root,
        branch_code: &branch_code,
        form: &asked.form,
        period: &asked.period,
        family,
        period_key: &period_key,
        state: &asked.state,
        content: &content,
        written_by: bearer.grant_id,
        handed_over: false,
    };
    write(&mut *tx, &state.config, &new).await?;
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
    .bind(family)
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
pub struct Read {
    pub(super) version: i32,
}

/// `DELETE /api/returns/{id}?version=`: drops the content at once and leaves
/// the mark. Deleting a deleted return again is done already; one whose
/// content went when the person stopped is deleted for every device by it.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(read): Query<Read>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    // Deleting works while returns are off too: it only ever takes away.
    bearer.require_app()?;
    let limit = &state.profile_limits.return_deletes;
    limit.check(bearer.account.id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let account_id = bearer.account.id;
    let mut tx = turn(&state.db, account_id).await?;
    let stored: Option<(i32, bool, bool)> = sqlx::query_as(
        "SELECT version, deleted_at IS NOT NULL, stopped FROM saved_returns WHERE account_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let version = match stored {
        None => return Err(ApiError::not_found()),
        Some((version, true, false)) => version,
        Some((version, false, _)) if version != read.version => {
            return Err(conflict(open(&mut *tx, &state.config, account_id, id).await?));
        }
        Some((version, ..)) => {
            sqlx::query(
                "UPDATE saved_returns SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
                     deleted_at = now(), stopped = false, written_by = $3, changed_at = clock_timestamp()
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
    Ok(no_store_json(json!({ "return": { "id": id, "deleted": true, "stopped": false, "version": version } })))
}

/// `DELETE /api/returns`: the person stops keeping returns online and has
/// all of them deleted here. Marks stay and say so: the devices keep their
/// copies. No device saves another until [`choose`] turns it on again. It has no limit: whoever takes the
/// returns back can do so at once.
pub async fn delete_all(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let deleted = drop_all(&state, bearer.account.id, bearer.grant_id).await?;
    Ok(no_store_json(json!({ "deleted": deleted })))
}

/// [`delete_all`], here or on My TINs, by the sign-in `by`. The forms and tax facts of the
/// years came with the same yes, so they go too, unless sharing by form keeps them.
pub async fn drop_all(state: &AppState, account_id: Uuid, by: Uuid) -> Result<u64, ApiError> {
    let by_form = access::offered(state, account_id).await?;
    let mut tx = turn(&state.db, account_id).await?;
    sqlx::query("UPDATE accounts SET returns_online = false, year_facts_online = false WHERE id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    let deleted = sqlx::query(
        "UPDATE saved_returns SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
             deleted_at = now(), stopped = true, written_by = $2, changed_at = clock_timestamp()
         WHERE account_id = $1 AND deleted_at IS NULL",
    )
    .bind(account_id)
    .bind(by)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    firm_drafts::remove_all(&mut tx, account_id).await?;
    if !by_form {
        profile_forms::drop_unkept(&mut *tx, account_id).await?;
    }
    year_facts::drop_unkept(&mut *tx, Some(account_id)).await?;
    tx.commit().await?;
    tracing::info!(account = %account_id, deleted, "the returns kept online were deleted");
    Ok(deleted)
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
    fn only_the_named_fields_and_the_forms_boxes_are_kept() {
        let field = |content: Value, state: &str| device_field(&Content::deserialize(content).unwrap(), state);
        let plain = json!({ "record": { "created_at": 1, "kept": {} }, "form": { "tin": "1", "rows": [{ "id": 1 }] } });
        assert_eq!(field(plain, "draft"), None);
        let filed = json!({ "record": {}, "filed": { "submitted_at": 1, "submitted_payload": "x" }, "form": {} });
        assert_eq!(field(filed.clone(), "filed"), None);
        for state in ["draft", "queued"] {
            assert_eq!(field(filed.clone(), state).as_deref(), Some("filed"));
        }
        for (content, named) in [
            (json!({ "record": {}, "form": {}, "queue": {} }), "queue"),
            (json!({ "record": { "status": "queued" }, "form": {} }), "record.status"),
            (json!({ "record": { "kept": { "relay_pending": 1 } }, "form": {} }), "record.relay_pending"),
            (json!({ "record": {}, "filed": { "submitted_at": { "receipt_id": 1 } }, "form": {} }), "filed.receipt_id"),
            (json!({ "record": {}, "form": { "submitted_at": 1 } }), "form.submitted_at"),
            (json!({ "record": {}, "filed": { "relay_receipt": null }, "form": {} }), "filed.relay_receipt"),
            (json!({ "record": {}, "form": { "id": 4 } }), "form.id"),
            (json!({ "record": {}, "form": { "relay_pending": false } }), "form.relay_pending"),
            (
                json!({ "record": {}, "form": { "rows": [{ "payment_receipt_path": "" }] } }),
                "form.payment_receipt_path",
            ),
        ] {
            assert_eq!(field(content, "filed").as_deref(), Some(named));
        }
    }

    #[test]
    fn a_sealed_return_opens_as_itself_alone() {
        let key = [7; 32];
        let (account, id) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (nonce, sealed) = crypto::seal(&key, &context(account, id, 3), b"{}").unwrap();
        assert!(crypto::open(&key, &context(account, id, 3), &nonce, &sealed).is_ok());
        for other in [context(id, id, 3), context(account, account, 3), context(account, id, 4)] {
            assert!(crypto::open(&key, &other, &nonce, &sealed).is_err());
        }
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
