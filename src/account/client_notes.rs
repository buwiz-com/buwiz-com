//! What a firm and the owner of a client's TIN are told, each thing once: the
//! firm's news (docs/relay-protocol.md, section 10) and the mails to both.
//!
//! A note is written from what the clients' lines say now, every hour and right
//! after an answer or a decision of staff, so nothing that happens to a client waits
//! for its note. The mails have fixed words. Of what a firm typed only the
//! client's name goes into one, and only to the firm itself; an owner reads the
//! firm's name as Buwiz checked it.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::client_letter;
use crate::account::clients::{self, ANSWER_DUE, OWNER, PAPER, ROW};
use crate::account::firm_questions::asking_sql;
use crate::account::firms;
use crate::account::oauth::Bearer;
use crate::account::tin::Tin;
use crate::base::config::ManagedTins;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::returns::{Since, parse_since};
use crate::uptime::keys::manila_day;

/// One page's size.
const PAGE: i64 = 100;
/// How long one round mails, and the failures in a row that end it.
const ROUND: Duration = Duration::from_secs(120);
const FAILURES: u32 = 3;
/// A note's tries, each later than the one before by an hour more.
const TRIES: i32 = 8;
/// What a note about an owner's answer is told once for: the client's line and this
/// activation of the TIN, from which its days count.
const ACTIVATION: &str = "md5(concat_ws(' ', m.id, o.id, extract(epoch FROM o.decided_at)))::uuid";

/// Writes the notes that are due and mails those not mailed yet. A failure is
/// logged: the next round goes on.
pub async fn round(state: &AppState) {
    if let Err(error) = write(&state.db, state.config.managed_tins).await {
        tracing::error!(%error, "notes about clients could not be written");
    }
    if let Err(error) = mail(state).await {
        tracing::error!(%error, "notes about clients could not be mailed");
    }
    if let Err(error) = client_letter::round(state).await {
        tracing::error!(error = ?error, "clients of firms could not be mailed");
    }
}

/// [`round`] beside the answer that is on its way.
pub(super) fn soon(state: &AppState) {
    if state.config.managed_tins == ManagedTins::Off {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move { round(&state).await });
}

/// Hourly: a round, which nothing waits for. Notes of 120 days ago go, and by then
/// nothing of [`write`] writes them again, as do the TINs a firm looked up more than
/// 31 days ago: staff read 30.
pub async fn upkeep(state: &AppState) -> sqlx::Result<()> {
    soon(state);
    client_letter::upkeep(&state.db).await?;
    sqlx::query("DELETE FROM client_notes WHERE at < now() - interval '120 days'").execute(&state.db).await?;
    sqlx::query("DELETE FROM client_looks WHERE day < current_date - 31").execute(&state.db).await?;
    Ok(())
}

