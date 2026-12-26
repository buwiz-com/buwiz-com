//! The copy's worker (relay-protocol.md §13.4). The push handler tries
//! the copy it just stored once after its commit; the hourly upkeep
//! retries what is still queued, in batches until the queue is empty.
//!
//! A copy is claimed under a lease: one `UPDATE` over the rows a
//! `SELECT … FOR UPDATE SKIP LOCKED` picked sets `claimed_until`, so no
//! second worker holds the same copy — the row locks of a bare `SELECT`
//! would end with the statement. The recipient is pinned and the attempt
//! counted under the lease, `still_on` is checked again right before the
//! send, and the send goes out with the confirmation's id as the
//! `Idempotency-Key` — a retry reuses the same key and the same body.
//! 23 hours after its first attempt a copy still unsent stops and raises
//! a staff alert with ids only, once: the alert goes out only when the
//! give-up's `UPDATE` changed the row.
//!
//! Amazon SES knows no such key ([`Mailer::drops_second_tries`]). There a
//! copy is marked sent before it goes, and only a clear no puts it back in
//! the queue. Without a clear answer it counts as sent, and staff are told,
//! by ids only.
//!
//! [`Mailer::drops_second_tries`]: crate::account::mail::Mailer::drops_second_tries

use sqlx::PgPool;
use uuid::Uuid;

use crate::account::mail::CopySent;
use crate::base::crypto;
use crate::base::state::AppState;
use crate::filing::{confirmations, copy, tin_mail};

/// The send lease in production: five minutes, covering one send of at
/// most the mailer's 60-second timeout with room to spare. Renewed at
/// each attempt, so a slow batch never outlives it.
pub const LEASE_SECS: f64 = 300.0;

/// One claimed copy, under lease until `claimed_until`.
#[derive(sqlx::FromRow)]
struct Claimed {
    confirmation_id: Uuid,
    claim_id: Uuid,
    account_id: Uuid,
    recipient_nonce: Option<Vec<u8>>,
    recipient_ciphertext: Option<Vec<u8>>,
    /// The lease this worker took, matched exactly at the pin and the
    /// count — which renew it in the same statement. The exact stamp
    /// proves this worker still holds the copy even when the lease's
    /// time has passed: a re-claim by another worker would change it.
    claimed_until: time::OffsetDateTime,
}

/// Claims up to `limit` copies under a five-minute lease, in one
/// statement: unsent, not given up on, not leased, the row approved
/// (paused included), the account unbanned, inside the key's window —
/// the inner `SELECT FOR UPDATE SKIP LOCKED` takes the rows one worker
/// at a time, and the `UPDATE` keeps them leased after it ends.
async fn claim(
    state: &AppState,
    limit: i64,
    only: Option<Uuid>,
    tried: &[Uuid],
    lease_secs: f64,
) -> sqlx::Result<Vec<Claimed>> {
    sqlx::query_as(
        "UPDATE tin_copy_sends SET claimed_until = now() + make_interval(secs => $4)
         WHERE confirmation_id IN (
             SELECT s.confirmation_id FROM tin_copy_sends s
             JOIN tin_claims cl ON cl.id = s.claim_id AND cl.status = 'approved'
             JOIN accounts a ON a.id = cl.account_id AND a.banned_at IS NULL
             WHERE s.sent_at IS NULL AND s.gave_up_at IS NULL
               AND (s.claimed_until IS NULL OR s.claimed_until < now())
               AND (s.first_attempted_at IS NULL OR s.first_attempted_at > now() - interval '23 hours')
               AND ($2::uuid IS NULL OR s.confirmation_id = $2)
               AND NOT (s.confirmation_id = ANY($3))
             ORDER BY s.queued_at
             LIMIT $1
             FOR UPDATE OF s SKIP LOCKED)
         RETURNING confirmation_id, claim_id,
                   (SELECT account_id FROM tin_claims WHERE id = claim_id) AS account_id,
                   recipient_nonce, recipient_ciphertext, claimed_until",
    )
    .bind(limit)
    .bind(only)
    .bind(tried)
    .bind(lease_secs)
    .fetch_all(&state.db)
    .await
}

/// The re-checks of §13.4 under the lease, right before the send: the
/// copy still on for the row (after the lazy promotion), the row
/// approved, `TIN_MAIL` letting the account see confirmations. `true`
/// sends, `false` drops.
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

