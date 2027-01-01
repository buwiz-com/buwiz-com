//! Drafts that an account of a share keeps in the owner's account
//! (relay-protocol.md, section 5.6): what it prepares for the owner, for the
//! forms the owner let it prepare or file, so that the owner sees them before
//! they are filed.
//!
//! They are the other account's work: it alone changes one, and the owner
//! reads it and may delete it. They are kept apart from the owner's own
//! returns ([`returns`]), with room of their own, and only while the owner
//! keeps returns online. When the share ends, or no longer lets the form be
//! prepared, they stay with the owner and the other account reads and changes
//! them no more. A return that was filed and handed over takes its draft's
//! place ([`super::hand_over`]).

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::covers;
use crate::account::oauth::Bearer;
use crate::account::rules;
use crate::base::config::{Config, ReturnsOnline};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::filing::returns::{self, MAX_BYTES, Since, parse_since};
use crate::sender::identity::ReturnKey;

/// The drafts of others kept for one TIN.
const PER_TIN: i64 = 500;
/// The rows for one TIN, the marks of those that are gone too. Those the
/// owner deleted do not count: only the owner makes them.
const ROWS_PER_TIN: i64 = 3 * PER_TIN;
/// What the drafts of others may take in one owner's account, beside what
/// the owner keeps.
const MAX_ACCOUNT_BYTES: i64 = 64 * 1024 * 1024;
/// One page of the list.
const PAGE: i64 = 200;

/// What a draft is bound to: nothing else opens it, a return of the owner's
/// neither.
fn context(owner: Uuid, id: Uuid, version: i32) -> Vec<u8> {
    format!("firm-draft/{owner}/{id}/{version}").into_bytes()
}

/// Which of these rows of owners take a draft now: the owner keeps returns
/// online and there is room for one of `bytes`, not counting the draft `but`.
/// Why one does not is never told.
pub async fn takers(
    db: impl PgExecutor<'_>,
    config: &Config,
    owner_claims: &[Uuid],
    but: Uuid,
    bytes: usize,
) -> sqlx::Result<HashSet<Uuid>> {
    let everybody = match config.returns_online {
        ReturnsOnline::Off => return Ok(HashSet::new()),
        ReturnsOnline::Test => false,
        ReturnsOnline::On => true,
    };
    let of_tin = "k.tin_root = oc.tin_root AND k.branch_code = oc.branch_code";
    let taking: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT oc.id FROM tin_claims oc JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         WHERE oc.id = ANY($1) AND (($2 AND {covered}) OR (NOT $2 AND oa.test_account AND oa.fixed_code_hash IS NULL))
           AND coalesce(oa.returns_online, $3)
           AND (SELECT count(*) FILTER (WHERE k.removed_at IS NULL AND {of_tin}) < {PER_TIN}
                       AND count(*) FILTER (WHERE NOT k.owner_removed AND {of_tin}) < {ROWS_PER_TIN}
                       AND coalesce(sum(k.size_bytes), 0) + $5 <= {MAX_ACCOUNT_BYTES}
                FROM firm_drafts k WHERE k.account_id = oc.account_id AND k.id <> $4)",
        covered = covers::covered_sql(config, "oa.id")
    ))
    .bind(owner_claims)
    .bind(everybody)
    .bind(config.returns_online_start)
    .bind(but)
    .bind(bytes as i64)
    .fetch_all(db)
    .await?;
    Ok(taking.into_iter().collect())
}

/// The owner's row that the firm's own row `profile_id` is shared with.
#[derive(sqlx::FromRow)]
struct Owner {
    account_id: Uuid,
    claim_id: Uuid,
    grant_id: Uuid,
    tin_root: String,
    branch_code: String,
}

/// Holds both accounts until the transaction ends, before anything of theirs.
/// An account's deletion takes them in that order too.
pub(crate) async fn hold_accounts(tx: &mut PgConnection, owner: Uuid, firm: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT 1 FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR KEY SHARE")
        .bind(owner)
        .bind(firm)
        .execute(tx)
        .await?;
    Ok(())
}

