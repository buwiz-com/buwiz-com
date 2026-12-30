//! What staff see and decide about a firm that files for clients
//! ([`crate::account::clients`]): its first clients are open at once, and one
//! look opens it for more. A frozen firm sends for no other TIN than its own, be it
//! a client's or one shared with it.

use sqlx::{PgConnection, PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::accounts::Account;
use crate::account::admin::{Line, Source, audit, lock_account, required_reason};
use crate::account::app_sign_in::mail_staff;
use crate::account::claims::DecideError;
use crate::account::client_letter;
use crate::account::clients;
use crate::account::notice::Notice;
use crate::account::roles::{self, Power, Staff};
use crate::base::config::Config;
use crate::base::state::AppState;
use crate::uptime::keys::hmac_sha256;

/// The condition that the account with the id `account`, an SQL text, is frozen.
pub fn frozen_sql(account: &str) -> String {
    format!("EXISTS (SELECT 1 FROM managing_firms mf WHERE mf.account_id = {account} AND mf.frozen_at IS NOT NULL)")
}

pub async fn is_frozen(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!("SELECT {}", frozen_sql("$1"))).bind(account_id).fetch_one(db).await
}

/// A firm as staff see it.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Firm {
    pub clients: i64,
    /// Clients that wait for the look.
    pub waiting: i64,
    /// Clients whose paper is there, and those whose paper is late.
    pub papers: i64,
    pub late: i64,
    /// Clients whose TIN's owner said that the firm is not theirs.
    pub not_hired: i64,
    /// TINs it looked at in the last 30 days, and those that have an owner here.
    pub looks: i64,
    pub owned: i64,
    pub opened_at: Option<OffsetDateTime>,
    pub refused_at: Option<OffsetDateTime>,
    pub frozen_at: Option<OffsetDateTime>,
}

/// None for an account that never had a client and that staff decided nothing
/// about.
pub async fn of(db: &PgPool, account_id: Uuid) -> sqlx::Result<Option<Firm>> {
    sqlx::query_as(&format!(
        "SELECT count(m.id) FILTER (WHERE m.ended_at IS NULL AND m.speaks) AS clients,
                count(m.id) FILTER (WHERE m.ended_at IS NULL AND m.opened_at IS NULL AND m.speaks) AS waiting,
                count(m.id) FILTER (WHERE m.ended_at IS NULL AND m.speaks AND m.paper) AS papers,
                count(m.id) FILTER (WHERE m.ended_at IS NULL AND m.speaks AND NOT m.paper AND m.cor_due_at <= now()) AS late,
                count(m.id) FILTER (WHERE m.ended_as = 'not_hired') AS not_hired,
                (SELECT count(DISTINCT (l.tin_root, l.branch_code)) FROM client_looks l
                 WHERE l.account_id = a.id AND l.day > current_date - 30) AS looks,
                (SELECT count(DISTINCT (l.tin_root, l.branch_code)) FROM client_looks l
                 WHERE l.account_id = a.id AND l.day > current_date - 30 AND l.owned) AS owned,
                f.opened_at, f.refused_at, f.frozen_at
         FROM accounts a
         LEFT JOIN managing_firms f ON f.account_id = a.id
         LEFT JOIN LATERAL (
             SELECT m.*, {} AS paper, {} AS speaks
             FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id WHERE c.account_id = a.id) m ON true
         WHERE a.id = $1
         GROUP BY a.id, f.account_id
         HAVING count(m.id) > 0 OR f.account_id IS NOT NULL
             OR EXISTS (SELECT 1 FROM client_letters l WHERE l.account_id = a.id AND l.reported_at IS NOT NULL)",
        clients::PAPER,
        clients::ROW
    ))
    .bind(account_id)
    .fetch_optional(db)
    .await
}

/// A firm that waits for the look, and for how many clients.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Waiting {
    pub account_id: Uuid,
    pub email: String,
    pub clients: i64,
}

