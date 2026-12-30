//! Accounts, email sign-in codes, and browser sessions.

use rand::Rng;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::firms;
use crate::account::notice::Notice;
use crate::account::roles;
use crate::base::crypto;

pub const CODE_TTL: Duration = Duration::minutes(10);
pub(crate) const CODES_PER_HOUR: i64 = 5;
/// How many of the web's codes may stay unused ([`UNUSED`]), those to every
/// address together, in an hour and in a day, before an address without an
/// account gets no more. Whoever gets past the form's other checks
/// ([`crate::account::guard`]) can still mail strangers no more than this;
/// on the form an address that has an account is never held back by it.
pub(crate) const NEW_ADDRESS_CODES_PER_HOUR: u32 = 20;
pub(crate) const NEW_ADDRESS_CODES_PER_DAY: u32 = 60;
/// The advisory lock they are counted and added under, so two posts at
/// once cannot both take the last place.
const NEW_ADDRESS_LOCK: i64 = 0x6275_7769_7a01;
pub(crate) const CODE_ATTEMPTS: i32 = 5;
pub const SESSION_TTL: Duration = Duration::days(30);
/// How long sign-in records are kept: codes from when they were made,
/// device and agent sign-ins from when they expired ([`upkeep`]).
const SIGN_IN_RECORDS_DAYS: i32 = 30;

/// What a code in `email_codes` is for. A code works only for its own
/// purpose: a sign-in code never deletes an account, and a deletion code
/// never signs anyone in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    SignIn,
    /// Deleting the account ([`crate::account::deletion`]).
    Delete,
    /// Signing in from an app ([`crate::account::app_sign_in`]): it works
    /// only with the request it was made for ([`try_code_row`]).
    AppSignIn,
    /// Resetting a forgotten app PIN ([`crate::account::pin_reset`]): it
    /// works only with the request it was made for ([`try_code_row`]).
    PinReset,
    /// Turning on or changing the copy of a TIN's BIR confirmations
    /// ([`crate::filing::copy`]): bound to the web session that asked for
    /// it, and refused by the sign-in and deletion paths as they refuse
    /// each other's.
    CopyAddress,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::Delete => "delete",
            Self::AppSignIn => "app_sign_in",
            Self::PinReset => "pin_reset",
            Self::CopyAddress => "copy_address",
        }
    }
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Account {
    pub id: Uuid,
    pub email: String,
}

/// Lowercased, trimmed address, or why it is not one.
pub fn normalize_email(raw: &str) -> Result<String, Notice> {
    let email = raw.trim().to_lowercase();
    let Some((local, domain)) = email.split_once('@') else {
        return Err(Notice::EmailInvalid);
    };
    let valid = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains('@')
        && email.len() <= 254
        && !email.chars().any(|ch| ch.is_whitespace() || ch.is_control());
    if valid { Ok(email) } else { Err(Notice::EmailInvalid) }
}

#[derive(Debug, thiserror::Error)]
pub enum CodeError {
    #[error("Too many codes were sent to this address. Try again in an hour.")]
    TooMany,
    /// A limit is reached past which an address without an account gets no
    /// code, and nothing was mailed. The answer must not differ from an
    /// account's.
    #[error("No codes go to addresses without an account right now.")]
    Busy,
    #[error("That code is wrong or has expired. Request a new one.")]
    Invalid,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for CodeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

/// How a sign-in code is stored: in `email_codes.code_hash`, and an
/// account's fixed code in `accounts.fixed_code_hash`, so the one can be
/// copied into the other.
pub(crate) fn code_hash(email: &str, code: &str) -> Vec<u8> {
    crypto::hash(&format!("{email}:{code}"))
}

/// A code [`issue_code`] stored.
pub enum IssuedCode {
    /// A random code, for the caller to mail.
    Mail(String),
    /// The account's fixed code ([`roles::fixed_code_sql`]): its hash was stored,
    /// its holder knows the code, and nothing is mailed.
    Fixed,
}

impl std::fmt::Debug for IssuedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mail(_) => f.write_str("Mail([hidden])"),
            Self::Fixed => f.write_str("Fixed"),
        }
    }
}