/// Pins the recipient and counts the attempt under the lease. At the
/// first attempt the recipient is the address in force then — "the
/// address in force when the copy is sent" means when it is first tried
/// — sealed onto the row, so a retry's body never changes under the
/// key. `None` when there is nothing to send to: the copy is dropped by
/// the caller. With the recipient, the lease's new stamp, which this
/// worker matches when it drops the copy. Each `UPDATE` checks again,
/// in the statement that counts the attempt, that the copy is on for an
/// approved row and the account is not banned: a copy turned off before
/// its attempt is counted is dropped, never sent, and a ban that lands
/// mid-batch defers the copy. A turn-off after the count is a send
/// already under way, which may still arrive once (§13.1):
/// [`copy::turn_off`] leaves a copy under a live lease, so that send is
/// marked sent, not lost. Errors when the lease or the pin is lost, so no
/// send goes out from a worker that no longer holds the copy.
async fn record_attempt(
    state: &AppState,
    claim: &Claimed,
    lease_secs: f64,
) -> anyhow::Result<Option<(String, time::OffsetDateTime)>> {
    if let (Some(nonce), Some(ciphertext)) = (&claim.recipient_nonce, &claim.recipient_ciphertext) {
        let address = crypto::open(&state.config.document_key, &recipient_context(claim.claim_id), nonce, ciphertext)?;
        let counted: Option<time::OffsetDateTime> = sqlx::query_scalar(
            "UPDATE tin_copy_sends SET attempts = attempts + 1, claimed_until = now() + make_interval(secs => $3)
             WHERE confirmation_id = $1 AND claimed_until = $2
               AND sent_at IS NULL AND gave_up_at IS NULL
               AND first_attempted_at > now() - interval '23 hours'
               AND EXISTS (
                   SELECT 1 FROM tin_copy_settings t JOIN tin_claims cl ON cl.id = t.claim_id AND cl.status = 'approved'
                   WHERE t.claim_id = tin_copy_sends.claim_id AND t.address_nonce IS NOT NULL)
               AND NOT EXISTS (
                   SELECT 1 FROM tin_claims cb JOIN accounts a ON a.id = cb.account_id
                   WHERE cb.id = tin_copy_sends.claim_id AND a.banned_at IS NOT NULL)
             RETURNING claimed_until",
        )
        .bind(claim.confirmation_id)
        .bind(claim.claimed_until)
        .bind(lease_secs)
        .fetch_optional(&state.db)
        .await?;
        let Some(stamp) = counted else {
            return lost_or_off(state, claim).await;
        };
        return Ok(Some((String::from_utf8(address)?, stamp)));
    }
    let Some(settings) = copy::settings_of(&state.db, &state.config.document_key, claim.claim_id).await? else {
        return Ok(None);
    };
    let Some(address) = settings.address(&state.config.document_key, claim.claim_id)? else {
        return Ok(None);
    };
    let (nonce, ciphertext) =
        crypto::seal(&state.config.document_key, &recipient_context(claim.claim_id), address.as_bytes())?;
    let pinned: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "UPDATE tin_copy_sends
         SET attempts = attempts + 1, first_attempted_at = now(), recipient_nonce = $2, recipient_ciphertext = $3,
             claimed_until = now() + make_interval(secs => $5)
         WHERE confirmation_id = $1 AND first_attempted_at IS NULL AND claimed_until = $4
           AND sent_at IS NULL AND gave_up_at IS NULL
           AND EXISTS (
               SELECT 1 FROM tin_copy_settings t JOIN tin_claims cl ON cl.id = t.claim_id AND cl.status = 'approved'
               WHERE t.claim_id = tin_copy_sends.claim_id AND t.address_nonce IS NOT NULL)
           AND NOT EXISTS (
               SELECT 1 FROM tin_claims cb JOIN accounts a ON a.id = cb.account_id
               WHERE cb.id = tin_copy_sends.claim_id AND a.banned_at IS NOT NULL)
         RETURNING claimed_until",
    )
    .bind(claim.confirmation_id)
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(claim.claimed_until)
    .bind(lease_secs)
    .fetch_optional(&state.db)
    .await?;
    let Some(stamp) = pinned else {
        return lost_or_off(state, claim).await;
    };
    Ok(Some((address, stamp)))
}