async fn write(db: &PgPool, switch: ManagedTins) -> sqlx::Result<()> {
    if switch == ManagedTins::Off {
        return Ok(());
    }
    let offered = clients::offered_sql(switch);
    let asking = asking_sql(switch);
    // Each only for a while after its time, so that a server which starts with
    // old lines tells nothing stale.
    let notes = [
        format!(
            "SELECT c.account_id, m.id, 'claimed', {ACTIVATION}, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now()"
        ),
        format!(
            "SELECT c.account_id, m.id, 'answer_due', {ACTIVATION}, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now() AND {ANSWER_DUE} <= now() + interval '7 days'"
        ),
        format!(
            "SELECT c.account_id, m.id, 'answer_late', {ACTIVATION}, NULL::timestamptz FROM {asking}
             WHERE {ANSWER_DUE} <= now() AND {ANSWER_DUE} > now() - interval '30 days'"
        ),
        format!(
            "SELECT o.account_id, m.id, 'firm_asks', {ACTIVATION}, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now()"
        ),
        format!(
            "SELECT o.account_id, m.id, 'firm_asks_due', {ACTIVATION}, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now() AND {ANSWER_DUE} <= now() + interval '7 days'"
        ),
        format!(
            "SELECT c.account_id, m.id, CASE WHEN m.cor_due_at > now() THEN 'cor_due' ELSE 'cor_late' END, m.id,
                    CASE WHEN m.cor_due_at > now() THEN m.cor_due_at END
             FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id AND {ROW}
             JOIN accounts a ON a.id = c.account_id AND {offered}
             WHERE m.ended_at IS NULL AND m.opened_at IS NOT NULL AND NOT {PAPER}
               AND m.cor_due_at > now() - interval '30 days' AND m.cor_due_at <= now() + interval '7 days'"
        ),
        // A firm is not told that an owner never hired it.
        format!(
            "SELECT c.account_id, m.id, CASE m.ended_as WHEN 'managed' THEN 'allowed_all' WHEN 'forms' THEN 'allowed_forms'
                                                        ELSE 'ended' END, m.id, NULL::timestamptz
             FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
             JOIN accounts a ON a.id = c.account_id AND {offered}
             WHERE m.ended_as IN ('managed', 'forms', 'ended', 'not_hired') AND m.ended_at > now() - interval '30 days'"
        ),
        format!(
            "SELECT l.account_id, NULL::uuid, CASE l.action WHEN 'firm_frozen' THEN 'frozen' ELSE 'lifted' END, l.id,
                    NULL::timestamptz
             FROM account_audit l JOIN accounts a ON a.id = l.account_id AND {offered}
             WHERE l.action IN ('firm_frozen', 'firm_lifted') AND l.created_at > now() - interval '7 days'
             ORDER BY l.created_at"
        ),
    ];
    for note in notes {
        sqlx::query(&format!(
            "INSERT INTO client_notes (account_id, managed_id, what, about, until) {note}
             ON CONFLICT ON CONSTRAINT client_notes_once DO NOTHING"
        ))
        .execute(db)
        .await?;
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Mail {
    id: Uuid,
    account_id: Uuid,
    what: String,
    until: Option<OffsetDateTime>,
    to: String,
    /// As the firm typed it.
    client: Option<String>,
    tin_root: Option<String>,
    branch_code: Option<String>,
    /// The name of the firm's business TIN, while that is active.
    firm: Option<String>,
}

/// Passes over the mails that no longer hold: the owner answered, the TIN is not
/// active any more, the day is over, the paper is there, or the firm was stopped or
/// lifted since; and those of three days ago. The firm reads its news all the same.
async fn pass_over(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "UPDATE client_notes n SET mailed_at = now()
         WHERE n.mailed_at IS NULL AND (n.until <= now() OR n.at < now() - interval '3 days'
            OR (n.what IN ('claimed', 'answer_due', 'answer_late', 'firm_asks', 'firm_asks_due') AND NOT EXISTS (
                    SELECT 1 FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN tin_claims o ON {OWNER}
                    WHERE m.id = n.managed_id AND m.ended_at IS NULL AND {ROW}))
            OR (n.what IN ('cor_due', 'cor_late') AND NOT EXISTS (
                    SELECT 1 FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
                    WHERE m.id = n.managed_id AND m.ended_at IS NULL AND {ROW} AND NOT {PAPER}))
            OR (n.what IN ('frozen', 'lifted') AND (n.what = 'frozen') <> {}))",
        firms::frozen_sql("n.account_id")
    ))
    .execute(db)
    .await?;
    Ok(())
}