/// A code [`issue_code`] stored for the sign-in form.
#[derive(Debug)]
pub struct WebCode {
    pub id: Uuid,
    pub code: IssuedCode,
    /// The web's unused codes were at their limit already
    /// ([`NewAddressBudget::Web`]), so an address without an account would
    /// have got none. Then whoever asked must read what its owner reads
    /// ([`Notice::CodeForAccounts`]).
    pub full: bool,
}

/// Stores a sign-in code for `email`: a random 6-digit one, returned for
/// mailing, or, for an account with a fixed code that is still a plain
/// test account ([`roles::fixed_code_sql`]; `admin_emails` is `ADMIN_EMAILS`), a
/// copy of that code's hash, with nothing to mail. Either way the code is
/// stored the same way after the same limits, so the ten minutes and the
/// five wrong guesses hold for both.
pub async fn issue_code(db: &PgPool, email: &str, admin_emails: &[String]) -> Result<WebCode, CodeError> {
    let mut tx = db.begin().await?;
    lock_address(&mut tx, email).await?;
    let (hash, code) = plan_code(&mut tx, email, admin_emails).await?;
    // Under the budget's lock for every address, with an account or not: so
    // of two posts at once for the last place, one finds the budget full
    // whoever they are for, and what the two read tells nothing.
    let full = budget_wait(&mut tx, NewAddressBudget::Web).await?.is_some();
    if full && !has_account(&mut tx, email).await? {
        tracing::warn!("web sign-in: the unused codes are at their limit; an address without an account gets none");
        return Err(CodeError::Busy);
    }
    let mailed = matches!(code, IssuedCode::Mail(_));
    let id = add_code(&mut tx, email, hash, Purpose::SignIn, CODE_TTL, false, mailed).await?;
    tx.commit().await?;
    Ok(WebCode { id, code, full })
}

/// Takes back a code of [`issue_code`]'s that could not be mailed: nobody can
/// use it, so it must take no place in a limit. When that fails it is only
/// logged.
pub(crate) async fn take_back(db: &PgPool, code_id: Uuid) {
    if let Err(error) = sqlx::query("DELETE FROM email_codes WHERE id = $1").bind(code_id).execute(db).await {
        tracing::error!(%error, %code_id, "web sign-in: an unmailed code could not be taken back");
    }
}

/// That code `c` of `email_codes` is unused, as SQL for [`cap_wait`]:
/// nobody signed in with its address since it was made. So a sign-in frees
/// every code its address asked for before, the one that ran out before a
/// second was sent too. Among given codes (`$3`, [`cap_wait`]'s `among`)
/// only a sign-in with one of them does.
pub(crate) const UNUSED: &str = "NOT EXISTS (
    SELECT 1 FROM email_codes u
    WHERE u.email = c.email AND u.purpose IN ('sign_in', 'app_sign_in') AND u.consumed_at >= c.created_at
        AND ($3::uuid[] IS NULL OR u.id = ANY($3))
)";

/// A limit on codes to every address together, past which an address without
/// an account gets none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewAddressBudget {
    /// The web's, 20 an hour and 60 a day: the sign-in form, and the apps
    /// with an app check. It counts the unused codes ([`UNUSED`]) to every
    /// address: so it moves the same whether an address has an account or
    /// not, and what the next one reads tells nothing about the last. The
    /// copy's form has limits of its own (D49).
    Web,
}

impl NewAddressBudget {
    /// Takes the advisory lock its codes are counted and added under, until
    /// the transaction ends.
    pub(crate) async fn lock(self, tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> sqlx::Result<()> {
        let key = match self {
            Self::Web => NEW_ADDRESS_LOCK,
        };
        sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(&mut **tx).await?;
        Ok(())
    }
}

/// Takes the address's lock for this transaction: every code for an
/// address, of any purpose, is counted and added under it, so requests at
/// once cannot all pass the count of five an hour.
pub(crate) async fn lock_address(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, email: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('code ' || $1, 0))")
        .bind(email)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The sign-in code `email` gets, in the caller's transaction, which holds
/// [`lock_address`]: its hash, for [`add_code`], and the code to mail, or
/// that it is the account's fixed one. Or [`CodeError::TooMany`], when the
/// address had its five codes this hour. An account with a fixed code has no
/// such limit: several people sign in to it from their own devices, and
/// nothing is mailed. Writes nothing.
pub(crate) async fn plan_code(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    admin_emails: &[String],
) -> Result<(Vec<u8>, IssuedCode), CodeError> {
    let fixed: Option<Vec<u8>> = sqlx::query_scalar::<_, Option<Vec<u8>>>(&format!(
        "SELECT a.fixed_code_hash FROM accounts a WHERE a.email = $1 AND {}",
        roles::fixed_code_sql("a", "$2")
    ))
    .bind(email)
    .bind(admin_emails)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    if fixed.is_none() && codes_this_hour(tx, email).await? >= CODES_PER_HOUR {
        return Err(CodeError::TooMany);
    }
    Ok(match fixed {
        Some(hash) => (hash, IssuedCode::Fixed),
        None => {
            let code = random_code();
            (code_hash(email, &code), IssuedCode::Mail(code))
        }
    })
}

/// Whether the address `email` has an account.
pub(crate) async fn has_account(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, email: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE email = $1)").bind(email).fetch_one(&mut **tx).await
}