/// Why an attempt's `UPDATE` changed nothing: `None` (the caller drops
/// the copy) when this worker still holds it and the copy is off or the
/// row no longer approved; an error otherwise, and the copy is left as it
/// is — the account banned (the copy waits for the ban to end), or the
/// lease or the pin lost, or the 23 hours ran out.
async fn lost_or_off(state: &AppState, claim: &Claimed) -> anyhow::Result<Option<(String, time::OffsetDateTime)>> {
    let (held, on, banned): (bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS (
                    SELECT 1 FROM tin_copy_sends
                    WHERE confirmation_id = $1 AND claimed_until = $2 AND sent_at IS NULL AND gave_up_at IS NULL
                      AND (first_attempted_at IS NULL) = $3),
                EXISTS (
                    SELECT 1 FROM tin_copy_settings t JOIN tin_claims cl ON cl.id = t.claim_id AND cl.status = 'approved'
                    WHERE t.claim_id = $4 AND t.address_nonce IS NOT NULL),
                EXISTS (
                    SELECT 1 FROM tin_claims cl JOIN accounts a ON a.id = cl.account_id
                    WHERE cl.id = $4 AND a.banned_at IS NOT NULL)",
    )
    .bind(claim.confirmation_id)
    .bind(claim.claimed_until)
    .bind(claim.recipient_nonce.is_none())
    .bind(claim.claim_id)
    .fetch_one(&state.db)
    .await?;
    anyhow::ensure!(held, "the lease or the pin is lost");
    if !on {
        return Ok(None);
    }
    anyhow::ensure!(!banned, "the account is banned: the copy waits for the ban to end");
    anyhow::bail!("the attempt was not counted: the 23 hours ran out")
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
/// worker's mark changes nothing. Whether this call marked it.
async fn mark_sent(db: &PgPool, confirmation_id: Uuid) -> sqlx::Result<bool> {
    let marked =
        sqlx::query("UPDATE tin_copy_sends SET sent_at = now() WHERE confirmation_id = $1 AND sent_at IS NULL")
            .bind(confirmation_id)
            .execute(db)
            .await?;
    Ok(marked.rows_affected() > 0)
}

/// Takes back the mark of a copy that did not go: it is in the queue again.
async fn mark_unsent(db: &PgPool, confirmation_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE tin_copy_sends SET sent_at = NULL WHERE confirmation_id = $1")
        .bind(confirmation_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Drops the copy: the re-checks failed, so nothing more is sent (§13.4).
/// Only under this worker's own lease, `stamp`: a copy another worker
/// re-claimed after this one's lease ran out may be mid-send, and is
/// left to it. The audit line is written only when the row went.
async fn drop_copy(db: &PgPool, claim: &Claimed, stamp: time::OffsetDateTime) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let gone =
        sqlx::query("DELETE FROM tin_copy_sends WHERE confirmation_id = $1 AND sent_at IS NULL AND claimed_until = $2")
            .bind(claim.confirmation_id)
            .bind(stamp)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if gone > 0 {
        copy::audit(&mut tx, claim.claim_id, claim.account_id, "dropped").await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Sends queued copies, in batches of `limit` until the queue is empty:
/// a copy whose send fails keeps its lease, so the same run never tries
/// it twice and the batch after it comes back empty. With `only`, just
/// the one confirmation the push handler just stored — never the whole
/// queue.
pub async fn send_waiting(state: &AppState, limit: i64, only: Option<Uuid>, lease_secs: f64) -> anyhow::Result<()> {
    // First: what a turn-off or an ending left under a lease is dropped,
    // so it is never given up on as if it were still wanted.
    drop_left_by_off(state).await?;
    // Then: what is past the key's window stops and tells staff, once.
    give_up_on_expired(state).await?;
    // One run tries each copy at most once: a copy whose send fails
    // keeps its lease, but the run never waits on it — slow failures
    // could outlast the lease, and without the exclusion the loop would
    // hand the same copies back forever during a provider outage, taking
    // the hourly upkeep down with it. What fails waits for the next hour.
    let mut tried: Vec<Uuid> = Vec::new();
    loop {
        let claimed = claim(state, limit, only, &tried, lease_secs).await?;
        if claimed.is_empty() {
            return Ok(());
        }
        for one in claimed {
            tried.push(one.confirmation_id);
            if let Err(error) = send_one(state, &one, lease_secs).await {
                tracing::warn!(confirmation = %one.confirmation_id, error = ?error, "tin-copy: a send failed; it stays queued");
            }
        }
        if only.is_some() {
            return Ok(());
        }
    }
}

/// One copy: the re-checks under the lease, the attempt pinned and
/// counted, the send, the mark. A mail service that would not know a second
/// try gets the copy marked first: whoever sets the mark sends it, once.
async fn send_one(state: &AppState, claimed: &Claimed, lease_secs: f64) -> anyhow::Result<()> {
    if !still_on(state, claimed).await? {
        drop_copy(&state.db, claimed, claimed.claimed_until).await?;
        return Ok(());
    }
    let Some((recipient, stamp)) = record_attempt(state, claimed, lease_secs).await? else {
        drop_copy(&state.db, claimed, claimed.claimed_until).await?;
        return Ok(());
    };
    let Some(mail) = raw_mail(state, claimed.confirmation_id, claimed.claim_id).await? else {
        drop_copy(&state.db, claimed, stamp).await?;
        return Ok(());
    };
    let id = claimed.confirmation_id;
    let once = !state.mailer.drops_second_tries();
    if once && !mark_sent(&state.db, id).await? {
        return Ok(());
    }
    match state.mailer.send_confirmation_copy(&recipient, &mail, &id.to_string()).await {
        Ok(CopySent::Taken) => {
            mark_sent(&state.db, id).await?;
        }
        Ok(CopySent::Unclear) => {
            let text = format!(
                "The mail service gave no clear answer when it was handed a copy of a BIR confirmation. The copy \
                 counts as sent and is not sent again: a second try could mail it twice.\n\n\
                 confirmation: {id}\nclaim: {}\naccount: {}\n\nThe confirmation itself is stored as always.\n\nBuwiz",
                claimed.claim_id, claimed.account_id
            );
            tell_staff(state, "A BIR confirmation copy may not have arrived", &text).await;
        }
        Err(error) => {
            if once {
                mark_unsent(&state.db, id).await?;
            }
            return Err(error);
        }
    }
    Ok(())
}

/// Mails every staff address. A mail that fails is only logged.
async fn tell_staff(state: &AppState, subject: &str, text: &str) {
    for address in &state.config.admin_emails {
        if let Err(error) = state.mailer.send_notice(address, subject, text).await {
            tracing::error!(error = ?error, "tin-copy: the staff alert itself failed");
        }
    }
}

/// Unsent copies whose copy is off or whose row ended, no longer under a
/// lease: [`copy::turn_off`] and [`copy::end_for`] leave a copy under a
/// live lease to the worker that holds it, so a send already under way is
/// marked sent; if that send failed instead, the copy is dropped here once
/// its lease ends.
async fn drop_left_by_off(state: &AppState) -> anyhow::Result<()> {
    let mut tx = state.db.begin().await?;
    let dropped: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "DELETE FROM tin_copy_sends s USING tin_claims cl
         WHERE cl.id = s.claim_id AND s.sent_at IS NULL AND s.gave_up_at IS NULL
           AND (s.claimed_until IS NULL OR s.claimed_until < now())
           AND NOT EXISTS (SELECT 1 FROM tin_copy_settings t WHERE t.claim_id = s.claim_id AND t.address_nonce IS NOT NULL)
         RETURNING s.claim_id, cl.account_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (claim_id, account_id) in dropped {
        copy::audit(&mut tx, claim_id, account_id, "dropped").await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Copies still unsent 23 hours after their first attempt: they stop
/// and raise a staff alert with ids only — once each, because the alert
/// goes out only when the give-up's own `UPDATE` changed the row. A copy
/// under a live lease is left alone: its send may be in flight.
async fn give_up_on_expired(state: &AppState) -> anyhow::Result<()> {
    let expired: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT s.confirmation_id, s.claim_id, cl.account_id FROM tin_copy_sends s
         JOIN tin_claims cl ON cl.id = s.claim_id
         WHERE s.sent_at IS NULL AND s.gave_up_at IS NULL
           AND (s.claimed_until IS NULL OR s.claimed_until < now())
           AND s.first_attempted_at IS NOT NULL AND s.first_attempted_at <= now() - interval '23 hours'",
    )
    .fetch_all(&state.db)
    .await?;
    for (confirmation_id, claim_id, account_id) in expired {
        let mut tx = state.db.begin().await?;
        let gave_up = sqlx::query(
            "UPDATE tin_copy_sends SET gave_up_at = now()
             WHERE confirmation_id = $1 AND gave_up_at IS NULL AND sent_at IS NULL
               AND (claimed_until IS NULL OR claimed_until < now())
               AND first_attempted_at <= now() - interval '23 hours'",
        )
        .bind(confirmation_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if gave_up == 0 {
            tx.rollback().await?;
            continue;
        }
        copy::audit(&mut tx, claim_id, account_id, "gave_up").await?;
        tx.commit().await?;
        let text = format!(
            "A copy of a BIR confirmation was still unsent 23 hours after its first try, and is not tried again.\n\n\
             confirmation: {confirmation_id}\nclaim: {claim_id}\naccount: {account_id}\n\n\
             No copy was sent for it. Decide whether to mail it by hand.\n\nBuwiz"
        );
        tell_staff(state, "A BIR confirmation copy could not be sent", &text).await;
    }
    Ok(())
}
