//! The copy's worker (relay-protocol.md §13.4). The push handler tries
//! each copy once after its commit; the hourly upkeep retries what is
//! still queued. A copy is claimed `FOR UPDATE SKIP LOCKED` with the
//! attempt recorded, sent with the confirmation's id as the
//! `Idempotency-Key` — a retry reuses the same key and the same body —
//! then marked sent. Before every attempt the copy, the row and
//! `TIN_MAIL` are checked again: fail any and the copy is dropped; a ban
//! only defers. 23 hours after its first attempt a copy still unsent
//! stops and raises a staff alert with ids only.

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::base::crypto;
use crate::base::state::AppState;
use crate::filing::{confirmations, copy, tin_mail};

/// One claimed copy.
#[derive(sqlx::FromRow)]
struct Claimed {
    confirmation_id: Uuid,
    claim_id: Uuid,
    account_id: Uuid,
    recipient_nonce: Option<Vec<u8>>,
    recipient_ciphertext: Option<Vec<u8>>,
    /// Read in the claim query, not here: the window is SQL's.
    #[allow(dead_code)]
    first_attempted_at: Option<OffsetDateTime>,
}

/// The copies the worker may send now, claimed in one transaction: not
/// sent, not given up on, the row approved (paused included), the
/// account unbanned, inside the key's window.
async fn claim(state: &AppState, limit: i64) -> sqlx::Result<Vec<Claimed>> {
    sqlx::query_as(
        "SELECT s.confirmation_id, s.claim_id, cl.account_id, s.recipient_nonce, s.recipient_ciphertext, s.first_attempted_at
         FROM tin_copy_sends s
         JOIN tin_claims cl ON cl.id = s.claim_id AND cl.status = 'approved'
         JOIN accounts a ON a.id = cl.account_id AND a.banned_at IS NULL
         WHERE s.sent_at IS NULL AND s.gave_up_at IS NULL
           AND (s.first_attempted_at IS NULL OR s.first_attempted_at > now() - interval '23 hours')
         ORDER BY s.queued_at
         LIMIT $1
         FOR UPDATE OF s SKIP LOCKED",
    )
    .bind(limit)
    .fetch_all(&state.db)
    .await
}

/// The re-checks of §13.4 before every attempt: the copy still on for
/// the row (after the lazy promotion), the row approved, `TIN_MAIL`
/// letting the account see confirmations. `true` sends, `false` drops.
async fn still_on(state: &AppState, claim: &Claimed) -> anyhow::Result<bool> {
    copy::promote(&state.db, &state.config.document_key).await?;
    let on: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM tin_copy_settings s JOIN tin_claims cl ON cl.id = s.claim_id AND cl.status = 'approved'
             WHERE s.claim_id = $1 AND s.address_nonce IS NOT NULL)",
    )
    .bind(claim.claim_id)
    .fetch_one(&state.db)
    .await?;
    if !on {
        return Ok(false);
    }
    Ok(tin_mail::visible(&state.db, &state.config, claim.account_id).await?)
}

/// Records the attempt of one claimed copy: the tries count, the first
/// attempt's time, and at the first attempt the recipient in force then,
/// pinned so a retry's body never changes under the key (§13.4).
async fn record_attempt(state: &AppState, claim: &Claimed) -> anyhow::Result<Option<String>> {
    if let (Some(nonce), Some(ciphertext)) = (&claim.recipient_nonce, &claim.recipient_ciphertext) {
        let address = crypto::open(&state.config.document_key, &recipient_context(claim.claim_id), nonce, ciphertext)?;
        sqlx::query("UPDATE tin_copy_sends SET attempts = attempts + 1 WHERE confirmation_id = $1")
            .bind(claim.confirmation_id)
            .execute(&state.db)
            .await?;
        return Ok(Some(String::from_utf8(address)?));
    }
    let Some(settings) = copy::settings_of(&state.db, &state.config.document_key, claim.claim_id).await? else {
        return Ok(None);
    };
    let Some(address) = settings.address(&state.config.document_key, claim.claim_id)? else {
        return Ok(None);
    };
    let (nonce, ciphertext) =
        crypto::seal(&state.config.document_key, &recipient_context(claim.claim_id), address.as_bytes())?;
    sqlx::query(
        "UPDATE tin_copy_sends
         SET attempts = attempts + 1, first_attempted_at = now(), recipient_nonce = $2, recipient_ciphertext = $3
         WHERE confirmation_id = $1 AND first_attempted_at IS NULL",
    )
    .bind(claim.confirmation_id)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(&state.db)
    .await?;
    Ok(Some(address))
}

/// The sealing context of a send row's pinned recipient.
fn recipient_context(claim_id: Uuid) -> Vec<u8> {
    format!("tin-copy-recipient/{claim_id}").into_bytes()
}

