//! The daily mail to an owner about what others changed on a managed share
//! ([`crate::account::managed`]), by `CHANGES_MAIL`: for each TIN how many changes
//! wait to be read and whose they are. What changed is read in the app or on My
//! TINs; the mail says none of it.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::tin::Tin;
use crate::base::config::{ChangesMail, SharingForms};
use crate::base::state::AppState;
use crate::uptime::keys::{MANILA, manila_day};

/// The hours of the day in Manila in which it mails.
const HOURS: std::ops::Range<u8> = 8..20;
/// How long one round mails, and the failures in a row that end it.
const ROUND: Duration = Duration::from_secs(120);
const FAILURES: u32 = 3;
/// The lines of one mail.
const LINES: usize = 20;
/// A change its owner has neither read nor been mailed of, of a TIN that is active.
const WAITS: &str =
    "p.read_at IS NULL AND p.mailed_at IS NULL AND EXISTS (SELECT 1 FROM tin_claims c WHERE c.account_id = p.account_id
     AND c.tin_root = p.tin_root AND c.branch_code = p.branch_code AND c.status = 'approved')";

/// Hourly: a round, which nothing waits for.
pub fn upkeep(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = round(&state, OffsetDateTime::now_utc()).await {
            tracing::error!(%error, "the mails about changes on managed shares failed");
        }
    });
}

#[derive(sqlx::FromRow)]
struct Due {
    account_id: Uuid,
    to: String,
}

#[derive(sqlx::FromRow)]
struct Line {
    tin_root: String,
    branch_code: String,
    by: Option<String>,
    changes: Vec<Uuid>,
}

/// Mails each owner with changes it was not mailed of, once a day. The day is taken
/// before the mail, so two rounds at once send none twice; the changes are marked after
/// it, so those of a mail that failed or broke off go into the next day's. Owners whose
/// mail did not go come last, so they hold nobody else up.
pub async fn round(state: &AppState, now: OffsetDateTime) -> sqlx::Result<()> {
    let tests_only = match (state.config.changes_mail, state.config.sharing_forms) {
        (ChangesMail::Off, _) | (_, SharingForms::Off) => return Ok(()),
        (ChangesMail::Test, _) | (_, SharingForms::Test) => true,
        (ChangesMail::On, SharingForms::On) => false,
    };
    if !HOURS.contains(&now.to_offset(MANILA).hour()) {
        return Ok(());
    }
    let start = Instant::now();
    let mut failures = 0;
    while start.elapsed() < ROUND && failures < FAILURES {
        let due: Option<Due> = sqlx::query_as(&format!(
            "WITH due AS (
                 SELECT p.account_id
                 FROM profile_changes p
                 JOIN accounts a ON a.id = p.account_id AND a.banned_at IS NULL AND a.fixed_code_hash IS NULL
                      AND (a.test_account OR NOT $2)
                 LEFT JOIN change_mails m ON m.account_id = p.account_id
                 WHERE (m.day IS NULL OR m.day < $1) AND {WAITS}
                 GROUP BY p.account_id, m.day, m.tries ORDER BY coalesce(m.tries, 0), m.day NULLS FIRST, min(p.seq) LIMIT 1),
             taken AS (
                 INSERT INTO change_mails AS m (account_id, day) SELECT account_id, $1 FROM due
                 ON CONFLICT (account_id) DO UPDATE SET day = excluded.day, tries = m.tries + 1 WHERE m.day < excluded.day
                 RETURNING m.account_id)
             SELECT t.account_id, a.email AS to FROM taken t JOIN accounts a ON a.id = t.account_id"
        ))
        .bind(manila_day(now))
        .bind(tests_only)
        .fetch_optional(&state.db)
        .await?;
        let Some(due) = due else { break };
        let lines = lines(&state.db, due.account_id).await?;
        if lines.is_empty() {
            continue;
        }
        let (subject, text) = words(&lines, &state.config.account_origin);
        match state.mailer.send_notice_once(&due.to, subject, &text).await {
            Ok(true) => failures = 0,
            // It may have gone: a second mail the next day is better than none.
            Ok(false) => {
                failures += 1;
                continue;
            }
            Err(error) => {
                failures += 1;
                tracing::error!(account = %due.account_id, error = ?error, "changes on a managed share could not be mailed");
                continue;
            }
        }
        let mailed: Vec<Uuid> = lines.into_iter().flat_map(|line| line.changes).collect();
        sqlx::query("UPDATE profile_changes SET mailed_at = now() WHERE id = ANY($1)")
            .bind(&mailed)
            .execute(&state.db)
            .await?;
        sqlx::query("UPDATE change_mails SET tries = 0 WHERE account_id = $1")
            .bind(due.account_id)
            .execute(&state.db)
            .await?;
    }
    Ok(())
}

async fn lines(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<Line>> {
    sqlx::query_as(&format!(
        "SELECT p.tin_root, p.branch_code, f.email AS by, array_agg(p.id) AS changes
         FROM profile_changes p LEFT JOIN accounts f ON f.id = p.firm_id
         WHERE p.account_id = $1 AND {WAITS}
         GROUP BY p.tin_root, p.branch_code, f.email ORDER BY p.tin_root, p.branch_code, f.email"
    ))
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// The subject and text, without a whole TIN and without a value.
fn words(lines: &[Line], origin: &str) -> (&'static str, String) {
    let mut text = "An account you let manage a TIN changed its tax profile:\n\n".to_owned();
    for line in lines.iter().take(LINES) {
        let tin = Tin::parse_any(&line.tin_root, &line.branch_code).map(|tin| tin.masked()).unwrap_or_default();
        let changes = match line.changes.len() {
            1 => "1 change".to_owned(),
            several => format!("{several} changes"),
        };
        let by = line.by.as_deref().unwrap_or("an account that no longer exists");
        let _ = writeln!(text, "- TIN {tin}: {changes} by {by}");
    }
    if lines.len() > LINES {
        text.push_str("- and more\n");
    }
    let _ = write!(
        text,
        "\nSee what changed, with the value before it, in the Buwiz app or at {origin}/tins. There you can also end the \
         share.\n\nWe send this at most once a day, and only when there is something new.\n\nBuwiz"
    );
    ("Changes to your tax profile", text)
}
