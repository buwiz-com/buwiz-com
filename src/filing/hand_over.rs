//! A return filed for the owner of a shared TIN, handed over whole
//! (relay-protocol.md, section 5.6): the account that filed it gives the owner
//! the return itself, to be kept with the owner's own ([`returns`]).
//!
//! It hangs on the filing record: only a return that this account sent, that
//! went to the BIR, for a TIN of the owner's that is still shared with it for
//! filing, or that it filed for as for a client before the owner answered
//! ([`crate::account::clients`]). The file inside must be the one that was
//! sent; the form, the period and the file's name come from the send. The form's boxes and the record are
//! the sender's word: this server does not read them, and the owner's app
//! holds them against the file. The return's id is the filing's, so nothing
//! of the owner's is ever written over, and each filing is handed over once:
//! from then on the return is the owner's alone.
//! It is stored only while the owner keeps returns online; what the filing
//! account chose for itself does not matter. And it is given only once the person who
//! filed said yes to that on this TIN ([`agree`]), where `HAND_OVER` offers it: an app
//! that never asked gives nothing.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgExecutor;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::blocks;
use crate::account::clients::FILING_ROW;
use crate::account::covers;
use crate::account::oauth::Bearer;
use crate::account::rules;
use crate::account::sharing::{self, Audit};
use crate::base::config::{Config, FilingRecord, HandOver, ReturnsOnline};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::filings::{self, Filing, PAGE};
use crate::filing::firm_drafts;
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::filing::returns::{self, Since, Version, parse_since};

/// The filings `f` that `$1` sent for the owner `oc` of a TIN shared with it
/// for filing now, on its own row `r`, and those it sent for a client whose owner
/// answered since, unless the answer was that the firm is not theirs. The
/// owner's row is the one of today, also when the TIN was removed and added
/// again since the filing.
fn for_an_owner() -> String {
    format!(
        "filed_returns f
         JOIN tin_claims fo ON fo.id = f.owner_claim_id
         JOIN tin_claims fw ON fw.id = {FILING_ROW} AND fw.account_id <> $1
         JOIN tin_claims oc ON oc.account_id = fw.account_id AND oc.tin_root = fw.tin_root
                           AND oc.branch_code = fw.branch_code AND oc.status = 'approved'
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         JOIN tin_claims r ON r.account_id = $1 AND r.tin_root = oc.tin_root AND r.branch_code = oc.branch_code AND r.{live}
         LEFT JOIN claim_grants g ON g.owner_claim_id = oc.id AND g.grantee_claim_id = r.id AND g.role = 'file'
                            AND g.revoked_at IS NULL AND g.left_at IS NULL
         LEFT JOIN submissions s ON s.id = f.submission_id
         WHERE f.filer_account_id = $1 AND r.gives_owner_to = oc.account_id AND {unblocked}
           AND (g.id IS NOT NULL OR EXISTS (
                 SELECT 1 FROM managed_tins m
                 WHERE m.id = f.managed_id AND m.ended_as IN ('managed', 'forms', 'ended') AND m.ended_by = oc.account_id))",
        live = gate::LIVE_SQL,
        unblocked = blocks::none_between("oc", "r")
    )
}

