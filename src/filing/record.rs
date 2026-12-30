//! The filing record: which returns of a TIN were filed, across the devices
//! of its owner and the accounts the owner shares it with.
//!
//! [`hold`] looks before a ticket is given and writes the return down as
//! being filed; from then on the row follows its send by itself (the
//! triggers of migration 36). `FILING_RECORD` ([`FilingRecord`]) decides
//! what a return that seems filed already does to the ticket: nothing is
//! looked at, the answer carries a warning, or the ticket is refused.
//!
//! What is refused is narrow, because a wrong refusal near a deadline is
//! worse than a warning: only an original of a form filed once for its
//! period, when the app says it is an original and so is the one on record.
//! An amended return, a form filed per payment or sale, and a record that
//! does not say what it was are never refused.

use serde_json::{Map, Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use http::StatusCode;

use crate::account::access;
use crate::account::clients::{self, FILING_ROW, OWNER, ROW};
use crate::account::sharing;
use crate::account::tin::{self, Tin};
use crate::base::config::{Config, FilingRecord};
use crate::base::error::ApiError;
use crate::filing::gate;
use crate::sender::identity::ReturnKey;

/// A return a ticket is asked for.
pub struct Asked<'a> {
    pub account_id: Uuid,
    pub device_id: Uuid,
    /// The asker's own row of the TIN.
    pub claim_id: Uuid,
    pub tin: &'a Tin,
    pub form: &'a str,
    pub period: &'a str,
    /// What the app says; apps from before this say nothing.
    pub amended: Option<bool>,
    pub jti: Uuid,
    pub expires_at: OffsetDateTime,
}

/// A return on record that is the asked one, or stands in for it.
#[derive(sqlx::FromRow)]
struct Known {
    form_family: String,
    period: String,
    amended: Option<bool>,
    state: String,
    filer_account_id: Option<Uuid>,
    device_id: Option<Uuid>,
    ticket_jti: Option<Uuid>,
    filed_at: Option<OffsetDateTime>,
}

impl Known {
    /// How strongly it says that the return is filed.
    fn weight(&self) -> u8 {
        match self.state.as_str() {
            "confirmed" => 4,
            "filed" => 3,
            "maybe" => 2,
            _ => 1,
        }
    }

    fn code(&self) -> &'static str {
        match self.state.as_str() {
            "confirmed" | "filed" => "already_filed",
            "maybe" => "maybe_filed",
            _ => "being_filed",
        }
    }

    fn json(&self, asker: Uuid, owner: Uuid) -> Value {
        json!({
            "form": self.form_family,
            "period": self.period,
            "amended": self.amended,
            "state": state_name(&self.state),
            "by": filed_by(self.filer_account_id, asker, owner),
            "filed_at": self.filed_at.map(OffsetDateTime::unix_timestamp),
        })
    }
}

/// The state as the apps read it.
pub fn state_name(state: &str) -> &'static str {
    match state {
        "confirmed" => "confirmed",
        "filed" => "filed",
        "maybe" => "maybe_filed",
        "held" | "sending" => "being_filed",
        _ => "not_filed",
    }
}

/// Who filed, as `asker` may read it: never which other account.
pub fn filed_by(filer: Option<Uuid>, asker: Uuid, owner: Uuid) -> &'static str {
    match filer {
        Some(filer) if filer == asker => "you",
        Some(filer) if filer == owner => "owner",
        _ => "another_account",
    }
}

fn message(code: &str) -> &'static str {
    match code {
        "already_filed" => "This return was already filed. File it as an amended return if you need to change it.",
        "maybe_filed" => {
            "This return may have been filed: its last send broke off. Check for the BIR's confirmation email first."
        }
        "being_filed" => "This return is being filed already. Wait a few minutes to see how that ends.",
        _ => "Another income tax form was filed for this year, or is being filed now.",
    }
}

/// Where a filing is written and whose it is.
struct On {
    row: Uuid,
    owner: Uuid,
    /// The client's line it is filed for.
    managed_id: Option<Uuid>,
}

