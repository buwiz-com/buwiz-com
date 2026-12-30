//! Sharing a TIN (docs/relay-protocol.md, section 10): the owner of a
//! verified TIN lets other Buwiz accounts view it or file for it, and an
//! account whose TIN is owned by someone else asks to file.
//!
//! Two ways to a grant, both ending in the same row joining the owner's
//! approved row to the other account's own row (`claim_grants`, D30): Ask
//! to file (`claim_access_requests`, D28), answered by the owner; or the
//! owner's invite of an email address (`claim_invites`, D27), accepted by
//! the invitee in the app. A grant is per row, as ownership is; it ends
//! when the owner revokes it, the grantee leaves, or either row ends. It
//! gives nothing of the TIN's letters until the owner says so ([`set_mail`]).
//!
//! Sends go through the sender's own row (D31): the gate asks
//! [`grant_standing`] when a claim of its own cannot send, so the ticket,
//! the return and the relay never carry the owner's claim id, and either
//! side can delete its account at any time. Every step is in `grant_audit`
//! (D34): no foreign keys, account and row ids only, never an email.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Bytes};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::access::{self, Access, Wish};
use crate::account::accounts::normalize_email;
use crate::account::oauth::Bearer;
use crate::account::profile_details;
use crate::account::profile_forms::{self, Listed};
use crate::account::roles;
use crate::account::tin::{self, Tin};
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::returns;
use crate::filing::{gate, mail_box};
use crate::sender::identity::ReturnKey;
use crate::uptime::keys::{RateLimiter, hmac_sha256};

// ---------------------------------------------------------------------
// Constants

/// How long an open ask to file works before it reads expired.
pub const REQUEST_TTL: Duration = Duration::days(30);
/// How long an open invite works before it reads expired.
pub const INVITE_TTL: Duration = Duration::days(14);
/// How long a row waits after a decline before it may ask again.
pub const REASK_WAIT: Duration = Duration::days(7);
/// The open asks one owner row answers at most (D14).
pub const MAX_OPEN_REQUESTS_PER_OWNER_ROW: i64 = 50;
/// The open asks one account makes at most (D28).
pub const MAX_OPEN_REQUESTS_PER_ACCOUNT: i64 = 20;
/// The live grants one row holds at most (D14).
pub const MAX_LIVE_GRANTS_PER_ROW: i64 = 20;
/// The open invites one owner row holds at most (D14).
pub const MAX_OPEN_INVITES_PER_ROW: i64 = 20;
/// The invites one owner account makes a day at most (D27).
pub const MAX_INVITES_PER_OWNER_DAY: i64 = 30;

const REQUESTS_PER_SIGN_IN: u32 = 5;
const INVITES_PER_SIGN_IN: u32 = 10;
const WINDOW: Duration = Duration::hours(1);

/// The limits on `POST …/access-request` and `POST …/invites`, per
/// sign-in, kept in memory as the TIN list's are (D17).
pub struct RequestLimits {
    pub asks: RateLimiter<Uuid>,
    pub invites: RateLimiter<Uuid>,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self {
            asks: RateLimiter::new(REQUESTS_PER_SIGN_IN, WINDOW),
            invites: RateLimiter::new(INVITES_PER_SIGN_IN, WINDOW),
        }
    }
}

/// The refusal of a practice account on every sharing write (D7).
pub const PRACTICE_SHARING_MESSAGE: &str =
    "This is a practice account: Buwiz never reviews or shares for a practice account.";
/// `403 tin_view_only`: a view grant prepares but never sends (D31).
pub const VIEW_ONLY_MESSAGE: &str = "You can view this TIN, but the owner did not allow filing for it.";
/// `403 tin_share_ended`: the share is gone — revoked, left, or a row
/// ended (D31).
pub const SHARE_ENDED_MESSAGE: &str = "Sharing of this TIN with your account has ended.";

// ---------------------------------------------------------------------
// Email hashing for invites (D27): never the address, never a bare hash.

/// The HMAC key for invite addresses, derived from the document key so a
/// bare SHA-256 of an address never matches.
pub fn invite_key(document_key: &[u8; 32]) -> [u8; 32] {
    let mut input = b"buwiz-claim-invites/".to_vec();
    input.extend_from_slice(document_key);
    crate::base::crypto::sha256(&input).try_into().expect("sha256 is 32 bytes")
}

/// HMAC-SHA-256 of the normalised address under [`invite_key`].
pub fn hash_email(invite_key: &[u8; 32], normalized_email: &str) -> Vec<u8> {
    hmac_sha256(invite_key, normalized_email.as_bytes()).to_vec()
}

/// The `r***@example.com` the owner's list shows: first letter of the
/// local part, then the domain. Never more of the address.
pub fn email_hint(normalized_email: &str) -> String {
    let Some((local, domain)) = normalized_email.split_once('@') else {
        return "***".to_owned();
    };
    let first = local.chars().next().unwrap_or('*');
    format!("{first}***@{domain}")
}

