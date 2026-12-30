//! The filing record as the apps read it (relay-protocol.md, section 5.5):
//! the filings of every TIN the account may see, by cursor; the ones that
//! stand in the way of one return; and the person's word that a send which
//! broke off never arrived. The record itself is [`record`].

use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::clients::FILING_ROW;
use crate::account::oauth::Bearer;
use crate::base::config::{Config, FilingRecord};
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::gate;
use crate::filing::mail_box::no_store_json;
use crate::filing::record::{self, STATE_NOW};
use crate::filing::returns::{Since, parse_since};
use crate::filing::submissions;
use crate::sender::identity::ReturnKey;

/// One page's size.
pub(super) const PAGE: i64 = 100;

/// The filings `$1` may read, as `f`, each with the reader's own row of the
/// TIN as `r`, the row it was written on as `fo` and the owner's as `oc`:
/// everything on record for a TIN active on the account, what others sent for
/// it as for a client too; what the reader sent for a client of its own; through
/// a live share, what the reader sent itself and what the share lets it view,
/// which for a share of the whole TIN is everything
/// when `$2` (`FILING_RECORD_FIRMS`) is true. A share lives as the
/// gate reads it: both rows are live and the owner is not banned.
fn visible() -> String {
    format!(
        "filed_returns f
         JOIN tin_claims fo ON fo.id = f.owner_claim_id
         JOIN tin_claims r ON r.account_id = $1 AND r.tin_root = fo.tin_root AND r.branch_code = fo.branch_code
         JOIN tin_claims oc ON oc.id = {FILING_ROW}
         WHERE ((oc.account_id = $1 AND r.status = 'approved')
                OR (fo.account_id = $1 AND r.{live} AND EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = r.id))
                OR (oc.account_id <> $1 AND r.{live} AND EXISTS (
                      SELECT 1 FROM claim_grants g JOIN tin_claims gc ON gc.id = g.owner_claim_id
                      JOIN accounts oa ON oa.id = gc.account_id AND oa.banned_at IS NULL
                      WHERE g.grantee_claim_id = r.id AND g.revoked_at IS NULL AND g.left_at IS NULL
                        AND gc.account_id = oc.account_id AND gc.status = 'approved'
                        AND (f.filer_account_id = $1 OR {may_view}))))",
        live = gate::LIVE_SQL,
        may_view = access::may_view_sql("f.form_family", "$2")
    )
}

/// What decides which filings `reader` may read, as a short text that changes
/// with it: the TINs active on the account, the live shares with what they
/// allow, and `firms`. It
/// goes with the cursor: a filing that comes into sight has not changed, so
/// the reader's place in the list says nothing about it.
async fn sight(db: &PgPool, reader: Uuid, firms: bool) -> sqlx::Result<String> {
    sqlx::query_scalar(&format!(
        "SELECT left(md5(coalesce(string_agg(one, ' ' ORDER BY one), '')), 12) FROM (
             SELECT r.id::text AS one FROM tin_claims r WHERE r.account_id = $1 AND (r.status = 'approved'
                 OR (r.{live} AND EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = r.id)))
             UNION ALL
             SELECT concat(g.id, $2::boolean, g.access, (SELECT string_agg(gf.form_family, ',' ORDER BY gf.form_family)
                                                         FROM grant_forms gf WHERE gf.grant_id = g.id))
             FROM claim_grants g
             JOIN tin_claims r ON r.id = g.grantee_claim_id AND r.account_id = $1 AND r.{live}
             JOIN tin_claims gc ON gc.id = g.owner_claim_id AND gc.status = 'approved'
             JOIN accounts oa ON oa.id = gc.account_id AND oa.banned_at IS NULL
             WHERE g.revoked_at IS NULL AND g.left_at IS NULL) seen",
        live = gate::LIVE_SQL
    ))
    .bind(reader)
    .bind(firms)
    .fetch_one(db)
    .await
}