/// The owner of a TIN shared with `firm`, while the share lives. The share is
/// held until the transaction ends, so a change of it is before or after.
async fn owner_of(tx: &mut PgConnection, firm: Uuid, profile_id: Uuid) -> Result<Owner, ApiError> {
    sqlx::query_as(&format!(
        "SELECT oc.account_id, oc.id AS claim_id, g.id AS grant_id, oc.tin_root, oc.branch_code
         FROM claim_grants g
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = $1 AND gc.{}
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         WHERE g.grantee_claim_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL
         ORDER BY g.created_at DESC LIMIT 1 FOR SHARE OF g",
        gate::LIVE_SQL
    ))
    .bind(firm)
    .bind(profile_id)
    .fetch_optional(tx)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// Whether the share lets the form be prepared.
async fn may_prepare(tx: &mut PgConnection, grant_id: Uuid, family: &str) -> sqlx::Result<bool> {
    let sql =
        format!("SELECT EXISTS (SELECT 1 FROM claim_grants g WHERE g.id = $1 AND {})", access::may_prepare_sql("$2"));
    sqlx::query_scalar(&sql).bind(grant_id).bind(family).fetch_one(tx).await
}

#[derive(sqlx::FromRow)]
struct Draft {
    id: Uuid,
    firm_id: Option<Uuid>,
    tin_root: String,
    branch_code: String,
    form_type: String,
    period: String,
    form_family: String,
    version: i32,
    size_bytes: i32,
    nonce: Option<Vec<u8>>,
    ciphertext: Option<Vec<u8>>,
    removed: bool,
    owner_removed: bool,
    changed_at: OffsetDateTime,
}

impl Draft {
    /// The draft `id` in the owner's account, whoever made it.
    async fn find(db: impl PgExecutor<'_>, owner: Uuid, id: Uuid) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(
            "SELECT id, firm_id, tin_root, branch_code, form_type, period, form_family, version, size_bytes, nonce,
                    ciphertext, removed_at IS NOT NULL AS removed, owner_removed, changed_at
             FROM firm_drafts WHERE account_id = $1 AND id = $2",
        )
        .bind(owner)
        .bind(id)
        .fetch_optional(db)
        .await
    }

    /// As both sides read it, `profile_id` being the reader's own row.
    fn json(&self, profile_id: Uuid) -> Value {
        let changed_at = self.changed_at.unix_timestamp();
        if self.removed {
            return json!({ "id": self.id, "deleted": true, "version": self.version, "changed_at": changed_at });
        }
        json!({
            "id": self.id,
            "deleted": false,
            "tax_profile_id": profile_id,
            "form": self.form_type,
            "period": self.period,
            "version": self.version,
            "size": self.size_bytes,
            "changed_at": changed_at,
        })
    }

    /// [`Draft::json`] with the content.
    fn whole(&self, config: &Config, owner: Uuid, profile_id: Uuid) -> anyhow::Result<Value> {
        let mut answer = self.json(profile_id);
        if let (Some(nonce), Some(ciphertext)) = (&self.nonce, &self.ciphertext) {
            let context = context(owner, self.id, self.version);
            let content = crypto::open(&returns::sealing_key(config), &context, nonce, ciphertext)?;
            answer["content"] = serde_json::from_slice(&content)?;
        }
        Ok(answer)
    }

    fn is_of(&self, firm: Uuid, owner: &Owner) -> bool {
        self.firm_id == Some(firm) && self.tin_root == owner.tin_root && self.branch_code == owner.branch_code
    }
}

/// The answer for a draft that the owner deleted: the app sends it no more.
fn owner_removed() -> ApiError {
    returns::refuse(StatusCode::GONE, "owner_removed", "The owner of this TIN deleted this draft.", Map::new())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    /// The version this one was made from; 0 for a new draft.
    version: i32,
    form: String,
    period: String,
    content: Value,
}

