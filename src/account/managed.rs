//! A managed share (relay-protocol.md, section 10): the other account writes
//! the owner's tax profile without asking, by the rules of the owner's own
//! write, and every change is told to the owner, with the value before it.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header::CACHE_CONTROL};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::oauth::Bearer;
use crate::account::profile_details::OwnerDetails;
use crate::account::profile_forms;
use crate::account::sharing::{OwnRow, own_row};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;

/// One page of the changes.
const PAGE: i64 = 200;

/// One detail or one form of a year, before and after.
struct Change {
    field: Option<&'static str>,
    form: Option<(String, i32)>,
    values: Values,
}

/// What is sealed of one.
#[derive(Serialize, Deserialize)]
struct Values {
    was: Value,
    now: Value,
}

fn context(id: Uuid) -> Vec<u8> {
    format!("profile-change/{id}").into_bytes()
}

/// The live share of the caller's own row `profile_id`: its id, the owner's
/// row, and whether it is managed. `lock` ends the statement.
async fn share(
    tx: &mut PgConnection,
    firm: Uuid,
    profile_id: Uuid,
    lock: &str,
) -> Result<(Uuid, Uuid, bool), ApiError> {
    sqlx::query_as(&format!(
        "SELECT g.id, oc.id, g.access = 'managed' FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.{}
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         WHERE gc.id = $1 AND gc.account_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL {lock}",
        gate::LIVE_SQL
    ))
    .bind(profile_id)
    .bind(firm)
    .fetch_optional(tx)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// The owner's profile held for a write by the caller, and the share that
/// allows it, held too. The owner's row comes first, as in the owner's own
/// changes of a share, so neither waits for the other.
async fn hold(
    tx: &mut PgConnection,
    key: &[u8; 32],
    firm: Uuid,
    profile_id: Uuid,
) -> Result<(Uuid, OwnerDetails), ApiError> {
    let (_, owner_claim_id, _) = share(&mut *tx, firm, profile_id, "").await?;
    let details = OwnerDetails::hold(&mut *tx, key, owner_claim_id).await?;
    let (grant_id, owner, managed) = share(tx, firm, profile_id, "FOR SHARE OF g").await?;
    if owner != owner_claim_id {
        return Err(ApiError::not_found());
    }
    if !managed {
        return Err(ApiError::forbidden(
            "not_managed",
            "The owner of this TIN answers changes of its tax profile. Suggest them instead.",
        ));
    }
    Ok((grant_id, details))
}

async fn tell(
    tx: &mut PgConnection,
    key: &[u8; 32],
    grant_id: Uuid,
    (account_id, tin_root, branch_code): (Uuid, &str, &str),
    changes: Vec<Change>,
) -> Result<(), ApiError> {
    for change in changes {
        let id = Uuid::new_v4();
        let values = serde_json::to_vec(&change.values).map_err(anyhow::Error::from)?;
        let (nonce, ciphertext) = crypto::seal(key, &context(id), &values)?;
        let (form, year) = change.form.unzip();
        sqlx::query(
            "INSERT INTO profile_changes (id, account_id, tin_root, branch_code, grant_id, field, form_family, year,
                 nonce, ciphertext)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(account_id)
        .bind(tin_root)
        .bind(branch_code)
        .bind(grant_id)
        .bind(change.field)
        .bind(form)
        .bind(year)
        .bind(&nonce)
        .bind(&ciphertext)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

fn no_store(answer: Value) -> Response {
    ([(CACHE_CONTROL, "no-store")], Json(answer)).into_response()
}

/// `PUT /api/tax-profiles/{id}/owner-details`: replaces the owner's details at
/// the version the caller read. What changes nothing makes no new version.
pub async fn put_details(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    access::check_offered(&state, bearer.account.id).await?;
    let key = &state.config.document_key;
    let mut tx = state.db.begin().await?;
    let (grant_id, mut details) = hold(&mut tx, key, bearer.account.id, profile_id).await?;
    let fields = details.put(&body)?;
    let changes: Vec<Change> = details
        .changes(&fields)
        .into_iter()
        .map(|(field, was, now)| Change { field: Some(field), form: None, values: Values { was, now } })
        .collect();
    if !changes.is_empty() {
        tell(&mut tx, key, grant_id, details.key(), changes).await?;
        details.write(&mut tx, key, fields, bearer.grant_id).await?;
        tx.commit().await?;
    }
    Ok(no_store(details.shared_json()))
}

/// `PUT /api/tax-profiles/{id}/owner-forms`: the same for the forms by year.
pub async fn put_forms(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let (version, years) = profile_forms::put_body(&body)?;
    access::check_offered(&state, bearer.account.id).await?;
    let key = &state.config.document_key;
    let mut tx = state.db.begin().await?;
    let (grant_id, details) = hold(&mut tx, key, bearer.account.id, profile_id).await?;
    let owner = details.key();
    let stored = profile_forms::read(&mut *tx, owner.0, owner.1, owner.2).await?;
    if stored.as_ref().map_or(0, |stored| stored.version) != version {
        return Err(profile_forms::version_conflict(stored.as_ref()));
    }
    let before = stored.as_ref().map(|stored| profile_forms::picks(&stored.years)).unwrap_or_default();
    let after = profile_forms::picks(&years);
    let changes: Vec<Change> = before
        .symmetric_difference(&after)
        .map(|(year, form)| {
            let now = after.contains(&(*year, form.clone()));
            Change {
                field: None,
                form: Some((form.clone(), *year)),
                values: Values { was: json!(!now), now: json!(now) },
            }
        })
        .collect();
    // A first list says that there are no other forms, also an empty one.
    if changes.is_empty() && stored.is_some() {
        return Ok(no_store(profile_forms::answer(stored.as_ref())));
    }
    let Some(written) = profile_forms::write(&mut *tx, owner, version, &years).await? else {
        let current = profile_forms::read(&mut *tx, owner.0, owner.1, owner.2).await?;
        return Err(profile_forms::version_conflict(current.as_ref()));
    };
    tell(&mut tx, key, grant_id, owner, changes).await?;
    tx.commit().await?;
    Ok(no_store(profile_forms::answer(Some(&written))))
}

/// The caller's own active TIN, whose changes it reads.
async fn owned(state: &AppState, bearer: &Bearer, profile_id: Uuid) -> Result<OwnRow, ApiError> {
    let row = own_row(&state.db, bearer.account.id, profile_id).await?;
    if row.status == "approved" { Ok(row) } else { Err(ApiError::not_found()) }
}

#[derive(Deserialize)]
pub struct Before {
    before: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Told {
    id: Uuid,
    grant_id: Option<Uuid>,
    field: Option<String>,
    form_family: Option<String>,
    year: Option<i32>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    changed_at: OffsetDateTime,
    read: bool,
    email: Option<String>,
    firm_name: Option<String>,
}

impl Told {
    fn json(&self, key: &[u8; 32]) -> anyhow::Result<Value> {
        let values: Values =
            serde_json::from_slice(&crypto::open(key, &context(self.id), &self.nonce, &self.ciphertext)?)?;
        let mut answer = json!({
            "id": self.id,
            "by": { "grant_id": self.grant_id, "email": self.email },
            "at": self.changed_at.unix_timestamp(),
            "was": values.was,
            "now": values.now,
            "read": self.read,
        });
        if let Some(name) = &self.firm_name {
            answer["by"]["name"] = json!(name);
        }
        if let Some(field) = &self.field {
            answer["field"] = json!(field);
        }
        if let (Some(form), Some(year)) = (&self.form_family, self.year) {
            answer["form"] = json!(form);
            answer["year"] = json!(year);
        }
        Ok(answer)
    }
}

/// `GET /api/tax-profiles/{id}/changes`: what others changed in the caller's
/// own tax profile, the newest first; after `before` the older ones.
pub async fn changes(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    Query(query): Query<Before>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row = owned(&state, &bearer, profile_id).await?;
    let mut told: Vec<Told> = sqlx::query_as(
        "SELECT p.id, p.grant_id, p.field, p.form_family, p.year, p.nonce, p.ciphertext, p.changed_at,
                p.read_at IS NOT NULL AS read, fa.email, fa.firm_name
         FROM profile_changes p
         LEFT JOIN claim_grants g ON g.id = p.grant_id
         LEFT JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         LEFT JOIN accounts fa ON fa.id = gc.account_id
         WHERE p.account_id = $1 AND p.tin_root = $2 AND p.branch_code = $3
           AND ($4::uuid IS NULL OR p.seq < (SELECT b.seq FROM profile_changes b WHERE b.id = $4 AND b.account_id = $1))
         ORDER BY p.seq DESC LIMIT $5",
    )
    .bind(bearer.account.id)
    .bind(&row.tin_root)
    .bind(&row.branch_code)
    .bind(query.before)
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    let more = told.len() as i64 > PAGE;
    told.truncate(PAGE as usize);
    let changes: Vec<Value> =
        told.iter().map(|told| told.json(&state.config.document_key)).collect::<anyhow::Result<_>>()?;
    Ok(no_store(json!({ "changes": changes, "more": more })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadUntil {
    until: Uuid,
}

/// `POST /api/tax-profiles/{id}/changes/read`: the owner has read this change
/// and all before it.
pub async fn read(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let asked: ReadUntil = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send until, the id of a change."))?;
    let row = owned(&state, &bearer, profile_id).await?;
    let until: Option<i64> = sqlx::query_scalar(
        "SELECT seq FROM profile_changes WHERE id = $1 AND account_id = $2 AND tin_root = $3 AND branch_code = $4",
    )
    .bind(asked.until)
    .bind(bearer.account.id)
    .bind(&row.tin_root)
    .bind(&row.branch_code)
    .fetch_optional(&state.db)
    .await?;
    sqlx::query(
        "UPDATE profile_changes SET read_at = now()
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND seq <= $4 AND read_at IS NULL",
    )
    .bind(bearer.account.id)
    .bind(&row.tin_root)
    .bind(&row.branch_code)
    .bind(until.ok_or_else(ApiError::not_found)?)
    .execute(&state.db)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// How many changes of each of these rows of the account it has not read.
pub async fn unread(db: &PgPool, account_id: Uuid, rows: &[Uuid]) -> sqlx::Result<Vec<(Uuid, i64)>> {
    sqlx::query_as(
        "SELECT c.id, count(*) FROM tin_claims c
         JOIN profile_changes p ON p.account_id = c.account_id AND p.tin_root = c.tin_root AND p.branch_code = c.branch_code
         WHERE c.id = ANY($1) AND c.account_id = $2 AND c.status = 'approved' AND p.read_at IS NULL GROUP BY c.id",
    )
    .bind(rows)
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// The hourly upkeep: a change goes 90 days after the owner read it, after a
/// year in any case, and with the TIN.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "DELETE FROM profile_changes p WHERE p.read_at < now() - interval '90 days'
           OR p.changed_at < now() - interval '1 year'
           OR NOT EXISTS (SELECT 1 FROM tin_claims c WHERE c.account_id = p.account_id AND c.tin_root = p.tin_root
                            AND c.branch_code = p.branch_code AND c.{})",
        gate::LIVE_SQL
    ))
    .execute(db)
    .await?;
    Ok(())
}