/// Whether `HAND_OVER` lets this account give returns to an owner, or take them as one.
pub async fn offered(db: impl PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    if config.hand_over == HandOver::Off {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT fixed_code_hash IS NULL AND (test_account OR NOT $2) FROM accounts WHERE id = $1")
        .bind(account_id)
        .bind(config.hand_over == HandOver::Test)
        .fetch_one(db)
        .await
}

/// That the account of the row `r` files, or filed, for the owner of the row `oc`: by a
/// live share for filing, or for a client whose owner answered since. An owner's answer
/// that the firm is not theirs reads as the others, since a firm is not told of it; what
/// is given goes by [`for_an_owner`] alone.
fn files_for() -> String {
    format!(
        "oc.tin_root = r.tin_root AND oc.branch_code = r.branch_code AND oc.status = 'approved'
         AND oc.account_id <> r.account_id AND r.{} AND {}
         AND (EXISTS (SELECT 1 FROM claim_grants g WHERE g.owner_claim_id = oc.id AND g.grantee_claim_id = r.id
                        AND g.role = 'file' AND g.revoked_at IS NULL AND g.left_at IS NULL)
              OR EXISTS (SELECT 1 FROM managed_tins m JOIN tin_claims mr ON mr.id = m.claim_id
                         WHERE mr.account_id = r.account_id AND mr.tin_root = r.tin_root AND mr.branch_code = r.branch_code
                           AND m.ended_as IN ('managed', 'forms', 'ended', 'not_hired') AND m.ended_by = oc.account_id))",
        gate::LIVE_SQL,
        blocks::none_between("oc", "r")
    )
}

/// Of these rows, those that file for an owner, each with whether its person agreed that
/// this owner gets the returns.
pub async fn asked(db: impl PgExecutor<'_>, rows: &[Uuid]) -> sqlx::Result<Vec<(Uuid, bool)>> {
    sqlx::query_as(&format!(
        "SELECT r.id, coalesce(r.gives_owner_to = oc.account_id, false) FROM tin_claims r JOIN tin_claims oc ON {}
         WHERE r.id = ANY($1)",
        files_for()
    ))
    .bind(rows)
    .fetch_all(db)
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Agreed {
    on: bool,
}

/// `PUT /api/tax-profiles/{id}/gives-owner`: the person says whether the owner of this
/// TIN also gets the returns filed for it, on the account's own row. The yes is for the
/// owner of now. No is always taken; what was given stays.
pub async fn agree(
    State(state): State<AppState>,
    Path(row): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let Agreed { on } = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with on, true or false."))?;
    if on && !offered(&state.db, &state.config, bearer.account.id).await? {
        return Err(ApiError::forbidden(
            "hand_over_off",
            "Returns are not given to the owner of a TIN for this account.",
        ));
    }
    if on {
        rules::check(&state.db, bearer.account.id).await?;
    }
    let sql = if on {
        format!(
            "UPDATE tin_claims r SET gives_owner_to = oc.account_id FROM tin_claims oc
             WHERE r.id = $1 AND r.account_id = $2 AND {}",
            files_for()
        )
    } else {
        format!(
            "UPDATE tin_claims r SET gives_owner_to = NULL WHERE r.id = $1 AND r.account_id = $2 AND r.{}",
            gate::LIVE_SQL
        )
    };
    let said = sqlx::query(&sql).bind(row).bind(bearer.account.id).execute(&state.db).await?;
    if said.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(no_store_json(json!({ "gives_owner": on })))
}

/// `GET /api/filings/to-hand-over`: the returns this account filed for owners
/// who keep returns online and do not have them yet, oldest change first.
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    filings::check(&state, &bearer)?;
    let (since, _) = parse_since(&query)?;
    let reader = bearer.account.id;
    if state.config.filing_record == FilingRecord::Off
        || state.config.returns_online == ReturnsOnline::Off
        || !offered(&state.db, &state.config, reader).await?
    {
        return Ok(no_store_json(filings::page(Vec::new(), since, reader, "")));
    }
    let online = state.config.returns_online == ReturnsOnline::On;
    let everybody = online && state.config.hand_over == HandOver::On;
    // An owner without room is left out, as one who keeps none is: the two
    // look the same to the account that filed.
    let filings: Vec<Filing> = sqlx::query_as(&format!(
        "SELECT {} FROM {from} AND f.state IN ('filed', 'confirmed') AND f.handed_over_at IS NULL
           AND oa.fixed_code_hash IS NULL AND ($2 OR oa.test_account) AND (NOT $7 OR {covered}) AND coalesce(oa.returns_online, $3)
           AND ($4::timestamptz IS NULL OR (f.changed_at, f.id) > ($4, $5))
           AND oc.id NOT IN (
               SELECT o.id FROM (SELECT DISTINCT oc.id, oc.account_id, oc.tin_root, oc.branch_code
                                 FROM {from} AND f.handed_over_at IS NULL) o
               JOIN saved_returns k ON k.account_id = o.account_id
               GROUP BY o.id, o.tin_root, o.branch_code HAVING {})
         ORDER BY f.changed_at, f.id LIMIT $6",
        filings::columns(),
        returns::no_room_sql(),
        from = for_an_owner(),
        covered = covers::covered_sql(&state.config, "oa.id")
    ))
    .bind(reader)
    .bind(everybody)
    .bind(state.config.returns_online_start)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .bind(online)
    .fetch_all(&state.db)
    .await?;
    Ok(no_store_json(filings::page(filings, since, reader, "")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Return {
    content: Value,
}

#[derive(sqlx::FromRow)]
struct Filed {
    owner: Uuid,
    owner_claim_id: Uuid,
    own_claim_id: Uuid,
    /// None for a client's return whose owner shares nothing.
    grant_id: Option<Uuid>,
    tin_root: String,
    branch_code: String,
    form_family: String,
    period_key: String,
    arrived: bool,
    marked: bool,
    stored: bool,
    ticket_jti: Option<Uuid>,
    #[sqlx(flatten)]
    sent: Sent,
}

/// The send, as the submission has it: none for one that is gone.
#[derive(sqlx::FromRow)]
struct Sent {
    submission_id: Option<Uuid>,
    form_type: Option<String>,
    period: Option<String>,
    filename: Option<String>,
    /// Of the file as it was sent.
    xml_sha256: Option<Vec<u8>>,
}

/// The filing `id` of the account `filer`, while it may hand it over. Its own row is held
/// too, so that a no waits for a hand-over under way and none follows it.
async fn filed(db: impl PgExecutor<'_>, filer: Uuid, id: Uuid) -> Result<Filed, ApiError> {
    sqlx::query_as(&format!(
        "SELECT oc.account_id AS owner, oc.id AS owner_claim_id, r.id AS own_claim_id, g.id AS grant_id,
                oc.tin_root, oc.branch_code, f.form_family, f.period AS period_key,
                f.state IN ('filed', 'confirmed') AS arrived, f.handed_over_at IS NOT NULL AS marked,
                EXISTS (SELECT 1 FROM saved_returns o WHERE o.account_id = oc.account_id AND o.id = f.id) AS stored,
                f.ticket_jti, s.id AS submission_id, s.form_type, s.period, s.filename, s.xml_sha256
         FROM {} AND f.id = $2 FOR UPDATE OF f FOR SHARE OF r",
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
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let filer = bearer.account.id;
    let limit = &state.profile_limits.return_saves;
    limit.check(filer, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    if state.config.filing_record == FilingRecord::Off || !offered(&state.db, &state.config, filer).await? {
        return Err(ApiError::not_found());
    }
    let body = returns::body_of(body)?;
    let Return { mut content } =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad_request", "Send content alone."))?;
    returns::checked(&content, "filed")?;

    // Whose turn to wait for; all of it is read again once it came.
    let owner = filed(&state.db, filer, id).await?.owner;
    let mut tx = returns::turn(&state.db, owner).await?;
    firm_drafts::hold_accounts(&mut tx, owner, filer).await?;
    let filed = filed(&mut *tx, filer, id).await?;
    let done = json!({ "handed_over": true });
    if filed.marked {
        return Ok(no_store_json(done));
    }
    if filed.stored {
        mark(&mut tx, id).await?;
        tx.commit().await?;
        return Ok(no_store_json(done));
    }
    if !filed.arrived {
        return Err(ApiError::conflict("not_filed", "Only a return that went to the BIR is handed over."));
    }
    let file = content["filed"]["submitted_payload"].as_str().map(str::to_owned);
    let digest = file.as_ref().map(|file| crypto::sha256(file.as_bytes()));
    let (Some(form), Some(period), true) =
        (&filed.sent.form_type, &filed.sent.period, digest.is_some() && digest == filed.sent.xml_sha256)
    else {
        return Err(ApiError::conflict("not_what_was_sent", "This is not the return that was sent with this filing."));
    };
    // What the server knows of the send itself; the times are the filing's.
    content["filed"] = json!({ "submitted_payload": file, "submission_filename": filed.sent.filename });
    let content = returns::checked(&content, "filed")?;
    let tin = (filed.tin_root.as_str(), filed.branch_code.as_str());
    // One answer whatever the reason: how full the owner is stays the owner's.
    // Room is for the largest return, whatever this one's size, as in [`list`].
    if !offered(&mut *tx, &state.config, owner).await?
        || !returns::kept(&mut *tx, &state.config, owner).await?
        || !returns::turned_on(&mut *tx, &state.config, owner).await?
        || returns::full(&mut *tx, owner, tin, id, returns::MAX_BYTES).await?.is_some()
    {
        return Err(ApiError::forbidden("owner_takes_none", "The owner of this TIN takes no returns online now."));
    }
    let new = Version {
        account_id: owner,
        id,
        version: 1,
        tin_root: &filed.tin_root,
        branch_code: &filed.branch_code,
        form,
        period,
        family: &filed.form_family,
        period_key: &filed.period_key,
        state: "filed",
        content: &content,
        written_by: bearer.grant_id,
        handed_over: true,
    };
    returns::write(&mut *tx, &state.config, &new).await?;
    firm_drafts::filed(&mut tx, owner, filer, tin, (&filed.form_family, period)).await?;
    mark(&mut tx, id).await?;
    let line = Audit {
        owner_account_id: Some(owner),
        grantee_account_id: Some(filer),
        owner_claim_id: Some(filed.owner_claim_id),
        grantee_claim_id: Some(filed.own_claim_id),
        grant_id: filed.grant_id,
        submission_id: filed.sent.submission_id,
        ticket_jti: filed.ticket_jti,
        ..Audit::default()
    };
    sharing::audit(&mut *tx, "return_given", line).await?;
    tx.commit().await?;
    tracing::info!(filing = %id, account = %filer, owner = %owner, "a filed return was handed over to its owner");
    Ok(no_store_json(done))
}

/// From now on this filing is off the list, and is not handed over again.
async fn mark(tx: &mut sqlx::PgConnection, id: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE filed_returns SET handed_over_at = now() WHERE id = $1").bind(id).execute(tx).await?;
    Ok(())
}