/// [`new_address_wait`] under the budget's lock, for whoever is about to add
/// a code to it.
pub(crate) async fn budget_wait(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    budget: NewAddressBudget,
) -> sqlx::Result<Option<i64>> {
    budget.lock(tx).await?;
    new_address_wait(tx, budget).await
}

/// How long `budget` stays used up, so that nothing may be mailed to an
/// address without an account, or `None` while it has room ([`cap_wait`]).
pub(crate) async fn new_address_wait(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    budget: NewAddressBudget,
) -> sqlx::Result<Option<i64>> {
    let (codes, per_hour, per_day) = match budget {
        NewAddressBudget::Web => (
            format!("NOT c.unchecked AND c.purpose IN ('sign_in', 'app_sign_in') AND {UNUSED}"),
            NEW_ADDRESS_CODES_PER_HOUR,
            NEW_ADDRESS_CODES_PER_DAY,
        ),
    };
    cap_wait(tx, None, &codes, per_hour, per_day).await
}

/// How long a cap on mailed codes is reached, in whole seconds, or `None`
/// while it has room: until its `per_hour`-th newest code is an hour old
/// and its `per_day`-th newest a day. `codes` is the SQL that picks its
/// codes (rows `c` of `email_codes`), words of this crate only; with
/// `among`, only the codes of those ids are looked at. A code that was not
/// mailed ([`add_code`]'s `mailed`) takes no place in any cap.
///
/// Read without the cap's lock it is only a look; whoever adds a code asks
/// again under the lock.
pub(crate) async fn cap_wait(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    among: Option<&[Uuid]>,
    codes: &str,
    per_hour: u32,
    per_day: u32,
) -> sqlx::Result<Option<i64>> {
    let wait: Option<f64> = sqlx::query_scalar(&format!(
        "WITH codes AS (
             SELECT c.created_at FROM email_codes c
             WHERE c.created_at > now() - interval '1 day' AND c.mailed AND {codes}
                 AND ($3::uuid[] IS NULL OR c.id = ANY($3))
         )
         SELECT extract(epoch FROM greatest(
             (SELECT created_at + interval '1 hour' FROM codes WHERE created_at > now() - interval '1 hour'
              ORDER BY created_at DESC OFFSET $1 LIMIT 1),
             (SELECT created_at + interval '1 day' FROM codes ORDER BY created_at DESC OFFSET $2 LIMIT 1)
         ) - clock_timestamp())::float8"
    ))
    .bind(i64::from(per_hour) - 1)
    .bind(i64::from(per_day) - 1)
    .bind(among)
    .fetch_one(&mut **tx)
    .await?;
    Ok(wait.map(|seconds| (seconds.ceil() as i64).max(1)))
}

/// Stores a code for deleting the account of `email` and returns it, for
/// mailing. Always a random one, mailed to the address: a test account's
/// fixed code never deletes it. It counts towards the address's five codes
/// an hour, as a sign-in code does, and the newest one asked for is the
/// only one that works.
pub(crate) async fn issue_deletion_code(db: &PgPool, email: &str) -> Result<String, CodeError> {
    let mut tx = db.begin().await?;
    lock_address(&mut tx, email).await?;
    if codes_this_hour(&mut tx, email).await? >= CODES_PER_HOUR {
        return Err(CodeError::TooMany);
    }
    let code = random_code();
    add_code(&mut tx, email, code_hash(email, &code), Purpose::Delete, CODE_TTL, false, true).await?;
    tx.commit().await?;
    Ok(code)
}