/// The firms with clients that wait and no answer yet, the longest first.
pub async fn waiting(db: &PgPool) -> sqlx::Result<Vec<Waiting>> {
    sqlx::query_as(&format!(
        "SELECT a.id AS account_id, a.email, count(*) AS clients
         FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id
         WHERE m.ended_at IS NULL AND m.opened_at IS NULL AND {} AND a.banned_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = a.id
                             AND (f.refused_at IS NOT NULL OR f.frozen_at IS NOT NULL))
         GROUP BY a.id ORDER BY min(m.started_at), a.id LIMIT 20",
        clients::ROW
    ))
    .fetch_all(db)
    .await
}

/// The firms with clients that said it is not theirs and that wait for a look, the
/// longest first.
pub async fn reported(db: &PgPool) -> sqlx::Result<Vec<Waiting>> {
    sqlx::query_as(
        "SELECT a.id AS account_id, a.email, count(*) AS clients
         FROM client_letters l JOIN accounts a ON a.id = l.account_id
         WHERE l.reported_at IS NOT NULL AND l.lifted_at IS NULL AND l.kept_at IS NULL AND a.banned_at IS NULL
           AND EXISTS (SELECT 1 FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
                       WHERE m.ended_at IS NULL AND c.account_id = l.account_id AND c.tin_root = l.tin_root
                         AND c.branch_code = l.branch_code)
         GROUP BY a.id ORDER BY min(l.reported_at), a.id LIMIT 20",
    )
    .fetch_all(db)
    .await
}

/// Staff let a firm send again for a client that said it is not theirs (`lift`), or
/// keep it held, with a reason; never about their own account.
pub async fn look_at_client(
    db: &PgPool,
    config: &Config,
    actor: &Staff,
    account_id: Uuid,
    letter: Uuid,
    lift: bool,
    reason: &str,
) -> Result<Notice, DecideError> {
    let reason = required_reason(reason)?;
    if account_id == actor.account.id {
        return Err(DecideError::Refused(Notice::OwnAccount));
    }
    let mut tx = db.begin().await?;
    roles::lock(&mut tx).await?;
    if !roles::may(&mut tx, config, actor.account.id, Power::ManageFirms).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    lock_account(&mut tx, account_id).await?;
    if client_letter::look(&mut tx, &actor.account, account_id, letter, lift, &reason).await? {
        tx.commit().await?;
        tracing::info!(account = %account_id, actor = %actor.account.id, %letter, lift, "a client's word was looked at");
    }
    // Somebody may have lifted it first: say what holds.
    let lifted: Option<bool> =
        sqlx::query_scalar("SELECT lifted_at IS NOT NULL FROM client_letters WHERE id = $1 AND account_id = $2")
            .bind(letter)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
    Ok(if lifted == Some(true) { Notice::ClientLifted } else { Notice::ClientKept })
}

/// What staff decide about a firm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Open for more than the first clients, those that wait too.
    Open,
    /// Not now: its first clients go on, the others wait.
    Refuse,
    Freeze,
    Lift,
}

impl Decision {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "open" => Some(Self::Open),
            "refuse" => Some(Self::Refuse),
            "freeze" => Some(Self::Freeze),
            "lift" => Some(Self::Lift),
            _ => None,
        }
    }

    /// What it sets, while that is not so yet, the history's line and what the
    /// page then says.
    fn change(self) -> (&'static str, &'static str, &'static str, Notice) {
        match self {
            Self::Open => {
                ("opened_at = now(), refused_at = NULL", "opened_at IS NULL", "firm_opened", Notice::FirmOpened)
            }
            Self::Refuse => {
                ("refused_at = now()", "refused_at IS NULL AND opened_at IS NULL", "firm_refused", Notice::FirmRefused)
            }
            Self::Freeze => ("frozen_at = now()", "frozen_at IS NULL", "firm_frozen", Notice::FirmFrozen),
            Self::Lift => ("frozen_at = NULL", "frozen_at IS NOT NULL", "firm_lifted", Notice::FirmLifted),
        }
    }
}

