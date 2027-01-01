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
use crate::account::rules;
use crate::account::sharing::{OwnRow, own_row};
use crate::account::year_facts::{self, YearFacts};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::firm_drafts::hold_accounts;
use crate::filing::gate;

/// One page of the changes.
const PAGE: i64 = 200;

/// What one change is about: a detail, or a form of a year, the form empty for
/// the year itself where it is listed without one. A fact of a year, or its
/// certificate, is a field with the year.
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
struct About {
    field: Option<String>,
    form_family: Option<String>,
    year: Option<i32>,
}

struct Change {
    about: About,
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

/// The live share of a firm's own row.
#[derive(sqlx::FromRow)]
struct Share {
    grant_id: Uuid,
    owner_claim_id: Uuid,
    owner_id: Uuid,
    managed: bool,
}

/// The share of the row `profile_id` of `firm`. `lock` ends the statement.
async fn share(tx: &mut PgConnection, firm: Uuid, profile_id: Uuid, lock: &str) -> Result<Share, ApiError> {
    sqlx::query_as(&format!(
        "SELECT g.id AS grant_id, oc.id AS owner_claim_id, oc.account_id AS owner_id, g.access = 'managed' AS managed
         FROM claim_grants g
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

/// The share a write goes by, before its transaction begins: both accounts are
/// offered this, since the owner's app must be able to tell what changed.
async fn offered(state: &AppState, firm: Uuid, profile_id: Uuid) -> Result<Share, ApiError> {
    access::check_offered(state, firm).await?;
    rules::check(&state.db, firm).await?;
    let share = share(&mut *state.db.acquire().await?, firm, profile_id, "").await?;
    access::check_offered(state, share.owner_id).await?;
    Ok(share)
}

/// The owner's profile held for a write by `firm`, and the share that allows
/// it, held too. The owner's row comes before the share, as in the owner's own
/// changes of one, and the accounts before both, as in their deletion, so none
/// waits for another in a circle.
async fn hold(
    tx: &mut PgConnection,
    key: &[u8; 32],
    (firm, profile_id): (Uuid, Uuid),
    seen: &Share,
) -> Result<OwnerDetails, ApiError> {
    hold_accounts(&mut *tx, seen.owner_id, firm).await?;
    let details = OwnerDetails::hold(&mut *tx, key, seen.owner_claim_id).await?;
    let now = share(tx, firm, profile_id, "FOR SHARE OF g").await?;
    if now.grant_id != seen.grant_id {
        return Err(ApiError::not_found());
    }
    if !now.managed {
        return Err(ApiError::forbidden(
            "not_managed",
            "The owner of this TIN answers changes of its tax profile. Suggest them instead.",
        ));
    }
    Ok(details)
}

/// Keeps the changes for the owner to read. One about the same as a change of
/// this account that the owner has not read yet takes its place and keeps the
/// value from before both, so what waits is never more than the profile holds.
async fn tell(
    tx: &mut PgConnection,
    key: &[u8; 32],
    (firm, grant_id): (Uuid, Uuid),
    (account_id, tin_root, branch_code): (Uuid, &str, &str),
    changes: Vec<Change>,
) -> Result<(), ApiError> {
    #[derive(sqlx::FromRow)]
    struct Waiting {
        id: Uuid,
        #[sqlx(flatten)]
        about: About,
        nonce: Vec<u8>,
        ciphertext: Vec<u8>,
    }
    let waiting: Vec<Waiting> = sqlx::query_as(
        "SELECT id, field, form_family, year, nonce, ciphertext FROM profile_changes
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND firm_id = $4 AND read_at IS NULL",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .bind(firm)
    .fetch_all(&mut *tx)
    .await?;
    let mut replaced = Vec::new();
    let (mut ids, mut nonces, mut ciphertexts) = (Vec::new(), Vec::new(), Vec::new());
    let (mut fields, mut forms, mut years) = (Vec::new(), Vec::new(), Vec::new());
    for Change { about, mut values } in changes {
        if let Some(earlier) = waiting.iter().find(|earlier| earlier.about == about) {
            let sealed = crypto::open(key, &context(earlier.id), &earlier.nonce, &earlier.ciphertext)?;
            let earlier_values: Values = serde_json::from_slice(&sealed).map_err(anyhow::Error::from)?;
            replaced.push(earlier.id);
            // Put back before the owner read it, and nobody changed it in
            // between: nothing is left to tell.
            if values.was == earlier_values.now && values.now == earlier_values.was {
                continue;
            }
            // What the owner or another wrote since is what this replaces.
            if values.was == earlier_values.now {
                values.was = earlier_values.was;
            }
        }
        let id = Uuid::new_v4();
        let values = serde_json::to_vec(&values).map_err(anyhow::Error::from)?;
        let (nonce, ciphertext) = crypto::seal(key, &context(id), &values)?;
        ids.push(id);
        nonces.push(nonce);
        ciphertexts.push(ciphertext);
        fields.push(about.field);
        forms.push(about.form_family);
        years.push(about.year);
    }
    sqlx::query("DELETE FROM profile_changes WHERE id = ANY($1)").bind(&replaced).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO profile_changes (id, account_id, tin_root, branch_code, firm_id, grant_id, field, form_family, year,
             nonce, ciphertext)
         SELECT t.id, $1, $2, $3, $4, $5, t.field, t.form_family, t.year, t.nonce, t.ciphertext
         FROM unnest($6::uuid[], $7::text[], $8::text[], $9::int[], $10::bytea[], $11::bytea[])
              WITH ORDINALITY AS t (id, field, form_family, year, nonce, ciphertext, place)
         ORDER BY t.place",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .bind(firm)
    .bind(grant_id)
    .bind(&ids)
    .bind(&fields)
    .bind(&forms)
    .bind(&years)
    .bind(&nonces)
    .bind(&ciphertexts)
    .execute(tx)
    .await?;
    Ok(())
}

/// Tells the owner of a year that uses another certificate of registration.
pub(crate) async fn tell_cor(
    tx: &mut PgConnection,
    key: &[u8; 32],
    by: (Uuid, Uuid),
    profile: (Uuid, &str, &str),
    year: i32,
    (was, now): (Value, Value),
) -> Result<(), ApiError> {
    let about = About { field: Some("cor".to_owned()), form_family: None, year: Some(year) };
    tell(tx, key, by, profile, vec![Change { about, values: Values { was, now } }]).await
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
    let firm = bearer.account.id;
    let share = offered(&state, firm, profile_id).await?;
    let key = &state.config.document_key;
    let mut tx = state.db.begin().await?;
    let mut details = hold(&mut tx, key, (firm, profile_id), &share).await?;
    let fields = details.put(&body)?;
    let changes: Vec<Change> = details
        .changes(&fields)
        .into_iter()
        .map(|(field, was, now)| Change {
            about: About { field: Some(field.to_owned()), form_family: None, year: None },
            values: Values { was, now },
        })
        .collect();
    if !changes.is_empty() {
        tell(&mut tx, key, (firm, share.grant_id), details.key(), changes).await?;
        if !details.write(&mut tx, key, fields, bearer.grant_id).await? {
            return Err(details.conflict(false));
        }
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
    let firm = bearer.account.id;
    let share = offered(&state, firm, profile_id).await?;
    let key = &state.config.document_key;
    let mut tx = state.db.begin().await?;
    let details = hold(&mut tx, key, (firm, profile_id), &share).await?;
    let owner = details.key();
    let stored = profile_forms::read(&mut *tx, owner.0, owner.1, owner.2).await?;
    if stored.as_ref().map_or(0, |stored| stored.version) != version {
        return Err(profile_forms::version_conflict(stored.as_ref()));
    }
    if let Some(stored) = &stored {
        stored.check_written()?;
    }
    // A first list says that there are no other forms, also an empty one.
    if stored.as_ref().is_some_and(|stored| stored.years == years) {
        return Ok(no_store(profile_forms::answer(stored.as_ref())));
    }
    let before = stored.as_ref().map(|stored| profile_forms::picks(&stored.years)).unwrap_or_default();
    let after = profile_forms::picks(&years);
    let changes: Vec<Change> = before
        .symmetric_difference(&after)
        .map(|pick| {
            let now = after.contains(pick);
            Change {
                about: About { field: None, form_family: Some(pick.1.clone()), year: Some(pick.0) },
                values: Values { was: json!(!now), now: json!(now) },
            }
        })
        .collect();
    let Some(written) = profile_forms::write(&mut *tx, owner, version, &years).await? else {
        let current = profile_forms::read(&mut *tx, owner.0, owner.1, owner.2).await?;
        return Err(profile_forms::version_conflict(current.as_ref()));
    };
    tell(&mut tx, key, (firm, share.grant_id), owner, changes).await?;
    tx.commit().await?;
    Ok(no_store(profile_forms::answer(Some(&written))))
}

/// `PUT /api/tax-profiles/{id}/owner-year-facts`: the same for the facts of the
/// years.
pub async fn put_facts(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let firm = bearer.account.id;
    let share = offered(&state, firm, profile_id).await?;
    let key = &state.config.document_key;
    let mut tx = state.db.begin().await?;
    let details = hold(&mut tx, key, (firm, profile_id), &share).await?;
    let owner = details.key();
    year_facts::check_shared(&mut tx, share.grant_id).await?;
    let (version, years) = year_facts::put_body(&body, owner.2)?;
    let mut facts = YearFacts::read(&mut *tx, key, owner).await?;
    if facts.version != version {
        return Err(facts.conflict());
    }
    facts.check_written()?;
    let changes: Vec<Change> = facts
        .changes(&years)
        .into_iter()
        .map(|(year, fact, was, now)| Change {
            about: About { field: Some(fact), form_family: None, year: Some(year) },
            values: Values { was, now },
        })
        .collect();
    if !changes.is_empty() {
        if !facts.write(&mut *tx, key, owner, years).await? {
            return Err(YearFacts::read(&mut *tx, key, owner).await?.conflict());
        }
        tell(&mut tx, key, (firm, share.grant_id), owner, changes).await?;
        tx.commit().await?;
    }
    Ok(no_store(facts.json()))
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
            let is_fact = self.year.is_some() && field != "cor";
            answer[if is_fact { "fact" } else { "field" }] = json!(field);
        }
        if let Some(year) = self.year {
            answer["year"] = json!(year);
        }
        if let Some(form) = self.form_family.as_ref().filter(|form| !form.is_empty()) {
            answer["form"] = json!(form);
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
    let (changes, more) = told(
        &state.db,
        &state.config.document_key,
        bearer.account.id,
        (&row.tin_root, &row.branch_code),
        query.before,
        false,
    )
    .await?;
    Ok(no_store(json!({ "changes": changes, "more": more })))
}

/// A page of what others changed in this profile, the newest first, and whether
/// there are older ones.
pub(crate) async fn told(
    db: &PgPool,
    key: &[u8; 32],
    account_id: Uuid,
    (tin_root, branch_code): (&str, &str),
    before: Option<Uuid>,
    unread_only: bool,
) -> Result<(Vec<Value>, bool), ApiError> {
    let mut told: Vec<Told> = sqlx::query_as(
        "SELECT p.id, p.grant_id, p.field, p.form_family, p.year, p.nonce, p.ciphertext, p.changed_at,
                p.read_at IS NOT NULL AS read, fa.email, fa.firm_name
         FROM profile_changes p
         LEFT JOIN accounts fa ON fa.id = p.firm_id
         WHERE p.account_id = $1 AND p.tin_root = $2 AND p.branch_code = $3
           AND ($4::uuid IS NULL OR p.seq < (SELECT b.seq FROM profile_changes b WHERE b.id = $4 AND b.account_id = $1))
           AND (NOT $6 OR p.read_at IS NULL)
         ORDER BY p.seq DESC LIMIT $5",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .bind(before)
    .bind(PAGE + 1)
    .bind(unread_only)
    .fetch_all(db)
    .await?;
    let more = told.len() as i64 > PAGE;
    told.truncate(PAGE as usize);
    Ok((told.iter().map(|told| told.json(key)).collect::<anyhow::Result<_>>()?, more))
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

/// The owner has read these changes, on My TINs.
pub(crate) async fn mark_read(db: &PgPool, account_id: Uuid, changes: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE profile_changes SET read_at = now() WHERE account_id = $1 AND id = ANY($2) AND read_at IS NULL",
    )
    .bind(account_id)
    .bind(changes)
    .execute(db)
    .await?;
    Ok(())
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