/// Mails what waits, one at a time, those never tried first. An account whose mail failed waits for the next
/// round, so it holds nobody else up; when several fail, the round ends. A note is taken right before it is sent, so
/// two rounds at once send none twice and a restart loses one at most.
async fn mail(state: &AppState) -> sqlx::Result<()> {
    if state.config.managed_tins == ManagedTins::Off {
        return Ok(());
    }
    pass_over(&state.db).await?;
    let start = Instant::now();
    let mut failures = 0;
    let mut failed: Vec<Uuid> = Vec::new();
    while start.elapsed() < ROUND && failures < FAILURES {
        let mail: Option<Mail> = sqlx::query_as(
            "WITH due AS (
                 SELECT n.id FROM client_notes n JOIN accounts a ON a.id = n.account_id AND a.banned_at IS NULL
                 WHERE n.mailed_at IS NULL AND n.try_at <= now() AND n.tries < $1 AND n.account_id <> ALL($2)
                 ORDER BY n.tries, n.at, n.id LIMIT 1 FOR UPDATE OF n SKIP LOCKED),
             taken AS (
                 UPDATE client_notes n SET mailed_at = now(), tries = n.tries + 1,
                     try_at = now() + (n.tries + 1) * interval '1 hour'
                 FROM due WHERE n.id = due.id RETURNING n.*)
             SELECT n.id, n.account_id, n.what, n.until, a.email AS to, c.registered_name AS client, c.tin_root, c.branch_code,
                    fc.registered_name AS firm
             FROM taken n JOIN accounts a ON a.id = n.account_id
             LEFT JOIN managed_tins m ON m.id = n.managed_id
             LEFT JOIN tin_claims c ON c.id = m.claim_id
             LEFT JOIN tin_claims fc ON fc.id = m.firm_claim_id AND fc.status = 'approved'",
        )
        .bind(TRIES)
        .bind(&failed)
        .fetch_optional(&state.db)
        .await?;
        let Some(mail) = mail else { break };
        let (subject, text) = words(&mail, &state.config.account_origin);
        match state.mailer.send_notice_once(&mail.to, subject, &text).await {
            Ok(true) => failures = 0,
            Ok(false) => failures += 1,
            Err(error) => {
                failures += 1;
                failed.push(mail.account_id);
                tracing::error!(note = %mail.id, error = ?error, "a note about a client could not be mailed");
                sqlx::query("UPDATE client_notes SET mailed_at = NULL WHERE id = $1")
                    .bind(mail.id)
                    .execute(&state.db)
                    .await?;
            }
        }
    }
    Ok(())
}

/// The subject and text of a note, without a whole TIN.
fn words(mail: &Mail, origin: &str) -> (&'static str, String) {
    let tin = match (&mail.tin_root, &mail.branch_code) {
        (Some(root), Some(branch)) => Tin::parse_any(root, branch).map(|tin| tin.masked()).unwrap_or_default(),
        _ => String::new(),
    };
    let client = format!("{} ({tin})", mail.client.as_deref().unwrap_or("A client"));
    let firm = mail.firm.as_deref().unwrap_or("An accounting firm");
    let until = mail.until.map(day).unwrap_or_default();
    let (subject, text) = match mail.what.as_str() {
        "claimed" => (
            "The owner of a client's TIN is now on Buwiz",
            format!(
                "The owner of {client} now has this TIN active on Buwiz.\n\nUntil {until} nothing changes in what your firm \
                 can file for it. Before then the owner decides about your firm, and you will get a mail with the answer."
            ),
        ),
        "answer_due" => (
            "A client's owner has not answered yet",
            format!(
                "The owner of {client} has not decided yet about your firm.\n\nAfter {until} nothing is sent for this client \
                 until the owner answers, so ask them to answer in the Buwiz app."
            ),
        ),
        "answer_late" => (
            "Filing for a client waits for its owner",
            format!(
                "The owner of {client} did not decide about your firm in time, so nothing is sent for this client now. \
                 It goes on as soon as the owner answers in Buwiz."
            ),
        ),
        "cor_due" => (
            "A client's certificate is due",
            format!(
                "The certificate of registration (COR) of {client} is due on {until}. For a person without one, the \
                 TIN ID is enough.\n\nAdd it in the Buwiz app. After that day nothing is sent for this client until it \
                 is there."
            ),
        ),
        "cor_late" => (
            "Filing for a client waits for its certificate",
            format!(
                "The certificate of registration (COR) of {client} is not in Buwiz, so nothing is sent for this client \
                 now. Add it in the Buwiz app, or the TIN ID for a person without one, and it goes on."
            ),
        ),
        "allowed_all" => (
            "A client lets your firm go on",
            format!("The owner of {client} lets your firm do everything for this TIN: every form and the tax profile."),
        ),
        "allowed_forms" => (
            "A client chose what your firm may do",
            format!(
                "The owner of {client} chose the forms your firm may work on. Open the TIN in the Buwiz app to see them."
            ),
        ),
        "ended" => (
            "Your firm no longer files for a client",
            format!(
                "The owner of {client} decided that your firm no longer files for this TIN. What you filed stays on \
                 your own devices."
            ),
        ),
        "frozen" => (
            "Sending for clients and shared TINs is paused",
            "Buwiz paused sending for your firm's clients and for TINs shared with you while a person looks at it. Returns \
             for your own TINs go on.\
             \n\nQuestions? Write to support@buwiz.com."
                .to_owned(),
        ),
        "lifted" => (
            "Sending for clients and shared TINs goes on",
            "Buwiz looked at it, and you can send for your clients and for TINs shared with you again.".to_owned(),
        ),
        "firm_asks" => (
            "A firm has your TIN as its client: please decide",
            format!(
                "{firm} added your TIN {tin} as its client in Buwiz, to file BIR returns for it.\n\nPlease decide before \
                 {until}, in the Buwiz app or at {origin}/tins: what the firm may do for you, or that it does nothing \
                 more, or that you never hired it. You also see there what it filed. You can file yourself in the meantime."
            ),
        ),
        _ => (
            "Your answer about a firm is due",
            format!(
                "{firm} has your TIN {tin} as its client in Buwiz, and you have not decided about it yet.\n\nAfter {until} it \
                 can send nothing for you until you answer, in the Buwiz app or at {origin}/tins. If you count on it for a return soon, answer \
                 before then."
            ),
        ),
    };
    (subject, format!("{text}\n\nBuwiz"))
}