/// The asker's own row and account; the owner's, when a live share to file joins
/// the two; or the asker's row for a client, whose owner's account it is once
/// there is one ([`FILING_ROW`]).
async fn owner_of(tx: &mut sqlx::PgConnection, claim_id: Uuid) -> sqlx::Result<On> {
    let (account_id, status): (Uuid, String) =
        sqlx::query_as("SELECT account_id, status FROM tin_claims WHERE id = $1")
            .bind(claim_id)
            .fetch_one(&mut *tx)
            .await?;
    if status != "approved"
        && let Some(grant) = sharing::live_file_grant(&mut *tx, claim_id).await?
    {
        let owner = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
            .bind(grant.owner_claim_id)
            .fetch_one(&mut *tx)
            .await?;
        return Ok(On { row: grant.owner_claim_id, owner, managed_id: None });
    }
    if status != "approved" {
        let line: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(&format!(
            "SELECT m.id, o.account_id FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id AND {ROW}
             LEFT JOIN tin_claims o ON {OWNER} WHERE m.claim_id = $1 AND m.ended_at IS NULL"
        ))
        .bind(claim_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((line, owner)) = line {
            return Ok(On { row: claim_id, owner: owner.unwrap_or(account_id), managed_id: Some(line) });
        }
    }
    Ok(On { row: claim_id, owner: account_id, managed_id: None })
}

/// Looks whether the asked return is on record, refuses its ticket or
/// returns a warning for the answer, and writes it down as being filed. In
/// the ticket's own transaction, one at a time for each return of a TIN, so
/// of two devices that ask at once one sees the other.
pub async fn hold(tx: &mut sqlx::PgConnection, config: &Config, asked: &Asked<'_>) -> Result<Option<Value>, ApiError> {
    if config.filing_record == FilingRecord::Off || asked.tin.is_test() {
        return Ok(None);
    }
    let Some(key) = ReturnKey::of(asked.form, asked.period) else {
        tracing::warn!(form = asked.form, "a return without a key: it is not on the filing record");
        return Ok(None);
    };
    let On { row, owner, managed_id } = owner_of(tx, asked.claim_id).await?;
    let (instead, instead_year) = key.instead.clone().unzip();
    // One lock for the forms that replace one another, one for any other.
    let what = match (&instead, &instead_year) {
        (Some(group), Some(year)) => format!("{group} {year}"),
        _ => format!("{} {}", key.family, key.period),
    };
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 36))")
        .bind(format!("{owner} {}{} {what}", asked.tin.root(), asked.tin.branch()))
        .execute(&mut *tx)
        .await?;

    let amended = asked.amended.or(key.version.map(|_| true));
    let mut warning = None;
    if amended != Some(true) {
        let known = known(tx, config, asked, owner, &key).await?;
        warning = weigh(tx, config, asked, owner, &key, amended, known).await?;
    }
    sqlx::query(
        "INSERT INTO filed_returns (owner_claim_id, filer_account_id, device_id, form_family, period, amended,
             instead, instead_year, state, held_until, ticket_jti, managed_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'held', $9, $10, $11)",
    )
    .bind(row)
    .bind(asked.account_id)
    .bind(asked.device_id)
    .bind(key.family)
    .bind(&key.period)
    .bind(amended)
    .bind(instead)
    .bind(instead_year)
    .bind(asked.expires_at)
    .bind(asked.jti)
    .bind(managed_id)
    .execute(&mut *tx)
    .await?;
    Ok(warning)
}

/// The state of the filing `f` now: a send that nothing ended for 10 minutes
/// broke off, also before the upkeep writes that down
/// ([`crate::filing::submissions::mark_stale_unknown`]).
pub(super) const STATE_NOW: &str = "CASE WHEN f.state = 'sending' AND EXISTS (
        SELECT 1 FROM submissions s WHERE s.id = f.submission_id AND s.status = 'sending'
          AND s.sending_since < now() - interval '10 minutes') THEN 'maybe' ELSE f.state END";