/// Of the filings [`visible`] or those to hand over, `$1` the reader. `held` past
/// its time is a ticket nothing came of.
pub(super) fn columns() -> String {
    format!(
        "f.id, r.id AS profile_id, f.form_family, f.period, f.amended, f.filed_at, f.changed_at,
         CASE WHEN f.state = 'held' AND f.held_until <= now() THEN 'not_filed' ELSE {STATE_NOW} END AS state,
         CASE WHEN f.state = 'held' AND f.held_until > now() THEN f.held_until END AS held_until,
         f.filer_account_id, f.ticket_jti, oc.account_id AS owner,
         oc.account_id = $1 AND EXISTS (
             SELECT 1 FROM managed_tins m WHERE m.id = f.managed_id AND m.ended_as = 'not_hired' AND m.ended_by = $1) AS not_hired"
    )
}

#[derive(sqlx::FromRow)]
pub(super) struct Filing {
    id: Uuid,
    profile_id: Uuid,
    form_family: String,
    period: String,
    amended: Option<bool>,
    state: String,
    held_until: Option<OffsetDateTime>,
    filed_at: Option<OffsetDateTime>,
    changed_at: OffsetDateTime,
    filer_account_id: Option<Uuid>,
    ticket_jti: Option<Uuid>,
    owner: Uuid,
    /// The reader said of the firm that sent it that it is not theirs.
    not_hired: bool,
}

impl Filing {
    fn json(&self, reader: Uuid) -> Value {
        // The ticket is the sender's own: by it an app finds its return.
        let sent_by_reader = self.filer_account_id == Some(reader);
        let mut filing = json!({
            "id": self.id,
            "ticket": self.ticket_jti.filter(|_| sent_by_reader),
            "tax_profile_id": self.profile_id,
            "form": self.form_family,
            "period": self.period,
            "amended": self.amended,
            "state": record::state_name(&self.state),
            "by": record::filed_by(self.filer_account_id, reader, self.owner),
            "until": self.held_until.map(OffsetDateTime::unix_timestamp),
            "filed_at": self.filed_at.map(OffsetDateTime::unix_timestamp),
            "changed_at": self.changed_at.unix_timestamp(),
        });
        if self.not_hired {
            filing["not_hired"] = json!(true);
        }
        filing
    }
}

/// The app alone, within its limit.
pub(super) fn check(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    bearer.require_app()?;
    state.profile_limits.filings.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// `GET /api/filings`: what changed after `since`, oldest change first. From
/// the start again, and says so, once the reader may read other filings than
/// when `since` was given ([`sight`]).
pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check(&state, &bearer)?;
    let (place, seen) = parse_since(&query)?;
    if state.config.filing_record == FilingRecord::Off {
        return Ok(no_store_json(json!({ "filings": [], "next": null, "more": false })));
    }
    let reader = bearer.account.id;
    let sight = sight(&state.db, reader, state.config.filing_record_firms).await?;
    let since = place.filter(|_| seen == sight);
    let filings: Vec<Filing> = sqlx::query_as(&format!(
        "SELECT {} FROM {} AND ($3::timestamptz IS NULL OR (f.changed_at, f.id) > ($3, $4))
         ORDER BY f.changed_at, f.id LIMIT $5",
        columns(),
        visible()
    ))
    .bind(reader)
    .bind(state.config.filing_record_firms)
    .bind(since.map(|(at, _)| at))
    .bind(since.map(|(_, id)| id))
    .bind(PAGE + 1)
    .fetch_all(&state.db)
    .await?;
    let mut answer = page(filings, since, reader, &sight);
    answer["from_start"] = json!(since.is_none());
    Ok(no_store_json(answer))
}

/// A page of the filings read, one more than fits when there is more.
pub(super) fn page(mut filings: Vec<Filing>, since: Option<cursor::Cursor>, reader: Uuid, sight: &str) -> Value {
    let more = filings.len() as i64 > PAGE;
    filings.truncate(PAGE as usize);
    let last = filings.last().map(|filing| (filing.changed_at, filing.id));
    let next = cursor::encode_with(cursor::next(last, since, more, OffsetDateTime::now_utc()), sight);
    let items: Vec<Value> = filings.iter().map(|filing| filing.json(reader)).collect();
    json!({ "filings": items, "next": next, "more": more })
}