/// Whatever ends a row writes `ended` for every live grant on it, in the
/// same transaction (D34): a grant ends when either of its rows does. The
/// line is written only where the other row still lives — if it ended
/// first, that end was the grant's.
pub async fn audit_grants_ended(conn: &mut sqlx::PgConnection, claim_id: Uuid) -> sqlx::Result<()> {
    let rows: Vec<(Uuid, Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(&format!(
        "SELECT g.id, g.owner_claim_id, g.grantee_claim_id, oc.account_id, gc.account_id
         FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE (g.owner_claim_id = $1 OR g.grantee_claim_id = $1)
           AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND (CASE WHEN g.owner_claim_id = $1 THEN gc.status ELSE oc.status END) IN ({live})",
        live = gate::LIVE_STATUSES.map(|s| format!("'{s}'")).join(", ")
    ))
    .bind(claim_id)
    .fetch_all(&mut *conn)
    .await?;
    for (grant_id, owner_claim_id, grantee_claim_id, owner_account_id, grantee_account_id) in rows {
        audit(
            &mut *conn,
            "ended",
            Audit {
                owner_account_id: Some(owner_account_id),
                grantee_account_id: Some(grantee_account_id),
                owner_claim_id: Some(owner_claim_id),
                grantee_claim_id: Some(grantee_claim_id),
                grant_id: Some(grant_id),
                ..Audit::default()
            },
        )
        .await?;
    }
    // An open ask on the row ends with it, audited `ask_expired` like
    // the lazy 30-day expiry: it never reads open on an ended row.
    let asks: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_access_requests SET state = 'expired', answered_at = now()
         WHERE state = 'open' AND (claim_id = $1 OR owner_claim_id = $1) RETURNING id, claim_id, owner_claim_id",
    )
    .bind(claim_id)
    .fetch_all(&mut *conn)
    .await?;
    for (request_id, ask_claim_id, owner_claim_id) in asks {
        audit_ask_expired(&mut *conn, request_id, ask_claim_id, owner_claim_id).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Audit (D34): ids only, no foreign keys, never an email.

/// One line in `grant_audit`. Every column but `action` may be empty:
/// what a step knows is what it writes.
#[derive(Default)]
pub struct Audit {
    pub owner_account_id: Option<Uuid>,
    pub grantee_account_id: Option<Uuid>,
    pub owner_claim_id: Option<Uuid>,
    pub grantee_claim_id: Option<Uuid>,
    pub grant_id: Option<Uuid>,
    pub request_id: Option<Uuid>,
    pub invite_id: Option<Uuid>,
    pub submission_id: Option<Uuid>,
    pub ticket_jti: Option<Uuid>,
    pub detail: String,
}

/// Writes one `grant_audit` line.
pub async fn audit(db: impl sqlx::PgExecutor<'_>, action: &str, line: Audit) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO grant_audit (action, owner_account_id, grantee_account_id, owner_claim_id, grantee_claim_id,
                                  grant_id, request_id, invite_id, submission_id, ticket_jti, detail)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(action)
    .bind(line.owner_account_id)
    .bind(line.grantee_account_id)
    .bind(line.owner_claim_id)
    .bind(line.grantee_claim_id)
    .bind(line.grant_id)
    .bind(line.request_id)
    .bind(line.invite_id)
    .bind(line.submission_id)
    .bind(line.ticket_jti)
    .bind(line.detail)
    .execute(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------
// The grant queries the gate and the send paths share.

/// A grant row joined to both claims, as the gate reads it.
#[derive(sqlx::FromRow)]
pub struct GrantRow {
    pub id: Uuid,
    pub role: String,
    pub owner_claim_id: Uuid,
    pub grantee_claim_id: Uuid,
    pub revoked_at: Option<OffsetDateTime>,
    pub left_at: Option<OffsetDateTime>,
    pub owner_status: String,
    pub owner_paused: bool,
    pub grantee_status: String,
    pub created_at: OffsetDateTime,
    /// While the owner's account is banned the share does nothing (D30):
    /// read when used, so lifting the ban brings it back.
    pub owner_banned: bool,
    /// Whether the owner shares the tax profile too.
    pub profile: bool,
}

const GRANT_COLUMNS: &str = "g.id, g.role, g.owner_claim_id, g.grantee_claim_id, g.revoked_at, g.left_at,
     oc.status AS owner_status, oc.paused_at IS NOT NULL AS owner_paused,
     gc.status AS grantee_status, g.created_at,
     (SELECT oa.banned_at IS NOT NULL FROM accounts oa WHERE oa.id = oc.account_id) AS owner_banned, g.profile";

/// Whether this grant row still works on the rows it joins: not revoked,
/// not left, and both rows live (an ended row ends the grant, D30).
pub fn grant_live(row: &GrantRow) -> bool {
    row.revoked_at.is_none()
        && row.left_at.is_none()
        && gate::is_live(&row.owner_status)
        && gate::is_live(&row.grantee_status)
}

/// The grants joining any row of this account for `tin` as the grantee,
/// live or ended, newest first. The gate asks this when the account's own
/// row cannot send, or is gone: a share that ended reads `tin_share_ended`
/// (D31) rather than `tin_not_active`.
pub async fn grants_for_tin(db: &PgPool, account_id: Uuid, tin: &Tin) -> sqlx::Result<Vec<GrantRow>> {
    sqlx::query_as(&format!(
        "SELECT {GRANT_COLUMNS} FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE gc.account_id = $1 AND gc.tin_root = $2 AND gc.branch_code = $3
         ORDER BY g.created_at DESC"
    ))
    .bind(account_id)
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_all(db)
    .await
}

/// As [`grants_for_tin`], for the claim a ticket or a return was made
/// for: the grants joining that one row.
pub async fn grants_for_claim(
    db: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    claim_id: Uuid,
) -> sqlx::Result<Vec<GrantRow>> {
    sqlx::query_as(&format!(
        "SELECT {GRANT_COLUMNS} FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE gc.account_id = $1 AND gc.id = $2
         ORDER BY g.created_at DESC"
    ))
    .bind(account_id)
    .bind(claim_id)
    .fetch_all(db)
    .await
}

/// As [`grants_for_claim`], locking the grant rows `FOR SHARE`: the
/// spend-time re-validation of a ticket reads them inside the spend's own
/// transaction, so a concurrent revoke or role change waits for the spend
/// rather than slipping between the check and the write.
pub async fn grants_for_claim_for_share(
    db: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    claim_id: Uuid,
) -> sqlx::Result<Vec<GrantRow>> {
    sqlx::query_as(&format!(
        "SELECT {GRANT_COLUMNS} FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE gc.account_id = $1 AND gc.id = $2
         ORDER BY g.created_at DESC
         FOR SHARE OF g"
    ))
    .bind(account_id)
    .bind(claim_id)
    .fetch_all(db)
    .await
}

/// Where the TIN stands for this account through sharing alone, given its
/// grants: a live `file` grant on an approved, unpaused owner row sends
/// (through the grantee's own row, D31); the owner's pause reads
/// [`gate::Standing::Paused`]; a live `view` grant refuses
/// [`gate::Standing::ViewOnly`]; any grant with none live reads
/// [`gate::Standing::ShareEnded`]. `None` when no grant ever joined.
pub fn grant_standing(grants: &[GrantRow], grantee_claim_id: Uuid) -> Option<gate::Standing> {
    // A banned owner's share does nothing while the ban lasts (D30): not
    // sendable, but not ended either — lifting the ban brings it back.
    let usable: Vec<&GrantRow> = grants.iter().filter(|row| !row.owner_banned).collect();
    if usable.len() != grants.len() && usable.is_empty() {
        return None;
    }
    let live: Vec<&GrantRow> = usable.iter().copied().filter(|row| grant_live(row)).collect();
    for row in &live {
        if row.owner_status != "approved" {
            continue;
        }
        if row.owner_paused {
            return Some(gate::Standing::Paused);
        }
        if row.role == "view" {
            return Some(gate::Standing::ViewOnly);
        }
        return Some(gate::Standing::Sendable { claim_id: grantee_claim_id });
    }
    if usable.is_empty() { None } else { Some(gate::Standing::ShareEnded) }
}

/// The live grant joining this row, if one works for sending: role
/// `file`, owner row approved and unpaused. The ticket and v1 return
/// paths audit their send under it (D34).
pub async fn live_file_grant(db: impl sqlx::PgExecutor<'_>, claim_id: Uuid) -> sqlx::Result<Option<GrantRow>> {
    let rows: Vec<GrantRow> = sqlx::query_as(&format!(
        "SELECT {GRANT_COLUMNS} FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE g.grantee_claim_id = $1 AND g.role = 'file' AND g.revoked_at IS NULL AND g.left_at IS NULL
         ORDER BY g.created_at DESC"
    ))
    .bind(claim_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().find(|row| grant_live(row) && row.owner_status == "approved" && !row.owner_paused))
}

/// The EXISTS half of the grant-aware sendable condition, on a claim
/// aliased `c` (D31): a live `file` grant joining `c` to an approved,
/// unpaused owner row, which allows the form of the submission `s`. The
/// relay's lock adds it to [`gate::SENDABLE_SQL`].
pub fn grant_sendable_sql() -> String {
    format!(
        "EXISTS (
    SELECT 1 FROM claim_grants g
    JOIN tin_claims ogc ON ogc.id = g.owner_claim_id
    WHERE g.grantee_claim_id = c.id AND g.role = 'file'
      AND g.revoked_at IS NULL AND g.left_at IS NULL
      AND ogc.status = 'approved' AND ogc.paused_at IS NULL
      AND EXISTS (SELECT 1 FROM accounts oa WHERE oa.id = ogc.account_id AND oa.banned_at IS NULL)
      AND c.status IN ('unverified', 'pending', 'needs_fix', 'approved')
      AND {})",
        access::may_file_sql(&access::family_sql("s.form_type"))
    )
}
// The grantee row's own paused_at is never in this condition because it
// cannot be set: staff pause only `approved` rows (claims::pause), and a
// grant's grantee row is never approved — the owner holds the TIN's one
// approved row (`tin_claims_one_owner`).

// ---------------------------------------------------------------------
// Shared checks

/// The practice refusal of a sharing write (D7), with its own sentence.
pub(crate) async fn practice_check(db: &PgPool, account_id: Uuid) -> Result<(), ApiError> {
    let practice: Option<bool> =
        sqlx::query_scalar(&format!("SELECT {} FROM accounts a WHERE a.id = $1", gate::PRACTICE_SQL))
            .bind(account_id)
            .fetch_optional(db)
            .await?;
    if practice == Some(true) {
        return Err(ApiError::Refused {
            status: StatusCode::FORBIDDEN,
            code: "account_practice",
            message: PRACTICE_SHARING_MESSAGE.to_owned(),
        });
    }
    Ok(())
}

/// The caller's own row `id`, or the `404` every foreign id answers (D9).
pub(crate) async fn own_row(db: &PgPool, account_id: Uuid, claim_id: Uuid) -> Result<OwnRow, ApiError> {
    let row: Option<OwnRow> = sqlx::query_as(
        "SELECT id, tin_root, branch_code, kind, registered_name, trade_name, status, paused_at IS NOT NULL AS paused
         FROM tin_claims WHERE id = $1 AND account_id = $2",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    row.ok_or_else(ApiError::not_found)
}

#[derive(sqlx::FromRow)]
pub struct OwnRow {
    pub id: Uuid,
    pub tin_root: String,
    pub branch_code: String,
    pub kind: String,
    pub registered_name: String,
    pub trade_name: Option<String>,
    pub status: String,
    pub paused: bool,
}

impl OwnRow {
    fn tin(&self) -> Tin {
        Tin::parse_any(&self.tin_root, &self.branch_code).expect("stored TINs have the shape of one")
    }
}

/// `400 test_tin` for a test TIN: sharing is not for one (D8).
pub(crate) fn test_tin_check(row: &OwnRow) -> Result<(), ApiError> {
    if row.tin().is_test() {
        return Err(ApiError::bad_request("test_tin", "Test TINs are not shared."));
    }
    Ok(())
}

fn parse_role(raw: &str) -> Result<&'static str, ApiError> {
    match raw {
        "view" => Ok("view"),
        "file" => Ok("file"),
        _ => Err(ApiError::bad_request("bad_request", "role is view or file.")),
    }
}

/// `429 rate_limited` with `Retry-After` of one day: the full owner row
/// never tells the asker that others asked (D28).
fn owner_queue_refusal() -> ApiError {
    ApiError::rate_limited(Duration::days(1))
}

fn unix(time: OffsetDateTime) -> i64 {
    time.unix_timestamp()
}

fn unix_opt(time: Option<OffsetDateTime>) -> Value {
    time.map(unix).map(Value::from).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------
// Ask to file (D28)

/// `POST /api/tax-profiles/{id}/access-request`: the caller asks to file
/// for the TIN of its own live, not-approved row `id`, which another
/// account holds approved: the forms its body names, or without one the whole
/// TIN. While a share by form lives, it asks for more. One open request per
/// row; after a decline the row waits 7 days, and with a live share what was
/// refused does. `201 {"request": …}`.
pub async fn ask(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.request_limits.asks.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    practice_check(&state.db, bearer.account.id).await?;
    let wish: Wish = if body.is_empty() {
        Wish::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with forms, profile or managed."))?
    };
    let mut wanted = wish.access("nothing_asked")?;
    if wanted.is_some() {
        access::check_offered(&state, bearer.account.id).await?;
    }
    let row = own_row(&state.db, bearer.account.id, claim_id).await?;
    if !gate::is_live(&row.status) {
        return Err(ApiError::not_found());
    }
    if row.status == "approved" {
        // Nothing to ask for: the row is the account's own active TIN.
        return Err(ApiError::not_found_msg("tin_not_owned_elsewhere", "No other account holds this TIN verified."));
    }
    test_tin_check(&row)?;
    let tin = row.tin();

    let mut tx = state.db.begin().await?;
    // Lazily expire open asks past 30 days, so their row may ask again.
    expire_requests(&mut tx).await?;

    // The owner's approved row of the same TIN and branch, another account's.
    let owner: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, account_id FROM tin_claims
         WHERE tin_root = $1 AND branch_code = $2 AND status = 'approved' AND account_id <> $3",
    )
    .bind(tin.root())
    .bind(tin.branch())
    .bind(bearer.account.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((owner_claim_id, owner_account_id)) = owner else {
        return Err(ApiError::not_found_msg("tin_not_owned_elsewhere", "No other account holds this TIN verified."));
    };

    // A live grant already joining these rows: only more than it allows is
    // left to ask, and of a share of the whole TIN only the managed one.
    let shared: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM claim_grants WHERE owner_claim_id = $1 AND grantee_claim_id = $2
         AND revoked_at IS NULL AND left_at IS NULL",
    )
    .bind(owner_claim_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(grant_id) = shared {
        let has = access::of_grants(&mut *tx, &[grant_id]).await?.remove(&grant_id);
        let more = match (&has, &wanted) {
            (Some(has), Some(asked)) if !has.is_legacy() || *asked == Access::Managed => asked.beyond(has),
            _ => return Err(ApiError::conflict("share_exists", "This TIN is already shared with your account.")),
        };
        if more.is_none() {
            return Err(ApiError::conflict("already_allowed", "The owner already allows all of this."));
        }
        wanted = more;
    }

    // One open request per row; a decline asks again only after 7 days.
    let open: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE claim_id = $1 AND state = 'open'")
            .bind(claim_id)
            .fetch_optional(&mut *tx)
            .await?;
    if open.is_some() {
        return Err(ApiError::conflict("request_already_open", "A request to file for this TIN is already open."));
    }
    // While a share lives, what was refused waits, not the rest. An invite
    // that was accepted answered the ask too, and refused nothing.
    let answered: Vec<(String, Option<Value>, Option<Value>)> = sqlx::query_as(
        "SELECT r.state, r.asked, r.allowed FROM claim_access_requests r
         WHERE r.claim_id = $1 AND r.state IN ('declined', 'view', 'file') AND r.answered_at > $2
           AND NOT EXISTS (SELECT 1 FROM claim_invites i
                           WHERE i.grant_id = r.grant_id AND i.answered_at = r.answered_at)",
    )
    .bind(claim_id)
    .bind(OffsetDateTime::now_utc() - REASK_WAIT)
    .fetch_all(&mut *tx)
    .await?;
    let mut too_soon = false;
    for (state, asked, allowed) in &answered {
        let declined = state == "declined";
        too_soon |= match (shared, &wanted, Access::stored(asked.as_ref())?) {
            (Some(_), Some(wanted), Some(asked)) => {
                let refused = match Access::stored(allowed.as_ref())? {
                    Some(allowed) => asked.beyond(&allowed),
                    None => Some(asked),
                };
                refused.is_some_and(|refused| refused.overlaps(wanted))
            }
            _ => declined,
        };
    }
    if too_soon {
        return Err(ApiError::conflict(
            "request_too_soon",
            "This request was declined. You can ask again after 7 days.",
        ));
    }

    // Caps: 20 open per asking account; 50 on the owner's row. The rows
    // are locked first, so asks made at once count one after another.
    sqlx::query("SELECT id FROM tin_claims WHERE id = $1 FOR UPDATE").bind(owner_claim_id).fetch_one(&mut *tx).await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE").bind(bearer.account.id).fetch_one(&mut *tx).await?;
    let mine: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM claim_access_requests r JOIN tin_claims c ON c.id = r.claim_id
         WHERE c.account_id = $1 AND r.state = 'open'",
    )
    .bind(bearer.account.id)
    .fetch_one(&mut *tx)
    .await?;
    if mine >= MAX_OPEN_REQUESTS_PER_ACCOUNT {
        return Err(ApiError::conflict("too_many_requests", "You have too many open requests to file."));
    }
    let owners: i64 =
        sqlx::query_scalar("SELECT count(*) FROM claim_access_requests WHERE owner_claim_id = $1 AND state = 'open'")
            .bind(owner_claim_id)
            .fetch_one(&mut *tx)
            .await?;
    if owners >= MAX_OPEN_REQUESTS_PER_OWNER_ROW {
        return Err(owner_queue_refusal());
    }

    let request_id: Uuid = match sqlx::query_scalar(
        "INSERT INTO claim_access_requests (claim_id, owner_claim_id, asked) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(claim_id)
    .bind(owner_claim_id)
    .bind(wanted.as_ref().map(Access::json))
    .fetch_one(&mut *tx)
    .await
    {
        Ok(id) => id,
        // Two identical asks made at once both pass the open check
        // before either locks; the one-live index admits one, and the
        // other is the documented conflict, never a 500.
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(ApiError::conflict("request_already_open", "A request to file for this TIN is already open."));
        }
        Err(error) => return Err(error.into()),
    };
    audit(
        &mut *tx,
        "asked",
        Audit {
            owner_account_id: Some(owner_account_id),
            grantee_account_id: Some(bearer.account.id),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            request_id: Some(request_id),
            detail: wanted.as_ref().map(Access::summary).unwrap_or_default(),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(%request_id, %claim_id, account = %bearer.account.id, "asked to file");
    let request = request_json(&state.db, request_id, false).await?.ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(json!({ "request": request }))).into_response())
}

/// `DELETE /api/tax-profiles/{id}/access-request`: the asker takes its
/// open request on row `id` back. `204`; `404` when none is open.
pub async fn take_back(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    let row = own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    expire_requests(&mut tx).await?;
    // The open ask is locked before it is withdrawn, so an owner's answer
    // cannot slip between the check and the write.
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM claim_access_requests WHERE claim_id = $1 AND state = 'open' FOR UPDATE")
            .bind(claim_id)
            .fetch_optional(&mut *tx)
            .await?;
    if locked.is_none() {
        return Err(ApiError::not_found());
    }
    let found: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_access_requests SET state = 'taken_back', answered_at = now()
         WHERE claim_id = $1 AND state = 'open' RETURNING id, owner_claim_id, (SELECT account_id FROM tin_claims WHERE id = owner_claim_id)",
    )
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((request_id, owner_claim_id, owner_account_id)) = found else {
        return Err(ApiError::not_found());
    };
    let _ = row;
    audit(
        &mut *tx,
        "taken_back",
        Audit {
            owner_account_id: Some(owner_account_id),
            grantee_account_id: Some(bearer.account.id),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            request_id: Some(request_id),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Lazily ends open asks past their 30 days, so lists and caps read them
/// expired and their row may ask again.
async fn expire_requests(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> sqlx::Result<()> {
    let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_access_requests SET state = 'expired', answered_at = now()
         WHERE state = 'open' AND asked_at < now() - interval '30 days' RETURNING id, claim_id, owner_claim_id",
    )
    .fetch_all(&mut **tx)
    .await?;
    for (request_id, claim_id, owner_claim_id) in rows {
        audit_ask_expired(tx, request_id, claim_id, owner_claim_id).await?;
    }
    Ok(())
}

/// The `ask_expired` line of one ask that ended unanswered: ids only —
/// the request, both accounts, the owner's row and the asker's own row as
/// the grantee side (D34).
async fn audit_ask_expired(
    tx: &mut sqlx::PgConnection,
    request_id: Uuid,
    claim_id: Uuid,
    owner_claim_id: Uuid,
) -> sqlx::Result<()> {
    let asker_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
        .bind(claim_id)
        .fetch_optional(&mut *tx)
        .await?;
    let owner_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
        .bind(owner_claim_id)
        .fetch_optional(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        "ask_expired",
        Audit {
            owner_account_id: owner_account,
            grantee_account_id: asker_account,
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            request_id: Some(request_id),
            ..Audit::default()
        },
    )
    .await?;
    Ok(())
}

/// Lazily ends open invites past their 14 days, audited `invite_expired`
/// (D34).
async fn expire_invites(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> sqlx::Result<()> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_invites SET state = 'expired', answered_at = now()
         WHERE state = 'open' AND created_at < now() - interval '14 days' RETURNING id, owner_claim_id",
    )
    .fetch_all(&mut **tx)
    .await?;
    for (invite_id, owner_claim_id) in rows {
        let owner_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
            .bind(owner_claim_id)
            .fetch_optional(&mut **tx)
            .await?;
        audit(
            &mut **tx,
            "invite_expired",
            Audit {
                owner_account_id: owner_account,
                owner_claim_id: Some(owner_claim_id),
                invite_id: Some(invite_id),
                ..Audit::default()
            },
        )
        .await?;
    }
    Ok(())
}

/// What an ask names and what was allowed of it, on the ask's own JSON. An ask
/// of an app that does not know forms has neither.
pub fn add_asked(request: &mut Value, asked: Option<Value>, allowed: Option<Value>) {
    for (name, access) in [("asked", asked), ("allowed", allowed)] {
        if let Some(access) = access {
            request[name] = access;
        }
    }
}

/// Whether a live share joins the rows of an ask `r`: it asks for more.
const MORE_SQL: &str = "EXISTS (SELECT 1 FROM claim_grants g WHERE g.owner_claim_id = r.owner_claim_id
    AND g.grantee_claim_id = r.claim_id AND g.revoked_at IS NULL AND g.left_at IS NULL)";

/// One request as the API shows it. `owner_side` adds the asker's email,
/// which only the owner ever sees (D28).
async fn request_json(db: &PgPool, request_id: Uuid, owner_side: bool) -> sqlx::Result<Option<Value>> {
    type Row = (Uuid, Uuid, String, OffsetDateTime, Option<OffsetDateTime>, Option<Value>, Option<Value>, Uuid);
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, claim_id, state, asked_at, answered_at, asked, allowed, owner_claim_id
         FROM claim_access_requests WHERE id = $1",
    )
    .bind(request_id)
    .fetch_optional(db)
    .await?;
    let Some((id, claim_id, state, asked_at, answered_at, mut asked, allowed, owner_claim_id)) = row else {
        return Ok(None);
    };
    let mut request = json!({
        "id": id,
        "tax_profile_id": claim_id,
        "state": state,
        "asked_at": unix(asked_at),
        "answered_at": unix_opt(answered_at),
    });
    if owner_side && let (Some(asked), Some(listed)) = (&mut asked, profile_forms::listed(db, owner_claim_id).await?) {
        listed.mark(asked);
    }
    add_asked(&mut request, asked, allowed);
    if owner_side {
        let email: Option<String> = sqlx::query_scalar(
            "SELECT a.email FROM accounts a JOIN tin_claims c ON c.account_id = a.id WHERE c.id = $1",
        )
        .bind(claim_id)
        .fetch_optional(db)
        .await?;
        request["requester_email"] = json!(email);
    }
    Ok(Some(request))
}

/// `GET /api/access-requests`: the open requests to the caller's own
/// approved rows, each with the asker's email (D28). Whole list, capped
/// where written (D14).
pub async fn list_requests(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let mut tx = state.db.begin().await?;
    expire_requests(&mut tx).await?;
    type Row = (Uuid, Uuid, OffsetDateTime, String, String, String, Option<Value>, bool, Option<Value>);
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT r.id, r.claim_id, r.asked_at, a.email, c.tin_root, c.branch_code, r.asked, {MORE_SQL}, f.years
         FROM claim_access_requests r
         JOIN tin_claims oc ON oc.id = r.owner_claim_id AND oc.account_id = $1
         JOIN tin_claims c ON c.id = r.claim_id
         JOIN accounts a ON a.id = c.account_id
         LEFT JOIN claim_forms f ON f.account_id = oc.account_id AND f.tin_root = oc.tin_root
              AND f.branch_code = oc.branch_code
         WHERE r.state = 'open' ORDER BY r.asked_at"
    ))
    .bind(bearer.account.id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let requests: Vec<Value> = rows
        .into_iter()
        .map(|(id, claim_id, asked_at, email, root, branch, mut asked, more, years)| {
            let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
            let mut request = json!({
                "id": id,
                "requester_email": email,
                "tax_profile_id": claim_id,
                "tin_masked": tin.masked(),
                "state": "open",
                "asked_at": unix(asked_at),
                "answered_at": Value::Null,
            });
            if let Some(asked) = &mut asked {
                request["more"] = json!(more);
                if let Some(years) = years {
                    Listed::of(&years).mark(asked);
                }
            }
            add_asked(&mut request, asked, None);
            request
        })
        .collect();
    Ok(Json(json!({ "requests": requests })).into_response())
}