/// The returns on record that are the asked one or replace it, and still
/// count: a hold only while its ticket works and its sender and device may
/// send, a failed send never, an amended return once it was sent. A firm that
/// files for the TIN as for a client is told as the owner is, once there is
/// one. An account the TIN is
/// shared with is shown what it sent itself and, where the share lets it view
/// the asked form, also the other form that was filed in its place.
async fn known(
    tx: &mut sqlx::PgConnection,
    config: &Config,
    asked: &Asked<'_>,
    owner: Uuid,
    key: &ReturnKey,
) -> sqlx::Result<Vec<Known>> {
    let (instead, instead_year) = key.instead.clone().unzip();
    sqlx::query_as(&format!(
        "SELECT f.form_family, f.period, f.amended, {STATE_NOW} AS state, f.filer_account_id, f.device_id,
                f.ticket_jti, f.filed_at
         FROM filed_returns f JOIN tin_claims fo ON fo.id = f.owner_claim_id
         JOIN tin_claims oc ON oc.id = {FILING_ROW}
         WHERE fo.tin_root = $2 AND fo.branch_code = $3 AND oc.account_id = $1
           AND ((f.form_family = $4 AND f.period = $5) OR (f.instead = $6 AND f.instead_year = $7))
           AND (f.amended IS DISTINCT FROM true OR f.state <> 'held')
           AND ($9 = $1 OR f.filer_account_id = $9
                OR EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = $10 AND m.ended_at IS NULL) OR EXISTS (
                 SELECT 1 FROM claim_grants g
                 JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = $9 AND gc.{live}
                 JOIN tin_claims go ON go.id = g.owner_claim_id AND go.account_id = $1 AND go.tin_root = $2
                      AND go.branch_code = $3 AND go.status = 'approved'
                 WHERE g.revoked_at IS NULL AND g.left_at IS NULL AND {may_view}))
           AND (f.state IN ('sending', 'filed', 'confirmed', 'maybe')
                OR (f.state = 'held' AND f.held_until > now()
                    AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.id = f.device_id AND d.revoked_at IS NOT NULL)
                    AND (f.filer_account_id = $1
                         OR EXISTS (SELECT 1 FROM tin_claims c JOIN accounts a ON a.id = c.account_id
                                    WHERE c.id = fo.id AND c.{live} AND {sendable}) OR EXISTS (
                          SELECT 1 FROM claim_grants g JOIN tin_claims gc ON gc.id = g.grantee_claim_id
                          WHERE g.owner_claim_id = oc.id AND gc.account_id = f.filer_account_id
                            AND gc.{live} AND g.role = 'file' AND g.revoked_at IS NULL AND g.left_at IS NULL
                            AND {may_file}))))
         ORDER BY f.created_at DESC",
        live = gate::LIVE_SQL,
        sendable = clients::sendable_sql(config.managed_tins),
        may_file = access::may_file_sql("f.form_family"),
        may_view = access::may_view_sql("$4", "$8")
    ))
    .bind(owner)
    .bind(asked.tin.root())
    .bind(asked.tin.branch())
    .bind(key.family)
    .bind(&key.period)
    .bind(instead)
    .bind(instead_year)
    .bind(config.filing_record_firms)
    .bind(asked.account_id)
    .bind(asked.claim_id)
    .fetch_all(&mut *tx)
    .await
}

/// A return that several accounts sent as an original.
#[derive(Debug, sqlx::FromRow)]
pub struct SentTwice {
    pub tin_root: String,
    pub branch_code: String,
    /// The form and the period, one for each account, in the order of `accounts`.
    pub returns: Vec<String>,
    /// Who sent it. Deleted accounts count as one, without id and email.
    pub accounts: Vec<Option<Uuid>>,
    pub emails: Vec<Option<String>>,
}

impl SentTwice {
    pub fn tin(&self) -> String {
        Tin::parse_any(&self.tin_root, &self.branch_code).expect("stored TINs have the shape of one").masked()
    }
}

/// The returns that more than one account sent, one of them a firm for its client, the
/// last of them in the past 30 days; the newest first. Nobody else hears of it before
/// the TIN has an owner: a warning would tell one firm about the other. An amended
/// return and a form filed for each payment or sale are right to come again; the record of
/// a TIN that the account it belongs to took away itself is shown to nobody until it adds
/// the TIN again; what staff decide about the TIN hides nothing. Where nobody
/// said whether a return is amended, its line says so. No index
/// serves the first step; it runs over the record once.
pub async fn sent_twice(db: &PgPool) -> sqlx::Result<Vec<SentTwice>> {
    sqlx::query_as(&format!(
        "WITH sent AS (
             SELECT fo.tin_root, fo.branch_code, f.filer_account_id, f.managed_id,
                    f.form_family || ' ' || f.period
                        || CASE WHEN f.amended IS NULL THEN ' (maybe amended)' ELSE '' END AS what,
                    coalesce(f.instead || ' ' || f.instead_year, f.form_family || ' ' || f.period) AS once,
                    coalesce(f.filed_at, f.created_at) AS at
             FROM filed_returns f JOIN tin_claims fo ON fo.id = f.owner_claim_id
             JOIN tin_claims oc ON oc.id = {FILING_ROW}
             WHERE (oc.status NOT IN ('removed', 'withdrawn')
                    OR EXISTS (SELECT 1 FROM tin_claims c WHERE c.account_id = oc.account_id
                                 AND c.tin_root = oc.tin_root AND c.branch_code = oc.branch_code AND c.{live}))
               AND f.amended IS DISTINCT FROM true AND f.form_family <> ALL($1)
               AND ({STATE_NOW}) IN ('filed', 'confirmed', 'maybe')),
         by_account AS (
             SELECT tin_root, branch_code, once, filer_account_id, min(what) AS what, max(at) AS at,
                    bool_or(managed_id IS NOT NULL) AS for_client
             FROM sent GROUP BY tin_root, branch_code, once, filer_account_id)
         SELECT b.tin_root, b.branch_code, array_agg(b.what ORDER BY b.at, a.id) AS returns,
                array_agg(a.id ORDER BY b.at, a.id) AS accounts,
                array_agg(a.email ORDER BY b.at, a.id) AS emails
         FROM by_account b LEFT JOIN accounts a ON a.id = b.filer_account_id
         GROUP BY b.tin_root, b.branch_code, b.once
         HAVING count(*) > 1 AND bool_or(b.for_client) AND max(b.at) > now() - interval '30 days'
         ORDER BY max(b.at) DESC, b.tin_root, b.branch_code, b.once LIMIT 20",
        live = gate::LIVE_SQL
    ))
    .bind(ReturnKey::several())
    .fetch_all(db)
    .await
}

