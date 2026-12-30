//! The send gate: the one place that knows whether a TIN can send returns
//! for an account. Tickets, both submission calls, the relay and the TIN
//! list all ask here, so they never disagree.
//!
//! Only the caller's own live row counts (`unverified`, `pending`,
//! `needs_fix` or `approved`; there is at most one, `tin_claims_one_live`).
//! No row, a row that ended (rejected, withdrawn, removed, revoked) and a
//! TIN another account owns all read [`Standing::NotActive`], with today's
//! `tin_not_active`: a refusal never tells whether someone else has the
//! TIN.
//!
//! A test TIN (a reserved root, [`Tin::is_test`]) stands as any TIN
//! does: an active, unpaused one is [`Standing::Sendable`], a paused one
//! [`Standing::Paused`]. Its send is a dry run, whatever `BIR_RELAY_MODE`
//! says: the Sender itself forces it from the TIN in the ticket or the
//! return (see `crate::sender`), so nothing for one reaches the BIR. This
//! server never trusts a mode to keep one from the BIR. (Servers before
//! the dry run refused one with `tin_test_only`; nothing answers that code
//! now.)
//!
//! A practice account (one with a fixed sign-in code, the kind app-store
//! reviewers use) never sends either, whatever its TINs: [`account_sends`]
//! refuses it with `account_practice` before any TIN is looked at. The app
//! only pretends to send on one; this is the server's half, so nothing
//! from one reaches the BIR even from an app that tried. Its TIN list is
//! left as it is: the app shows the account's TINs as it would anyone's.
//!
//! A refusal's words are fixed sentences. The note staff write when they
//! send a claim back is never in one: refusals end up where an assistant can
//! read them. It travels only in the app's TIN list (`include=all`).

use axum::http::StatusCode;
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::account::claims;
use crate::account::clients::{self, Hold};
use crate::account::tin::Tin;
use crate::base::config::ManagedTins;
use crate::base::error::ApiError;

/// The condition on a claim `c` that may send, for queries that lock or
/// list sendable claims themselves (the relay, the licence list). The same
/// rule as [`classify`]'s [`Standing::Sendable`]; a test checks the two
/// agree on every status, paused or not, test TIN or not. A test TIN is
/// not left out: its send is a dry run (the Sender's doing).
pub const SENDABLE_SQL: &str = "c.status = 'approved' AND c.paused_at IS NULL";

/// The statuses of a live row: the one row an account may hold per TIN
/// (`tin_claims_one_live`, whose condition a test checks against this
/// list). Every other status has ended.
pub const LIVE_STATUSES: [&str; 4] = ["unverified", "pending", "needs_fix", "approved"];

/// [`LIVE_STATUSES`] as SQL on a `status` column. Write `c.{LIVE_SQL}` for
/// an aliased table.
pub const LIVE_SQL: &str = "status IN ('unverified', 'pending', 'needs_fix', 'approved')";

/// Whether a claim with this `status` is live ([`LIVE_STATUSES`]).
pub fn is_live(status: &str) -> bool {
    LIVE_STATUSES.contains(&status)
}

pub const UNVERIFIED_MESSAGE: &str =
    "This TIN is not verified yet. Verify it with its papers on My TINs at account.buwiz.com to send returns.";
pub const PENDING_MESSAGE: &str =
    "This TIN's papers are still being checked, usually within one business day. You can send once it is active.";
pub const NEEDS_FIX_PREFIX: &str = "Sent back for a fix: ";
pub const NEEDS_FIX_NO_REASON: &str = "Sent back for a fix. See what to change on My TINs at account.buwiz.com.";
pub const PAUSED_MESSAGE: &str = "Sending is paused for this TIN. Write to support@buwiz.com.";
pub const NOT_ACTIVE_MESSAGE: &str = "this TIN is not active on your account";
pub const PRACTICE_MESSAGE: &str =
    "This is a practice account: you can prepare returns, but Buwiz never sends them to the BIR.";
/// The TIN list's line for an active test TIN, in place of the usual
/// "Active." one.
pub const TEST_TIN_MESSAGE: &str =
    "A test TIN: a send for it ends as a dry run, with a signed receipt. Buwiz never sends it to the BIR.";