#[derive(Deserialize)]
pub struct AnswerBody {
    answer: String,
    #[serde(flatten)]
    wish: Wish,
}

/// `POST /api/access-requests/{request_id}/answer`: the owner answers
/// `decline`, `allow` with what it allows, or as an app that does not know
/// forms `view` or `file` ([`access::answered`]). Allowing makes the grant
/// joining the two rows (D30), or adds to the one there. `200 {"request": …}`; a second answer is `409
/// request_already_answered`; a request whose row ended is `404` (no
/// grant is ever made on an ended row).
pub async fn answer(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(request_id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    let body: AnswerBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with answer."))?;
    if !["decline", "allow", "view", "file"].contains(&body.answer.as_str()) {
        return Err(ApiError::bad_request("bad_request", "answer is decline, allow, view or file."));
    }
    if body.answer == "allow" {
        access::check_offered(&state, bearer.account.id).await?;
    }

    let mut tx = state.db.begin().await?;
    expire_requests(&mut tx).await?;
    // The request must be to one of the caller's own approved rows (D9).
    let found: Option<(Uuid, Uuid, String, Uuid, Option<Value>)> = sqlx::query_as(
        "SELECT r.claim_id, r.owner_claim_id, r.state, oc.account_id, r.asked
         FROM claim_access_requests r
         JOIN tin_claims oc ON oc.id = r.owner_claim_id AND oc.account_id = $1
         WHERE r.id = $2
         FOR UPDATE OF r",
    )
    .bind(bearer.account.id)
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((claim_id, owner_claim_id, req_state, owner_account_id, asked)) = found else {
        return Err(ApiError::not_found());
    };
    if req_state == "expired" {
        return Err(ApiError::conflict("request_expired", "This request expired unanswered."));
    }
    if req_state != "open" {
        return Err(ApiError::conflict("request_already_answered", "This request is already answered."));
    }
    // No grant is ever made on an ended row: both rows must still be live.
    let rows_live: Option<(String, String)> = sqlx::query_as(
        "SELECT (SELECT status FROM tin_claims WHERE id = $1), (SELECT status FROM tin_claims WHERE id = $2)",
    )
    .bind(claim_id)
    .bind(owner_claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let live = rows_live.map(|(asker, owner)| gate::is_live(&asker) && owner == "approved").unwrap_or(false);
    if !live {
        return Err(ApiError::not_found());
    }

    let asked = Access::stored(asked.as_ref())?;
    let listed = profile_forms::listed(&mut *tx, owner_claim_id).await?;
    let allowed = access::answered(&body.answer, body.wish, asked.as_ref(), listed.as_ref())?;
    let ask = Asked { request_id, claim_id, owner_claim_id, owner_account_id, by_form: asked.is_some() };
    match settle(&mut tx, &ask, allowed.as_ref()).await? {
        Settled::Done => {}
        Settled::SharedAlready => {
            tx.commit().await?;
            return Err(ApiError::conflict("share_exists", "These rows are already shared."));
        }
        Settled::WholeTin => {
            return Err(ApiError::conflict(
                "share_exists",
                "The whole TIN is shared already. Choose the forms on the share itself, or decline.",
            ));
        }
        Settled::TooMany => {
            return Err(ApiError::conflict("too_many_shares", "This TIN is shared with too many accounts already."));
        }
    }
    tx.commit().await?;
    tracing::info!(%request_id, answer = body.answer, account = %bearer.account.id, "request answered");
    let request = request_json(&state.db, request_id, true).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "request": request })).into_response())
}

