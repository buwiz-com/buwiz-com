//! A return filed for the owner of a shared TIN, handed over whole
//! (relay-protocol.md, section 5.6): the account that filed it gives the owner
//! the return itself, to be kept with the owner's own ([`returns`]).
//!
//! It hangs on the filing record: only a return that this account sent, that
//! went to the BIR, for a TIN of the owner's that is still shared with it for
//! filing. The file inside must be the one that was sent. The return's id is
//! the filing's, so nothing of the owner's is ever written over, and each
//! filing is handed over once: from then on the return is the owner's alone.
//! It is stored only while the owner keeps returns online; what the filing
//! account chose for itself does not matter.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::base::config::{FilingRecord, ReturnsOnline};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::filings::{self, COLUMNS, Filing, PAGE};
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::filing::returns::{self, Since, Version, parse_since};
use crate::sender::identity::ReturnKey;

/// The filings `f` that `$1` sent for the owner `oc` of a TIN shared with it
/// for filing now, on its own row `r`.
fn for_an_owner() -> String {
    format!(
        "filed_returns f
         JOIN tin_claims oc ON oc.id = f.owner_claim_id AND oc.status = 'approved' AND oc.account_id <> $1
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         JOIN claim_grants g ON g.owner_claim_id = oc.id AND g.role = 'file'
                            AND g.revoked_at IS NULL AND g.left_at IS NULL
         JOIN tin_claims r ON r.id = g.grantee_claim_id AND r.account_id = $1 AND r.{}
         WHERE f.filer_account_id = $1",
        gate::LIVE_SQL
    )
}

/// `GET /api/filings/to-hand-over`: the returns this account filed for owners
/// who keep returns online and do not have them yet, oldest change first.
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    filings::check(&state, &bearer)?;
    let since = parse_since(&query)?;
    let reader = bearer.account.id;
    let everybody = match (state.config.filing_record, state.config.returns_online) {
        (FilingRecord::Off, _) | (_, ReturnsOnline::Off) => {
            return Ok(no_store_json(filings::page(Vec::new(), since, reader)));
        }
        (_, online) => online == ReturnsOnline::On,
    };
    let filings: Vec<Filing> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM {} AND f.state IN ('filed', 'confirmed') AND f.handed_over_at IS NULL
           AND ($2 OR (oa.test_account AND oa.fixed_code_hash IS NULL)) AND coalesce(oa.returns_online, $3)
           AND ($4::timestamptz IS NULL OR (f.changed_at, f.id) > ($4, $5))
         ORDER BY f.changed_at, f.id LIMIT $6",
        for_an_owner()
    ))
    .bind(reader)
    .bind(everybody)
    .bind(state.config.returns_online_start)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    Ok(no_store_json(filings::page(filings, since, reader)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Return {
    form: String,
    period: String,
    content: Value,
}

#[derive(sqlx::FromRow)]
struct Filed {
    owner: Uuid,
    tin_root: String,
    branch_code: String,
    form_family: String,
    period: String,
    arrived: bool,
    handed_over: bool,
    /// Of the file as it was sent.
    sent_sha256: Option<Vec<u8>>,
}

/// The filing `id` of the account `filer`, while the share lives.
async fn filed(db: impl sqlx::PgExecutor<'_>, filer: Uuid, id: Uuid) -> Result<Filed, ApiError> {
    sqlx::query_as(&format!(
        "SELECT oc.account_id AS owner, oc.tin_root, oc.branch_code, f.form_family, f.period,
                f.state IN ('filed', 'confirmed') AS arrived, f.handed_over_at IS NOT NULL
                    OR EXISTS (SELECT 1 FROM saved_returns s WHERE s.account_id = oc.account_id AND s.id = f.id)
                    AS handed_over,
                (SELECT s.xml_sha256 FROM submissions s WHERE s.id = f.submission_id) AS sent_sha256
         FROM {} AND f.id = $2 FOR UPDATE OF f",
        for_an_owner()
    ))
    .bind(filer)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// `PUT /api/filings/{id}/return`: hands the return of this filing over to
/// the owner of the TIN. Said again, it is done already, also when the owner
/// deleted it since.
pub async fn give(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let filer = bearer.account.id;
    let limit = &state.profile_limits.return_saves;
    limit.check(filer, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    if state.config.filing_record == FilingRecord::Off {
        return Err(ApiError::not_found());
    }
    let asked: Return = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send form, period and content."))?;
    let content = returns::checked(&asked.content, "filed")?;

    // Whose turn to wait for; all of it is read again once it came.
    let owner = filed(&state.db, filer, id).await?.owner;
    let mut tx = returns::turn(&state.db, owner).await?;
    let filed = filed(&mut *tx, filer, id).await?;
    if filed.handed_over {
        return Ok(no_store_json(json!({ "handed_over": true })));
    }
    if !filed.arrived {
        return Err(ApiError::conflict("not_filed", "Only a return that went to the BIR is handed over."));
    }
    let same = ReturnKey::of(&asked.form, &asked.period)
        .is_some_and(|key| key.family == filed.form_family && key.period == filed.period);
    let file = asked.content["filed"]["submitted_payload"].as_str().map(|file| crypto::sha256(file.as_bytes()));
    if !same || file.is_none() || file != filed.sent_sha256 {
        return Err(ApiError::conflict("not_what_was_sent", "This is not the return that was sent with this filing."));
    }
    if !returns::kept_for(&state, owner).await? || !returns::turned_on(&mut *tx, &state.config, owner).await? {
        return Err(ApiError::forbidden("owner_returns_off", "The owner of this TIN does not keep returns online."));
    }
    let tin = (filed.tin_root.as_str(), filed.branch_code.as_str());
    if returns::full(&mut *tx, owner, tin, id, content.len()).await?.is_some() {
        return Err(ApiError::conflict("owner_storage_full", "The owner of this TIN has no room for more returns."));
    }
    let new = Version {
        account_id: owner,
        id,
        version: 1,
        tin_root: &filed.tin_root,
        branch_code: &filed.branch_code,
        form: &asked.form,
        period: &asked.period,
        family: &filed.form_family,
        period_key: &filed.period,
        state: "filed",
        content: &content,
        written_by: bearer.grant_id,
        handed_over: true,
    };
    returns::write(&mut *tx, &state.config, &new).await?;
    sqlx::query("UPDATE filed_returns SET handed_over_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!(filing = %id, account = %filer, owner = %owner, "a filed return was handed over to its owner");
    Ok(no_store_json(json!({ "handed_over": true })))
}
