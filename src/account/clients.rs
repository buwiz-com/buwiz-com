//! The clients of a firm (docs/relay-protocol.md, section 10): a TIN that no
//! account has proven, for which a firm files with its own row of it. The gate
//! ([`crate::filing::gate`]) asks [`Line::standing`] beside the shares.
//!
//! A line sends while all of this holds, asked anew each time: the switch
//! (`MANAGED_TINS`) is on for the account, the firm is not frozen, its own
//! business TIN is active, the client did not say that the firm is not theirs, it is
//! open, its certificate of registration is
//! there or not due yet, and the TIN has no owner, or one that still has time
//! to answer.

use serde_json::{Value, json};
use sqlx::PgExecutor;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::blocks;
use crate::account::client_letter::REPORTED;
use crate::base::config::ManagedTins;
use crate::filing::gate::{self, Standing};

/// The condition on an account `a` that is offered clients. Never a practice
/// account.
pub(super) fn offered_sql(switch: ManagedTins) -> &'static str {
    match switch {
        ManagedTins::Off => "false",
        ManagedTins::Test => "(a.fixed_code_hash IS NULL AND a.test_account)",
        ManagedTins::On => "(a.fixed_code_hash IS NULL)",
    }
}

/// Whether clients are offered to the account.
pub async fn offered(db: impl PgExecutor<'_>, account_id: Uuid, switch: ManagedTins) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!("SELECT {} FROM accounts a WHERE a.id = $1", offered_sql(switch)))
        .bind(account_id)
        .fetch_one(db)
        .await
}

/// Where a live line `m` of the row `c` of the account `a` stands, by the name
/// the apps read.
pub(super) fn state_sql(switch: ManagedTins) -> String {
    format!(
        "CASE
            WHEN NOT {offered} THEN 'off'
            WHEN EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = c.account_id AND f.frozen_at IS NOT NULL)
                THEN 'frozen'
            WHEN NOT EXISTS (SELECT 1 FROM tin_claims fc WHERE fc.id = m.firm_claim_id AND fc.account_id = c.account_id
                               AND fc.kind = 'business' AND fc.status = 'approved' AND fc.paused_at IS NULL)
                THEN 'firm_not_active'
            WHEN {REPORTED} THEN 'reported'
            WHEN m.opened_at IS NULL THEN 'waits_for_look'
            WHEN m.cor_due_at <= now() AND NOT {PAPER} THEN 'cor_late'
            ELSE coalesce((
                SELECT CASE WHEN o.paused_at IS NOT NULL THEN 'tin_paused'
                            WHEN {ANSWER_DUE} > now() AND {unblocked} THEN 'owner_asked'
                            ELSE 'answer_late' END
                FROM tin_claims o WHERE {OWNER}), 'ok')
         END",
        offered = offered_sql(switch),
        unblocked = blocks::none_between("o", "c")
    )
}

/// The active row `o` of the TIN of `c` on another account; there is one at most.
pub(crate) const OWNER: &str = "o.tin_root = c.tin_root AND o.branch_code = c.branch_code AND o.status = 'approved'
                     AND o.account_id <> c.account_id";
/// The firm's row `c` while a line speaks for it. Once the firm proved the TIN
/// itself the row stands on its own, paused or not.
pub(crate) const ROW: &str = "c.status IN ('unverified', 'pending', 'needs_fix')";
/// The client's paper is there: its certificate or, for a person, the TIN ID.
pub(super) const PAPER: &str = "EXISTS (SELECT 1 FROM cor_certificates p WHERE p.claim_id = m.claim_id
                             AND (p.paper = 'cor' OR m.taxpayer = 'person'))";
/// The row that a filing `f`, written on the row `fo`, belongs to: the active one
/// of the TIN on another account when it was filed for a client, else `fo` itself.
/// Nothing is moved when a TIN becomes active, so an approval that staff take
/// back changes nothing that was written.
pub(crate) const FILING_ROW: &str = "coalesce((SELECT o.id FROM tin_claims o
             WHERE f.managed_id IS NOT NULL AND o.tin_root = fo.tin_root AND o.branch_code = fo.branch_code
               AND o.status = 'approved' AND o.account_id <> fo.account_id LIMIT 1), fo.id)";