/// Whether the account of `email` signs in with a fixed code
/// ([`roles::fixed_code_sql`]), so nothing is mailed to it.
pub(crate) async fn has_fixed_code(
    db: impl sqlx::PgExecutor<'_>,
    email: &str,
    admin_emails: &[String],
) -> sqlx::Result<bool> {
    let fixed: Option<bool> =
        sqlx::query_scalar(&format!("SELECT {} FROM accounts a WHERE a.email = $1", roles::fixed_code_sql("a", "$2")))
            .bind(email)
            .bind(admin_emails)
            .fetch_optional(db)
            .await?;
    Ok(fixed.unwrap_or(false))
}

fn random_code() -> String {
    format!("{:06}", rand::rng().random_range(0..1_000_000))
}

/// Codes of any purpose made for `email` in the last hour.
pub(crate) async fn codes_this_hour(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, email: &str) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM email_codes WHERE email = $1 AND created_at > now() - interval '1 hour'")
        .bind(email)
        .fetch_one(&mut **tx)
        .await
}

/// Stores a code for `email` and returns its id. `unchecked`: an app asked
/// for it without an app check. `mailed`: false for a sign-in with a test
/// account's fixed code, which counts towards the address's five an hour as
/// every code does, and towards no cap on mail ([`cap_wait`]).
pub(crate) async fn add_code(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    hash: Vec<u8>,
    purpose: Purpose,
    ttl: Duration,
    unchecked: bool,
    mailed: bool,
) -> sqlx::Result<Uuid> {
    // Dated when it is added, not when the transaction began: the code
    // added last (after waiting for the lock) must be the newest, because
    // only the newest can be redeemed.
    sqlx::query_scalar(
        "INSERT INTO email_codes (email, code_hash, expires_at, created_at, purpose, unchecked, mailed)
         VALUES ($1, $2, $3, clock_timestamp(), $4, $5, $6) RETURNING id",
    )
    .bind(email)
    .bind(hash)
    .bind(OffsetDateTime::now_utc() + ttl)
    .bind(purpose.as_str())
    .bind(unchecked)
    .bind(mailed)
    .fetch_one(&mut **tx)
    .await
}

/// What trying a code came to ([`try_code_row`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tried {
    /// It was the code, which is now used up.
    Taken,
    /// It was wrong, or the code's tries were used up already: the tries
    /// it has left (0 when none).
    Wrong { attempts_left: i32 },
    /// The code is not open (used, expired or gone).
    NoCode,
}

