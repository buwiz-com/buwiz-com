//! "Report this account": a person tells Buwiz's staff about another account, from
//! something of it that the app shows. The other account is not told. Staff see it on
//! the Overview and on that account's page, with how many accounts blocked it.

use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::admin::required_reason;
use crate::account::app_sign_in::mail_staff_but;
use crate::account::blocks::Of;
use crate::account::claims::DecideError;
use crate::account::notice::Notice;
use crate::account::oauth::Bearer;
use crate::account::roles::{self, Power, Staff};
use crate::account::rules;
use crate::base::config::Config;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;

const MAX_PER_DAY: i64 = 10;
const MAX_CHARS: usize = 1_000;
/// How long a report is kept, looked at or not.
const KEPT: &str = "interval '12 months'";

/// Why, as the app sends it and as staff read it.
const WHY: [(&str, &str); 7] = [
    ("unknown", "They do not know this account"),
    ("pretends", "It pretends to be somebody else"),
    ("no_consent", "It works on their taxes without their consent"),
    ("false_data", "What it entered is false"),
    ("abuse", "Threats, insults or other abuse"),
    ("spam", "Advertising or asking again and again"),
    ("other", "Something else"),
];

/// What the report is about, as staff read it.
const KINDS: [(&str, &str); 9] = [
    ("access_request", "a request"),
    ("invite", "an invitation"),
    ("grant", "a share"),
    ("firm_question", "a firm that files for them"),
    ("filing", "a return it filed"),
    ("suggestion", "a suggestion"),
    ("change", "a change in their tax profile"),
    ("certificate", "a certificate of registration"),
    ("draft", "a draft"),
];