/// `PUT /api/tax-profiles/{id}/owner-drafts/{draft_id}`: keeps a draft for the
/// owner, at the version it was made from.
pub async fn save(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let firm = bearer.account.id;
    let limit = &state.profile_limits.return_saves;
    limit.check(firm, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    access::check_offered(&state, firm).await?;
    rules::check(&state.db, firm).await?;
    let body = returns::body_of(body)?;
    let asked: Save = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send version, form, period and content."))?;
    if !returns::names_return(&asked.form, &asked.period) {
        return Err(ApiError::bad_request("bad_return", "form or period is not valid"));
    }
    if asked.version < 0 {
        return Err(ApiError::bad_request("bad_version", "version must be a whole number from 0 up"));
    }
    let content = returns::checked(&asked.content, "draft")?;
    let family = ReturnKey::family_of(&asked.form);

    // Whose turn to wait for; all of it is read again once it came.
    let owner = owner_of(&mut *state.db.acquire().await?, firm, profile_id).await?.account_id;
    let mut tx = returns::turn(&state.db, owner).await?;
    hold_accounts(&mut tx, owner, firm).await?;
    let owner = owner_of(&mut tx, firm, profile_id).await?;
    if !may_prepare(&mut tx, owner.grant_id, family).await? {
        return Err(returns::refuse(
            StatusCode::FORBIDDEN,
            "form_not_shared",
            "The owner of this TIN has not allowed you to prepare this form.",
            Map::from_iter([("form".to_owned(), json!(family))]),
        ));
    }
    let stored = Draft::find(&mut *tx, owner.account_id, id).await?;
    // Room is for the largest draft, unless this one has its place already.
    let has_its_place = stored.as_ref().is_some_and(|stored| stored.is_of(firm, &owner) && !stored.removed);
    let bytes = if has_its_place { content.len() } else { MAX_BYTES };
    if !takers(&mut *tx, &state.config, &[owner.claim_id], id, bytes).await?.contains(&owner.claim_id) {
        return Err(ApiError::forbidden("owner_takes_none", "The owner of this TIN takes no returns online now."));
    }
    match &stored {
        Some(stored) if !stored.is_of(firm, &owner) || stored.form_family != family => {
            return Err(ApiError::conflict("another_return", "A draft keeps its TIN and form; save this one as new."));
        }
        Some(stored) if stored.owner_removed => return Err(owner_removed()),
        Some(stored) if stored.version != asked.version => {
            let current = stored.whole(&state.config, owner.account_id, profile_id)?;
            return Err(returns::conflict(Some(current)));
        }
        None if asked.version > 0 => {
            return Err(ApiError::conflict(
                "not_stored",
                "This draft is not kept for the owner any more. Save it as new, with version 0, to keep it.",
            ));
        }
        _ => {}
    }
    let version = asked.version + 1;
    let (nonce, ciphertext) =
        crypto::seal(&returns::sealing_key(&state.config), &context(owner.account_id, id, version), &content)?;
    sqlx::query(
        "INSERT INTO firm_drafts (account_id, id, firm_id, tin_root, branch_code, form_type, period, form_family,
             version, size_bytes, nonce, ciphertext)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         ON CONFLICT (account_id, id) DO UPDATE SET form_type = $6, period = $7, version = $9,
             size_bytes = $10, nonce = $11, ciphertext = $12, removed_at = NULL, changed_at = clock_timestamp()",
    )
    .bind(owner.account_id)
    .bind(id)
    .bind(firm)
    .bind(&owner.tin_root)
    .bind(&owner.branch_code)
    .bind(&asked.form)
    .bind(&asked.period)
    .bind(family)
    .bind(version)
    .bind(i32::try_from(content.len()).map_err(anyhow::Error::from)?)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(&mut *tx)
    .await?;
    let saved = Draft::find(&mut *tx, owner.account_id, id).await?.ok_or_else(ApiError::not_found)?;
    tx.commit().await?;
    Ok(no_store_json(json!({ "draft": saved.json(profile_id) })))
}

/// The firm's own draft, while the share lets it prepare the form.
async fn own(tx: &mut PgConnection, firm: Uuid, profile_id: Uuid, id: Uuid) -> Result<(Owner, Draft), ApiError> {
    let owner = owner_of(tx, firm, profile_id).await?;
    let draft = Draft::find(&mut *tx, owner.account_id, id).await?.filter(|draft| draft.is_of(firm, &owner));
    let draft = draft.ok_or_else(ApiError::not_found)?;
    if !may_prepare(tx, owner.grant_id, &draft.form_family).await? {
        return Err(ApiError::not_found());
    }
    if draft.owner_removed {
        return Err(owner_removed());
    }
    Ok((owner, draft))
}

/// `GET /api/tax-profiles/{id}/owner-drafts/{draft_id}`: the firm's own draft
/// with its content, for another of its devices.
pub async fn show_own(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let limit = &state.profile_limits.returns;
    limit.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let (owner, draft) = own(&mut *state.db.acquire().await?, bearer.account.id, profile_id, id).await?;
    Ok(no_store_json(json!({ "draft": draft.whole(&state.config, owner.account_id, profile_id)? })))
}