/// An open ask whose row the caller locked, and both of whose rows it found
/// live.
struct Asked {
    request_id: Uuid,
    claim_id: Uuid,
    owner_claim_id: Uuid,
    owner_account_id: Uuid,
    /// It named forms, or everything.
    by_form: bool,
}

/// How an answer ended.
enum Settled {
    Done,
    /// The ask is answered by the share there was, which stays as it is.
    SharedAlready,
    /// An ask by form where the whole TIN is shared, and the answer is not
    /// managed: one share cannot be both. Nothing is written, the ask stays
    /// open.
    WholeTin,
    /// The owner row's 20 live grants are all taken: nothing is written.
    TooMany,
}

/// The owner's answer, written: `allowed` is what the asker may do now, None
/// a decline. The app and the website answer through this.
async fn settle(tx: &mut sqlx::PgConnection, ask: &Asked, allowed: Option<&Access>) -> sqlx::Result<Settled> {
    let mut grant_id: Option<Uuid> = None;
    let mut state = allowed.map_or("declined", Access::role).to_owned();
    let mut detail = allowed.map_or("declined".to_owned(), Access::summary);
    let mut settled = Settled::Done;
    if let Some(allowed) = allowed {
        // A live grant on the pair already takes what was allowed on top of
        // what it has. One that cannot (an accepted invite, say, for the
        // whole TIN) answers the ask as it is: the ask never stays open
        // behind a grant, and the owner reads why nothing new was made.
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM claim_grants
             WHERE owner_claim_id = $1 AND grantee_claim_id = $2 AND revoked_at IS NULL AND left_at IS NULL
             FOR UPDATE",
        )
        .bind(ask.owner_claim_id)
        .bind(ask.claim_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(existing) = existing {
            grant_id = Some(existing);
            let has = access::of_grants(&mut *tx, &[existing]).await?.remove(&existing);
            match has {
                Some(has) if !allowed.is_legacy() && (!has.is_legacy() || *allowed == Access::Managed) => {
                    access::store(tx, existing, &has.merged(allowed)).await?;
                }
                _ if ask.by_form => return Ok(Settled::WholeTin),
                has => {
                    state = has.as_ref().map_or("view", Access::role).to_owned();
                    detail = "already_shared".to_owned();
                    settled = Settled::SharedAlready;
                }
            }
        } else {
            // Grants are capped at 20 live per owner row (D14). The row is
            // locked first, so two answers at once cannot both pass the count.
            sqlx::query("SELECT id FROM tin_claims WHERE id = $1 FOR UPDATE")
                .bind(ask.owner_claim_id)
                .fetch_one(&mut *tx)
                .await?;
            let live_grants: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM claim_grants WHERE owner_claim_id = $1 AND revoked_at IS NULL AND left_at IS NULL",
            )
            .bind(ask.owner_claim_id)
            .fetch_one(&mut *tx)
            .await?;
            if live_grants >= MAX_LIVE_GRANTS_PER_ROW {
                return Ok(Settled::TooMany);
            }
            grant_id = Some(make_grant(tx, ask.owner_claim_id, ask.claim_id, allowed).await?);
        }
    }
    let kept = allowed.filter(|allowed| !allowed.is_legacy() && matches!(settled, Settled::Done));
    sqlx::query(
        "UPDATE claim_access_requests SET state = $2, answered_at = now(), grant_id = $3, allowed = $4 WHERE id = $1",
    )
    .bind(ask.request_id)
    .bind(&state)
    .bind(grant_id)
    .bind(kept.map(Access::json))
    .execute(&mut *tx)
    .await?;
    let asker_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
        .bind(ask.claim_id)
        .fetch_optional(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        "answered",
        Audit {
            owner_account_id: Some(ask.owner_account_id),
            grantee_account_id: asker_account,
            owner_claim_id: Some(ask.owner_claim_id),
            grantee_claim_id: Some(ask.claim_id),
            grant_id,
            request_id: Some(ask.request_id),
            detail,
            ..Audit::default()
        },
    )
    .await?;
    Ok(settled)
}

/// A new share of the owner's row with the other account's.
async fn make_grant(
    tx: &mut sqlx::PgConnection,
    owner_claim_id: Uuid,
    grantee_claim_id: Uuid,
    access: &Access,
) -> sqlx::Result<Uuid> {
    let grant_id = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(owner_claim_id)
    .bind(grantee_claim_id)
    .bind(access.role())
    .fetch_one(&mut *tx)
    .await?;
    access::store(tx, grant_id, access).await?;
    Ok(grant_id)
}

// ---------------------------------------------------------------------
// Grants (D30)

/// One grant as the owner's list shows it (the grantee's email is the
/// owner's own data: they chose it or answered the ask). `can_read_mail`
/// is there only while the owner has Mail (`mail_on`), and never on a test
/// TIN. `returns` is what the account may view of the returns kept online,
/// there while the owner is offered that (`may_show`) or something is shown.
async fn grant_json(
    state: &AppState,
    owner: Uuid,
    grant_id: Uuid,
    mail_on: bool,
    may_show: bool,
) -> sqlx::Result<Option<Value>> {
    let db = &state.db;
    #[derive(sqlx::FromRow)]
    struct Grant {
        id: Uuid,
        role: String,
        created_at: OffsetDateTime,
        grantee_claim_id: Uuid,
        email: String,
        tin_root: String,
        branch_code: String,
        can_read_mail: bool,
        returns_view: String,
        returns_forms: Vec<String>,
    }
    let grant: Option<Grant> = sqlx::query_as(
        "SELECT g.id, g.role, g.created_at, g.grantee_claim_id, a.email, gc.tin_root, gc.branch_code,
                g.mail_since IS NOT NULL AS can_read_mail, g.returns_view, g.returns_forms
         FROM claim_grants g
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         JOIN accounts a ON a.id = gc.account_id
         WHERE g.id = $1",
    )
    .bind(grant_id)
    .fetch_optional(db)
    .await?;
    let access = access::of_grants(db, &[grant_id]).await?.remove(&grant_id);
    let by_form = access::offered(state, owner).await?;
    Ok(grant.map(|grant| {
        let tin = Tin::parse_any(&grant.tin_root, &grant.branch_code).expect("stored TINs have the shape of one");
        let mut json = json!({
            "id": grant.id,
            "role": grant.role,
            "since": unix(grant.created_at),
            "grantee_email": grant.email,
            "grantee_tax_profile_id": grant.grantee_claim_id,
            "tin_masked": tin.masked(),
        });
        if mail_on && !tin.is_test() {
            json["can_read_mail"] = json!(grant.can_read_mail);
        }
        if may_show || grant.returns_view != "none" {
            json["returns"] = json!({ "view": grant.returns_view, "forms": grant.returns_forms });
        }
        if let Some(access) = access.filter(|access| by_form || !access.is_legacy()) {
            json["access"] = access.json();
        }
        json
    }))
}

/// `GET /api/tax-profiles/{id}/grants`: the live grants of the owner's
/// own row `id`, whole (D14). `{"grants": […]}`.
pub async fn list_grants(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT g.id FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE g.owner_claim_id = $1 AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND oc.{} AND gc.{}
         ORDER BY g.created_at",
        gate::LIVE_SQL,
        gate::LIVE_SQL
    ))
    .bind(claim_id)
    .fetch_all(&state.db)
    .await?;
    let mail_on = mail_box::is_on(&state.db, &state.config, bearer.account.id).await?;
    let may_show = returns::may_show(&state, bearer.account.id).await?;
    let mut grants = Vec::new();
    for id in ids {
        if let Some(grant) = grant_json(&state, bearer.account.id, id, mail_on, may_show).await? {
            grants.push(grant);
        }
    }
    Ok(Json(json!({ "grants": grants })).into_response())
}

#[derive(Deserialize)]
pub struct RoleBody {
    role: String,
}

/// `PUT /api/tax-profiles/{id}/grants/{grant_id}`: the owner changes the
/// role of a live grant of its own row. `200 {"grant": …}`.
pub async fn change_grant(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    let body: RoleBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with role."))?;
    let role = parse_role(&body.role)?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    // A grant that isn't live — either row ended — is not found: nothing
    // changes it, and no audit line is written for it (the grant already
    // read its end).
    let found: Option<(String, Uuid)> = sqlx::query_as(&format!(
        "UPDATE claim_grants g SET role = $3
         WHERE g.id = $1 AND g.owner_claim_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND g.access = 'legacy'
           AND EXISTS (SELECT 1 FROM tin_claims oc WHERE oc.id = g.owner_claim_id AND oc.{live})
           AND EXISTS (SELECT 1 FROM tin_claims gc WHERE gc.id = g.grantee_claim_id AND gc.{live})
         RETURNING g.role, (SELECT account_id FROM tin_claims WHERE id = g.grantee_claim_id)",
        live = gate::LIVE_SQL
    ))
    .bind(grant_id)
    .bind(claim_id)
    .bind(role)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((_, grantee_account_id)) = found else {
        // One word cannot say what a share by form allows.
        let by_form: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM claim_grants WHERE id = $1 AND owner_claim_id = $2
                              AND revoked_at IS NULL AND left_at IS NULL AND access <> 'legacy')",
        )
        .bind(grant_id)
        .bind(claim_id)
        .fetch_one(&mut *tx)
        .await?;
        if by_form {
            return Err(ApiError::conflict(
                "share_has_forms",
                "This share is set form by form. Change it in the newest Buwiz Forms.",
            ));
        }
        return Err(ApiError::not_found());
    };
    audit(
        &mut *tx,
        "role_changed",
        Audit {
            owner_account_id: Some(bearer.account.id),
            grantee_account_id: Some(grantee_account_id),
            owner_claim_id: Some(claim_id),
            grant_id: Some(grant_id),
            detail: role.to_owned(),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    let mail_on = mail_box::is_on(&state.db, &state.config, bearer.account.id).await?;
    let may_show = returns::may_show(&state, bearer.account.id).await?;
    let grant =
        grant_json(&state, bearer.account.id, grant_id, mail_on, may_show).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "grant": grant })).into_response())
}

