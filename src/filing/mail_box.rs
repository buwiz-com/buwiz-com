//! Mail: the boxes of the TINs, and who reads the letters in them (D52 to
//! D57, relay-protocol.md §14). [`readable_sql`] alone says whose letters
//! an account reads. Every read of a letter goes through it: the app's
//! calls, here and in [`crate::filing::confirmations_feed`], and the
//! website's Mail page.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::{Json, http};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::account::roles;
use crate::account::tin::{self, Tin};
use crate::base::config::{Config, TinMail};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::{bir_mail, confirmations, gate};

/// The most unread letters named at once (§14.1): past them a letter
/// counts as read.
const UNREAD_MAX: i64 = 1_000;

/// The most letters one call marks as read (§14.4).
const READ_MAX: usize = 100;

/// The branch code of a head office.
const HEAD_OFFICE: &str = "00000";

/// The condition on an account that is a practice account:
/// [`gate::PRACTICE_SQL`], for any alias.
fn practice_sql(account: &str) -> String {
    format!("({account}.fixed_code_hash IS NOT NULL)")
}

/// The condition that Mail is on for an account at all (D47).
fn on_sql(setting: TinMail, account: &str) -> String {
    match setting {
        TinMail::Off => "false".into(),
        TinMail::Test => practice_sql(account),
        TinMail::Staff => format!("({} OR {})", practice_sql(account), roles::is_staff_sql(account, "$2")),
        TinMail::On => "true".into(),
    }
}

/// [`on_sql`], for the letters of one TIN: a practice account reads its
/// test TIN only, whatever else is on it.
fn open_sql(setting: TinMail, account: &str, root: &str) -> String {
    format!(
        "({} AND (NOT {} OR {root} IN ({})))",
        on_sql(setting, account),
        practice_sql(account),
        tin::test_roots_sql()
    )
}

/// The rows whose letters account `$1` reads (D55); `$2` is the list
/// `ADMIN_EMAILS`. Each with the reader's own row of the same TIN and
/// branch (`profile_id`), and since when its letters are new to the reader
/// (`since`, NULL for all of them).
///
/// Its own approved rows, paused or not. And the approved rows of an owner
/// who lets it read them, for as long as the two share the TIN; never a
/// test TIN, and nothing while either account is banned.
fn readable_sql(setting: TinMail) -> String {
    format!(
        "SELECT cl.id AS claim_id, cl.id AS profile_id, 'own' AS access, NULL::timestamptz AS since,
                cl.tin_root, cl.branch_code, cl.registered_name, cl.trade_name
         FROM tin_claims cl JOIN accounts a ON a.id = cl.account_id
         WHERE cl.account_id = $1 AND $2::text[] IS NOT NULL
           AND cl.status = 'approved' AND a.banned_at IS NULL AND {own}
         UNION ALL
         SELECT oc.id, gc.id, 'lent', g.mail_since,
                oc.tin_root, oc.branch_code, gc.registered_name, gc.trade_name
         FROM claim_grants g
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.account_id = $1 AND gc.{live}
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
         JOIN accounts a ON a.id = gc.account_id AND a.banned_at IS NULL
         JOIN accounts o ON o.id = oc.account_id AND o.banned_at IS NULL
         WHERE g.mail_since IS NOT NULL AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND oc.tin_root NOT IN ({test_roots}) AND {reader} AND {owner}",
        own = open_sql(setting, "a", "cl.tin_root"),
        live = gate::LIVE_SQL,
        test_roots = tin::test_roots_sql(),
        reader = open_sql(setting, "a", "oc.tin_root"),
        owner = open_sql(setting, "o", "oc.tin_root"),
    )
}

/// The condition that letter `c` of the readable row `m` is new to the
/// reader `$1`: not opened, and not from before it was lent the box.
const NEW_SQL: &str = "((m.since IS NULL OR c.created_at >= m.since)
     AND NOT EXISTS (SELECT 1 FROM tin_mail_reads r WHERE r.confirmation_id = c.id AND r.account_id = $1))";

/// The box of one TIN: nine digits, and the branches the reader reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailBox {
    pub root: String,
    pub name: String,
    /// By code, never empty.
    pub branches: Vec<Branch>,
}

/// One branch of a box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    /// The reader's own row for it, the `id` in its TIN list.
    pub profile_id: Uuid,
    pub code: String,
    pub name: String,
    /// What the branch is called beside the others of its box.
    pub label: String,
    /// Another account's, whose owner lets the reader read it.
    pub lent: bool,
}