/// Uses up the newest open code of `purpose` for `email` if `code` is it.
/// Only the newest counts, so a code asked for earlier stops working once
/// a new one is asked for. A wrong code counts towards that code's five
/// tries; the caller commits either way, so the try stays counted.
pub(crate) async fn take_code(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    purpose: Purpose,
    code: &str,
) -> sqlx::Result<bool> {
    let row: Option<(Uuid, Vec<u8>, i32)> = sqlx::query_as(
        "SELECT id, code_hash, attempts FROM email_codes
         WHERE email = $1 AND purpose = $2 AND consumed_at IS NULL AND expires_at > now()
         ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(email)
    .bind(purpose.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(try_open(tx, email, row, code).await? == Tried::Taken)
}

/// Uses up the code `code_id` (an app's, for `email`, of `purpose`) if
/// `code` is it and it is open: only that one code is tried, whatever else
/// is open for the address, and a code of another purpose is no code here.
/// A wrong code counts towards its five tries, as in [`take_code`].
pub(crate) async fn try_code_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    code_id: Uuid,
    email: &str,
    purpose: Purpose,
    code: &str,
) -> sqlx::Result<Tried> {
    let row: Option<(Uuid, Vec<u8>, i32)> = sqlx::query_as(
        "SELECT id, code_hash, attempts FROM email_codes
         WHERE id = $1 AND email = $2 AND purpose = $3 AND consumed_at IS NULL AND expires_at > now() FOR UPDATE",
    )
    .bind(code_id)
    .bind(email)
    .bind(purpose.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    try_open(tx, email, row, code).await
}

/// Tries `code` on an open code row (id, hash, tries so far).
async fn try_open(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    row: Option<(Uuid, Vec<u8>, i32)>,
    code: &str,
) -> sqlx::Result<Tried> {
    let code: String = code.chars().filter(char::is_ascii_digit).collect();
    let Some((code_id, stored, attempts)) = row else {
        return Ok(Tried::NoCode);
    };
    if attempts >= CODE_ATTEMPTS {
        return Ok(Tried::Wrong { attempts_left: 0 });
    }
    if code.len() != 6 || !crypto::same(&stored, &code_hash(email, &code)) {
        sqlx::query("UPDATE email_codes SET attempts = attempts + 1 WHERE id = $1")
            .bind(code_id)
            .execute(&mut **tx)
            .await?;
        return Ok(Tried::Wrong { attempts_left: CODE_ATTEMPTS - attempts - 1 });
    }
    sqlx::query("UPDATE email_codes SET consumed_at = now() WHERE id = $1").bind(code_id).execute(&mut **tx).await?;
    Ok(Tried::Taken)
}

/// The account of `email`, made now if there is none: what a right
/// sign-in code leads to. True beside it when the firm this address had before was
/// deleted while stopped, and this sign-in stopped the new account too
/// ([`firms::stop_returned`]): the caller mails staff once it committed.
pub(crate) async fn account_for(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    key: &[u8; 32],
    email: &str,
) -> sqlx::Result<(Account, bool)> {
    sqlx::query("INSERT INTO accounts (email) VALUES ($1) ON CONFLICT (email) DO NOTHING")
        .bind(email)
        .execute(&mut **tx)
        .await?;
    let account: Account =
        sqlx::query_as("SELECT id, email FROM accounts WHERE email = $1").bind(email).fetch_one(&mut **tx).await?;
    let stopped = firms::stop_returned(tx, key, account.id).await?;
    Ok((account, stopped))
}

/// Checks the newest open sign-in code for `email`, in `tx` (the caller
/// sets its lock timeout). A match signs the person in, creating the
/// account the first time; the answer is [`account_for`]'s.
pub async fn redeem_code(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    key: &[u8; 32],
    email: &str,
    code: &str,
) -> Result<(Account, bool), CodeError> {
    if !take_code(&mut tx, email, Purpose::SignIn, code).await? {
        tx.commit().await?;
        return Err(CodeError::Invalid);
    }
    let account = account_for(&mut tx, key, email).await?;
    tx.commit().await?;
    Ok(account)
}

/// Starts a browser session and returns its cookie value.
pub async fn start_session(db: &PgPool, account_id: Uuid) -> sqlx::Result<String> {
    let token = crypto::new_token("bws_");
    sqlx::query("INSERT INTO web_sessions (account_id, token_hash, expires_at) VALUES ($1, $2, $3)")
        .bind(account_id)
        .bind(crypto::hash(&token))
        .bind(OffsetDateTime::now_utc() + SESSION_TTL)
        .execute(db)
        .await?;
    Ok(token)
}

/// The account of a website session. A banned account has none: a ban
/// ends its sessions, and this refuses any that is left.
pub async fn session_account(db: &PgPool, token: &str) -> sqlx::Result<Option<Account>> {
    sqlx::query_as(
        "SELECT a.id, a.email FROM web_sessions s JOIN accounts a ON a.id = s.account_id
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() AND a.banned_at IS NULL",
    )
    .bind(crypto::hash(token))
    .fetch_optional(db)
    .await
}

/// A browser session's id, age and account, for the copy's fresh
/// sign-in and same-session rules (§13.2): a copy POST is refused when
/// the session signed in more than 10 minutes ago, and a copy code is
/// bound to the session that asked for it.
pub struct SessionDetails {
    pub session_id: Uuid,
    pub created_at: OffsetDateTime,
    pub account: Account,
}

/// The session of a browser cookie, with its age ([`SessionDetails`]).
pub async fn session_details(db: &PgPool, token: &str) -> sqlx::Result<Option<SessionDetails>> {
    let row: Option<(Uuid, OffsetDateTime, Uuid, String)> = sqlx::query_as(
        "SELECT s.id, s.created_at, a.id, a.email FROM web_sessions s JOIN accounts a ON a.id = s.account_id
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() AND a.banned_at IS NULL",
    )
    .bind(crypto::hash(token))
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(session_id, created_at, id, email)| SessionDetails {
        session_id,
        created_at,
        account: Account { id, email },
    }))
}