/// Staff decide about a firm, with a reason; never about their own account.
pub async fn decide(
    db: &PgPool,
    config: &Config,
    actor: &Staff,
    account_id: Uuid,
    decision: Decision,
    reason: &str,
) -> Result<Notice, DecideError> {
    let reason = required_reason(reason)?;
    if account_id == actor.account.id {
        return Err(DecideError::Refused(Notice::OwnAccount));
    }
    let mut tx = db.begin().await?;
    roles::lock(&mut tx).await?;
    if !roles::may(&mut tx, config, actor.account.id, Power::ManageFirms).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    // The account's lock is the one adding clients takes, so none is added past
    // this decision.
    let target = lock_account(&mut tx, account_id).await?;
    let (change, unless, action, notice) = decision.change();
    sqlx::query("INSERT INTO managing_firms (account_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(target.id)
        .execute(&mut *tx)
        .await?;
    let changed = sqlx::query(&format!("UPDATE managing_firms SET {change} WHERE account_id = $1 AND {unless}"))
        .bind(target.id)
        .execute(&mut *tx)
        .await?;
    // Somebody was first: nothing to do, and no line of its own. A firm that was
    // opened meanwhile stays open.
    if changed.rows_affected() == 0 {
        let opened: bool = sqlx::query_scalar("SELECT opened_at IS NOT NULL FROM managing_firms WHERE account_id = $1")
            .bind(target.id)
            .fetch_one(&mut *tx)
            .await?;
        return Ok(if decision == Decision::Refuse && opened { Notice::FirmOpened } else { notice });
    }
    if decision == Decision::Open {
        sqlx::query(
            "UPDATE managed_tins m SET opened_at = now() FROM tin_claims c
             WHERE c.id = m.claim_id AND c.account_id = $1 AND m.ended_at IS NULL AND m.opened_at IS NULL",
        )
        .bind(target.id)
        .execute(&mut *tx)
        .await?;
    }
    // Looked at and let go on: nothing holds its next account.
    if decision == Decision::Lift {
        sqlx::query("DELETE FROM stopped_firms WHERE address_hash = $1")
            .bind(address_hash(&config.document_key, &target.email))
            .execute(&mut *tx)
            .await?;
    }
    let line = Line {
        account_id: target.id,
        action,
        old_value: None,
        new_value: None,
        source: Source::Web,
        reason: Some(&reason),
    };
    audit(&mut tx, &actor.account, line).await?;
    tx.commit().await?;
    tracing::info!(account = %target.id, actor = %actor.account.id, action, "a firm was decided about");
    Ok(notice)
}

/// Mails staff that a firm waits for the look. A failure is logged; the firm is
/// on the Overview.
pub async fn mail_look(state: &AppState, account_id: Uuid) {
    let text = format!(
        "A firm added more clients than are open at once. Its first ones go on, the others wait until a person \
         looked at the firm.\n\n{}/staff/users/{account_id}?tab=tins",
        state.config.account_origin
    );
    mail_staff(state, "A firm waits for a look", &text).await;
}

/// Stops a firm whose client said that it is not theirs, until staff looked.
/// False when it was stopped already.
///
/// The history's line is Buwiz's own and names the firm alone.
pub(super) async fn freeze_reported(tx: &mut PgConnection, firm: Uuid) -> sqlx::Result<bool> {
    let changed = sqlx::query(
        "INSERT INTO managing_firms (account_id, frozen_at) VALUES ($1, now())
         ON CONFLICT (account_id) DO UPDATE SET frozen_at = now() WHERE managing_firms.frozen_at IS NULL",
    )
    .bind(firm)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    audit_stop(tx, firm, "The owner of a client's TIN said that this firm is not theirs.").await?;
    Ok(true)
}

/// The history's line of a stop that is Buwiz's own.
async fn audit_stop(tx: &mut PgConnection, firm: Uuid, reason: &str) -> sqlx::Result<()> {
    let line = Line {
        account_id: firm,
        action: "firm_frozen",
        old_value: None,
        new_value: None,
        source: Source::App,
        reason: Some(reason),
    };
    let email = sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1").bind(firm).fetch_one(&mut *tx).await?;
    audit(tx, &Account { id: firm, email }, line).await
}

/// How long a stopped firm is remembered after its account was deleted.
const REMEMBERED: &str = "interval '12 months'";

/// What is kept of the address of a stopped firm.
fn address_hash(key: &[u8; 32], email: &str) -> Vec<u8> {
    hmac_sha256(key, format!("stopped-firm\n{}", email.to_lowercase()).as_bytes()).to_vec()
}

/// Remembers that the firm of this address was stopped when its account was deleted.
pub(super) async fn remember_stopped(tx: &mut PgConnection, key: &[u8; 32], email: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO stopped_firms (address_hash) VALUES ($1)
         ON CONFLICT (address_hash) DO UPDATE SET deleted_at = now()",
    )
    .bind(address_hash(key, email))
    .execute(tx)
    .await?;
    Ok(())
}