impl MailBox {
    pub fn address(&self) -> String {
        format!("{}@buwiz.com", self.root)
    }

    /// Whether the box takes test letters only (D53).
    pub fn is_test(&self) -> bool {
        tin::is_test_root(&self.root)
    }

    /// Whether every branch in it is lent: a box with one of the reader's
    /// own stands with the reader's own TINs.
    pub fn is_lent(&self) -> bool {
        self.branches.iter().all(|branch| branch.lent)
    }

    fn json(&self) -> Value {
        json!({
            "tin": format!("{}-{}-{}", &self.root[..3], &self.root[3..6], &self.root[6..]),
            "name": self.name,
            "address": self.address(),
            "test": self.is_test(),
            "branches": self.branches.iter().map(|branch| json!({
                "profile_id": branch.profile_id,
                "code": branch.code,
                "name": branch.name,
                "label": branch.label,
                "access": access(branch.lent),
            })).collect::<Vec<_>>(),
        })
    }
}

fn access(lent: bool) -> &'static str {
    if lent { "lent" } else { "own" }
}

/// A readable row, before the rows of one TIN are put together.
#[derive(sqlx::FromRow)]
struct Row {
    profile_id: Uuid,
    lent: bool,
    tin_root: String,
    branch_code: String,
    registered_name: String,
    trade_name: Option<String>,
}

/// The rows as boxes (§14.1): the ones with a branch of the reader's own
/// first, then by name, then by TIN.
fn boxes(mut rows: Vec<Row>) -> Vec<MailBox> {
    rows.sort_by(|a, b| (&a.tin_root, &a.branch_code).cmp(&(&b.tin_root, &b.branch_code)));
    let mut boxes: Vec<MailBox> = rows
        .chunk_by(|a, b| a.tin_root == b.tin_root)
        .map(|rows| {
            // The lowest code is the head office's, when it is here.
            let first = &rows[0];
            let trade = |row: &Row| row.trade_name.as_deref().map(str::trim).unwrap_or_default().to_owned();
            let head_name = Some(first).filter(|row| row.branch_code == HEAD_OFFICE).map(trade);
            let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
            let branches = rows.iter().map(|row| {
                let own_name = trade(row);
                let name = if own_name.is_empty() { row.registered_name.clone() } else { own_name };
                // Branches mostly carry the taxpayer's own name, which
                // tells none of them from the others.
                let shared =
                    same(&name, &first.registered_name) || head_name.as_ref().is_some_and(|head| same(&name, head));
                let label = match row.branch_code.as_str() {
                    HEAD_OFFICE => "Head office".to_owned(),
                    code if shared => format!("Branch {code}"),
                    _ => name.clone(),
                };
                Branch { profile_id: row.profile_id, code: row.branch_code.clone(), name, label, lent: row.lent }
            });
            MailBox { root: first.tin_root.clone(), name: first.registered_name.clone(), branches: branches.collect() }
        })
        .collect();
    boxes.sort_by_cached_key(|mail_box| (mail_box.is_lent(), mail_box.name.to_lowercase(), mail_box.root.clone()));
    boxes
}

/// Everything of an account's Mail but the letters themselves.
#[derive(Debug, Default)]
pub struct Mail {
    /// Whether the account is shown Mail at all (D47).
    pub on: bool,
    pub boxes: Vec<MailBox>,
    /// The letters it has not read, newest first, each with its branch's
    /// `profile_id`; at most [`UNREAD_MAX`].
    pub unread: Vec<(Uuid, Uuid)>,
    pub newest_stored_at: Option<OffsetDateTime>,
}

/// Whether an account is shown Mail at all (D47).
pub async fn is_on(db: impl PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    if config.tin_mail == TinMail::Off {
        return Ok(false);
    }
    let on: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT a.banned_at IS NULL AND $2::text[] IS NOT NULL AND {} FROM accounts a WHERE a.id = $1",
        on_sql(config.tin_mail, "a")
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .fetch_optional(db)
    .await?;
    Ok(on.unwrap_or(false))
}