/// By when the owner answers.
pub(super) const ANSWER_DUE: &str = "coalesce(m.answer_due_at, o.decided_at + interval '30 days')";

/// The condition on a claim `c` of the account `a` that sends for a client.
pub fn sendable_sql(switch: ManagedTins) -> String {
    format!(
        "EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = c.id AND m.ended_at IS NULL AND {}
                   AND {} IN ('ok', 'owner_asked'))",
        ROW,
        state_sql(switch)
    )
}

/// Why nothing is sent for a client now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Off,
    Frozen,
    FirmNotActive,
    /// The client said that the firm is not theirs.
    Reported,
    WaitsForLook,
    CorLate,
    TinPaused,
    AnswerLate,
}

impl Hold {
    /// The reason as the apps read it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Frozen => "frozen",
            Self::FirmNotActive => "firm_not_active",
            Self::Reported => "reported",
            Self::WaitsForLook => "waits_for_look",
            Self::CorLate => "cor_late",
            Self::TinPaused => "tin_paused",
            Self::AnswerLate => "answer_late",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [
            Self::Off,
            Self::Frozen,
            Self::FirmNotActive,
            Self::Reported,
            Self::WaitsForLook,
            Self::CorLate,
            Self::TinPaused,
            Self::AnswerLate,
        ]
        .into_iter()
        .find(|hold| hold.name() == name)
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Off => "Filing for clients is not available now. Write to support@buwiz.com.",
            Self::Frozen => "Sending for clients and for TINs shared with you is paused. Write to support@buwiz.com.",
            Self::Reported => "Sending for this client is paused until Buwiz looked at it. Write to support@buwiz.com.",
            Self::FirmNotActive => "Your own business TIN must be active to send for this client.",
            Self::WaitsForLook => "Buwiz looks at your firm once before you can send for more clients. This one waits.",
            Self::CorLate => "This client's certificate of registration is late. Add it to send again.",
            Self::TinPaused => gate::PAUSED_MESSAGE,
            Self::AnswerLate => "The owner of this TIN has not answered yet. You can send again once they allow it.",
        }
    }
}

/// The newest line of a row.
#[derive(sqlx::FromRow)]
pub struct Line {
    pub claim_id: Uuid,
    taxpayer: String,
    started_at: OffsetDateTime,
    cor_due_at: Option<OffsetDateTime>,
    ended_as: Option<String>,
    /// Set while the TIN has an owner.
    answer_due_at: Option<OffsetDateTime>,
    state: String,
}

impl Line {
    /// Where the row stands through this line. None where it says nothing: a
    /// line the firm or staff ended, or one a share took the place of.
    pub fn standing(&self) -> Option<Standing> {
        match (self.ended_as.as_deref(), self.state.as_str()) {
            (Some("ended" | "not_hired"), _) => Some(Standing::ShareEnded),
            (Some(_), _) => None,
            (None, "ok" | "owner_asked") => Some(Standing::Sendable { claim_id: self.claim_id }),
            // A state this does not know never sends.
            (None, state) => Some(Standing::Held(Hold::parse(state).unwrap_or(Hold::Off))),
        }
    }

    /// What My TINs says of a live line.
    pub fn message(&self) -> &'static str {
        match self.state.as_str() {
            "ok" => "You file for this client from the Buwiz app.",
            "owner_asked" => "You file for this client from the Buwiz app. Its owner decides about your firm now.",
            state => Hold::parse(state).unwrap_or(Hold::Off).message(),
        }
    }

    pub fn is_live(&self) -> bool {
        self.ended_as.is_none()
    }

    /// `managed` of the firm's row in the list of TINs.
    pub fn json(&self) -> Value {
        json!({
            "since": self.started_at.unix_timestamp(),
            "state": self.state,
            "taxpayer": self.taxpayer,
            "cor": if self.cor_due_at.is_some() { "missing" } else { "kept" },
            "cor_due_at": self.cor_due_at.map(OffsetDateTime::unix_timestamp),
            "answer_due_at": self.answer_due_at.map(OffsetDateTime::unix_timestamp),
        })
    }
}