#[derive(Deserialize)]
pub struct AccessBody {
    kind: String,
    #[serde(flatten)]
    wish: Wish,
}

/// `PUT /api/tax-profiles/{id}/grants/{grant_id}/access`: the owner says what
/// a live grant of its own row allows, all of it: the way to raise, lower or
/// end one form, to and from managed, and from a share of the whole TIN to one
/// by form. `200 {"grant": …}`.
pub async fn change_access(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    access::check_offered(&state, bearer.account.id).await?;
    let body: AccessBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with kind, profile and forms."))?;
    let allowed = match body.kind.as_str() {
        "managed" => Access::Managed,
        "forms" => match body.wish.access("nothing_allowed")? {
            Some(allowed @ Access::Forms { .. }) => allowed,
            _ => return Err(ApiError::bad_request("bad_request", "Send the forms this share allows.")),
        },
        _ => return Err(ApiError::bad_request("bad_request", "kind is forms or managed.")),
    };
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    let found: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT gc.account_id FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.{live}
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.{live}
         WHERE g.id = $1 AND g.owner_claim_id = $2 AND g.revoked_at IS NULL AND g.left_at IS NULL
         FOR UPDATE OF g",
        live = gate::LIVE_SQL
    ))
    .bind(grant_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let grantee_account_id = found.ok_or_else(ApiError::not_found)?;
    let has = access::of_grants(&mut *tx, &[grant_id]).await?.remove(&grant_id);
    allowed.check_listed(has.as_ref(), profile_forms::listed(&mut *tx, claim_id).await?.as_ref())?;
    if has.as_ref() != Some(&allowed) {
        access::store(&mut tx, grant_id, &allowed).await?;
        audit(
            &mut *tx,
            "role_changed",
            Audit {
                owner_account_id: Some(bearer.account.id),
                grantee_account_id: Some(grantee_account_id),
                owner_claim_id: Some(claim_id),
                grant_id: Some(grant_id),
                detail: allowed.summary(),
                ..Audit::default()
            },
        )
        .await?;
    }
    tx.commit().await?;
    let mail_on = mail_box::is_on(&state.db, &state.config, bearer.account.id).await?;
    let may_show = returns::may_show(&state, bearer.account.id).await?;
    let grant =
        grant_json(&state, bearer.account.id, grant_id, mail_on, may_show).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "grant": grant })).into_response())
}

#[derive(Deserialize)]
pub struct MailBody {
    can_read_mail: bool,
}

/// `PUT /api/tax-profiles/{id}/grants/{grant_id}/mail` (§14): the owner
/// lets the other account of a live grant read the TIN's letters, or no
/// longer. `200 {"grant": …}`. A practice account turns it off, never on.
pub async fn change_mail(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let body: MailBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with can_read_mail: true or false."))?;
    if body.can_read_mail {
        practice_check(&state.db, bearer.account.id).await?;
    }
    if !set_mail(&state, bearer.account.id, claim_id, grant_id, body.can_read_mail).await? {
        return Err(ApiError::not_found());
    }
    let may_show = returns::may_show(&state, bearer.account.id).await?;
    let grant =
        grant_json(&state, bearer.account.id, grant_id, true, may_show).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "grant": grant })).into_response())
}

/// Sets "Can read mail" on a grant (D55), for the app and the website.
/// `false`, and nothing changes, when the grant is not the account's or not
/// live, when it is a test TIN's, and while the account has no Mail.
pub async fn set_mail(
    state: &AppState,
    account_id: Uuid,
    claim_id: Uuid,
    grant_id: Uuid,
    on: bool,
) -> sqlx::Result<bool> {
    if !mail_box::is_on(&state.db, &state.config, account_id).await? {
        return Ok(false);
    }
    let mut tx = state.db.begin().await?;
    // Locked as it is read, so two changes at once never write the same
    // line twice. A second yes keeps the time of the first.
    let found: Option<(bool, Uuid, Uuid)> = sqlx::query_as(&format!(
        "UPDATE claim_grants g SET mail_since = CASE WHEN $4 THEN coalesce(g.mail_since, now()) END
         FROM (SELECT s.id, s.mail_since IS NOT NULL AS was_on, s.grantee_claim_id, gc.account_id
               FROM claim_grants s
               JOIN tin_claims oc ON oc.id = s.owner_claim_id AND oc.account_id = $3 AND oc.{live}
               JOIN tin_claims gc ON gc.id = s.grantee_claim_id AND gc.{live}
               WHERE s.id = $1 AND s.owner_claim_id = $2 AND s.revoked_at IS NULL AND s.left_at IS NULL
                 AND oc.tin_root NOT IN ({test_roots})
               FOR UPDATE OF s) was
         WHERE g.id = was.id
         RETURNING was.was_on, was.grantee_claim_id, was.account_id",
        live = gate::LIVE_SQL,
        test_roots = tin::test_roots_sql()
    ))
    .bind(grant_id)
    .bind(claim_id)
    .bind(account_id)
    .bind(on)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((was_on, grantee_claim_id, grantee_account_id)) = found else {
        return Ok(false);
    };
    if was_on != on {
        audit(
            &mut *tx,
            if on { "mail_on" } else { "mail_off" },
            Audit {
                owner_account_id: Some(account_id),
                grantee_account_id: Some(grantee_account_id),
                owner_claim_id: Some(claim_id),
                grantee_claim_id: Some(grantee_claim_id),
                grant_id: Some(grant_id),
                ..Audit::default()
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnsBody {
    view: String,
    #[serde(default)]
    forms: Vec<String>,
}

/// `PUT /api/tax-profiles/{id}/grants/{grant_id}/returns`: the owner chooses
/// which of its returns kept online the other account of a live grant may
/// view: `none`, `forms` with their codes, or `all`. `200 {"grant": …}`. A
/// practice account takes it back, never gives it.
pub async fn change_returns(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    let mut body: ReturnsBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with view and forms."))?;
    body.forms.sort_unstable();
    body.forms.dedup();
    let fits = match body.view.as_str() {
        "none" | "all" => body.forms.is_empty(),
        "forms" => !body.forms.is_empty(),
        _ => false,
    };
    if !fits {
        return Err(ApiError::bad_request("bad_view", "view must be none, all, or forms with at least one form"));
    }
    if !body.forms.iter().all(|form| ReturnKey::is_family(form)) {
        return Err(ApiError::bad_request(
            "bad_form",
            "a form is named by its code without the version, such as 1701Q",
        ));
    }
    if body.view != "none" {
        practice_check(&state.db, bearer.account.id).await?;
        // Not given while there is nothing to view: the person would think
        // that it works.
        if !returns::may_show(&state, bearer.account.id).await? {
            return Err(ApiError::forbidden("returns_off", "Returns can't be shown to another account now."));
        }
    }
    match set_returns_view(&state, bearer.account.id, claim_id, grant_id, &body.view, &body.forms).await? {
        ReturnsChoice::Saved => {}
        ReturnsChoice::Gone => return Err(ApiError::not_found()),
        ReturnsChoice::NotOn => {
            return Err(ApiError::forbidden("returns_not_on", "Turn on keeping your returns online first."));
        }
    }
    let mail_on = mail_box::is_on(&state.db, &state.config, bearer.account.id).await?;
    let may_show = returns::may_show(&state, bearer.account.id).await?;
    let grant =
        grant_json(&state, bearer.account.id, grant_id, mail_on, may_show).await?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "grant": grant })).into_response())
}

/// How a choice of the returns to show ended.
pub enum ReturnsChoice {
    Saved,
    /// The grant is not the account's, or not live. Nothing changed.
    Gone,
    /// The account keeps no returns online now. Nothing changed.
    NotOn,
}