fn words(list: &[(&str, &'static str)], code: &str) -> &'static str {
    list.iter().find(|(name, _)| *name == code).map_or("Something else", |(_, words)| words)
}

fn context(id: Uuid) -> Vec<u8> {
    format!("account-report/{id}").into_bytes()
}

#[derive(Deserialize)]
struct Asked {
    why: String,
    text: Option<String>,
    /// The thing, as [`Of::one`] reads it.
    #[serde(flatten)]
    thing: HashMap<String, Uuid>,
}

/// `POST /api/reports`: `201 {"report": {"id"}}`.
pub async fn add(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let account = &bearer.account;
    rules::check_offered(&state, account.id).await?;
    let bad = |message: &str| ApiError::bad_request("bad_request", message);
    let asked: Asked =
        serde_json::from_slice(&body).map_err(|_| bad("Send one thing with its id, why and, if any, text."))?;
    let (kind, thing_id, of) = Of::one(asked.thing)?;
    if !WHY.iter().any(|(code, _)| *code == asked.why) {
        return Err(bad("why is not one of the reasons."));
    }
    let text = asked.text.as_deref().map(str::trim).filter(|text| !text.is_empty());
    if text.is_some_and(|text| text.chars().count() > MAX_CHARS || text.contains('\0')) {
        return Err(ApiError::bad_request("text_too_long", "Use at most 1,000 characters."));
    }
    let (reported, _) = of.other(&state, account).await?;
    let id = Uuid::new_v4();
    let sealed = match text {
        Some(text) => Some(crypto::seal(&state.config.document_key, &context(id), text.as_bytes())?),
        None => None,
    };
    let (nonce, ciphertext) = sealed.unzip();
    let mut tx = state.db.begin().await?;
    // Both held, so that reports at once count one after another, for either.
    let held: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, email FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE")
            .bind(account.id)
            .bind(reported)
            .fetch_all(&mut *tx)
            .await?;
    let Some((_, reported_email)) = held.into_iter().find(|(id, _)| *id == reported) else {
        return Err(ApiError::not_found());
    };
    let today: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM account_reports WHERE account_id = $1 AND created_at > now() - interval '1 day'",
    )
    .bind(account.id)
    .fetch_one(&mut *tx)
    .await?;
    if today >= MAX_PER_DAY {
        return Err(ApiError::rate_limited(Duration::days(1)));
    }
    // One mail for each account that waits for a look.
    let waits: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account_reports WHERE reported_id = $1 AND done_at IS NULL)")
            .bind(reported)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "INSERT INTO account_reports (id, account_id, reported_id, kind, thing_id, why, nonce, ciphertext)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(account.id)
    .bind(reported)
    .bind(kind)
    .bind(thing_id)
    .bind(&asked.why)
    .bind(nonce)
    .bind(ciphertext)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(report = %id, account = %reported, why = asked.why, "an account reported");
    if !waits {
        let state = state.clone();
        tokio::spawn(async move {
            let text = format!(
                "A person reported an account. What they wrote is on its page.\n\n{}/staff/users/{reported}?tab=account",
                state.config.account_origin
            );
            mail_staff_but(&state, "An account was reported", &text, Some(&reported_email)).await;
        });
    }
    Ok((StatusCode::CREATED, Json(json!({ "report": { "id": id } }))).into_response())
}

/// A report, as staff read it.
pub struct Report {
    pub id: Uuid,
    /// None once the account that made it is gone.
    pub by: Option<(Uuid, String)>,
    pub about: &'static str,
    pub why: &'static str,
    pub text: Option<String>,
    pub created_at: OffsetDateTime,
    /// Once staff looked: when, who, and what they found.
    pub done: Option<Done>,
}

pub struct Done {
    pub at: OffsetDateTime,
    /// None once that account is gone.
    pub by: Option<String>,
    pub note: String,
}

/// What staff read about an account: its reports, those that wait first, and how many
/// accounts blocked it, never which.
#[derive(Default)]
pub struct Standing {
    pub reports: Vec<Report>,
    pub blocks: i64,
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    account_id: Option<Uuid>,
    email: Option<String>,
    kind: String,
    why: String,
    nonce: Option<Vec<u8>>,
    ciphertext: Option<Vec<u8>>,
    created_at: OffsetDateTime,
    done_at: Option<OffsetDateTime>,
    done_by: Option<String>,
    done_note: Option<String>,
}

impl Stored {
    fn text(&self, key: &[u8; 32]) -> anyhow::Result<Option<String>> {
        let (Some(nonce), Some(ciphertext)) = (&self.nonce, &self.ciphertext) else { return Ok(None) };
        Ok(Some(String::from_utf8(crypto::open(key, &context(self.id), nonce, ciphertext)?)?))
    }
}

pub async fn of(db: &PgPool, key: &[u8; 32], account_id: Uuid) -> sqlx::Result<Standing> {
    let stored: Vec<Stored> = sqlx::query_as(
        "SELECT r.id, r.account_id, a.email, r.kind, r.why, r.nonce, r.ciphertext, r.created_at,
                r.done_at, d.email AS done_by, r.done_note
         FROM account_reports r LEFT JOIN accounts a ON a.id = r.account_id LEFT JOIN accounts d ON d.id = r.done_by
         WHERE r.reported_id = $1 ORDER BY r.done_at DESC NULLS FIRST, r.created_at, r.id LIMIT 50",
    )
    .bind(account_id)
    .fetch_all(db)
    .await?;
    let mut reports = Vec::with_capacity(stored.len());
    for report in stored {
        let text = report.text(key).unwrap_or_else(|error| {
            tracing::error!(report = %report.id, error = ?error, "a report's text could not be read");
            Some("(This text could not be read.)".to_owned())
        });
        reports.push(Report {
            id: report.id,
            by: report.account_id.zip(report.email),
            about: words(&KINDS, &report.kind),
            why: words(&WHY, &report.why),
            text,
            created_at: report.created_at,
            done: report.done_at.zip(report.done_note).map(|(at, note)| Done { at, by: report.done_by, note }),
        });
    }
    let blocks = sqlx::query_scalar("SELECT count(DISTINCT account_id) FROM account_blocks WHERE blocked_id = $1")
        .bind(account_id)
        .fetch_one(db)
        .await?;
    Ok(Standing { reports, blocks })
}

/// An account with reports that wait, and how many.
#[derive(sqlx::FromRow)]
pub struct Waiting {
    pub account_id: Uuid,
    pub email: String,
    pub reports: i64,
}

/// Those that staff did not ban yet, the longest first, without the one who reads it.
pub async fn waiting(db: &PgPool, reader: Uuid) -> sqlx::Result<Vec<Waiting>> {
    sqlx::query_as(
        "SELECT a.id AS account_id, a.email, count(*) AS reports
         FROM account_reports r JOIN accounts a ON a.id = r.reported_id WHERE r.done_at IS NULL
           AND a.banned_at IS NULL AND a.id <> $1
         GROUP BY a.id ORDER BY min(r.created_at), a.id LIMIT 20",
    )
    .bind(reader)
    .fetch_all(db)
    .await
}

/// Staff looked at a report, with a note of what they found; never at one about their
/// own account.
pub async fn done(
    db: &PgPool,
    config: &Config,
    actor: &Staff,
    (account_id, report): (Uuid, Uuid),
    note: &str,
) -> Result<Notice, DecideError> {
    let note = required_reason(note)?;
    if account_id == actor.account.id {
        return Err(DecideError::Refused(Notice::OwnAccount));
    }
    let mut tx = db.begin().await?;
    roles::lock(&mut tx).await?;
    if !roles::may(&mut tx, config, actor.account.id, Power::ManageFirms).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    let changed = sqlx::query(
        "UPDATE account_reports SET done_at = now(), done_by = $3, done_note = $4
         WHERE id = $1 AND reported_id = $2 AND done_at IS NULL",
    )
    .bind(report)
    .bind(account_id)
    .bind(actor.account.id)
    .bind(&note)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if changed.rows_affected() == 1 {
        tracing::info!(%report, account = %account_id, actor = %actor.account.id, "a report was looked at");
    }
    Ok(Notice::ReportDone)
}

/// The hourly upkeep: they go after [`KEPT`].
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!("DELETE FROM account_reports WHERE created_at < now() - {KEPT}")).execute(db).await?;
    Ok(())
}
