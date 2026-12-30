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
use crate::account::clients::{self, OWNER, ROW};
use crate::account::tin::Tin;
use crate::account::web::{internal, same_origin};
use crate::base::config::ManagedTins;
use crate::base::crypto;
use crate::base::state::AppState;
use crate::uptime::keys::hmac_sha256;

/// Where the mail's link leads, with the token behind it.
pub const PAGE: &str = "/not-my-accountant";
const TOKEN: &str = "bzl_";
/// How long one round mails.
const ROUND: Duration = Duration::from_secs(120);
/// A client's tries, each an hour later than the one before: nine days in all.
const TRIES: i32 = 20;
/// The failures of one firm's clients that leave the rest of them to the next round,
/// and those in a row that end the round.
const OF_ONE_FIRM: usize = 3;
const FAILURES: usize = 9;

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
    letter_tries: i32,
    firm: String,
    firm_email: String,
}

/// Mails the clients that wait for it, one at a time, those never tried first. A
/// failure is tried again later, the last one takes the address along. A line that
/// is taken comes back in an hour at the earliest, so a restart loses none.
pub(super) async fn round(state: &AppState) -> anyhow::Result<()> {
    let switch = state.config.managed_tins;
    if switch == ManagedTins::Off {
        return Ok(());
    }
    let take = format!(
        "WITH due AS (
             SELECT m.id FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
             WHERE m.ended_at IS NULL AND m.email_ciphertext IS NOT NULL AND m.letter_try_at <= now()
               AND a.id <> ALL($1) AND a.banned_at IS NULL AND {ROW} AND {} = 'ok'
             ORDER BY m.letter_tries, m.letter_try_at, m.id LIMIT 1 FOR UPDATE OF m SKIP LOCKED),
         taken AS (
             UPDATE managed_tins m SET letter_tries = m.letter_tries + 1,
                 letter_try_at = now() + (m.letter_tries + 1) * interval '1 hour'
             FROM due WHERE m.id = due.id RETURNING m.*)
         SELECT m.id, c.account_id, c.tin_root, c.branch_code, m.email_nonce, m.email_ciphertext, m.letter_tries,
                fc.registered_name AS firm, a.email AS firm_email
         FROM taken m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
         JOIN tin_claims fc ON fc.id = m.firm_claim_id",
        clients::state_sql(switch)
    );
    let start = Instant::now();
    let mut failures = 0;
    let mut failed: Vec<Uuid> = Vec::new();
    while start.elapsed() < ROUND && failures < FAILURES {
        let held: Vec<Uuid> = failed
            .iter()
            .copied()
            .filter(|firm| failed.iter().filter(|other| *other == firm).count() >= OF_ONE_FIRM)
            .collect();
        let client: Option<Client> = sqlx::query_as(&take).bind(&held).fetch_optional(&state.db).await?;
        let Some(client) = client else { break };
        let done = match send(state, &client).await {
            Ok(Sent::Done) => {
                failures = 0;
                true
            }
            Ok(Sent::Elsewhere) => false,
            Ok(Sent::Unclear) => {
                failures += 1;
                true
            }
            Err(error) => {
                failures += 1;
                failed.push(client.account_id);
                tracing::error!(line = %client.id, error = ?error, "a firm's client could not be mailed");
                client.letter_tries >= TRIES
            }
        };
        if done {
            sqlx::query(
                "UPDATE managed_tins SET letter_at = now(), email_nonce = NULL, email_ciphertext = NULL WHERE id = $1",
            )
            .bind(client.id)
            .execute(&state.db)
            .await?;
        }
    }
    Ok(())
}

/// Deletes the addresses that wait for no mail any more: the TIN has an owner, who is
/// asked in the app and by mail, or the client was added 90 days ago.
pub(super) async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "UPDATE managed_tins m SET letter_at = now(), email_nonce = NULL, email_ciphertext = NULL FROM tin_claims c
         WHERE c.id = m.claim_id AND m.email_ciphertext IS NOT NULL
           AND (m.started_at < now() - interval '90 days' OR c.status = 'approved'
                OR EXISTS (SELECT 1 FROM tin_claims o WHERE {OWNER}))"
    ))
    .execute(db)
    .await?;
    Ok(())
}

