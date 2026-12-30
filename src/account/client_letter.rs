//! The one mail to a client whom a firm added with an email address
//! (docs/relay-protocol.md, section 10): which firm files for the TIN, and that
//! nothing is needed. One goes to an address for a TIN, whichever firm adds it, once
//! the client is open and can be sent for; then the address is deleted.
//!
//! Its "Not your accountant?" link opens a page and changes nothing. The page's
//! button holds the sending for this one client until staff looked.

use std::time::{Duration, Instant};

use axum::Form;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::account::accounts::Account;
use crate::account::admin::{Line, Source, audit};
use crate::account::app_sign_in::mail_staff;
use crate::account::client_list::email_context;
use crate::account::clients::{self, ROW};
use crate::account::tin::Tin;
use crate::account::web::{internal, same_origin};
use crate::base::config::ManagedTins;
use crate::base::crypto;
use crate::base::state::AppState;
use crate::uptime::keys::hmac_sha256;

/// Where the mail's link leads, with the token behind it.
pub const PAGE: &str = "/not-my-accountant";
const TOKEN: &str = "bzl_";
/// How long one round mails, and the failures in a row that end it.
const ROUND: Duration = Duration::from_secs(120);
const FAILURES: u32 = 3;
const TRIES: i32 = 8;

/// The condition that the client of the firm's row `c` said the firm is not theirs,
/// and staff have not lifted it. It holds for the firm and the TIN, so a client that
/// is stopped and added again is held too.
pub(super) const REPORTED: &str = "EXISTS (SELECT 1 FROM client_letters l WHERE l.account_id = c.account_id
         AND l.tin_root = c.tin_root AND l.branch_code = c.branch_code
         AND l.reported_at IS NOT NULL AND l.lifted_at IS NULL)";

#[derive(sqlx::FromRow)]
struct Client {
    id: Uuid,
    account_id: Uuid,
    tin_root: String,
    branch_code: String,
    email_nonce: Vec<u8>,
    email_ciphertext: Vec<u8>,
    firm: String,
    firm_email: String,
}

/// Mails the clients that wait for it, one at a time; a failure is tried again
/// later. A line is taken right before its mail, so two rounds send none twice.
pub(super) async fn round(state: &AppState) -> anyhow::Result<()> {
    let switch = state.config.managed_tins;
    if switch == ManagedTins::Off {
        return Ok(());
    }
    let take = format!(
        "WITH due AS (
             SELECT m.id FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
             WHERE m.ended_at IS NULL AND m.email_ciphertext IS NOT NULL AND m.letter_at IS NULL
               AND m.letter_try_at <= now() AND m.letter_tries < $1 AND a.banned_at IS NULL AND {ROW}
               AND {} = 'ok'
             ORDER BY m.started_at, m.id LIMIT 1 FOR UPDATE OF m SKIP LOCKED),
         taken AS (
             UPDATE managed_tins m SET letter_at = now(), letter_tries = m.letter_tries + 1,
                 letter_try_at = now() + (m.letter_tries + 1) * interval '1 hour'
             FROM due WHERE m.id = due.id RETURNING m.*)
         SELECT m.id, c.account_id, c.tin_root, c.branch_code, m.email_nonce, m.email_ciphertext,
                fc.registered_name AS firm, a.email AS firm_email
         FROM taken m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
         JOIN tin_claims fc ON fc.id = m.firm_claim_id",
        clients::state_sql(switch)
    );
    let start = Instant::now();
    let mut failures = 0;
    while start.elapsed() < ROUND && failures < FAILURES {
        let client: Option<Client> = sqlx::query_as(&take).bind(TRIES).fetch_optional(&state.db).await?;
        let Some(client) = client else { break };
        match send(state, &client).await {
            Ok(()) => {
                failures = 0;
                sqlx::query("UPDATE managed_tins SET email_nonce = NULL, email_ciphertext = NULL WHERE id = $1")
                    .bind(client.id)
                    .execute(&state.db)
                    .await?;
            }
            Err(error) => {
                failures += 1;
                tracing::error!(line = %client.id, error = ?error, "a firm's client could not be mailed");
                sqlx::query("UPDATE managed_tins SET letter_at = NULL WHERE id = $1")
                    .bind(client.id)
                    .execute(&state.db)
                    .await?;
            }
        }
    }
    Ok(())
}