/// A day in Manila, as "5 January 2027".
fn day(at: OffsetDateTime) -> String {
    let day = manila_day(at);
    format!("{} {} {}", day.day(), day.month(), day.year())
}

#[derive(sqlx::FromRow)]
struct News {
    id: Uuid,
    at: OffsetDateTime,
    what: String,
    until: Option<OffsetDateTime>,
    claim_id: Option<Uuid>,
    name: Option<String>,
}

/// `GET /api/clients/news`: what happened to the firm's clients, oldest first.
pub async fn news(
    State(state): State<AppState>,
    Query(query): Query<Since>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.filings.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let (since, _) = parse_since(&query)?;
    let mut news: Vec<News> = if clients::offered(&state.db, bearer.account.id, state.config.managed_tins).await? {
        sqlx::query_as(
            "SELECT n.id, n.at, n.what, n.until, m.claim_id, c.registered_name AS name
             FROM client_notes n LEFT JOIN managed_tins m ON m.id = n.managed_id LEFT JOIN tin_claims c ON c.id = m.claim_id
             WHERE n.account_id = $1 AND n.what NOT IN ('answer_due', 'cor_due', 'firm_asks', 'firm_asks_due')
               AND ($2::timestamptz IS NULL OR (n.at, n.id) > ($2, $3))
             ORDER BY n.at, n.id LIMIT $4",
        )
        .bind(bearer.account.id)
        .bind(since.map(|(at, _)| at))
        .bind(since.map(|(_, id)| id))
        .bind(PAGE + 1)
        .fetch_all(&state.db)
        .await?
    } else {
        Vec::new()
    };
    let more = news.len() as i64 > PAGE;
    news.truncate(PAGE as usize);
    let last = news.last().map(|news| (news.at, news.id));
    let next = cursor::encode(cursor::next(last, since, more, OffsetDateTime::now_utc()));
    let news: Vec<Value> = news
        .iter()
        .map(|news| {
            json!({
                "id": news.id,
                "at": news.at.unix_timestamp(),
                "tax_profile_id": news.claim_id,
                "name": news.name,
                "what": news.what,
                "until": news.until.map(OffsetDateTime::unix_timestamp),
            })
        })
        .collect();
    Ok(Json(json!({ "news": news, "next": next, "more": more })).into_response())
}
