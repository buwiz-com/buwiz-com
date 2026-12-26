//! The copy of each BIR confirmation to an email address of the owner's
//! choice (relay-protocol.md §13, D49 to D51). The copy is set on My
//! TINs only, behind a fresh web session and a code mailed to the new
//! address; the address is stored sealed and shown as a hint. Each
//! confirmation stored while the copy is on is copied once: queued in
//! the storing transaction, sent by a worker with the confirmation's id
//! as the idempotency key, the recipient pinned at the first attempt.

use rand::Rng as _;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::accounts::{self, CodeError, Purpose};
use crate::base::crypto;
use crate::filing::tin_mail;

/// The 24 hours a confirmed change waits before it takes effect (§13.1).
pub const EFFECTIVE_DELAY: time::Duration = time::Duration::hours(24);
/// The idempotency key's window, counted from the first attempt with one
/// hour of margin on the provider's 24 (§13.4).
pub const KEY_WINDOW: time::Duration = time::Duration::hours(23);
/// The advisory lock under which the form's codes are counted and added.
const CODES_LOCK: i64 = 0x6275_7769_7a05;

/// The sealing context of a row's copy addresses.
fn context(claim_id: Uuid) -> Vec<u8> {
    format!("tin-copy-address/{claim_id}").into_bytes()
}

/// The address as a hint (`r***@example.com`): the first letter, the
/// domain in full, never more (D49).
pub fn hint(address: &str) -> String {
    let Some((local, domain)) = address.split_once('@') else { return "***".into() };
    let first = local.chars().next().map(|c| c.to_string()).unwrap_or_default();
    format!("{first}***@{domain}")
}

/// The copy's state of one row as the TIN list shows it (§13): off, on
/// with the hint, or waiting with both hints and the effective time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    On { hint: String },
    Waiting { hint: String, effective_at: OffsetDateTime, current_hint: Option<String> },
}

impl State {
    /// The row's `copy` field, or none where no copy can exist (§13).
    pub fn json(&self) -> serde_json::Value {
        match self {
            Self::Off => serde_json::json!({ "state": "off" }),
            Self::On { hint } => serde_json::json!({ "state": "on", "hint": hint }),
            Self::Waiting { hint, effective_at, current_hint } => serde_json::json!({
                "state": "waiting",
                "hint": hint,
                "effective_at": effective_at.unix_timestamp(),
                "current_hint": current_hint,
            }),
        }
    }
}

/// The settings row of one claim, addresses still sealed.
#[derive(sqlx::FromRow)]
pub struct Settings {
    pub address_nonce: Option<Vec<u8>>,
    pub address_ciphertext: Option<Vec<u8>>,
    pub pending_nonce: Option<Vec<u8>>,
    pub pending_ciphertext: Option<Vec<u8>>,
    pub pending_effective_at: Option<OffsetDateTime>,
}

impl Settings {
    fn open(key: &[u8; 32], claim_id: Uuid, nonce: &[u8], ciphertext: &[u8]) -> anyhow::Result<String> {
        Ok(String::from_utf8(crypto::open(key, &context(claim_id), nonce, ciphertext)?)?)
    }

    /// The address in force, unsealed, when there is one.
    pub fn address(&self, key: &[u8; 32], claim_id: Uuid) -> anyhow::Result<Option<String>> {
        match (&self.address_nonce, &self.address_ciphertext) {
            (Some(nonce), Some(ciphertext)) => Ok(Some(Self::open(key, claim_id, nonce, ciphertext)?)),
            _ => Ok(None),
        }
    }

    /// The waiting address, unsealed, when there is one.
    pub fn pending(&self, key: &[u8; 32], claim_id: Uuid) -> anyhow::Result<Option<String>> {
        match (&self.pending_nonce, &self.pending_ciphertext) {
            (Some(nonce), Some(ciphertext)) => Ok(Some(Self::open(key, claim_id, nonce, ciphertext)?)),
            _ => Ok(None),
        }
    }