/// The refusal or the warning `known` gives, the strongest first.
async fn weigh(
    tx: &mut sqlx::PgConnection,
    config: &Config,
    asked: &Asked<'_>,
    owner: Uuid,
    key: &ReturnKey,
    amended: Option<bool>,
    mut known: Vec<Known>,
) -> Result<Option<Value>, ApiError> {
    let same = |row: &Known| row.form_family == key.family && row.period == key.period;
    let refuses = config.filing_record == FilingRecord::Refuse && amended == Some(false) && !key.several;
    known.sort_by_key(|row| std::cmp::Reverse((same(row), row.weight())));
    let mut warning = None;
    for row in known {
        // Another yearly form that is being filed only warns: it is another
        // return, and its ticket goes on working.
        if row.state == "held" && same(&row) {
            // This device asks again, with a corrected file or after its
            // answer was lost, or the owner asks while a firm's ticket has
            // not started: where a hold refuses, the old ticket stops
            // working first, so only one of the two can be sent. Elsewhere
            // both work, and the second one says so.
            let own = row.device_id == Some(asked.device_id);
            let owners_turn = asked.account_id == owner && row.filer_account_id != Some(owner);
            if refuses
                && (own || owners_turn)
                && let Some(ticket) = row.ticket_jti
                && take_over(tx, ticket).await?
            {
                continue;
            }
        }
        let code = if same(&row) { row.code() } else { "other_form_filed" };
        let filing = row.json(asked.account_id, owner);
        if refuses && same(&row) && row.amended == Some(false) {
            tracing::info!(code, form = key.family, account = %asked.account_id, "ticket refused: the return is on record");
            return Err(ApiError::WithFields {
                status: StatusCode::CONFLICT,
                code,
                message: message(code).to_owned(),
                fields: Map::from_iter([("filing".to_owned(), filing)]),
            });
        }
        warning.get_or_insert_with(|| json!({ "code": code, "message": message(code), "filing": filing }));
    }
    Ok(warning)
}

/// Ends a ticket nothing was sent with, and the sealed return waiting under
/// it. False when it started sending meanwhile.
async fn take_over(tx: &mut sqlx::PgConnection, ticket: Uuid) -> sqlx::Result<bool> {
    sqlx::query("UPDATE tickets SET used_at = now() WHERE jti = $1 AND used_at IS NULL")
        .bind(ticket)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE submissions SET status = 'failed', envelope = NULL, purged_at = now(),
             error = 'this return was sent for again, so this try was dropped; nothing of it was sent'
         WHERE ticket_jti = $1 AND status = 'ready'",
    )
    .bind(ticket)
    .execute(&mut *tx)
    .await?;
    let ended = sqlx::query(
        "UPDATE filed_returns SET state = 'not_filed'
         WHERE ticket_jti = $1 AND state IN ('held', 'not_filed')
           AND NOT EXISTS (SELECT 1 FROM submissions s WHERE s.ticket_jti = $1 AND s.status NOT IN ('failed', 'expired'))",
    )
    .bind(ticket)
    .execute(&mut *tx)
    .await?;
    Ok(ended.rows_affected() == 1)
}

