//! What a firm and the owner of a client's TIN are told, each thing once: the
//! firm's news (docs/relay-protocol.md, section 10) and the mails to both.
//!
//! A note is written from what the clients' lines say now, every hour and right
//! after an answer or a decision of staff, so nothing that happens to a client waits
//! for its note. The mails have fixed words. Of what a firm typed only the
//! client's name goes into one, and only to the firm itself; an owner reads the
//! firm's name as Buwiz checked it.

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::clients::{self, ANSWER_DUE, PAPER, ROW};
use crate::account::firm_questions::asking_sql;
use crate::account::oauth::Bearer;
use crate::account::tin::Tin;
use crate::base::config::ManagedTins;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::cursor;
use crate::filing::returns::{Since, parse_since};
use crate::uptime::keys::manila_day;

/// One page's size, and the mails of one round.
const PAGE: i64 = 100;
const MAILS: i64 = 500;

/// Writes the notes that are due and mails those not mailed yet. A failure is
/// logged: the next round goes on.
pub async fn round(state: &AppState) {
    if let Err(error) = write(&state.db, state.config.managed_tins).await {
        tracing::error!(%error, "notes about clients could not be written");
    }
    if let Err(error) = mail(state).await {
        tracing::error!(%error, "notes about clients could not be mailed");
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

/// Hourly: a round, and notes of 120 days ago go. By then nothing of [`write`]
/// writes them again.
pub async fn upkeep(state: &AppState) -> sqlx::Result<()> {
    round(state).await;
    sqlx::query("DELETE FROM client_notes WHERE at < now() - interval '120 days'").execute(&state.db).await?;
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
            "SELECT c.account_id, m.id, 'claimed', o.id, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now()"
        ),
        format!(
            "SELECT c.account_id, m.id, 'answer_due', o.id, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now() AND {ANSWER_DUE} <= now() + interval '7 days'"
        ),
        format!(
            "SELECT c.account_id, m.id, 'answer_late', o.id, NULL::timestamptz FROM {asking}
             WHERE {ANSWER_DUE} <= now() AND {ANSWER_DUE} > now() - interval '30 days'"
        ),
        format!(
            "SELECT o.account_id, m.id, 'firm_asks', m.id, {ANSWER_DUE} FROM {asking}
             WHERE {ANSWER_DUE} > now()"
        ),
        format!(
            "SELECT o.account_id, m.id, 'firm_asks_due', m.id, {ANSWER_DUE} FROM {asking}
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

/// Mails what waits, each at most five times and for three days. A note is taken
/// before it is sent, so two rounds at once send none twice.
async fn mail(state: &AppState) -> sqlx::Result<()> {
    if state.config.managed_tins == ManagedTins::Off {
        return Ok(());
    }
    let mails: Vec<Mail> = sqlx::query_as(
        "WITH due AS (
             SELECT id FROM client_notes
             WHERE mailed_at IS NULL AND tries < 5 AND at > now() - interval '3 days'
             ORDER BY at, id LIMIT $1 FOR UPDATE SKIP LOCKED),
         taken AS (
             UPDATE client_notes n SET mailed_at = now(), tries = n.tries + 1 FROM due WHERE n.id = due.id RETURNING n.*)
         SELECT n.id, n.what, n.until, a.email AS to, c.registered_name AS client, c.tin_root, c.branch_code,
                fc.registered_name AS firm
         FROM taken n JOIN accounts a ON a.id = n.account_id AND a.banned_at IS NULL
         LEFT JOIN managed_tins m ON m.id = n.managed_id
         LEFT JOIN tin_claims c ON c.id = m.claim_id
         LEFT JOIN tin_claims fc ON fc.id = m.firm_claim_id AND fc.status = 'approved'
         ORDER BY n.at, n.id",
    )
    .bind(MAILS)
    .fetch_all(&state.db)
    .await?;
    for mail in mails {
        let (subject, text) = words(&mail, &state.config.account_origin);
        if let Err(error) = state.mailer.send_notice(&mail.to, subject, &text).await {
            tracing::error!(note = %mail.id, error = ?error, "a note about a client could not be mailed");
            sqlx::query("UPDATE client_notes SET mailed_at = NULL WHERE id = $1")
                .bind(mail.id)
                .execute(&state.db)
                .await?;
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
                "The owner of {client} now has this TIN active on Buwiz.\n\nYou can go on filing for it until {until}. \
                 Before then the owner decides what your firm may do: everything, some forms, or nothing. You will get \
                 a mail with the answer."
            ),
        ),
        "answer_due" => (
            "A client's owner has not answered yet",
            format!(
                "The owner of {client} has not decided yet about your firm.\n\nYou can file for this client until \
                 {until}. After that filing waits for the owner's answer, so ask them to answer in Buwiz."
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
            "Sending for your clients is paused",
            "Buwiz paused sending for your firm's clients while a person looks at it. Returns for your own TINs go on.\
             \n\nQuestions? Write to support@buwiz.com."
                .to_owned(),
        ),
        "lifted" => (
            "Sending for your clients goes on",
            "Buwiz looked at your firm, and you can send for your clients again.".to_owned(),
        ),
        "firm_asks" => (
            "A firm files for your TIN: please decide",
            format!(
                "{firm} has been filing BIR returns for your TIN {tin} as for its client.\n\nPlease decide before \
                 {until}, in the Buwiz app or at {origin}/tins: let it go on with everything, choose the forms, end it, \
                 or tell us that you never hired it. You can file yourself in the meantime."
            ),
        ),
        _ => (
            "Your answer about a firm is due",
            format!(
                "{firm} files BIR returns for your TIN {tin}, and you have not decided about it yet.\n\nFrom {until} on \
                 it can send nothing more for you until you answer, in the Buwiz app or at {origin}/tins. If it files a \
                 return for you soon, answer before then."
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