/// The condition on an account `a` that is a practice account. A stored
/// fixed code counts, working or not ([`crate::account::roles::fixed_code_sql`]
/// also asks for the test label, no role and no ban): wider than the
/// `practice` the app reads on `GET /me`, never narrower. Only an Admin sets
/// one, and only on a test account (`accounts_fixed_code_check`).
pub const PRACTICE_SQL: &str = "a.fixed_code_hash IS NOT NULL";

/// The refusal for a practice account, as the apps read it.
pub const PRACTICE_CODE: &str = "account_practice";

/// `Ok` if this account may send at all; the `403` for a practice account.
/// Every way of sending asks this before the TIN ([`own`], [`of_claim`]).
pub async fn account_sends(db: impl PgExecutor<'_>, account_id: Uuid) -> Result<(), ApiError> {
    let practice: Option<bool> = sqlx::query_scalar(&format!("SELECT {PRACTICE_SQL} FROM accounts a WHERE a.id = $1"))
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    if practice == Some(true) {
        return Err(practice_refusal());
    }
    Ok(())
}

/// The `403` [`account_sends`] answers for a practice account.
pub fn practice_refusal() -> ApiError {
    ApiError::Refused { status: StatusCode::FORBIDDEN, code: PRACTICE_CODE, message: PRACTICE_MESSAGE.to_owned() }
}

/// Where a TIN stands for sending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Active and not paused: this claim sends.
    Sendable { claim_id: Uuid },
    /// Added without papers.
    Unverified,
    /// Papers waiting for review.
    Pending,
    /// Sent back; the reason sentences from [`claims::FIX_REASONS`].
    NeedsFix { reasons: Vec<&'static str> },
    /// Active, but staff paused sending.
    Paused,
    /// Shared for viewing only: prepares, never sends (D31).
    ViewOnly,
    /// The share that covered this TIN ended: revoked, left, or a row
    /// ended (D31).
    ShareEnded,
    /// A client of a firm, for which nothing is sent now.
    Held(Hold),
    /// Anything else: no row, ended, someone else's.
    NotActive,
}

/// Where a claim with this `status` stands. `fix_reasons` are its stored
/// reason codes; unknown ones are left out. A test TIN stands as any TIN.
pub fn classify(claim_id: Uuid, status: &str, paused: bool, fix_reasons: &[String]) -> Standing {
    match status {
        "approved" if paused => Standing::Paused,
        "approved" => Standing::Sendable { claim_id },
        "unverified" => Standing::Unverified,
        "pending" => Standing::Pending,
        "needs_fix" => Standing::NeedsFix {
            reasons: fix_reasons.iter().filter_map(|code| claims::fix_reason(code)).map(|(_, text)| text).collect(),
        },
        _ => Standing::NotActive,
    }
}

type Row = (Uuid, String, bool, Vec<String>);