/// Spends a ticket whose TIN row ended, so that only the one given in its
/// place can be sent. False when a return was sealed under it meanwhile.
pub async fn let_go(tx: &mut sqlx::PgConnection, ticket: Uuid) -> sqlx::Result<bool> {
    // Waits for a send that is spending the ticket now; the next line then
    // sees its return.
    sqlx::query("UPDATE tickets SET used_at = coalesce(used_at, now()) WHERE jti = $1")
        .bind(ticket)
        .execute(&mut *tx)
        .await?;
    let sealed: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM submissions WHERE ticket_jti = $1)")
        .bind(ticket)
        .fetch_one(&mut *tx)
        .await?;
    if sealed {
        return Ok(false);
    }
    sqlx::query("UPDATE filed_returns SET state = 'not_filed' WHERE ticket_jti = $1 AND state = 'held'")
        .bind(ticket)
        .execute(&mut *tx)
        .await?;
    Ok(true)
}

/// Startup and hourly upkeep, while the record is on: live sends from before
/// it are written down, as neither original nor amended unless their name
/// says amended, and holds nothing came of are dropped after a day.
pub async fn upkeep(db: &PgPool, config: &Config) -> sqlx::Result<()> {
    if config.filing_record == FilingRecord::Off {
        return Ok(());
    }
    sqlx::query("DELETE FROM filed_returns WHERE state = 'held' AND held_until < now() - interval '1 day'")
        .execute(db)
        .await?;
    #[derive(sqlx::FromRow)]
    struct Sent {
        id: Uuid,
        account_id: Uuid,
        device_id: Option<Uuid>,
        form_type: String,
        period: String,
        state: String,
        ticket_jti: Option<Uuid>,
        filed_at: Option<OffsetDateTime>,
        created_at: OffsetDateTime,
        owner_claim_id: Uuid,
        managed_id: Option<Uuid>,
    }
    let sent: Vec<Sent> = sqlx::query_as(&format!(
        "SELECT s.id, s.account_id, s.device_id, s.form_type, s.period, s.ticket_jti, s.created_at,
                CASE WHEN l.ticket_jti IS NOT NULL THEN 'confirmed' WHEN s.status = 'sent' THEN 'filed'
                     ELSE 'maybe' END AS state,
                coalesce(s.sent_at, l.bir_received_at) AS filed_at, oc.id AS owner_claim_id,
                (SELECT m.id FROM managed_tins m WHERE m.claim_id = oc.id AND oc.status <> 'approved'
                   AND s.created_at >= m.started_at AND (m.ended_at IS NULL OR s.created_at <= m.ended_at) LIMIT 1) AS managed_id
         FROM submissions s
         LEFT JOIN tin_confirmations l ON l.ticket_jti = s.ticket_jti
         JOIN tin_claims oc ON oc.id = coalesce(
             (SELECT a.owner_claim_id FROM grant_audit a
              WHERE a.action = 'filed' AND (a.ticket_jti = s.ticket_jti OR a.submission_id = s.id) LIMIT 1),
             s.claim_id)
         WHERE (s.status = 'sent' AND s.mode = 'live' OR s.status = 'unknown' AND coalesce(s.mode, 'live') = 'live')
           AND oc.tin_root NOT IN ({})
           AND NOT EXISTS (SELECT 1 FROM filed_returns f WHERE f.submission_id = s.id OR f.ticket_jti = s.ticket_jti)",
        tin::test_roots_sql()
    ))
    .fetch_all(db)
    .await?;
    let mut written = 0;
    for send in sent {
        let Some(key) = ReturnKey::of(&send.form_type, &send.period) else { continue };
        let (instead, instead_year) = key.instead.unzip();
        written += sqlx::query(
            "INSERT INTO filed_returns (owner_claim_id, filer_account_id, device_id, form_family, period, amended,
                 instead, instead_year, state, ticket_jti, submission_id, filed_at, created_at, managed_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             ON CONFLICT DO NOTHING",
        )
        .bind(send.owner_claim_id)
        .bind(send.account_id)
        .bind(send.device_id)
        .bind(key.family)
        .bind(&key.period)
        .bind(key.version.map(|_| true))
        .bind(instead)
        .bind(instead_year)
        .bind(&send.state)
        .bind(send.ticket_jti)
        .bind(send.id)
        .bind(send.filed_at)
        .bind(send.created_at)
        .bind(send.managed_id)
        .execute(db)
        .await?
        .rows_affected();
    }
    if written > 0 {
        tracing::info!(written, "filing record: earlier sends written down");
    }
    Ok(())
}