/// The raw mail of the confirmation, unsealed, for the attachment.
async fn raw_mail(state: &AppState, confirmation_id: Uuid, claim_id: Uuid) -> anyhow::Result<Option<Vec<u8>>> {
    let sealed: Option<(Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT raw_nonce, raw_ciphertext FROM tin_confirmations WHERE id = $1")
            .bind(confirmation_id)
            .fetch_optional(&state.db)
            .await?;
    let Some((nonce, ciphertext)) = sealed else { return Ok(None) };
    Ok(Some(crypto::open(
        &state.config.document_key,
        &confirmations::context(confirmation_id, claim_id),
        &nonce,
        &ciphertext,
    )?))
}

/// Marks the copy sent — only when it still is unsent, so a second
/// worker's mark changes nothing.
async fn mark_sent(db: &PgPool, confirmation_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE tin_copy_sends SET sent_at = now() WHERE confirmation_id = $1 AND sent_at IS NULL")
        .bind(confirmation_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Drops the copy: the re-checks failed, so nothing more is sent (§13.4).
async fn drop_copy(db: &PgPool, claim: &Claimed) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM tin_copy_sends WHERE confirmation_id = $1 AND sent_at IS NULL")
        .bind(claim.confirmation_id)
        .execute(&mut *tx)
        .await?;
    copy::audit(&mut tx, claim.claim_id, claim.account_id, "dropped").await?;
    tx.commit().await?;
    Ok(())
}

/// Sends the queued copies waiting, at most `limit`. The push handler
/// calls it after its commit for what it just queued; the hourly upkeep
/// for everything still waiting. A copy whose re-checks fail is dropped;
/// a send failure leaves it queued for the next run.
pub async fn send_waiting(state: &AppState, limit: i64) -> anyhow::Result<()> {
    // First: what is past the key's window stops and tells staff, once.
    give_up_on_expired(state).await?;
    for claimed in claim(state, limit).await? {
        if let Err(error) = send_one(state, &claimed).await {
            tracing::warn!(confirmation = %claimed.confirmation_id, error = ?error, "tin-copy: a send failed; it stays queued");
        }
    }
    Ok(())
}

/// One copy: the re-checks, the attempt, the send, the mark.
async fn send_one(state: &AppState, claimed: &Claimed) -> anyhow::Result<()> {
    if !still_on(state, claimed).await? {
        drop_copy(&state.db, claimed).await?;
        return Ok(());
    }
    let Some(recipient) = record_attempt(state, claimed).await? else {
        drop_copy(&state.db, claimed).await?;
        return Ok(());
    };
    let Some(mail) = raw_mail(state, claimed.confirmation_id, claimed.claim_id).await? else {
        drop_copy(&state.db, claimed).await?;
        return Ok(());
    };
    state.mailer.send_confirmation_copy(&recipient, &mail, &claimed.confirmation_id.to_string()).await?;
    mark_sent(&state.db, claimed.confirmation_id).await?;
    Ok(())
}

/// Copies still unsent 23 hours after their first attempt: they stop
/// and raise a staff alert with ids only, once each (§13.4).
async fn give_up_on_expired(state: &AppState) -> anyhow::Result<()> {
    let expired: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT s.confirmation_id, s.claim_id, cl.account_id FROM tin_copy_sends s
         JOIN tin_claims cl ON cl.id = s.claim_id
         WHERE s.sent_at IS NULL AND s.gave_up_at IS NULL
           AND s.first_attempted_at IS NOT NULL AND s.first_attempted_at <= now() - interval '23 hours'",
    )
    .fetch_all(&state.db)
    .await?;
    for (confirmation_id, claim_id, account_id) in expired {
        let mut tx = state.db.begin().await?;
        sqlx::query("UPDATE tin_copy_sends SET gave_up_at = now() WHERE confirmation_id = $1 AND gave_up_at IS NULL")
            .bind(confirmation_id)
            .execute(&mut *tx)
            .await?;
        copy::audit(&mut tx, claim_id, account_id, "gave_up").await?;
        tx.commit().await?;
        for address in &state.config.admin_emails {
            let subject = "A BIR confirmation copy could not be sent";
            let text = format!(
                "A copy of a BIR confirmation was still unsent after the mail service stopped knowing its key.\n\n\
                 confirmation: {confirmation_id}\nclaim: {claim_id}\naccount: {account_id}\n\n\
                 No copy was sent for it. Decide whether to mail it by hand.\n\nBuwiz"
            );
            if let Err(error) = state.mailer.send_notice(address, subject, &text).await {
                tracing::error!(error = ?error, "tin-copy: the give-up alert itself failed");
            }
        }
    }
    Ok(())
}