/// Where `tin` stands on this account: its own live row first, then the
/// grants covering it (D31). A row that sends on its own never reads a
/// grant — one account cannot both own a TIN approved and hold a share of
/// it (`tin_claims_one_owner`). A row that cannot, or no row, asks
/// [`crate::account::sharing`]: a live `file` grant on an approved,
/// unpaused owner row sends through the account's own row, a live `view`
/// grant is [`Standing::ViewOnly`], the owner's pause [`Standing::Paused`],
/// and a share that ended with none live is [`Standing::ShareEnded`]
/// rather than [`Standing::NotActive`]. The grant's refusal reaches a row
/// that is `unverified` — it has no papers of its own to wait on, so
/// there is no standing of its own worth keeping — while `pending` and
/// `needs_fix` keep their own refusal: those are papers this person
/// sent. Verifying stays open to the unverified row itself: it is a true
/// owner's way to contest, and the review answers `tin_owned_elsewhere`
/// until staff end the owner's ownership. A firm's client ([`clients`]) stands
/// beside the shares, as [`beside`] says; `managed` is the switch for them.
pub async fn own(db: &sqlx::PgPool, account_id: Uuid, tin: &Tin, managed: ManagedTins) -> sqlx::Result<Standing> {
    let row: Option<Row> = sqlx::query_as(&format!(
        "SELECT id, status, paused_at IS NOT NULL, fix_reasons FROM tin_claims
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND {LIVE_SQL}"
    ))
    .bind(account_id)
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_optional(db)
    .await?;
    if let Some((id, status, paused, reasons)) = row {
        let standing = classify(id, &status, paused, &reasons);
        if standing.can_send() {
            return Ok(standing);
        }
        let grants = crate::account::sharing::grants_for_claim(db, account_id, id).await?;
        let shared = crate::account::sharing::grant_standing(&grants, id);
        return Ok(beside(standing, shared, clients::of_claim(db, id, managed).await?));
    }
    // No live row of its own: a grant may still join an ended row, and
    // reads `tin_share_ended` rather than `tin_not_active` (D31). The nil
    // claim id stands in for the row there is not: a `Sendable` built on
    // it would name no real row, so it reads as the share's end instead.
    let grants = crate::account::sharing::grants_for_tin(db, account_id, tin).await?;
    Ok(match crate::account::sharing::grant_standing(&grants, Uuid::nil()) {
        Some(Standing::Sendable { .. }) => Standing::ShareEnded,
        other => other.unwrap_or(Standing::NotActive),
    })
}

/// Where a row that does not send by itself stands, given its shares and the
/// firm's client on it. One that makes the row sendable always wins. Short of
/// that the refusal of either wins while the row is `unverified` or ended — a
/// row nobody sent papers for has no standing of its own to keep — but
/// `pending` and `needs_fix` keep their own: those are papers this person sent
/// (D31). A share that lives comes before a client, and a client that lives
/// before a share that ended.
fn beside(own: Standing, shared: Option<Standing>, client: Option<clients::Line>) -> Standing {
    let client = client.and_then(|line| line.standing());
    let through = match shared {
        Some(Standing::ShareEnded) | None => client.or(shared),
        live => live,
    };
    match through {
        Some(through) if through.can_send() || matches!(own, Standing::NotActive | Standing::Unverified) => through,
        _ => own,
    }
}

/// Where the claim a ticket or a return was made for stands now, for the
/// account sending it. A claim that ended is [`Standing::NotActive`] even
/// when the account added the TIN again since: the ticket belongs to the
/// old one. So is a claim of another account (a claim never changes
/// account, but nothing here relies on that).
pub async fn of_claim(
    db: &sqlx::PgPool,
    account_id: Uuid,
    claim_id: Uuid,
    managed: ManagedTins,
) -> sqlx::Result<Standing> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, status, paused_at IS NOT NULL, fix_reasons FROM tin_claims WHERE id = $1 AND account_id = $2",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    let Some((id, status, paused, reasons)) = row else {
        return Ok(Standing::NotActive);
    };
    let standing = classify(id, &status, paused, &reasons);
    if standing.can_send() {
        return Ok(standing);
    }
    let grants = crate::account::sharing::grants_for_claim(db, account_id, claim_id).await?;
    let shared = crate::account::sharing::grant_standing(&grants, claim_id);
    Ok(beside(standing, shared, clients::of_claim(db, claim_id, managed).await?))
}

/// [`of_claim`] inside a transaction: the spend-time re-validation of a
/// ticket runs in the spend's own transaction, so a revocation cannot
/// slip between the check and the spend.
pub async fn of_claim_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    claim_id: Uuid,
    managed: ManagedTins,
) -> sqlx::Result<Standing> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, status, paused_at IS NOT NULL, fix_reasons FROM tin_claims WHERE id = $1 AND account_id = $2",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((id, status, paused, reasons)) = row else {
        return Ok(Standing::NotActive);
    };
    let standing = classify(id, &status, paused, &reasons);
    if standing.can_send() {
        return Ok(standing);
    }
    // FOR SHARE on the grant rows: a revoke or a role change waits for
    // the spend's own transaction, so it cannot slip between this check
    // and the spend.
    let grants = crate::account::sharing::grants_for_claim_for_share(&mut **tx, account_id, claim_id).await?;
    let shared = crate::account::sharing::grant_standing(&grants, claim_id);
    Ok(beside(standing, shared, clients::of_claim_for_share(&mut **tx, claim_id, managed).await?))
}