/// Mails one client, unless this address was told of the TIN before.
async fn send(state: &AppState, client: &Client) -> anyhow::Result<()> {
    let key = &state.config.document_key;
    let address = crypto::open(key, &email_context(client.id), &client.email_nonce, &client.email_ciphertext)?;
    let address = String::from_utf8(address)?;
    let told = format!("client-letter\n{address}\n{}{}", client.tin_root, client.branch_code);
    let token = crypto::new_token(TOKEN);
    let letter: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO client_letters (account_id, tin_root, branch_code, address_hash, token_hash)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (address_hash) DO NOTHING RETURNING id",
    )
    .bind(client.account_id)
    .bind(&client.tin_root)
    .bind(&client.branch_code)
    .bind(hmac_sha256(key, told.as_bytes()).to_vec())
    .bind(crypto::hash(&token))
    .fetch_optional(&state.db)
    .await?;
    let Some(letter) = letter else { return Ok(()) };
    let origin = &state.config.account_origin;
    let text = format!(
        "{} ({}) added your TIN ending in {} as a client in Buwiz, to file BIR returns for it, and says that you \
         authorized them.\n\n\
         Nothing is needed from you.\n\n\
         If you want to see your returns and decide what the firm may do, claim your TIN:\n{origin}/tins/new\n\n\
         Not your accountant? Tell us, and we stop them:\n{origin}{PAGE}/{token}\n\n\
         This is the only mail we send you about this.\n\nBuwiz",
        client.firm,
        client.firm_email,
        client.tin_root.get(6..).unwrap_or_default(),
    );
    let sent = state.mailer.send_notice_once(&address, "An accountant files your taxes with Buwiz", &text).await;
    if sent.is_err() {
        sqlx::query("DELETE FROM client_letters WHERE id = $1").bind(letter).execute(&state.db).await?;
    }
    sent
}

/// A letter whose firm still has the client.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Letter {
    pub id: Uuid,
    account_id: Uuid,
    pub firm: String,
    tin_root: String,
    branch_code: String,
    pub reported: bool,
}

impl Letter {
    /// The TIN by its last digits.
    pub fn ending(&self) -> &str {
        self.tin_root.get(6..).unwrap_or_default()
    }
}

/// The letter of a link. None for one nobody was given, or once the firm has the
/// client no more.
pub async fn by_token(db: impl PgExecutor<'_>, token: &str) -> sqlx::Result<Option<Letter>> {
    if !crypto::is_token(token, TOKEN) {
        return Ok(None);
    }
    sqlx::query_as(&format!(
        "SELECT l.id, l.account_id, fc.registered_name AS firm, l.tin_root, l.branch_code,
                l.reported_at IS NOT NULL AS reported
         FROM client_letters l
         JOIN tin_claims c ON c.account_id = l.account_id AND c.tin_root = l.tin_root AND c.branch_code = l.branch_code
         JOIN managed_tins m ON m.claim_id = c.id AND m.ended_at IS NULL
         JOIN tin_claims fc ON fc.id = m.firm_claim_id
         WHERE l.token_hash = $1 AND {ROW} LIMIT 1"
    ))
    .bind(crypto::hash(token))
    .fetch_optional(db)
    .await
}

#[derive(Deserialize)]
pub(super) struct TellForm {
    #[serde(default)]
    token: String,
}