/// The filings on record for one return of the TIN of `profile_id`, those
/// of a form that replaces it for the year too, newest first. None when the
/// texts name no return a form is filed for.
pub async fn of_return(
    db: &PgPool,
    config: &Config,
    reader: Uuid,
    profile_id: Uuid,
    form: &str,
    period: &str,
) -> sqlx::Result<Option<Vec<Value>>> {
    let Some(key) = ReturnKey::of(form, period) else { return Ok(None) };
    if config.filing_record == FilingRecord::Off {
        return Ok(Some(Vec::new()));
    }
    let (instead, instead_year) = key.instead.unzip();
    let filings: Vec<Filing> = sqlx::query_as(&format!(
        "SELECT {} FROM {} AND r.id = $3
           AND ((f.form_family = $4 AND f.period = $5) OR (f.instead = $6 AND f.instead_year = $7))
           AND f.state <> 'not_filed' AND (f.state <> 'held' OR f.held_until > now())
         ORDER BY f.created_at DESC LIMIT {PAGE}",
        columns(),
        visible()
    ))
    .bind(reader)
    .bind(config.filing_record_firms)
    .bind(profile_id)
    .bind(key.family)
    .bind(&key.period)
    .bind(instead)
    .bind(instead_year)
    .fetch_all(db)
    .await?;
    Ok(Some(filings.iter().map(|filing| filing.json(reader)).collect()))
}

#[derive(Deserialize)]
pub struct Return {
    form: String,
    period: String,
}

/// `GET /api/tax-profiles/{id}/filings?form=&period=`: is this return on
/// record?
pub async fn one_return(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    Query(asked): Query<Return>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check(&state, &bearer)?;
    let reader = bearer.account.id;
    let own: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tin_claims WHERE id = $1 AND account_id = $2)")
        .bind(profile_id)
        .bind(reader)
        .fetch_one(&state.db)
        .await?;
    if !own {
        return Err(ApiError::not_found());
    }
    let filings = of_return(&state.db, &state.config, reader, profile_id, &asked.form, &asked.period)
        .await?
        .ok_or(ApiError::bad_request("bad_return", "form or period is not valid for a BIR return"))?;
    Ok(no_store_json(json!({ "filings": filings })))
}

/// `POST /api/filings/{id}/not-arrived`: the person says that a send which
/// broke off never reached the BIR, so the return may be filed again. Only
/// the TIN's owner and the account that sent it, and only for `maybe_filed`.
/// The BIR's letter still corrects it.
pub async fn not_arrived(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    check(&state, &bearer)?;
    let reader = bearer.account.id;
    if state.config.filing_record == FilingRecord::Off {
        return Err(ApiError::not_found());
    }
    let mut tx = state.db.begin().await?;
    // One the server lost is written down as broken off first.
    let ticket: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT f.ticket_jti FROM filed_returns f JOIN tin_claims fo ON fo.id = f.owner_claim_id
         JOIN tin_claims oc ON oc.id = {FILING_ROW}
         WHERE f.id = $1 AND $2 IN (oc.account_id, f.filer_account_id) AND f.state = 'sending'"
    ))
    .bind(id)
    .bind(reader)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    if ticket.is_some() {
        submissions::mark_stale_unknown(&mut *tx, ticket).await?;
    }
    let changed = sqlx::query(&format!(
        "UPDATE filed_returns f SET state = 'not_filed' FROM tin_claims fo, tin_claims oc
         WHERE f.id = $1 AND fo.id = f.owner_claim_id AND oc.id = {FILING_ROW}
           AND $2 IN (oc.account_id, f.filer_account_id) AND f.state = 'maybe'"
    ))
    .bind(id)
    .bind(reader)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let filing: Filing = sqlx::query_as(&format!(
        "SELECT {} FROM {} AND f.id = $3 AND $1 IN (oc.account_id, f.filer_account_id)
         ORDER BY r.created_at DESC LIMIT 1",
        columns(),
        visible()
    ))
    .bind(reader)
    .bind(state.config.filing_record_firms)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;
    if filing.state != "not_filed" {
        return Err(ApiError::conflict("not_maybe_filed", "only a send that broke off can be marked as not arrived"));
    }
    tx.commit().await?;
    if changed > 0 {
        tracing::info!(filing = %id, account = %reader, "a send that broke off was marked as not arrived");
    }
    Ok(no_store_json(json!({ "filing": filing.json(reader) })))
}