    /// The state as the TIN list shows it.
    pub fn state(&self, key: &[u8; 32], claim_id: Uuid) -> anyhow::Result<State> {
        if let (Some(pending), Some(effective_at)) = (self.pending(key, claim_id)?, self.pending_effective_at) {
            let current_hint = self.address(key, claim_id)?.map(|address| hint(&address));
            return Ok(State::Waiting { hint: hint(&pending), effective_at, current_hint });
        }
        match self.address(key, claim_id)? {
            Some(address) => Ok(State::On { hint: hint(&address) }),
            None => Ok(State::Off),
        }
    }
}

/// The lazy 24 hours, as the one conditional `UPDATE` of §13.1: a
/// waiting address whose time has come moves into force. Run where the
/// list is read, where a confirmation is stored and where a copy is
/// sent, so all three agree; the hourly upkeep runs it as tidying.
pub async fn promote(db: impl sqlx::PgExecutor<'_>, key: &[u8; 32]) -> sqlx::Result<()> {
    let _ = key;
    sqlx::query(
        "UPDATE tin_copy_settings
         SET address_nonce = pending_nonce, address_ciphertext = pending_ciphertext,
             pending_nonce = NULL, pending_ciphertext = NULL, pending_effective_at = NULL
         WHERE pending_effective_at IS NOT NULL AND pending_effective_at <= now()",
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The settings of one row, after the lazy promotion.
pub async fn settings_of(db: &PgPool, key: &[u8; 32], claim_id: Uuid) -> sqlx::Result<Option<Settings>> {
    promote(db, key).await?;
    sqlx::query_as(
        "SELECT address_nonce, address_ciphertext, pending_nonce, pending_ciphertext, pending_effective_at
         FROM tin_copy_settings WHERE claim_id = $1",
    )
    .bind(claim_id)
    .fetch_optional(db)
    .await
}

/// The settings of every row of `claim_ids` at once, after the lazy
/// promotion, keyed by claim.
pub async fn settings_of_many(
    db: &PgPool,
    key: &[u8; 32],
    claim_ids: &[Uuid],
) -> sqlx::Result<std::collections::HashMap<Uuid, Settings>> {
    if claim_ids.is_empty() {
        return Ok(Default::default());
    }
    promote(db, key).await?;
    type Row = (Uuid, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, Option<OffsetDateTime>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT claim_id, address_nonce, address_ciphertext, pending_nonce, pending_ciphertext, pending_effective_at
         FROM tin_copy_settings WHERE claim_id = ANY($1)",
    )
    .bind(claim_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, an, ac, pn, pc, pe)| {
            (
                id,
                Settings {
                    address_nonce: an,
                    address_ciphertext: ac,
                    pending_nonce: pn,
                    pending_ciphertext: pc,
                    pending_effective_at: pe,
                },
            )
        })
        .collect())
}

/// One audit line (D34-style: ids only).
pub async fn audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claim_id: Uuid,
    account_id: Uuid,
    action: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO tin_copy_audit (claim_id, account_id, action) VALUES ($1, $2, $3)")
        .bind(claim_id)
        .bind(account_id)
        .bind(action)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Queue the copy of a stored confirmation when the row's copy is on