/// Why the history says a returned firm was stopped.
const RETURNED: &str = "The account that this address had before was deleted while its firm was stopped.";

/// Whether the account is stopped only because its address came back
/// ([`stop_returned`]). Such a person may delete it: the memory is not on its rows.
pub async fn is_returned(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<bool> {
    let last: Option<Option<String>> = sqlx::query_scalar(
        "SELECT reason FROM account_audit WHERE account_id = $1 AND action IN ('firm_frozen', 'firm_lifted')
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    Ok(last.flatten().as_deref() == Some(RETURNED))
}

/// Stops an account whose address had a firm that was deleted while stopped, until staff
/// looked: at each sign-in, so before it can send for a client or a shared TIN, and when
/// it adds clients. True when this did it. Staff who decided about the firm before did so
/// knowing it.
pub(super) async fn stop_returned(tx: &mut PgConnection, key: &[u8; 32], account_id: Uuid) -> sqlx::Result<bool> {
    let email: String =
        sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1").bind(account_id).fetch_one(&mut *tx).await?;
    let stopped = sqlx::query(&format!(
        "INSERT INTO managing_firms (account_id, frozen_at)
         SELECT $1, now() FROM stopped_firms WHERE address_hash = $2 AND deleted_at > now() - {REMEMBERED}
         ON CONFLICT DO NOTHING"
    ))
    .bind(account_id)
    .bind(address_hash(key, &email))
    .execute(&mut *tx)
    .await?;
    if stopped.rows_affected() == 0 {
        return Ok(false);
    }
    audit_stop(tx, account_id, RETURNED).await?;
    Ok(true)
}

/// Mails staff that a stopped firm came back, on its own task. A failure is logged.
pub fn mail_returned(state: &AppState, account_id: Uuid) {
    let text = format!(
        "Somebody signed in with an address whose earlier account was deleted while its firm was stopped. The new \
         account sends nothing for clients or shared TINs until a person looked and lifted it.\n\n{}/staff/users/{account_id}?tab=tins",
        state.config.account_origin
    );
    let state = state.clone();
    tokio::spawn(async move { mail_staff(&state, "A stopped firm came back", &text).await });
}

/// The hourly upkeep: a stopped firm is forgotten in the end.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!("DELETE FROM stopped_firms WHERE deleted_at < now() - {REMEMBERED}")).execute(db).await?;
    Ok(())
}

/// Mails staff that a firm was stopped. A failure is logged.
pub async fn mail_frozen(state: &AppState, account_id: Uuid) {
    let text = format!(
        "The owner of a client's TIN said that this firm is not theirs. Nothing is sent for its clients until a \
         person looked and lifted it. Its other clients wait too, so look soon.\n\n{}/staff/users/{account_id}?tab=tins",
        state.config.account_origin
    );
    mail_staff(state, "A firm was stopped: an owner says it is not theirs", &text).await;
}