fn lines_sql(switch: ManagedTins) -> String {
    format!(
        "SELECT m.claim_id, m.taxpayer, m.started_at, CASE WHEN NOT {PAPER} THEN m.cor_due_at END AS cor_due_at, m.ended_as,
                (SELECT CASE WHEN {} THEN {ANSWER_DUE} ELSE o.decided_at END FROM tin_claims o WHERE {OWNER}) AS answer_due_at,
                {} AS state
         FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
         WHERE {ROW}",
        // A block is not told: the day agrees with the late answer that the state says.
        blocks::none_between("o", "c"),
        state_sql(switch)
    )
}

/// The newest line of the live row `claim_id`.
pub async fn of_claim(db: impl PgExecutor<'_>, claim_id: Uuid, switch: ManagedTins) -> sqlx::Result<Option<Line>> {
    newest(db, claim_id, switch, "").await
}

/// [`of_claim`], held until the transaction ends: what ends the line or changes
/// its dates waits for a send that was allowed by it.
pub async fn of_claim_for_share(
    db: impl PgExecutor<'_>,
    claim_id: Uuid,
    switch: ManagedTins,
) -> sqlx::Result<Option<Line>> {
    newest(db, claim_id, switch, "FOR SHARE OF m").await
}

async fn newest(
    db: impl PgExecutor<'_>,
    claim_id: Uuid,
    switch: ManagedTins,
    lock: &str,
) -> sqlx::Result<Option<Line>> {
    sqlx::query_as(&format!(
        "{} AND m.claim_id = $1 ORDER BY m.ended_at IS NULL DESC, m.started_at DESC LIMIT 1 {lock}",
        lines_sql(switch)
    ))
    .bind(claim_id)
    .fetch_optional(db)
    .await
}

/// Ends the live line of a row in the transaction of what the TIN's owner
/// decided: a share, which takes the line's place for good, or a no.
pub async fn end(db: impl PgExecutor<'_>, claim_id: Uuid, ended_as: Ended) -> sqlx::Result<()> {
    let ended_as = match ended_as {
        Ended::Managed => "managed",
        Ended::Forms => "forms",
        Ended::Ended => "ended",
        Ended::NotHired => "not_hired",
        Ended::ByFirm => "by_firm",
    };
    sqlx::query(&format!(
        "UPDATE managed_tins SET ended_at = now(), ended_as = $2, email_nonce = NULL, email_ciphertext = NULL,
             ended_by = CASE WHEN $2 <> 'by_firm'
                             THEN (SELECT o.account_id FROM tin_claims c JOIN tin_claims o ON {OWNER} WHERE c.id = $1) END
         WHERE claim_id = $1 AND ended_at IS NULL"
    ))
    .bind(claim_id)
    .bind(ended_as)
    .execute(db)
    .await?;
    Ok(())
}

/// How a line ended.
#[derive(Clone, Copy, Debug)]
pub enum Ended {
    Managed,
    /// A share that is less than everything.
    Forms,
    Ended,
    /// The firm is not theirs.
    NotHired,
    /// The firm blocked the owner.
    ByFirm,
}

/// The live lines of these rows.
pub async fn live_of(db: impl PgExecutor<'_>, claims: &[Uuid], switch: ManagedTins) -> sqlx::Result<Vec<Line>> {
    sqlx::query_as(&format!("{} AND m.claim_id = ANY($1) AND m.ended_at IS NULL", lines_sql(switch)))
        .bind(claims)
        .fetch_all(db)
        .await
}