/// (§13.4), in the storing transaction after the lazy promotion. A
/// practice account's and one `TIN_MAIL` holds back are never queued
/// (D47); a waiting change from off queues nothing until it is in force.
pub async fn queue_for(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    config: &crate::base::config::Config,
    confirmation_id: Uuid,
    claim_id: Uuid,
    account_id: Uuid,
) -> sqlx::Result<()> {
    promote(&mut **tx, &config.document_key).await?;
    let on: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tin_copy_settings WHERE claim_id = $1 AND address_nonce IS NOT NULL)",
    )
    .bind(claim_id)
    .fetch_one(&mut **tx)
    .await?;
    if !on {
        return Ok(());
    }
    if !tin_mail::visible(&mut **tx, config, account_id).await? {
        return Ok(());
    }
    sqlx::query("INSERT INTO tin_copy_sends (confirmation_id, claim_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(confirmation_id)
        .bind(claim_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The row ending takes the copy with it (§13.1): the transactions that
/// end a row call this in the same transaction, since ending is an
/// UPDATE and no cascade fires. A copy under a live lease is a send that
/// may be under way: it is left to its worker, which marks it sent or,
/// once the lease ends, drops it ([`crate::filing::copy_worker`]).
pub async fn end_for(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claim_id: Uuid,
    account_id: Uuid,
) -> sqlx::Result<()> {
    let had: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tin_copy_settings WHERE claim_id = $1)")
        .bind(claim_id)
        .fetch_one(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM tin_copy_sends WHERE claim_id = $1 AND sent_at IS NULL
           AND (claimed_until IS NULL OR claimed_until < now())",
    )
    .bind(claim_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM tin_copy_settings WHERE claim_id = $1").bind(claim_id).execute(&mut **tx).await?;
    if had {
        audit(tx, claim_id, account_id, "ended").await?;
    }
    Ok(())
}

/// Turns the copy off at once (§13.1): the settings go, the unsent
/// copies of the row are dropped — except one under a live lease, a send
/// that may be under way: it is left to its worker, which marks it sent
/// or, once the lease ends, drops it ([`crate::filing::copy_worker`]).
/// A worker that has not yet counted its attempt sees the copy off and
/// sends nothing.
pub async fn turn_off(db: &PgPool, claim_id: Uuid, account_id: Uuid) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "DELETE FROM tin_copy_sends WHERE claim_id = $1 AND sent_at IS NULL
           AND (claimed_until IS NULL OR claimed_until < now())",
    )
    .bind(claim_id)
    .execute(&mut *tx)
    .await?;
    let gone = sqlx::query("DELETE FROM tin_copy_settings WHERE claim_id = $1")
        .bind(claim_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if gone > 0 {
        audit(&mut tx, claim_id, account_id, "off").await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The address confirmed: sealed into the settings, the 24 hours start
/// (another change starts them again, for the newest address).
pub async fn confirm(db: &PgPool, key: &[u8; 32], claim_id: Uuid, account_id: Uuid, address: &str) -> sqlx::Result<()> {
    let (nonce, ciphertext) = crypto::seal(key, &context(claim_id), address.as_bytes())
        .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?;
    let mut tx = db.begin().await?;
    let had: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tin_copy_settings WHERE claim_id = $1)")
        .bind(claim_id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO tin_copy_settings (claim_id, pending_nonce, pending_ciphertext, pending_effective_at)
         VALUES ($1, $2, $3, now() + interval '24 hours')
         ON CONFLICT (claim_id) DO UPDATE
         SET pending_nonce = $2, pending_ciphertext = $3, pending_effective_at = now() + interval '24 hours'",
    )
    .bind(claim_id)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, claim_id, account_id, if had { "changed" } else { "on" }).await?;
    tx.commit().await?;
    Ok(())
}

/// Whether the copy's form may mail another code. Codes that nobody typed in
/// count: 5 an hour and 10 a day for one account, and 20 an hour and 60 a day
/// for all of them together, so one account alone never uses up what all
/// share. One account gets 60 a day in all, typed in or not. Every address counts alike, so the answer tells nobody which address has an
/// account.
async fn may_mail_a_code(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(CODES_LOCK).execute(&mut **tx).await?;
    let (own_hour, own_open, own_day, hour, day): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE own AND open AND recent),
                count(*) FILTER (WHERE own AND open),
                count(*) FILTER (WHERE own),
                count(*) FILTER (WHERE open AND recent),
                count(*) FILTER (WHERE open)
         FROM (SELECT e.created_at > now() - interval '1 hour' AS recent, e.consumed_at IS NULL AS open,
                      c.account_id = (SELECT account_id FROM tin_claims WHERE id = $1) AS own
               FROM email_codes e LEFT JOIN tin_claims c ON c.id = e.copy_claim_id
               WHERE e.purpose = 'copy_address' AND e.created_at > now() - interval '1 day') codes",
    )
    .bind(claim_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(own_hour < 5 && own_open < 10 && own_day < 60 && hour < 20 && day < 60)
}