/// `DELETE /api/tax-profiles/{id}/owner-drafts/{draft_id}?version=`: the firm
/// takes the version it knows back. Said again, it is done already.
pub async fn take_back(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    Query(read): Query<returns::Read>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let firm = bearer.account.id;
    let limit = &state.profile_limits.return_deletes;
    limit.check(firm, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let owner = owner_of(&mut *state.db.acquire().await?, firm, profile_id).await?.account_id;
    let mut tx = returns::turn(&state.db, owner).await?;
    hold_accounts(&mut tx, owner, firm).await?;
    let (owner, stored) = own(&mut tx, firm, profile_id, id).await?;
    if !stored.removed && stored.version != read.version {
        return Err(returns::conflict(Some(stored.whole(&state.config, owner.account_id, profile_id)?)));
    }
    let version = remove(&mut tx, owner.account_id, id, false).await?;
    tx.commit().await?;
    Ok(no_store_json(json!({ "draft": { "id": id, "deleted": true, "version": version } })))
}

/// Drops the content of the draft and leaves its mark; its version then.
async fn remove(tx: &mut PgConnection, owner: Uuid, id: Uuid, by_owner: bool) -> sqlx::Result<i32> {
    sqlx::query(
        "UPDATE firm_drafts SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
             removed_at = now(), changed_at = clock_timestamp()
         WHERE account_id = $1 AND id = $2 AND removed_at IS NULL",
    )
    .bind(owner)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query_scalar(
        "UPDATE firm_drafts SET owner_removed = owner_removed OR $3 WHERE account_id = $1 AND id = $2 RETURNING version",
    )
    .bind(owner)
    .bind(id)
    .bind(by_owner)
    .fetch_one(tx)
    .await
}

/// The filed return took the place of what `firm` had prepared of it: its draft
/// of that very form and period. Where it has several of them, none can be
/// told to be the one, and the app takes back its own.
pub(super) async fn filed(
    tx: &mut PgConnection,
    owner: Uuid,
    firm: Uuid,
    (tin_root, branch_code): (&str, &str),
    (family, period): (&str, &str),
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE firm_drafts SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
             removed_at = now(), changed_at = clock_timestamp()
         WHERE account_id = $1 AND firm_id = $2 AND tin_root = $3 AND branch_code = $4 AND form_family = $5
           AND period = $6 AND removed_at IS NULL
           AND (SELECT count(*) FROM firm_drafts o
                WHERE o.account_id = $1 AND o.firm_id = $2 AND o.tin_root = $3 AND o.branch_code = $4
                  AND o.form_family = $5 AND o.period = $6 AND o.removed_at IS NULL) = 1",
    )
    .bind(owner)
    .bind(firm)
    .bind(tin_root)
    .bind(branch_code)
    .bind(family)
    .bind(period)
    .execute(tx)
    .await?;
    Ok(())
}

/// The owner deletes all that is kept online, the drafts of others too.
pub(super) async fn remove_all(tx: &mut PgConnection, owner: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE firm_drafts SET version = version + 1, size_bytes = 0, nonce = NULL, ciphertext = NULL,
             removed_at = now(), owner_removed = true, changed_at = clock_timestamp()
         WHERE account_id = $1 AND removed_at IS NULL",
    )
    .bind(owner)
    .execute(tx)
    .await?;
    Ok(())
}

/// A draft in the owner's list: whose it is, and whether it can still change.
#[derive(sqlx::FromRow)]
struct FromFirm {
    #[sqlx(flatten)]
    draft: Draft,
    profile_id: Uuid,
    email: Option<String>,
    firm_name: Option<String>,
    /// The live share that lets the form be prepared.
    grant_id: Option<Uuid>,
}

impl FromFirm {
    fn add_to(&self, mut answer: Value) -> Value {
        if !self.draft.removed {
            answer["by"] = json!({ "grant_id": self.grant_id, "email": self.email });
            if let Some(name) = &self.firm_name {
                answer["by"]["name"] = json!(name);
            }
            answer["ended"] = json!(self.grant_id.is_none());
        }
        answer
    }
}

/// The drafts `d` of others in the account `$1`, on its live rows of the TIN.
fn from_firms_sql(content: &str) -> String {
    format!(
        "SELECT d.id, d.firm_id, d.tin_root, d.branch_code, d.form_type, d.period, d.form_family, d.version,
                d.size_bytes, {content}, d.removed_at IS NOT NULL AS removed, d.owner_removed, d.changed_at,
                oc.id AS profile_id, fa.email, fa.firm_name, live.grant_id
         FROM firm_drafts d
         JOIN tin_claims oc ON oc.account_id = d.account_id AND oc.tin_root = d.tin_root
                           AND oc.branch_code = d.branch_code AND oc.status = 'approved'
         LEFT JOIN accounts fa ON fa.id = d.firm_id
         LEFT JOIN LATERAL (
             SELECT g.id AS grant_id FROM claim_grants g
             JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = d.firm_id AND gc.{}
             WHERE g.owner_claim_id = oc.id AND g.revoked_at IS NULL AND g.left_at IS NULL AND {}
             ORDER BY g.created_at DESC LIMIT 1) live ON true
         WHERE d.account_id = $1",
        gate::LIVE_SQL,
        access::may_prepare_sql("d.form_family")
    )
}