/// An account's Mail, as of one moment.
pub async fn mail(db: &PgPool, config: &Config, account_id: Uuid) -> sqlx::Result<Mail> {
    if config.tin_mail == TinMail::Off {
        return Ok(Mail::default());
    }
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
    if !is_on(&mut *tx, config, account_id).await? {
        return Ok(Mail::default());
    }
    let readable = readable_sql(config.tin_mail);
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT m.profile_id, m.access = 'lent' AS lent, m.tin_root, m.branch_code, m.registered_name, m.trade_name
         FROM ({readable}) m"
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .fetch_all(&mut *tx)
    .await?;
    let unread = sqlx::query_as(&format!(
        "SELECT c.id, m.profile_id FROM ({readable}) m JOIN tin_confirmations c ON c.claim_id = m.claim_id
         WHERE {} AND {NEW_SQL}
         ORDER BY c.created_at DESC, c.id DESC LIMIT {UNREAD_MAX}",
        confirmations::RETENTION_SQL
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .fetch_all(&mut *tx)
    .await?;
    let newest_stored_at = sqlx::query_scalar(&format!(
        "SELECT max(c.created_at) FROM ({readable}) m JOIN tin_confirmations c ON c.claim_id = m.claim_id
         WHERE {}",
        confirmations::RETENTION_SQL
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .fetch_one(&mut *tx)
    .await?;
    Ok(Mail { on: true, boxes: boxes(rows), unread, newest_stored_at })
}

/// A letter as one reader sees it.
#[derive(Clone, sqlx::FromRow)]
pub struct Letter {
    pub id: Uuid,
    pub profile_id: Uuid,
    pub lent: bool,
    tin_root: String,
    branch_code: String,
    pub file_name: String,
    pub form_type: Option<String>,
    pub period: Option<String>,
    pub bir_received_at: Option<OffsetDateTime>,
    pub received_at: OffsetDateTime,
    pub created_at: OffsetDateTime,
    pub size_bytes: i32,
    ticket_jti: Option<Uuid>,
    ticket_account: Option<Uuid>,
    pub test: bool,
    pub is_new: bool,
}

impl Letter {
    /// The TIN the letter is for: the file name's own, which says another
    /// branch when that branch is on no account and the letter went to the
    /// head office (D54). Else its row's, also when the letter had more than
    /// one file name and none was taken (D44).
    pub fn tin(&self) -> Tin {
        self.form_type
            .as_ref()
            .and_then(|_| bir_mail::read_file_name(&self.file_name))
            .map(|name| name.tin)
            .filter(|tin| tin.root() == self.tin_root)
            .unwrap_or_else(|| {
                Tin::parse_any(&self.tin_root, &self.branch_code).expect("stored TINs have the shape of one")
            })
    }

    /// The time the letter goes by: the BIR's own, else when it came.
    pub fn at(&self) -> OffsetDateTime {
        self.bir_received_at.unwrap_or(self.received_at)
    }

    /// The item in the feed's shape (§12.1). `ticket` is there only when
    /// the ticket was issued to the reader. `sent_through_share` tells the
    /// TIN's owner that an account the owner lets file sent the return
    /// (D48); who else files for a TIN is nothing for a reader of a lent
    /// box.
    pub fn json(&self, reader: Uuid) -> Value {
        let own_ticket = self.ticket_jti.filter(|_| self.ticket_account == Some(reader));
        json!({
            "id": self.id,
            "profile_id": self.profile_id,
            "tin": self.tin().to_string(),
            "file_name": self.file_name,
            "form_type": self.form_type,
            "period": self.period,
            "bir_received_at": self.bir_received_at.map(OffsetDateTime::unix_timestamp),
            "received_at": self.received_at.unix_timestamp(),
            "stored_at": self.created_at.unix_timestamp(),
            "size_bytes": self.size_bytes,
            "ticket": own_ticket,
            "sent_through_share": self.ticket_jti.is_some() && own_ticket.is_none() && !self.lent,
        })
    }

    /// [`Letter::json`] with what Mail adds (§14.2).
    pub fn mail_json(&self, reader: Uuid) -> Value {
        let mut item = self.json(reader);
        item["access"] = json!(access(self.lent));
        item["test"] = json!(self.test);
        item["new"] = json!(self.is_new);
        item
    }
}

/// Which way letters go by time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// By when the server stored them: nothing slips in behind a page that
    /// was read.
    Stored,
    /// By [`Letter::at`], as people read them.
    Received,
}

impl Order {
    fn sql(self) -> &'static str {
        match self {
            Self::Stored => "c.created_at",
            Self::Received => "coalesce(c.bir_received_at, c.received_at)",
        }
    }

    /// Where `letter` stands in this order, for the page after it.
    pub fn place(self, letter: &Letter) -> (OffsetDateTime, Uuid) {
        match self {
            Self::Stored => (letter.created_at, letter.id),
            Self::Received => (letter.at(), letter.id),
        }
    }
}

/// Which of the readable letters a page shows, newest first.
#[derive(Clone, Debug)]
pub struct Page {
    /// The branches, by the reader's rows; none for every one.
    pub profiles: Option<Vec<Uuid>>,
    /// Only the BIR's letters to the reader's own rows, as an app from
    /// before Mail knows them.
    pub own_only: bool,
    pub order: Order,
    /// Letters after this place.
    pub after: Option<(OffsetDateTime, Uuid)>,
    pub limit: i64,
}

const LETTER_COLUMNS: &str = "c.id, m.profile_id, m.access = 'lent' AS lent, m.tin_root, m.branch_code,
     c.file_name, c.form_type, c.period, c.bir_received_at, c.received_at, c.created_at, c.size_bytes,
     c.ticket_jti, t.account_id AS ticket_account, c.test";

/// The letters of `page` that the account reads.
pub async fn letters(db: &PgPool, config: &Config, account_id: Uuid, page: &Page) -> sqlx::Result<Vec<Letter>> {
    if config.tin_mail == TinMail::Off {
        return Ok(Vec::new());
    }
    let (after_at, after_id) = page.after.unzip();
    sqlx::query_as(&format!(
        "SELECT {LETTER_COLUMNS}, {NEW_SQL} AS is_new
         FROM ({readable}) m
         JOIN tin_confirmations c ON c.claim_id = m.claim_id
         LEFT JOIN tickets t ON t.jti = c.ticket_jti
         WHERE {retention}
           AND ($3::uuid[] IS NULL OR m.profile_id = ANY($3))
           AND (NOT $4 OR (m.access = 'own' AND NOT c.test))
           AND ($5::timestamptz IS NULL OR ({by}, c.id) < ($5, $6))
         ORDER BY {by} DESC, c.id DESC LIMIT $7",
        readable = readable_sql(config.tin_mail),
        retention = confirmations::RETENTION_SQL,
        by = page.order.sql(),
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .bind(page.profiles.as_deref())
    .bind(page.own_only)
    .bind(after_at)
    .bind(after_id)
    .bind(page.limit)
    .fetch_all(db)
    .await
}

/// One letter the account reads, or none: another's reads as one that is
/// not there.
pub async fn letter(db: &PgPool, config: &Config, account_id: Uuid, id: Uuid) -> sqlx::Result<Option<Letter>> {
    if config.tin_mail == TinMail::Off {
        return Ok(None);
    }
    sqlx::query_as(&format!(
        "SELECT {LETTER_COLUMNS}, {NEW_SQL} AS is_new
         FROM ({}) m
         JOIN tin_confirmations c ON c.claim_id = m.claim_id
         LEFT JOIN tickets t ON t.jti = c.ticket_jti
         WHERE {} AND c.id = $3",
        readable_sql(config.tin_mail),
        confirmations::RETENTION_SQL
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .bind(id)
    .fetch_optional(db)
    .await
}

/// The mail of a letter the account reads, unsealed, or none.
pub async fn original(db: &PgPool, config: &Config, account_id: Uuid, id: Uuid) -> anyhow::Result<Option<Vec<u8>>> {
    if config.tin_mail == TinMail::Off {
        return Ok(None);
    }
    let sealed: Option<(Uuid, Vec<u8>, Vec<u8>)> = sqlx::query_as(&format!(
        "SELECT c.claim_id, c.raw_nonce, c.raw_ciphertext
         FROM ({}) m JOIN tin_confirmations c ON c.claim_id = m.claim_id
         WHERE {} AND c.id = $3",
        readable_sql(config.tin_mail),
        confirmations::RETENTION_SQL
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .bind(id)
    .fetch_optional(db)
    .await?;
    sealed
        .map(|(claim_id, nonce, ciphertext)| {
            crypto::open(&config.document_key, &confirmations::context(id, claim_id), &nonce, &ciphertext)
        })
        .transpose()
}

/// A return the reader sent with the TIN's own address and has no letter
/// for: "No letter yet".
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Waiting {
    pub profile_id: Uuid,
    pub form_type: String,
    pub period: String,
    pub sent_at: OffsetDateTime,
}

/// The reader's own returns of the last 30 days that wait for the BIR's
/// letter, newest first. One that came for the same branch, form and period
/// since the return went out ends the wait, whether or not it names the
/// return. The head office's row also holds letters for branches that are on
/// no account (D54), so the letter's own file name says its branch, in three
/// digits or in five.
pub async fn waiting(db: &PgPool, config: &Config, account_id: Uuid) -> sqlx::Result<Vec<Waiting>> {
    if config.tin_mail == TinMail::Off {
        return Ok(Vec::new());
    }
    sqlx::query_as(&format!(
        "SELECT m.profile_id, s.form_type, s.period, s.sent_at
         FROM ({}) m JOIN submissions s ON s.claim_id = m.profile_id AND s.account_id = $1
         WHERE s.status = 'sent' AND s.sent_at > now() - interval '30 days'
           AND s.filename LIKE '%#' || m.tin_root || '@buwiz.com#.xml'
           AND NOT EXISTS (SELECT 1 FROM tin_confirmations c
                           WHERE c.claim_id = m.claim_id AND c.form_type = s.form_type AND c.period = s.period
                             AND (starts_with(c.file_name, m.tin_root || m.branch_code || '-')
                                  OR '00' || substr(c.file_name, 10, 4) = m.branch_code || '-')
                             AND c.received_at >= s.sending_since)
         ORDER BY s.sent_at DESC, s.id",
        readable_sql(config.tin_mail)
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .fetch_all(db)
    .await
}

/// What a sealed search is bound to: it opens for the account that typed it.
fn search_context(account_id: Uuid) -> Vec<u8> {
    format!("mail-search:{account_id}").into_bytes()
}

/// What a person typed in a search of Mail, 100 characters at most, as a
/// page's address carries it: sealed, since it can be a TIN. `None` for
/// nothing typed.
pub fn seal_search(config: &Config, account_id: Uuid, typed: &str) -> anyhow::Result<Option<String>> {
    let typed: String = typed.trim().chars().take(100).collect();
    if typed.is_empty() {
        return Ok(None);
    }
    let (nonce, words) = crypto::seal(&config.document_key, &search_context(account_id), typed.as_bytes())?;
    Ok(Some(URL_SAFE_NO_PAD.encode([nonce, words].concat())))
}

/// What [`seal_search`] sealed for this account; anything else is no search.
pub fn open_search(config: &Config, account_id: Uuid, sealed: &str) -> Option<String> {
    let sealed = URL_SAFE_NO_PAD.decode(sealed).ok()?;
    let (nonce, words) = sealed.split_at_checked(12)?;
    let words = crypto::open(&config.document_key, &search_context(account_id), nonce, words).ok()?;
    String::from_utf8(words).ok()
}

/// Marks letters as read by this account (D56). One it does not read, or
/// has marked before, is passed over.
pub async fn mark_read(db: &PgPool, config: &Config, account_id: Uuid, ids: &[Uuid]) -> sqlx::Result<()> {
    if config.tin_mail == TinMail::Off || ids.is_empty() {
        return Ok(());
    }
    // Each letter is held while its mark goes in, so the hourly upkeep
    // cannot take it away in between; in one order, so two calls with the
    // same letters never wait for each other.
    sqlx::query(&format!(
        "INSERT INTO tin_mail_reads (confirmation_id, account_id)
         SELECT c.id, $1 FROM ({}) m JOIN tin_confirmations c ON c.claim_id = m.claim_id
         WHERE {} AND c.id = ANY($3)
         ORDER BY c.id FOR KEY SHARE OF c
         ON CONFLICT DO NOTHING",
        readable_sql(config.tin_mail),
        confirmations::RETENTION_SQL
    ))
    .bind(account_id)
    .bind(&config.admin_emails)
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------
// The app's calls (§14)

/// Every answer about letters is `no-store`.
pub(crate) fn no_store_json(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

/// One sign-in's calls about its boxes, 60 in 10 minutes (§14.5).
fn check_limit(state: &AppState, bearer: &Bearer) -> Result<(), ApiError> {
    state.profile_limits.mail.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)
}

/// `GET /api/mail/boxes` (§14.1).
pub async fn list(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let mail = mail(&state.db, &state.config, bearer.account.id).await?;
    Ok(no_store_json(json!({
        "on": mail.on,
        "boxes": mail.boxes.iter().map(MailBox::json).collect::<Vec<_>>(),
        "unread": mail.unread.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "newest_stored_at": mail.newest_stored_at.map(OffsetDateTime::unix_timestamp),
    })))
}

#[derive(Deserialize)]
struct ReadBody {
    ids: Vec<Uuid>,
}

/// `POST /api/mail/read` (§14.4): `204`, whatever became of each id.
pub async fn read(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    check_limit(&state, &bearer)?;
    let body: ReadBody = serde_json::from_slice(&body)
        .ok()
        .filter(|body: &ReadBody| (1..=READ_MAX).contains(&body.ids.len()))
        .ok_or(ApiError::bad_request("bad_request", "Send a JSON object with ids: 1 to 100 letters."))?;
    mark_read(&state.db, &state.config, bearer.account.id, &body.ids).await?;
    Ok((StatusCode::NO_CONTENT, [(http::header::CACHE_CONTROL, "no-store")]).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(root: &str, code: &str, registered: &str, trade: Option<&str>, lent: bool) -> Row {
        Row {
            profile_id: Uuid::new_v4(),
            lent,
            tin_root: root.into(),
            branch_code: code.into(),
            registered_name: registered.into(),
            trade_name: trade.map(str::to_owned),
        }
    }

    #[test]
    fn a_box_is_named_after_its_head_office_and_each_branch_after_itself() {
        let found = boxes(vec![
            row("000123453", "00007", "Santos Bakery", None, false),
            row("000123453", "00003", "Santos Bakery", Some("Santos Bakery Cebu"), false),
            row("000123453", "00000", "Santos Bakery", Some("  "), false),
            row("000123453", "00009", "Santos Bakery", Some("SANTOS BAKERY"), false),
        ]);
        let [santos] = found.as_slice() else { panic!("{found:?}") };
        assert_eq!((santos.name.as_str(), santos.address().as_str()), ("Santos Bakery", "000123453@buwiz.com"));
        let labels: Vec<_> =
            santos.branches.iter().map(|branch| (branch.code.as_str(), branch.label.as_str())).collect();
        assert_eq!(
            labels,
            [
                ("00000", "Head office"),
                ("00003", "Santos Bakery Cebu"),
                ("00007", "Branch 00007"),
                ("00009", "Branch 00009")
            ]
        );
        // Without the head office, the first branch names the box, and a
        // branch with a name of its own still goes by it.
        let found = boxes(vec![
            row("000222111", "00005", "Reyes Hardware", None, true),
            row("000222111", "00002", "Reyes Hardware", Some("Reyes North"), true),
        ]);
        assert_eq!(found[0].name, "Reyes Hardware");
        assert_eq!(found[0].branches[0].label, "Reyes North");
        assert_eq!(found[0].branches[1].label, "Branch 00005");
    }

    #[test]
    fn boxes_go_own_first_then_by_name_then_by_tin() {
        let found = boxes(vec![
            row("000333333", "00000", "Aling Nena", None, true),
            row("000444444", "00000", "zamora store", None, false),
            row("000222222", "00000", "Bautista", None, false),
            row("000111111", "00000", "Bautista", None, false),
            // One own branch among lent ones: the reader's own TIN.
            row("000555555", "00000", "Cruz", None, false),
            row("000555555", "00001", "Cruz", None, true),
        ]);
        let order: Vec<_> = found.iter().map(|mail_box| (mail_box.root.as_str(), mail_box.is_lent())).collect();
        assert_eq!(
            order,
            [
                ("000111111", false),
                ("000222222", false),
                ("000555555", false),
                ("000444444", false),
                ("000333333", true)
            ]
        );
    }

    #[test]
    fn who_mail_is_on_for() {
        assert_eq!(practice_sql("a"), format!("({})", gate::PRACTICE_SQL));
        assert_eq!(on_sql(TinMail::Off, "a"), "false");
        assert_eq!(on_sql(TinMail::On, "a"), "true");
        // Whatever the setting, a practice account reads test TINs alone.
        let only_tests = "(NOT (a.fixed_code_hash IS NOT NULL) OR cl.tin_root IN ('000000000', '111111114'))";
        for setting in [TinMail::Test, TinMail::Staff, TinMail::On] {
            let open = open_sql(setting, "a", "cl.tin_root");
            assert!(open.contains(only_tests), "{open}");
        }
    }
}