/// Stores a code for turning the copy on or changing its address and returns
/// it, for mailing: always random, of the copy's purpose, bound to the session
/// that asked (§13.2). Counts towards the address's five an hour and the
/// form's own limits ([`may_mail_a_code`]), never towards the sign-in form's
/// mail to new addresses.
pub async fn issue_code(db: &PgPool, email: &str, session_id: Uuid, claim_id: Uuid) -> Result<String, CodeError> {
    let mut tx = db.begin().await?;
    if !may_mail_a_code(&mut tx, claim_id).await? {
        return Err(CodeError::Busy);
    }
    accounts::lock_address(&mut tx, email).await?;
    if accounts::codes_this_hour(&mut tx, email).await? >= accounts::CODES_PER_HOUR {
        return Err(CodeError::TooMany);
    }
    // Never a fixed code: whoever turns a copy on must read the new address's
    // mailbox, as with a deletion code.
    let code = format!("{:06}", rand::rng().random_range(0..1_000_000));
    let id = accounts::add_code(
        &mut tx,
        email,
        accounts::code_hash(email, &code),
        Purpose::CopyAddress,
        accounts::CODE_TTL,
        false,
        true,
    )
    .await?;
    sqlx::query("UPDATE email_codes SET web_session_id = $2, copy_claim_id = $3 WHERE id = $1")
        .bind(id)
        .bind(session_id)
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(code)
}

/// The rows whose newest copy code the session asked for and can still type
/// in, each with the hint of the address it was mailed to.
pub async fn open_codes(db: &PgPool, session_id: Uuid) -> sqlx::Result<std::collections::HashMap<Uuid, String>> {
    let codes: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT DISTINCT ON (copy_claim_id) copy_claim_id, email,
                consumed_at IS NULL AND expires_at > now() AND attempts < $2
         FROM email_codes
         WHERE web_session_id = $1 AND purpose = 'copy_address' AND copy_claim_id IS NOT NULL
         ORDER BY copy_claim_id, created_at DESC",
    )
    .bind(session_id)
    .bind(accounts::CODE_ATTEMPTS)
    .fetch_all(db)
    .await?;
    Ok(codes.into_iter().filter(|(_, _, open)| *open).map(|(claim_id, email, _)| (claim_id, hint(&email))).collect())
}

/// Uses up the session's newest open copy code when `code` is it, as
/// [`accounts::take_code`] counts a wrong try either way. On the code:
/// the address it was mailed to, in clear from the row, for sealing.
pub async fn redeem_code(
    db: &PgPool,
    session_id: Uuid,
    claim_id: Uuid,
    code: &str,
) -> Result<Option<String>, CodeError> {
    let mut tx = db.begin().await?;
    let row: Option<(Uuid, String)> = open_code_of(&mut tx, session_id, claim_id).await?;
    let Some((code_id, email)) = row else {
        tx.commit().await?;
        return Ok(None);
    };
    let taken = accounts::try_code_row(&mut tx, code_id, &email, Purpose::CopyAddress, code).await?;
    tx.commit().await?;
    match taken {
        accounts::Tried::Taken => Ok(Some(email)),
        _ => Ok(None),
    }
}

/// The newest open copy code of the session, with the address it was
/// mailed to in clear — as a sign-in address sits in its row (§13.2).
pub async fn open_code_of(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    session_id: Uuid,
    claim_id: Uuid,
) -> sqlx::Result<Option<(Uuid, String)>> {
    sqlx::query_as(
        "SELECT id, email FROM email_codes
         WHERE web_session_id = $1 AND copy_claim_id = $2 AND purpose = 'copy_address'
           AND consumed_at IS NULL AND expires_at > now()
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .bind(claim_id)
    .fetch_optional(&mut **tx)
    .await
}