/// What became of one client's mail.
enum Sent {
    /// It went, now or before.
    Done,
    /// It may have gone, and is not sent again.
    Unclear,
    /// Another round is mailing the address.
    Elsewhere,
}

/// Mails one client, unless this address was told of the TIN before.
async fn send(state: &AppState, client: &Client) -> anyhow::Result<Sent> {
    let key = &state.config.document_key;
    let address = crypto::open(key, &email_context(client.id), &client.email_nonce, &client.email_ciphertext)?;
    let address = String::from_utf8(address)?;
    let told =
        hmac_sha256(key, format!("client-letter\n{address}\n{}{}", client.tin_root, client.branch_code).as_bytes());
    // The same link at every try, should one mail have gone that seemed to fail. After a
    // restart another firm leaves the letter to the first one, whose link may be out.
    let token = [b"client-letter-link\n".as_slice(), client.account_id.as_bytes().as_slice(), told.as_slice()].concat();
    let token = crypto::token_of(TOKEN, &hmac_sha256(key, &token));
    let letter: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO client_letters AS l (account_id, tin_root, branch_code, firm, address_hash, token_hash, taken_until)
         VALUES ($1, $2, $3, $4, $5, $6, now() + interval '10 minutes')
         ON CONFLICT (address_hash) DO UPDATE
             SET account_id = excluded.account_id, firm = excluded.firm, token_hash = excluded.token_hash,
                 taken_until = excluded.taken_until
             WHERE l.sent_at IS NULL AND l.reported_at IS NULL
               AND (l.taken_until IS NULL OR (l.taken_until < now() AND l.account_id = excluded.account_id)
                    OR l.taken_until < now() - interval '2 days')
         RETURNING l.id",
    )
    .bind(client.account_id)
    .bind(&client.tin_root)
    .bind(&client.branch_code)
    .bind(&client.firm)
    .bind(told.as_slice())
    .bind(crypto::hash(&token))
    .fetch_optional(&state.db)
    .await?;
    let Some(letter) = letter else {
        let told: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM client_letters
                            WHERE address_hash = $1 AND (sent_at IS NOT NULL OR reported_at IS NOT NULL))",
        )
        .bind(told.as_slice())
        .fetch_one(&state.db)
        .await?;
        return Ok(if told { Sent::Done } else { Sent::Elsewhere });
    };
    let origin = &state.config.account_origin;
    let text = format!(
        "{} ({}) added your TIN ending in {} as a client in Buwiz, to file BIR returns for it, and says that you \
         agreed to it in writing.\n\n\
         Nothing is needed from you.\n\n\
         If you want to see your returns and decide what the firm may do, claim your TIN:\n{origin}/tins/new\n\n\
         Not your accountant? Tell us, and we stop them:\n{origin}{PAGE}/{token}\n\n\
         This is the only mail we send you about this.\n\nBuwiz",
        client.firm,
        client.firm_email,
        client.tin_root.get(6..).unwrap_or_default(),
    );
    let sent = state.mailer.send_notice_once(&address, "An accountant files your taxes with Buwiz", &text).await;
    sqlx::query("UPDATE client_letters SET taken_until = NULL, sent_at = CASE WHEN $2 THEN now() END WHERE id = $1")
        .bind(letter)
        .bind(sent.is_ok())
        .execute(&state.db)
        .await?;
    sent.map(|clear| if clear { Sent::Done } else { Sent::Unclear })
}