/// `POST /not-my-accountant`: the page's button. It needs no sign-in, and a second
/// press changes nothing.
pub(super) async fn tell(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<TellForm>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    match report(&state.db, &form.token).await {
        Ok(Some(firm)) => {
            tokio::spawn(async move { mail_reported(&state, firm).await });
        }
        Ok(None) => {}
        Err(error) => return internal(error),
    }
    let token = if crypto::is_token(&form.token, TOKEN) { &*form.token } else { "gone" };
    Redirect::to(&format!("{PAGE}/{token}")).into_response()
}

/// Holds the client's sending and answers the firm, unless that was done before.
async fn report(db: &PgPool, token: &str) -> sqlx::Result<Option<Uuid>> {
    let mut tx = db.begin().await?;
    let Some(letter) = by_token(&mut *tx, token).await? else { return Ok(None) };
    let changed = sqlx::query("UPDATE client_letters SET reported_at = now() WHERE id = $1 AND reported_at IS NULL")
        .bind(letter.id)
        .execute(&mut *tx)
        .await?;
    if changed.rows_affected() == 0 {
        return Ok(None);
    }
    // Buwiz's own line in the firm's history, as when an owner stops a firm.
    let email = sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1")
        .bind(letter.account_id)
        .fetch_one(&mut *tx)
        .await?;
    let tin = masked(&letter.tin_root, &letter.branch_code);
    let line = Line {
        account_id: letter.account_id,
        action: "client_reported",
        old_value: None,
        new_value: Some(&tin),
        source: Source::Web,
        reason: Some("A client said by the link in our mail that this firm is not theirs."),
    };
    audit(&mut tx, &Account { id: letter.account_id, email }, line).await?;
    tx.commit().await?;
    tracing::info!(account = %letter.account_id, letter = %letter.id, "a client said that a firm is not theirs");
    Ok(Some(letter.account_id))
}

async fn mail_reported(state: &AppState, account_id: Uuid) {
    let text = format!(
        "A client said, by the link in our mail, that this firm is not their accountant. Nothing is sent for this \
         client until a person looked and lifted it. The firm's other clients go on.\n\n\
         {}/staff/users/{account_id}?tab=tins",
        state.config.account_origin
    );
    mail_staff(state, "A client says a firm is not theirs", &text).await;
}

fn masked(root: &str, branch: &str) -> String {
    Tin::parse_any(root, branch).map(|tin| tin.masked()).unwrap_or_default()
}

/// A client of a firm that waits for staff after its word.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Reported {
    pub id: Uuid,
    tin_root: String,
    branch_code: String,
    pub reported_at: time::OffsetDateTime,
}

impl Reported {
    pub fn tin(&self) -> String {
        masked(&self.tin_root, &self.branch_code)
    }
}

pub async fn reported(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<Reported>> {
    sqlx::query_as(
        "SELECT id, tin_root, branch_code, reported_at FROM client_letters
         WHERE account_id = $1 AND reported_at IS NOT NULL AND lifted_at IS NULL ORDER BY reported_at, id",
    )
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// Lifts what a client said about the firm, once staff looked. False when that
/// was done before.
pub(super) async fn lift(
    tx: &mut sqlx::PgConnection,
    actor: &Account,
    account_id: Uuid,
    letter: Uuid,
    reason: &str,
) -> sqlx::Result<bool> {
    let client: Option<(String, String)> = sqlx::query_as(
        "UPDATE client_letters SET lifted_at = now()
         WHERE id = $1 AND account_id = $2 AND reported_at IS NOT NULL AND lifted_at IS NULL
         RETURNING tin_root, branch_code",
    )
    .bind(letter)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((root, branch)) = client else { return Ok(false) };
    let tin = masked(&root, &branch);
    let line = Line {
        account_id,
        action: "client_lifted",
        old_value: None,
        new_value: Some(&tin),
        source: Source::Web,
        reason: Some(reason),
    };
    audit(tx, actor, line).await?;
    Ok(true)
}