/// Sets what the other account of a grant may view of the returns kept
/// online, for the app and the website. Showing some takes the account's
/// turn, so that a stop at the same time ([`show_no_returns`]) clears it or
/// refuses it, and never misses it. Showing none waits for nothing.
pub async fn set_returns_view(
    state: &AppState,
    account_id: Uuid,
    claim_id: Uuid,
    grant_id: Uuid,
    view: &str,
    forms: &[String],
) -> Result<ReturnsChoice, ApiError> {
    let mut tx = if view == "none" {
        state.db.begin().await?
    } else {
        let mut tx = returns::turn(&state.db, account_id).await?;
        if !returns::turned_on(&mut *tx, &state.config, account_id).await? {
            return Ok(ReturnsChoice::NotOn);
        }
        tx
    };
    let found: Option<(bool, Uuid, Uuid)> = sqlx::query_as(&format!(
        "UPDATE claim_grants g SET returns_view = $4, returns_forms = $5
         FROM (SELECT s.id, (s.returns_view, s.returns_forms) IS DISTINCT FROM ($4, $5) AS changed,
                      s.grantee_claim_id, gc.account_id
               FROM claim_grants s
               JOIN tin_claims oc ON oc.id = s.owner_claim_id AND oc.account_id = $3 AND oc.{live}
               JOIN tin_claims gc ON gc.id = s.grantee_claim_id AND gc.{live}
               WHERE s.id = $1 AND s.owner_claim_id = $2 AND s.revoked_at IS NULL AND s.left_at IS NULL
               FOR UPDATE OF s) was
         WHERE g.id = was.id
         RETURNING was.changed, was.grantee_claim_id, was.account_id",
        live = gate::LIVE_SQL
    ))
    .bind(grant_id)
    .bind(claim_id)
    .bind(account_id)
    .bind(view)
    .bind(forms)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((changed, grantee_claim_id, grantee_account_id)) = found else {
        return Ok(ReturnsChoice::Gone);
    };
    if changed {
        audit(
            &mut *tx,
            "returns_view",
            Audit {
                owner_account_id: Some(account_id),
                grantee_account_id: Some(grantee_account_id),
                owner_claim_id: Some(claim_id),
                grantee_claim_id: Some(grantee_claim_id),
                grant_id: Some(grant_id),
                detail: if view == "forms" { forms.join(",") } else { view.to_owned() },
                ..Audit::default()
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ReturnsChoice::Saved)
}

/// The owner stopped keeping returns online: every live share of the
/// account's TINs shows none from now on, also after a new start.
pub async fn show_no_returns(tx: &mut sqlx::PgConnection, account_id: Uuid) -> sqlx::Result<()> {
    let hidden: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_grants g SET returns_view = 'none', returns_forms = '{}'
         FROM tin_claims oc, tin_claims gc
         WHERE oc.id = g.owner_claim_id AND oc.account_id = $1 AND gc.id = g.grantee_claim_id
           AND g.revoked_at IS NULL AND g.left_at IS NULL AND g.returns_view <> 'none'
         RETURNING g.id, oc.id, gc.id, gc.account_id",
    )
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await?;
    for (grant_id, owner_claim_id, grantee_claim_id, grantee_account_id) in hidden {
        audit(
            &mut *tx,
            "returns_view",
            Audit {
                owner_account_id: Some(account_id),
                grantee_account_id: Some(grantee_account_id),
                owner_claim_id: Some(owner_claim_id),
                grantee_claim_id: Some(grantee_claim_id),
                grant_id: Some(grant_id),
                detail: "none".to_owned(),
                ..Audit::default()
            },
        )
        .await?;
    }
    Ok(())
}

/// `DELETE /api/tax-profiles/{id}/grants/{grant_id}`: the owner revokes a
/// live grant of its own row. `204`.
pub async fn revoke_grant(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_grants SET revoked_at = now()
         WHERE id = $1 AND owner_claim_id = $2 AND revoked_at IS NULL AND left_at IS NULL
         RETURNING grantee_claim_id, (SELECT account_id FROM tin_claims WHERE id = grantee_claim_id)",
    )
    .bind(grant_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((grantee_claim_id, grantee_account_id)) = found else {
        return Err(ApiError::not_found());
    };
    audit(
        &mut *tx,
        "grant_revoked",
        Audit {
            owner_account_id: Some(bearer.account.id),
            grantee_account_id: Some(grantee_account_id),
            owner_claim_id: Some(claim_id),
            grantee_claim_id: Some(grantee_claim_id),
            grant_id: Some(grant_id),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/tax-profiles/{id}/grant`: the grantee stops using the
/// share on its own row `id`. `204`; `404` when no live grant joins it.
pub async fn leave_grant(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    let found: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_grants SET left_at = now()
         WHERE grantee_claim_id = $1 AND revoked_at IS NULL AND left_at IS NULL
         RETURNING id, owner_claim_id, (SELECT account_id FROM tin_claims WHERE id = owner_claim_id)",
    )
    .bind(claim_id)
    .fetch_all(&mut *tx)
    .await?;
    if found.is_empty() {
        return Err(ApiError::not_found());
    }
    for (grant_id, owner_claim_id, owner_account_id) in found {
        audit(
            &mut *tx,
            "left",
            Audit {
                owner_account_id: Some(owner_account_id),
                grantee_account_id: Some(bearer.account.id),
                owner_claim_id: Some(owner_claim_id),
                grantee_claim_id: Some(claim_id),
                grant_id: Some(grant_id),
                ..Audit::default()
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------------------------------------------------------------------
// Invites (D27)

#[derive(Deserialize)]
pub struct InviteBody {
    email: String,
    role: Option<String>,
    #[serde(flatten)]
    wish: Wish,
}

/// One invite as the owner's list and the answer to making it show it.
#[derive(sqlx::FromRow)]
struct Invite {
    id: Uuid,
    hint: String,
    role: String,
    offered: Option<Value>,
    state: String,
    created_at: OffsetDateTime,
    answered_at: Option<OffsetDateTime>,
}

impl Invite {
    fn json(self) -> Value {
        let mut json = json!({
            "id": self.id,
            "email_hint": self.hint,
            "role": self.role,
            "state": self.state,
            "created_at": unix(self.created_at),
            "expires_at": unix(self.created_at + INVITE_TTL),
            "answered_at": unix_opt(self.answered_at),
        });
        if let Some(offered) = self.offered {
            json["offered"] = offered;
        }
        json
    }
}

/// `POST /api/tax-profiles/{id}/invites`: the owner invites an email
/// address to the forms it names, or with `role` alone to view or file for
/// the whole TIN, of its own approved row `id`.
/// `201 {"invite": …}` in state `open`, the same whether or not the
/// address has an account: making an invite never reads `accounts`, and
/// the stored key is HMAC-SHA-256 of the normalised address, never the
/// address. An open invite for the same address answers the one already
/// made. Caps: 20 open per row, 10 a sign-in an hour, 30 an account a
/// day.
pub async fn create_invite(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.request_limits.invites.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    practice_check(&state.db, bearer.account.id).await?;
    let body: InviteBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with email and forms or role."))?;
    let email = normalize_email(&body.email)
        .map_err(|_| ApiError::bad_request("bad_request", "That is not an email address."))?;
    let offered = body.wish.access("nothing_offered")?;
    let offer = match (&offered, body.role) {
        (Some(offered), None) => {
            access::check_offered(&state, bearer.account.id).await?;
            offered.clone()
        }
        (Some(_), Some(_)) => return Err(ApiError::bad_request("bad_request", "Send role, or the forms, not both.")),
        (None, role) => Access::Legacy { role: parse_role(&role.unwrap_or_default())?.to_owned() },
    };
    let offered = offered.as_ref().map(Access::json);
    let row = own_row(&state.db, bearer.account.id, claim_id).await?;
    if row.status != "approved" {
        return Err(ApiError::not_found());
    }
    test_tin_check(&row)?;
    offer.check_listed(None, profile_forms::listed(&state.db, claim_id).await?.as_ref())?;

    let key = invite_key(&state.config.document_key);
    let hash = hash_email(&key, &email);
    let hint = email_hint(&email);

    let mut tx = state.db.begin().await?;
    expire_invites(&mut tx).await?;
    // An open invite for the same address answers as itself (the owner
    // learns nothing new: they typed the address), and offers from now on
    // what this call says.
    if let Some(mut invite) = open_invite(&mut *tx, claim_id, &hash).await? {
        if (invite.role.as_str(), &invite.offered) != (offer.role(), &offered) {
            let changed =
                sqlx::query("UPDATE claim_invites SET role = $2, offered = $3 WHERE id = $1 AND state = 'open'")
                    .bind(invite.id)
                    .bind(offer.role())
                    .bind(&offered)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            if changed != 1 {
                return Err(ApiError::conflict("invite_answered", "This invitation was answered just now."));
            }
            offer.role().clone_into(&mut invite.role);
            invite.offered = offered;
            audit(
                &mut *tx,
                "invited",
                Audit {
                    owner_account_id: Some(bearer.account.id),
                    owner_claim_id: Some(claim_id),
                    invite_id: Some(invite.id),
                    detail: offer.summary(),
                    ..Audit::default()
                },
            )
            .await?;
        }
        tx.commit().await?;
        return Ok((StatusCode::CREATED, Json(json!({ "invite": invite.json() }))).into_response());
    }
    // The row and the account are locked before the caps count, so two
    // invites made at once cannot both pass.
    sqlx::query("SELECT id FROM tin_claims WHERE id = $1 FOR UPDATE").bind(claim_id).fetch_one(&mut *tx).await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE").bind(bearer.account.id).fetch_one(&mut *tx).await?;
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM claim_invites WHERE owner_claim_id = $1 AND state = 'open'")
            .bind(claim_id)
            .fetch_one(&mut *tx)
            .await?;
    if open >= MAX_OPEN_INVITES_PER_ROW {
        return Err(ApiError::conflict("too_many_invites", "This TIN has too many open invitations."));
    }
    let today: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM claim_invites i JOIN tin_claims c ON c.id = i.owner_claim_id
         WHERE c.account_id = $1 AND i.created_at > now() - interval '1 day'",
    )
    .bind(bearer.account.id)
    .fetch_one(&mut *tx)
    .await?;
    if today >= MAX_INVITES_PER_OWNER_DAY {
        return Err(ApiError::rate_limited(Duration::days(1)));
    }
    let inserted = sqlx::query_as(
        "INSERT INTO claim_invites (owner_claim_id, email_hash, email_hint, role, offered)
         VALUES ($1, $2, $3, $4, $5) RETURNING id, created_at",
    )
    .bind(claim_id)
    .bind(&hash)
    .bind(&hint)
    .bind(offer.role())
    .bind(&offered)
    .fetch_one(&mut *tx)
    .await;
    // Two identical invites made at once both pass the existing check
    // before either locks; the one-open index admits one, and the other
    // answers the invite already made, as the repeat path does — never a
    // 500.
    let (invite_id, created_at): (Uuid, OffsetDateTime) = match inserted {
        Ok(made) => made,
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            tx.rollback().await?;
            let invite = open_invite(&state.db, claim_id, &hash).await?.ok_or_else(ApiError::not_found)?;
            return Ok((StatusCode::CREATED, Json(json!({ "invite": invite.json() }))).into_response());
        }
        Err(error) => return Err(error.into()),
    };
    audit(
        &mut *tx,
        "invited",
        Audit {
            owner_account_id: Some(bearer.account.id),
            owner_claim_id: Some(claim_id),
            invite_id: Some(invite_id),
            detail: offer.summary(),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(%invite_id, %claim_id, account = %bearer.account.id, "invite made");
    let invite = Invite {
        id: invite_id,
        hint,
        role: offer.role().to_owned(),
        offered,
        state: "open".to_owned(),
        created_at,
        answered_at: None,
    };
    Ok((StatusCode::CREATED, Json(json!({ "invite": invite.json() }))).into_response())
}

/// The open invite of an owner's row to an address.
async fn open_invite(
    db: impl sqlx::PgExecutor<'_>,
    owner_claim_id: Uuid,
    email_hash: &[u8],
) -> sqlx::Result<Option<Invite>> {
    sqlx::query_as(
        "SELECT id, email_hint AS hint, role, offered, state, created_at, answered_at FROM claim_invites
         WHERE owner_claim_id = $1 AND email_hash = $2 AND state = 'open'",
    )
    .bind(owner_claim_id)
    .bind(email_hash)
    .fetch_optional(db)
    .await
}

/// `GET /api/tax-profiles/{id}/invites`: the invites of the owner's own
/// row, each with its hint only — `open`, `accepted`, `declined` or
/// `expired` (D27). Whole list.
pub async fn list_invites(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    expire_invites(&mut tx).await?;
    let rows: Vec<Invite> = sqlx::query_as(
        "SELECT id, email_hint AS hint, role, offered, state, created_at, answered_at FROM claim_invites
         WHERE owner_claim_id = $1 ORDER BY created_at DESC",
    )
    .bind(claim_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let invites: Vec<Value> = rows.into_iter().map(Invite::json).collect();
    Ok(Json(json!({ "invites": invites })).into_response())
}

/// `DELETE /api/tax-profiles/{id}/invites/{invite_id}`: the owner revokes
/// an open invite of its own row. `204`. Once accepted, the grant is
/// revoked instead (D27).
pub async fn revoke_invite(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, invite_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    own_row(&state.db, bearer.account.id, claim_id).await?;
    let mut tx = state.db.begin().await?;
    let found: Option<Uuid> = sqlx::query_scalar(
        "UPDATE claim_invites SET state = 'revoked', answered_at = now()
         WHERE id = $1 AND owner_claim_id = $2 AND state = 'open' RETURNING id",
    )
    .bind(invite_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    if found.is_none() {
        return Err(ApiError::not_found());
    }
    audit(
        &mut *tx,
        "invite_revoked",
        Audit {
            owner_account_id: Some(bearer.account.id),
            owner_claim_id: Some(claim_id),
            invite_id: Some(invite_id),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// An open invite joined to its owner row and account, as `my_invites` and
/// the accept/decline path read it.
type InviteJoined = (Uuid, String, Uuid, String, String, String, String, Uuid, Option<Value>);
/// `my_invites`'s listing shape: no owner_claim_id, but the owner account id.
type InviteListed = (Uuid, String, OffsetDateTime, String, String, String, String, Uuid, Option<Value>);

/// `GET /api/invites`: the open invites to the caller's own proven
/// address (`roles::has_signed_in`, D27), each with its TIN, registered
/// name, role, expiry and the inviting account's email.
pub async fn my_invites(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    if !roles::has_signed_in(&state.db, bearer.account.id).await? {
        return Ok(Json(json!({ "invites": [] })).into_response());
    }
    let key = invite_key(&state.config.document_key);
    let hash = hash_email(&key, &bearer.account.email);
    let mut tx = state.db.begin().await?;
    expire_invites(&mut tx).await?;
    let rows: Vec<InviteListed> = sqlx::query_as(
        "SELECT i.id, i.role, i.created_at, c.tin_root, c.branch_code, c.registered_name, a.email, c.account_id, i.offered
         FROM claim_invites i
         JOIN tin_claims c ON c.id = i.owner_claim_id
         JOIN accounts a ON a.id = c.account_id
         WHERE i.email_hash = $1 AND i.state = 'open' AND c.status = 'approved'
           AND NOT EXISTS (SELECT 1 FROM accounts oa WHERE oa.id = c.account_id AND oa.banned_at IS NOT NULL)
         ORDER BY i.created_at",
    )
    .bind(&hash)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let invites: Vec<Value> = rows
        .into_iter()
        .filter(|(_, _, _, _, _, _, _, owner_account, _)| *owner_account != bearer.account.id)
        .map(|(id, role, created_at, root, branch, registered_name, inviter_email, _, offered)| {
            let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
            let mut invite = json!({
                "id": id,
                "tin_masked": tin.masked(),
                "registered_name": registered_name,
                "role": role,
                "inviter_email": inviter_email,
                "created_at": unix(created_at),
                "expires_at": unix(created_at + INVITE_TTL),
            });
            if let Some(offered) = offered {
                invite["offered"] = offered;
            }
            invite
        })
        .collect();
    Ok(Json(json!({ "invites": invites })).into_response())
}

/// The invite addressed to this caller, with its owner row: proven
/// address only (D27), never the owner's own account, one the caller can
/// still act on. Inside a transaction it locks the invite row `FOR
/// UPDATE`, so a revoke or an answer between the read and the write
/// cannot slip past (the write re-checks the rows it changed).
async fn invite_for(
    db: impl sqlx::PgExecutor<'_>,
    document_key: &[u8; 32],
    account: &crate::account::accounts::Account,
    invite_id: Uuid,
) -> Result<Option<InviteJoined>, ApiError> {
    let key = invite_key(document_key);
    let hash = hash_email(&key, &account.email);
    let row: Option<InviteJoined> = sqlx::query_as(
        "SELECT i.id, i.role, i.owner_claim_id, c.tin_root, c.branch_code, c.kind, c.registered_name, c.account_id,
                i.offered
         FROM claim_invites i JOIN tin_claims c ON c.id = i.owner_claim_id
         WHERE i.id = $1 AND i.email_hash = $2 AND i.state = 'open'
         FOR UPDATE OF i",
    )
    .bind(invite_id)
    .bind(&hash)
    .fetch_optional(db)
    .await?;
    Ok(row.filter(|(_, _, _, _, _, _, _, owner_account, _)| *owner_account != account.id))
}

/// `POST /api/invites/{invite_id}/decline`: the invitee declines.
/// `200 {"invite": …}`.
pub async fn decline_invite(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(invite_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    if !roles::has_signed_in(&state.db, bearer.account.id).await? {
        return Err(ApiError::not_found());
    }
    let mut tx = state.db.begin().await?;
    expire_invites(&mut tx).await?;
    // The invite is read under its lock inside this one transaction, so a
    // revoke or a second answer cannot slip between the read and the write.
    let Some((_, _, owner_claim_id, _, _, _, _, _, _)) =
        invite_for(&mut *tx, &state.config.document_key, &bearer.account, invite_id).await?
    else {
        return Err(ApiError::not_found());
    };
    // The owner's row must still be approved and its account unbanned:
    // no answer on an ended row, and a banned owner's share does nothing
    // (D30).
    let owner_live: Option<(String, bool)> = sqlx::query_as(
        "SELECT c.status, a.banned_at IS NOT NULL FROM tin_claims c JOIN accounts a ON a.id = c.account_id WHERE c.id = $1",
    )
    .bind(owner_claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    if owner_live.as_ref().map(|(status, banned)| status != "approved" || *banned).unwrap_or(true) {
        return Err(ApiError::not_found());
    }
    let changed = sqlx::query(
        "UPDATE claim_invites SET state = 'declined', answered_at = now() WHERE id = $1 AND state = 'open'",
    )
    .bind(invite_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed != 1 {
        // Concurrently answered or revoked after all: nothing changed.
        return Err(ApiError::not_found());
    }
    audit(
        &mut *tx,
        "invite_declined",
        Audit {
            grantee_account_id: Some(bearer.account.id),
            owner_claim_id: Some(owner_claim_id),
            invite_id: Some(invite_id),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "invite": { "id": invite_id, "state": "declined" } })).into_response())
}

/// `POST /api/invites/{invite_id}/accept`: the invitee accepts. Uses the
/// account's own live row for the TIN and branch, or makes one (not
/// verified, with the owner's kind and registered name, D27), then makes
/// the grant with the invite's role. `201 {"grant": …}`; `409
/// share_exists` when a live grant already joins those rows.
pub async fn accept_invite(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(invite_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    practice_check(&state.db, bearer.account.id).await?;
    if !roles::has_signed_in(&state.db, bearer.account.id).await? {
        return Err(ApiError::not_found());
    }
    let mut tx = state.db.begin().await?;
    expire_invites(&mut tx).await?;
    // The invite is read under its lock inside this one transaction, so a
    // revoke or a second accept cannot slip between the read and the write.
    let Some((_, role, owner_claim_id, tin_root, branch_code, kind, registered_name, owner_account_id, offered)) =
        invite_for(&mut *tx, &state.config.document_key, &bearer.account, invite_id).await?
    else {
        return Err(ApiError::not_found());
    };

    let offer = Access::stored(offered.as_ref())?.unwrap_or(Access::Legacy { role });

    // The owner's row must still be approved and its account unbanned:
    // no grant on an ended row, and a banned owner's invite cannot be
    // accepted (D30). The row is locked so the cap count below cannot
    // race another grant made on it.
    let owner_live: Option<(String, bool)> = sqlx::query_as(
        "SELECT c.status, a.banned_at IS NOT NULL FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.id = $1 FOR UPDATE OF c",
    )
    .bind(owner_claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    if owner_live.as_ref().map(|(status, banned)| status != "approved" || *banned).unwrap_or(true) {
        return Err(ApiError::not_found());
    }
    // The invitee's own live row for this TIN, or a new unverified one.
    let own: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM tin_claims WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND {}",
        gate::LIVE_SQL
    ))
    .bind(bearer.account.id)
    .bind(&tin_root)
    .bind(&branch_code)
    .fetch_optional(&mut *tx)
    .await?;
    let grantee_claim_id = match own {
        Some(id) => id,
        None => {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
                 VALUES ($1, $2, $3, $4, $5, 'unverified') RETURNING id",
            )
            .bind(bearer.account.id)
            .bind(&kind)
            .bind(&tin_root)
            .bind(&branch_code)
            .bind(&registered_name)
            .fetch_one(&mut *tx)
            .await?;
            // The audit line an accept writes for the row it makes:
            // `created` from `app` (D27), as an add from the app writes.
            let tin_masked = crate::account::tin::Tin::parse_any(&tin_root, &branch_code)
                .expect("stored TINs have the shape of one")
                .masked();
            sqlx::query(
                "INSERT INTO claim_audit
                     (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source, claim_kind)
                 VALUES ($1, $2, $3, 'created', 'new', $4, $5, $6, 'app', $7)",
            )
            .bind(id)
            .bind(bearer.account.id)
            .bind(tin_masked)
            .bind(bearer.account.id)
            .bind(&bearer.account.email)
            .bind(crate::account::claims::ADDED_FROM_APP)
            .bind(&kind)
            .execute(&mut *tx)
            .await?;
            id
        }
    };
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM claim_grants WHERE owner_claim_id = $1 AND grantee_claim_id = $2 AND revoked_at IS NULL AND left_at IS NULL",
    )
    .bind(owner_claim_id)
    .bind(grantee_claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_some() {
        return Err(ApiError::conflict("share_exists", "This TIN is already shared with your account."));
    }
    let live_grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM claim_grants WHERE owner_claim_id = $1 AND revoked_at IS NULL AND left_at IS NULL",
    )
    .bind(owner_claim_id)
    .fetch_one(&mut *tx)
    .await?;
    if live_grants >= MAX_LIVE_GRANTS_PER_ROW {
        return Err(ApiError::conflict("too_many_shares", "This TIN is shared with too many accounts already."));
    }
    let grant_id = make_grant(&mut tx, owner_claim_id, grantee_claim_id, &offer).await?;
    let changed =
        sqlx::query("UPDATE claim_invites SET state = 'accepted', answered_at = now(), grant_id = $2 WHERE id = $1 AND state = 'open'")
            .bind(invite_id)
            .bind(grant_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if changed != 1 {
        // Revoked or answered concurrently after all: the transaction
        // rolls back with nothing in it — no row, no grant.
        return Err(ApiError::not_found());
    }
    // An open ask on the row the grant joins is answered by it: the
    // access the ask wanted exists now. Audited `answered`, as the owner's
    // own answer would be (D34).
    let answered_ask: Option<Uuid> = sqlx::query_scalar(
        "UPDATE claim_access_requests SET state = $2, answered_at = now(), grant_id = $3, allowed = $5
         WHERE claim_id = $1 AND owner_claim_id = $4 AND state = 'open' RETURNING id",
    )
    .bind(grantee_claim_id)
    .bind(offer.role())
    .bind(grant_id)
    .bind(owner_claim_id)
    .bind(&offered)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(request_id) = answered_ask {
        audit(
            &mut *tx,
            "answered",
            Audit {
                owner_account_id: Some(owner_account_id),
                grantee_account_id: Some(bearer.account.id),
                owner_claim_id: Some(owner_claim_id),
                grantee_claim_id: Some(grantee_claim_id),
                grant_id: Some(grant_id),
                request_id: Some(request_id),
                detail: offer.summary(),
                ..Audit::default()
            },
        )
        .await?;
    }
    audit(
        &mut *tx,
        "invite_accepted",
        Audit {
            owner_account_id: Some(owner_account_id),
            grantee_account_id: Some(bearer.account.id),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(grantee_claim_id),
            grant_id: Some(grant_id),
            invite_id: Some(invite_id),
            detail: offer.summary(),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    tracing::info!(%invite_id, %grant_id, account = %bearer.account.id, "invite accepted");
    let mut grant = json!({ "id": grant_id, "role": offer.role(), "tax_profile_id": grantee_claim_id });
    if !offer.is_legacy() {
        grant["access"] = offer.json();
    }
    Ok((StatusCode::CREATED, Json(json!({ "grant": grant }))).into_response())
}

// ---------------------------------------------------------------------
// The owner-details read.

/// The owner row facts needed to answer its details.
#[derive(sqlx::FromRow)]
struct OwnerProfile {
    account_id: Uuid,
    tin_root: String,
    branch_code: String,
    registered_name: String,
    trade_name: Option<String>,
}

/// `GET /api/tax-profiles/{id}/owner-details`: the owner's details on the
/// caller's own row while a live grant joins the rows. A grant whose owner
/// is banned is not live for this read either, so nothing of the owner's is
/// shown while the ban stands.
pub async fn owner_details(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let grants = grants_for_claim(&state.db, bearer.account.id, claim_id).await?;
    let Some(grant) = grants.iter().find(|row| grant_live(row) && !row.owner_banned) else {
        return Err(ApiError::not_found());
    };
    if !grant.profile {
        return Err(ApiError::forbidden(
            "profile_not_shared",
            "The owner of this TIN has not shared its tax profile with you.",
        ));
    }
    // `grant_live` has already required both rows to be live; this re-read loads the owner's details under the same live-row rule.
    let Some(owner) = sqlx::query_as::<_, OwnerProfile>(&format!(
        "SELECT account_id, tin_root, branch_code, registered_name, trade_name FROM tin_claims
         WHERE id = $1 AND {}",
        gate::LIVE_SQL
    ))
    .bind(grant.owner_claim_id)
    .fetch_optional(&state.db)
    .await?
    else {
        return Err(ApiError::not_found());
    };
    let forms = profile_forms::read(&state.db, owner.account_id, &owner.tin_root, &owner.branch_code).await?;
    profile_details::details_response(
        &state.db,
        &state.config.document_key,
        owner.account_id,
        &owner.tin_root,
        &owner.branch_code,
        (&owner.registered_name, owner.trade_name.as_deref().unwrap_or("")),
        profile_details::OWNERS_ALONE,
        forms.as_ref(),
    )
    .await
}

// ---------------------------------------------------------------------
// The owner side on the account website (My TINs). The same operations
// as the app's endpoints, behind the session and `same_origin` (D35),
// ending in redirects with notices rather than JSON.

/// An open ask to the caller's own rows, as the website shows it.
#[derive(sqlx::FromRow)]
pub struct WebRequest {
    pub id: Uuid,
    pub claim_id: Uuid,
    pub owner_claim_id: Uuid,
    pub requester_email: String,
    pub tin_root: String,
    pub branch_code: String,
    pub registered_name: String,
    pub asked_at: OffsetDateTime,
    /// What it asks for, None of an app that does not know forms.
    pub asked: Option<Value>,
}

/// The open asks to this account's approved rows, oldest first.
pub async fn web_requests(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<WebRequest>> {
    sqlx::query_as(
        "SELECT r.id, r.claim_id, r.owner_claim_id, a.email AS requester_email,
                oc.tin_root, oc.branch_code, oc.registered_name, r.asked_at, r.asked
         FROM claim_access_requests r
         JOIN tin_claims oc ON oc.id = r.owner_claim_id AND oc.account_id = $1
         JOIN tin_claims c ON c.id = r.claim_id
         JOIN accounts a ON a.id = c.account_id
         WHERE r.state = 'open' AND r.asked_at > now() - interval '30 days'
         ORDER BY r.asked_at",
    )
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// A live grant on the caller's own rows, as the website's People section
/// shows it.
#[derive(sqlx::FromRow)]
pub struct WebGrant {
    pub id: Uuid,
    pub owner_claim_id: Uuid,
    pub role: String,
    pub grantee_email: String,
    pub tin_root: String,
    pub branch_code: String,
    pub registered_name: String,
    pub created_at: OffsetDateTime,
    pub can_read_mail: bool,
    pub returns_view: String,
    pub returns_forms: Vec<String>,
    /// 'legacy', 'forms' or 'managed'.
    pub access: String,
}

/// The live grants of this account's rows, oldest first.
pub async fn web_grants(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<WebGrant>> {
    sqlx::query_as(&format!(
        "SELECT g.id, g.owner_claim_id, g.role, a.email AS grantee_email,
                oc.tin_root, oc.branch_code, oc.registered_name, g.created_at,
                g.mail_since IS NOT NULL AS can_read_mail, g.returns_view, g.returns_forms, g.access
         FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.account_id = $1
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         JOIN accounts a ON a.id = gc.account_id
         WHERE g.revoked_at IS NULL AND g.left_at IS NULL
           AND oc.{live} AND gc.{live}
         ORDER BY g.created_at",
        live = gate::LIVE_SQL
    ))
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// How the website's answer to an ask ended.
pub enum WebAnswer {
    /// Answered (or closed against a grant that already existed).
    Done,
    /// Not the account's to answer, or no longer open.
    Gone,
    /// The owner row's 20 live grants are all taken.
    TooMany,
    /// More than the page's words can say: the app answers it.
    InApp,
}

/// The website's answer to an ask: the same operation as [`answer`].
pub async fn answer_web(
    db: &PgPool,
    account_id: Uuid,
    claim_id: Uuid,
    request_id: Uuid,
    answer: &str,
) -> sqlx::Result<WebAnswer> {
    let mut tx = db.begin().await?;
    expire_requests(&mut tx).await?;
    // The request must be to this one row of the caller's (D9: a foreign
    // id reads exactly as a missing one). `FOR UPDATE OF r` locks the ask
    // row, so a second answer cannot slip between the read and the write.
    let found: Option<(Uuid, String, Option<Value>)> = sqlx::query_as(
        "SELECT r.claim_id, r.state, r.asked FROM claim_access_requests r
         JOIN tin_claims oc ON oc.id = r.owner_claim_id AND oc.account_id = $1
         WHERE r.id = $2 AND r.owner_claim_id = $3
         FOR UPDATE OF r",
    )
    .bind(account_id)
    .bind(request_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((asker_claim_id, req_state, asked)) = found else {
        return Ok(WebAnswer::Gone);
    };
    if req_state != "open" {
        return Ok(WebAnswer::Gone);
    }
    let rows_live: Option<(String, String)> = sqlx::query_as(
        "SELECT (SELECT status FROM tin_claims WHERE id = $1), (SELECT status FROM tin_claims WHERE id = $2)",
    )
    .bind(asker_claim_id)
    .bind(claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let live = rows_live.map(|(asker, owner)| gate::is_live(&asker) && owner == "approved").unwrap_or(false);
    if !live {
        return Ok(WebAnswer::Gone);
    }
    let asked = Access::stored(asked.as_ref())?;
    let listed = profile_forms::listed(&mut *tx, claim_id).await?;
    let Ok(allowed) = access::answered(answer, Wish::default(), asked.as_ref(), listed.as_ref()) else {
        return Ok(WebAnswer::InApp);
    };
    let by_form = asked.is_some();
    let ask =
        Asked { request_id, claim_id: asker_claim_id, owner_claim_id: claim_id, owner_account_id: account_id, by_form };
    match settle(&mut tx, &ask, allowed.as_ref()).await? {
        Settled::Done | Settled::SharedAlready => {}
        Settled::WholeTin => return Ok(WebAnswer::InApp),
        Settled::TooMany => return Ok(WebAnswer::TooMany),
    }
    tx.commit().await?;
    Ok(WebAnswer::Done)
}

/// The website's revoke: the same operation as [`revoke_grant`], `false`
/// when the grant is not the account's or no longer live.
pub async fn revoke_web(db: &PgPool, account_id: Uuid, claim_id: Uuid, grant_id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE claim_grants g SET revoked_at = now() FROM tin_claims oc
         WHERE g.id = $1 AND g.owner_claim_id = $2 AND oc.id = g.owner_claim_id AND oc.account_id = $3
           AND g.revoked_at IS NULL AND g.left_at IS NULL
         RETURNING g.grantee_claim_id, (SELECT account_id FROM tin_claims WHERE id = g.grantee_claim_id)",
    )
    .bind(grant_id)
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((grantee_claim_id, grantee_account_id)) = found else {
        return Ok(false);
    };
    audit(
        &mut *tx,
        "grant_revoked",
        Audit {
            owner_account_id: Some(account_id),
            grantee_account_id: Some(grantee_account_id),
            owner_claim_id: Some(claim_id),
            grantee_claim_id: Some(grantee_claim_id),
            grant_id: Some(grant_id),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// The website's role change: the same operation as [`change_grant`].
pub async fn change_role_web(
    db: &PgPool,
    account_id: Uuid,
    claim_id: Uuid,
    grant_id: Uuid,
    role: &str,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    // As the app's change: only a live grant (both rows live) changes;
    // anything else reads as not found, without an audit line.
    let found: Option<Uuid> = sqlx::query_scalar(&format!(
        "UPDATE claim_grants g SET role = $4 FROM tin_claims oc
         WHERE g.id = $1 AND g.owner_claim_id = $2 AND oc.id = g.owner_claim_id AND oc.account_id = $3
           AND g.revoked_at IS NULL AND g.left_at IS NULL AND g.access = 'legacy'
           AND oc.{live}
           AND EXISTS (SELECT 1 FROM tin_claims gc WHERE gc.id = g.grantee_claim_id AND gc.{live})
         RETURNING (SELECT account_id FROM tin_claims WHERE id = g.grantee_claim_id)",
        live = gate::LIVE_SQL
    ))
    .bind(grant_id)
    .bind(claim_id)
    .bind(account_id)
    .bind(role)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(grantee_account_id) = found else {
        return Ok(false);
    };
    audit(
        &mut *tx,
        "role_changed",
        Audit {
            owner_account_id: Some(account_id),
            grantee_account_id: Some(grantee_account_id),
            owner_claim_id: Some(claim_id),
            grant_id: Some(grant_id),
            detail: role.to_owned(),
            ..Audit::default()
        },
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_hides_all_but_one_letter_and_the_domain() {
        assert_eq!(email_hint("rosa@example.com"), "r***@example.com");
        assert_eq!(email_hint("a@b.co"), "a***@b.co");
    }

    #[test]
    fn hashes_are_keyed() {
        let key = invite_key(&[7u8; 32]);
        let one = hash_email(&key, "rosa@example.com");
        assert_eq!(one.len(), 32);
        assert_ne!(one, hash_email(&key, "other@example.com"));
        let other_key = invite_key(&[8u8; 32]);
        assert_ne!(one, hash_email(&other_key, "rosa@example.com"));
    }
}