/// `GET /api/returns/from-firms`: the drafts of others that changed after
/// `since`, without the content; from the start again once a share that lets
/// one change began or ended.
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    returns::check_own_read(&state, &bearer).await?;
    let (place, seen) = parse_since(&query)?;
    let sql = from_firms_sql("NULL::bytea AS nonce, NULL::bytea AS ciphertext");
    let sight: String = sqlx::query_scalar(&format!(
        "SELECT left(md5(coalesce(string_agg(DISTINCT s.stands, ' ' ORDER BY s.stands), '')), 12)
         FROM (SELECT concat_ws(' ', y.profile_id, y.firm_id, md5(coalesce(y.firm_name, '')), y.form_family, y.grant_id) AS stands FROM ({sql}) y) s"
    ))
    .bind(bearer.account.id)
    .fetch_one(&state.db)
    .await?;
    let since = place.filter(|_| seen == sight);
    let mut found: Vec<FromFirm> = sqlx::query_as(&format!(
        "{sql} AND ($2::timestamptz IS NULL OR (d.changed_at, d.id) > ($2, $3)) ORDER BY d.changed_at, d.id LIMIT $4"
    ))
    .bind(bearer.account.id)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    let more = found.len() as i64 > PAGE;
    found.truncate(PAGE as usize);
    let last = found.last().map(|found| (found.draft.changed_at, found.draft.id));
    let next = cursor::encode_with(cursor::next(last, since, more, OffsetDateTime::now_utc()), &sight);
    let drafts: Vec<Value> = found.iter().map(|found| found.add_to(found.draft.json(found.profile_id))).collect();
    Ok(no_store_json(json!({ "returns": drafts, "next": next, "more": more })))
}

/// `GET /api/returns/from-firms/{draft_id}`: one of them with its content.
pub async fn show(State(state): State<AppState>, Path(id): Path<Uuid>, bearer: Bearer) -> Result<Response, ApiError> {
    returns::check_own_read(&state, &bearer).await?;
    let owner = bearer.account.id;
    let found: Option<FromFirm> = sqlx::query_as(&format!("{} AND d.id = $2", from_firms_sql("d.nonce, d.ciphertext")))
        .bind(owner)
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    let found = found.ok_or_else(ApiError::not_found)?;
    let whole = found.draft.whole(&state.config, owner, found.profile_id)?;
    Ok(no_store_json(json!({ "return": found.add_to(whole) })))
}

/// `DELETE /api/returns/from-firms/{draft_id}`: the owner deletes it. It does
/// not come back: the other account is told so at its next save. As with the
/// owner's own, it works while returns are off too.
pub async fn delete(State(state): State<AppState>, Path(id): Path<Uuid>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let owner = bearer.account.id;
    let limit = &state.profile_limits.return_deletes;
    limit.check(owner, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let mut tx = returns::turn(&state.db, owner).await?;
    if Draft::find(&mut *tx, owner, id).await?.is_none() {
        return Err(ApiError::not_found());
    }
    let version = remove(&mut tx, owner, id, true).await?;
    tx.commit().await?;
    Ok(no_store_json(json!({ "return": { "id": id, "deleted": true, "version": version } })))
}

/// The hourly upkeep, as for the owner's own returns: marks go after 90 days,
/// and the drafts of a TIN 30 days after it left the owner's account. The mark
/// of one the owner deleted stays while the other account has a share of the
/// TIN: without it, a device long unused would bring the draft back.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "DELETE FROM firm_drafts d WHERE d.removed_at < now() - interval '90 days'
         AND NOT (d.owner_removed AND EXISTS (
             SELECT 1 FROM claim_grants g
             JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = d.firm_id AND gc.{}
             JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.account_id = d.account_id
                               AND oc.tin_root = d.tin_root AND oc.branch_code = d.branch_code
             WHERE g.revoked_at IS NULL AND g.left_at IS NULL))",
        gate::LIVE_SQL
    ))
    .execute(db)
    .await?;
    let live = format!(
        "EXISTS (SELECT 1 FROM tin_claims c WHERE c.account_id = d.account_id AND c.tin_root = d.tin_root
                   AND c.branch_code = d.branch_code AND c.{})",
        gate::LIVE_SQL
    );
    sqlx::query(&format!(
        "UPDATE firm_drafts d SET tin_gone_at = CASE WHEN {live} THEN NULL ELSE now() END
         WHERE (d.tin_gone_at IS NULL) <> {live}"
    ))
    .execute(db)
    .await?;
    sqlx::query("DELETE FROM firm_drafts WHERE tin_gone_at < now() - interval '30 days'").execute(db).await?;
    Ok(())
}