impl Standing {
    /// The claim to send with, or the `403` that says why not.
    pub fn sendable(self) -> Result<Uuid, ApiError> {
        match self {
            Self::Sendable { claim_id } => Ok(claim_id),
            Self::Held(hold) => Err(ApiError::WithFields {
                status: StatusCode::FORBIDDEN,
                code: self.code(),
                message: self.message(),
                fields: [("reason".to_owned(), hold.name().into())].into_iter().collect(),
            }),
            refused => Err(ApiError::Refused {
                status: StatusCode::FORBIDDEN,
                code: refused.code(),
                message: refused.message(),
            }),
        }
    }

    pub fn can_send(&self) -> bool {
        matches!(self, Self::Sendable { .. })
    }

    /// The `status` of the TIN list's row (`include=all`): `approved` only
    /// for a TIN that can send. A row shared for viewing, or whose share
    /// ended, never takes these standings in the list: it reads its own
    /// state there, as the grant does not change what the row itself is.
    pub fn api_status(&self) -> &'static str {
        match self {
            Self::Sendable { .. } => "approved",
            Self::Unverified => "unverified",
            Self::Pending => "pending",
            Self::NeedsFix { .. } => "needs_fix",
            Self::Held(Hold::WaitsForLook) => "pending",
            Self::Paused | Self::Held(_) => "paused",
            Self::ViewOnly | Self::ShareEnded | Self::NotActive => "not_active",
        }
    }

    /// What the app does next with the TIN list's row (`include=all`):
    /// `send` exactly when it can send; `fix` when the person has a step to
    /// take (verify it, or fix it and send it again: the row's `action`,
    /// which only the BIR app's token gets); `wait` while it is with staff
    /// (in review, or paused). A TIN that is
    /// not active is never listed; it reads `wait`, as it can do nothing.
    pub fn next(&self) -> &'static str {
        match self {
            Self::Sendable { .. } => "send",
            Self::Unverified | Self::NeedsFix { .. } => "fix",
            Self::Pending | Self::Paused | Self::Held(_) | Self::ViewOnly | Self::ShareEnded | Self::NotActive => {
                "wait"
            }
        }
    }

    /// The TIN list's line for the row: where it stands and what is next.
    pub fn list_message(&self) -> String {
        match self {
            Self::Sendable { .. } => "Active. You can send returns for this TIN.".to_owned(),
            Self::Unverified => "Not verified. Verify it with its papers to send returns.".to_owned(),
            Self::Pending => "Waiting for review, usually within one business day.".to_owned(),
            Self::NeedsFix { .. }
            | Self::Paused
            | Self::Held(_)
            | Self::ViewOnly
            | Self::ShareEnded
            | Self::NotActive => self.message(),
        }
    }

    /// The refusal code, as the apps read it.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Sendable { .. } => "",
            Self::Unverified => "tin_unverified",
            Self::Pending => "tin_pending",
            Self::NeedsFix { .. } => "tin_needs_fix",
            Self::Held(Hold::WaitsForLook) => "tin_pending",
            Self::Paused | Self::Held(_) => "tin_paused",
            Self::ViewOnly => "tin_view_only",
            Self::ShareEnded => "tin_share_ended",
            Self::NotActive => "tin_not_active",
        }
    }

    /// The refusal's words: one sentence or two, with the next step.
    pub fn message(&self) -> String {
        match self {
            Self::Sendable { .. } => String::new(),
            Self::Unverified => UNVERIFIED_MESSAGE.to_owned(),
            Self::Pending => PENDING_MESSAGE.to_owned(),
            Self::NeedsFix { reasons } if reasons.is_empty() => NEEDS_FIX_NO_REASON.to_owned(),
            Self::NeedsFix { reasons } => format!("{NEEDS_FIX_PREFIX}{}", reasons.join(" ")),
            Self::Paused => PAUSED_MESSAGE.to_owned(),
            Self::Held(hold) => hold.message().to_owned(),
            Self::ViewOnly => crate::account::sharing::VIEW_ONLY_MESSAGE.to_owned(),
            Self::ShareEnded => crate::account::sharing::SHARE_ENDED_MESSAGE.to_owned(),
            Self::NotActive => NOT_ACTIVE_MESSAGE.to_owned(),
        }
    }

    /// `"{message} ({code})"`: how a refusal reads in a relay `result`, the
    /// shape the apps already print server errors in.
    pub fn failure(&self) -> String {
        format!("{} ({})", self.message(), self.code())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|code| (*code).to_owned()).collect()
    }

    #[test]
    fn only_an_active_unpaused_claim_sends() {
        let id = Uuid::new_v4();
        assert_eq!(classify(id, "approved", false, &[]), Standing::Sendable { claim_id: id });
        assert_eq!(classify(id, "approved", true, &[]), Standing::Paused);
        assert_eq!(classify(id, "unverified", false, &[]), Standing::Unverified);
        assert_eq!(classify(id, "pending", false, &[]), Standing::Pending);
        for ended in ["rejected", "withdrawn", "removed", "revoked", "something new"] {
            assert_eq!(classify(id, ended, false, &[]), Standing::NotActive, "{ended}");
            assert!(!is_live(ended), "{ended}");
        }
        for live in LIVE_STATUSES {
            assert!(LIVE_SQL.contains(&format!("'{live}'")), "{live}");
            assert_ne!(classify(id, live, false, &[]), Standing::NotActive, "{live}");
        }
        assert_eq!(LIVE_SQL.matches('\'').count(), 2 * LIVE_STATUSES.len(), "{LIVE_SQL}");
        assert_eq!(Standing::Sendable { claim_id: id }.sendable().unwrap(), id);
        assert!(Standing::Paused.sendable().is_err());
    }

    #[test]
    fn what_is_next_follows_where_the_tin_stands() {
        let id = Uuid::new_v4();
        let cases = [
            (classify(id, "approved", false, &[]), "send"),
            (classify(id, "approved", true, &[]), "wait"),
            (classify(id, "pending", false, &[]), "wait"),
            (classify(id, "unverified", false, &[]), "fix"),
            (classify(id, "needs_fix", false, &codes(&["blurry"])), "fix"),
            (classify(id, "removed", false, &[]), "wait"),
        ];
        for (standing, next) in cases {
            assert_eq!(standing.next(), next, "{standing:?}");
            // `send` exactly when it can send.
            assert_eq!(standing.next() == "send", standing.can_send(), "{standing:?}");
        }
    }

    #[test]
    fn the_sendable_sql_leaves_no_tin_out() {
        // A test TIN sends as a dry run: nothing in the gate tells it apart.
        assert!(!SENDABLE_SQL.contains("tin_root"), "{SENDABLE_SQL}");
    }

    #[test]
    fn a_claim_sent_back_names_its_fixed_reasons_only() {
        let fix = classify(Uuid::nil(), "needs_fix", false, &codes(&["blurry", "tin_mismatch", "not_a_code"]));
        assert_eq!(
            fix.message(),
            "Sent back for a fix: A photo is too blurry to read. The TIN you typed doesn't match the document."
        );
        assert_eq!(fix.code(), "tin_needs_fix");
        assert_eq!(classify(Uuid::nil(), "needs_fix", false, &[]).message(), NEEDS_FIX_NO_REASON);
    }

    #[test]
    fn refusals_are_whole_sentences_without_another_code_in_them() {
        let all = [
            Standing::Unverified,
            Standing::Pending,
            Standing::NeedsFix { reasons: vec!["A photo is too blurry to read."] },
            Standing::NeedsFix { reasons: Vec::new() },
            Standing::Paused,
            Standing::NotActive,
        ];
        for standing in all {
            let message = standing.message();
            assert!(!message.contains("tin_not_active") && !message.is_empty(), "{message}");
            assert_eq!(standing.failure(), format!("{message} ({})", standing.code()));
        }
    }
}