/// Where a client's word about a firm stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Nothing,
    /// The firm is not theirs: nothing is sent.
    Held,
    /// Staff let the firm go on.
    Lifted,
    /// The TIN is active on the firm's account, or shared with it by its owner: this
    /// link holds nothing.
    Shared,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Letter {
    pub id: Uuid,
    account_id: Uuid,
    pub firm: String,
    tin_root: String,
    branch_code: String,
    reported: bool,
    lifted: bool,
    shared: bool,
}

impl Letter {
    /// The TIN by its last digits.
    pub fn ending(&self) -> &str {
        self.tin_root.get(6..).unwrap_or_default()
    }

    pub fn said(&self) -> Said {
        if self.shared {
            return Said::Shared;
        }
        match (self.reported, self.lifted) {
            (false, _) => Said::Nothing,
            (true, false) => Said::Held,
            (true, true) => Said::Lifted,
        }
    }
}

/// The letter of a link, None for one nobody was given. It is there also while the
/// firm does not have the client: it could add it anew, and no second mail goes.
pub async fn by_token(db: impl PgExecutor<'_>, token: &str) -> sqlx::Result<Option<Letter>> {
    if !crypto::is_token(token, TOKEN) {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT id, account_id, firm, tin_root, branch_code, reported_at IS NOT NULL AS reported,
                lifted_at IS NOT NULL AS lifted,
                EXISTS (SELECT 1 FROM tin_claims c
                        WHERE c.account_id = l.account_id AND c.tin_root = l.tin_root AND c.branch_code = l.branch_code
                          AND (c.status = 'approved'
                               OR EXISTS (SELECT 1 FROM claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id
                                          WHERE g.grantee_claim_id = c.id AND oc.status = 'approved'
                                            AND g.revoked_at IS NULL AND g.left_at IS NULL))) AS shared
         FROM client_letters l WHERE token_hash = $1",
    )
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
    if letter.said() != Said::Nothing {
        return Ok(None);
    }
    // Waits for a send that the client's line allowed, as whatever ends the line.
    sqlx::query(
        "SELECT 1 FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
         WHERE c.account_id = $1 AND c.tin_root = $2 AND c.branch_code = $3 AND m.ended_at IS NULL FOR UPDATE OF m",
    )
    .bind(letter.account_id)
    .bind(&letter.tin_root)
    .bind(&letter.branch_code)
    .execute(&mut *tx)
    .await?;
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
        source: Source::App,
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
    /// Staff looked, and it stays held.
    pub kept: bool,
}

impl Reported {
    pub fn tin(&self) -> String {
        masked(&self.tin_root, &self.branch_code)
    }
}

pub async fn reported(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<Reported>> {
    sqlx::query_as(
        "SELECT id, tin_root, branch_code, reported_at, kept_at IS NOT NULL AS kept FROM client_letters
         WHERE account_id = $1 AND reported_at IS NOT NULL AND lifted_at IS NULL ORDER BY reported_at, id",
    )
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// Staff looked at what a client said about the firm: the firm goes on for it
/// (`lift`), or it stays held. False when that was done before.
pub(super) async fn look(
    tx: &mut sqlx::PgConnection,
    actor: &Account,
    account_id: Uuid,
    letter: Uuid,
    lift: bool,
    reason: &str,
) -> sqlx::Result<bool> {
    let (change, unless, action) = if lift {
        ("lifted_at = now()", "true", "client_lifted")
    } else {
        ("kept_at = now()", "kept_at IS NULL", "client_kept")
    };
    let client: Option<(String, String)> = sqlx::query_as(&format!(
        "UPDATE client_letters SET {change}
         WHERE id = $1 AND account_id = $2 AND reported_at IS NOT NULL AND lifted_at IS NULL AND {unless}
         RETURNING tin_root, branch_code"
    ))
    .bind(letter)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((root, branch)) = client else { return Ok(false) };
    let tin = masked(&root, &branch);
    let line =
        Line { account_id, action, old_value: None, new_value: Some(&tin), source: Source::Web, reason: Some(reason) };
    audit(tx, actor, line).await?;
    Ok(true)
}