/// The account of a website session, banned or not: only for deleting the
/// account (`/delete`), which a banned account may do. Every other page
/// asks [`session_account`].
pub async fn deletion_session_account(db: &PgPool, token: &str) -> sqlx::Result<Option<Account>> {
    sqlx::query_as(
        "SELECT a.id, a.email FROM web_sessions s JOIN accounts a ON a.id = s.account_id
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now()",
    )
    .bind(crypto::hash(token))
    .fetch_optional(db)
    .await
}

pub async fn is_banned(db: &PgPool, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT banned_at IS NOT NULL FROM accounts WHERE id = $1").bind(account_id).fetch_one(db).await
}

pub async fn end_session(db: &PgPool, token: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE web_sessions SET revoked_at = now() WHERE token_hash = $1 AND revoked_at IS NULL")
        .bind(crypto::hash(token))
        .execute(db)
        .await?;
    Ok(())
}

/// Ends an account's browser sessions and the sign-ins approved but not yet
/// picked up by an app or agent; with `grants`, also every app and agent
/// grant (which ends their access and refresh tokens). Staff sign an account
/// out everywhere with `grants`; a ban leaves the grants (the API refuses a
/// banned account's calls anyway).
pub(crate) async fn end_sign_ins(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    grants: bool,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE web_sessions SET revoked_at = now() WHERE account_id = $1 AND revoked_at IS NULL")
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
    if grants {
        sqlx::query(
            "UPDATE oauth_grants SET revoked_at = now(), revoke_reason = 'signed_out_everywhere'
             WHERE account_id = $1 AND revoked_at IS NULL",
        )
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("UPDATE device_authorizations SET consumed_at = now() WHERE account_id = $1 AND consumed_at IS NULL")
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE oauth_codes SET used_at = now() WHERE account_id = $1 AND used_at IS NULL")
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The hourly upkeep: deletes sign-in records once nothing needs them.
/// Codes go 30 days after they were made (the limits per address look back
/// an hour and a day), and device, in-app and agent sign-ins and PIN reset
/// requests 30 days after they expired (nothing reads one after that). The
/// days staff were mailed about the apps' codes and the new-device mails'
/// record go after 30.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM email_codes WHERE created_at < now() - make_interval(days => $1)")
        .bind(SIGN_IN_RECORDS_DAYS)
        .execute(db)
        .await?;
    for table in ["device_authorizations", "oauth_codes", "app_sign_ins", "pin_resets"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE expires_at < now() - make_interval(days => $1)"))
            .bind(SIGN_IN_RECORDS_DAYS)
            .execute(db)
            .await?;
    }
    // The TIN check helper's sign-in is over with its token, which lasts 15
    // minutes: the lists of sign-ins say so.
    sqlx::query(
        "UPDATE oauth_grants SET revoked_at = now(), revoke_reason = 'expired'
         WHERE scope = $1 AND revoked_at IS NULL AND created_at < now() - interval '1 hour'",
    )
    .bind(crate::account::oauth::SCOPE_TIN_CHECK)
    .execute(db)
    .await?;
    for table in ["app_sign_in_alerts", "new_device_mails"] {
        sqlx::query(&format!("DELETE FROM {table} WHERE sent_at < now() - make_interval(days => $1)"))
            .bind(SIGN_IN_RECORDS_DAYS)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// The value of cookie `name` in a `Cookie` header map.
pub fn cookie<'a>(headers: &'a http::HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_checks_addresses() {
        assert_eq!(normalize_email("  Juan@Example.PH ").unwrap(), "juan@example.ph");
        assert!(normalize_email("juan").is_err());
        assert!(normalize_email("@example.ph").is_err());
        assert!(normalize_email("juan@example").is_err());
        assert!(normalize_email("ju an@example.ph").is_err());
    }

    #[test]
    fn reads_one_cookie_among_many() {
        let mut headers = http::HeaderMap::new();
        headers.append(http::header::COOKIE, "a=1; buwiz_session=bws_x".parse().unwrap());
        assert_eq!(cookie(&headers, "buwiz_session"), Some("bws_x"));
        assert_eq!(cookie(&headers, "missing"), None);
    }
}
