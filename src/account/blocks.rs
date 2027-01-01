//! Blocking an account: what is open between the two ends at once, and the blocked
//! one asks for nothing and invites to nothing afterwards. It is not told.
//!
//! The app names the thing it has of the other account, never the account. One known
//! by a return it filed alone stays without its address, as in the list of filings.

use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::accounts::Account;
use crate::account::clients::{self, Ended};
use crate::account::oauth::Bearer;
use crate::account::rules;
use crate::account::sharing::{self, Audit};
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;

/// Something the caller has of another account.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Of {
    AccessRequest(Uuid),
    Invite(Uuid),
    Grant(Uuid),
    FirmQuestion(Uuid),
    Filing(Uuid),
    Suggestion(Uuid),
    Change(Uuid),
    Certificate(Uuid),
    Draft(Uuid),
}

impl Of {
    /// `{"grant": "…"}`: one kind and its id.
    pub(crate) fn one(thing: HashMap<String, Uuid>) -> Result<(String, Uuid, Self), ApiError> {
        let mut thing = thing.into_iter();
        if let (Some((kind, id)), None) = (thing.next(), thing.next())
            && let Some(of) = Self::named(&kind, id)
        {
            return Ok((kind, id, of));
        }
        Err(ApiError::bad_request(
            "bad_request",
            "Send one thing of the other account, such as grant or filing, with its id.",
        ))
    }

    fn named(kind: &str, id: Uuid) -> Option<Self> {
        Some(match kind {
            "access_request" => Self::AccessRequest(id),
            "invite" => Self::Invite(id),
            "grant" => Self::Grant(id),
            "firm_question" => Self::FirmQuestion(id),
            "filing" => Self::Filing(id),
            "suggestion" => Self::Suggestion(id),
            "change" => Self::Change(id),
            "certificate" => Self::Certificate(id),
            "draft" => Self::Draft(id),
            _ => return None,
        })
    }

    /// The other account of it, for `account`, and whether `account` is shown its
    /// address there. A thing that ended counts too.
    pub(crate) async fn other(self, state: &AppState, account: &Account) -> Result<(Uuid, bool), ApiError> {
        let (sql, id) = match self {
            Self::AccessRequest(id) => (
                "SELECT CASE WHEN oc.account_id = $2 THEN gc.account_id ELSE oc.account_id END, oc.account_id = $2
                 FROM claim_access_requests r JOIN tin_claims oc ON oc.id = r.owner_claim_id
                 JOIN tin_claims gc ON gc.id = r.claim_id
                 WHERE r.id = $1 AND $2 IN (oc.account_id, gc.account_id)",
                id,
            ),
            Self::Invite(id) => {
                let hash = sharing::hash_email(&sharing::invite_key(&state.config.document_key), &account.email);
                let found: Option<Uuid> = sqlx::query_scalar(
                    "SELECT c.account_id FROM claim_invites i JOIN tin_claims c ON c.id = i.owner_claim_id
                     WHERE i.id = $1 AND i.email_hash = $2 AND c.account_id <> $3",
                )
                .bind(id)
                .bind(hash)
                .bind(account.id)
                .fetch_optional(&state.db)
                .await?;
                return found.map(|other| (other, true)).ok_or_else(ApiError::not_found);
            }
            Self::Grant(id) => (
                // Who came by an invitation was shown whose it is.
                "SELECT CASE WHEN oc.account_id = $2 THEN gc.account_id ELSE oc.account_id END,
                        oc.account_id = $2 OR EXISTS (SELECT 1 FROM claim_invites i WHERE i.grant_id = g.id)
                 FROM claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id
                 JOIN tin_claims gc ON gc.id = g.grantee_claim_id
                 WHERE g.id = $1 AND $2 IN (oc.account_id, gc.account_id)",
                id,
            ),
            Self::FirmQuestion(id) => (
                "SELECT c.account_id, true FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
                 JOIN tin_claims o ON o.tin_root = c.tin_root AND o.branch_code = c.branch_code
                                  AND o.status = 'approved' AND o.account_id = $2
                 WHERE m.id = $1 AND c.account_id <> $2",
                id,
            ),
            Self::Filing(id) => (
                "SELECT f.filer_account_id, false FROM filed_returns f JOIN tin_claims fo ON fo.id = f.owner_claim_id
                 JOIN tin_claims o ON o.tin_root = fo.tin_root AND o.branch_code = fo.branch_code
                                  AND o.status = 'approved' AND o.account_id = $2
                 WHERE f.id = $1 AND f.filer_account_id <> $2",
                id,
            ),
            Self::Suggestion(id) => (
                "SELECT CASE WHEN oc.account_id = $2 THEN gc.account_id ELSE oc.account_id END, oc.account_id = $2
                 FROM profile_suggestions s JOIN claim_grants g ON g.id = s.grant_id
                 JOIN tin_claims oc ON oc.id = g.owner_claim_id JOIN tin_claims gc ON gc.id = g.grantee_claim_id
                 WHERE s.id = $1 AND $2 IN (oc.account_id, gc.account_id)",
                id,
            ),
            Self::Change(id) => (
                "SELECT firm_id, true FROM profile_changes WHERE id = $1 AND account_id = $2 AND firm_id IS NOT NULL",
                id,
            ),
            // The owner's, read on a share. One that another account sent is its suggestion
            // or change.
            Self::Certificate(id) => (
                "SELECT oc.account_id, false FROM cor_certificates p JOIN tin_claims oc ON oc.id = p.claim_id
                 WHERE p.id = $1 AND EXISTS (
                     SELECT 1 FROM claim_grants g JOIN tin_claims gc ON gc.id = g.grantee_claim_id
                     WHERE g.owner_claim_id = oc.id AND g.profile AND g.access <> 'legacy' AND gc.account_id = $2)",
                id,
            ),
            Self::Draft(id) => {
                ("SELECT firm_id, true FROM firm_drafts WHERE id = $1 AND account_id = $2 AND firm_id IS NOT NULL", id)
            }
        };
        sqlx::query_as(sql).bind(id).bind(account.id).fetch_optional(&state.db).await?.ok_or_else(ApiError::not_found)
    }
}

/// Whether `account_id` blocked `other`.
pub(crate) async fn blocked(db: impl PgExecutor<'_>, account_id: Uuid, other: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM account_blocks WHERE account_id = $1 AND blocked_id = $2)")
        .bind(account_id)
        .bind(other)
        .fetch_one(db)
        .await
}

/// That neither of the accounts of two rows blocked the other.
pub(crate) fn none_between(one: &str, other: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM account_blocks b
                     WHERE (b.account_id = {one}.account_id AND b.blocked_id = {other}.account_id)
                        OR (b.account_id = {other}.account_id AND b.blocked_id = {one}.account_id))"
    )
}

/// The `409` of inviting an account that the caller blocked. One without its address is
/// not told apart: the answer would say whose it is.
pub(crate) async fn check_not_blocked_by(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    other_email: &str,
) -> Result<(), ApiError> {
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_blocks b JOIN accounts a ON a.id = b.blocked_id
                        WHERE b.account_id = $1 AND b.named AND a.email = $2)",
    )
    .bind(account_id)
    .bind(other_email)
    .fetch_one(db)
    .await?;
    if blocked {
        return Err(ApiError::conflict("you_blocked", "You blocked this account. Unblock it first."));
    }
    Ok(())
}

/// What a block ended.
#[derive(Default)]
struct Closed {
    requests: usize,
    invites: usize,
    shares: usize,
}

/// Ends what is open between the two, each as its own answer would.
async fn close(
    tx: &mut PgConnection,
    key: &[u8; 32],
    account: &Account,
    (other, named): (Uuid, bool),
) -> Result<Closed, ApiError> {
    let mut closed = Closed::default();
    let asks: Vec<(Uuid, Uuid, Uuid, bool)> = sqlx::query_as(
        "UPDATE claim_access_requests r
         SET state = CASE WHEN oc.account_id = $1 THEN 'declined' ELSE 'taken_back' END, answered_at = now()
         FROM tin_claims oc, tin_claims gc
         WHERE r.state = 'open' AND oc.id = r.owner_claim_id AND gc.id = r.claim_id
           AND ((oc.account_id = $1 AND gc.account_id = $2) OR (oc.account_id = $2 AND gc.account_id = $1))
         RETURNING r.id, oc.id, gc.id, oc.account_id = $1",
    )
    .bind(account.id)
    .bind(other)
    .fetch_all(&mut *tx)
    .await?;
    let between = |mine: bool| if mine { (account.id, other) } else { (other, account.id) };
    for (request_id, owner_claim_id, claim_id, mine) in asks {
        let (owner, grantee) = between(mine);
        let line = Audit {
            owner_account_id: Some(owner),
            grantee_account_id: Some(grantee),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            request_id: Some(request_id),
            ..Audit::default()
        };
        sharing::audit(&mut *tx, if mine { "answered" } else { "taken_back" }, line).await?;
        closed.requests += 1;
    }
    let other_email: String =
        sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1").bind(other).fetch_one(&mut *tx).await?;
    let key = sharing::invite_key(key);
    for (from, to, state, action) in [
        (other, &account.email, "declined", "invite_declined"),
        (account.id, &other_email, "revoked", "invite_revoked"),
    ] {
        // The caller sees its own invitations with their addresses: one that ends with the
        // block would say who an account without its address is. It opens for nobody meanwhile.
        if from == account.id && !named {
            continue;
        }
        let ended: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE claim_invites i SET state = $3, answered_at = now() FROM tin_claims c
             WHERE i.state = 'open' AND c.id = i.owner_claim_id AND c.account_id = $1 AND i.email_hash = $2
             RETURNING i.id, c.id",
        )
        .bind(from)
        .bind(sharing::hash_email(&key, to))
        .bind(state)
        .fetch_all(&mut *tx)
        .await?;
        for (invite_id, owner_claim_id) in ended {
            let line = Audit {
                owner_account_id: Some(from),
                owner_claim_id: Some(owner_claim_id),
                invite_id: Some(invite_id),
                ..Audit::default()
            };
            sharing::audit(&mut *tx, action, line).await?;
            closed.invites += 1;
        }
    }
    let grants: Vec<(Uuid, Uuid, Uuid, bool)> = sqlx::query_as(
        "UPDATE claim_grants g
         SET revoked_at = CASE WHEN oc.account_id = $1 THEN now() END,
             left_at = CASE WHEN oc.account_id = $2 THEN now() END
         FROM tin_claims oc, tin_claims gc
         WHERE g.revoked_at IS NULL AND g.left_at IS NULL AND oc.id = g.owner_claim_id AND gc.id = g.grantee_claim_id
           AND ((oc.account_id = $1 AND gc.account_id = $2) OR (oc.account_id = $2 AND gc.account_id = $1))
         RETURNING g.id, oc.id, gc.id, oc.account_id = $1",
    )
    .bind(account.id)
    .bind(other)
    .fetch_all(&mut *tx)
    .await?;
    for (grant_id, owner_claim_id, claim_id, mine) in grants {
        let (owner, grantee) = between(mine);
        let line = Audit {
            owner_account_id: Some(owner),
            grantee_account_id: Some(grantee),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            grant_id: Some(grant_id),
            ..Audit::default()
        };
        sharing::audit(&mut *tx, if mine { "grant_revoked" } else { "left" }, line).await?;
        closed.shares += 1;
    }
    // A firm that filed for the TIN as for a client, before its owner answered.
    let lines: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(&format!(
        "SELECT c.id, o.id, o.account_id = $1 FROM managed_tins m
         JOIN tin_claims c ON c.id = m.claim_id AND c.{}
         JOIN tin_claims o ON o.tin_root = c.tin_root AND o.branch_code = c.branch_code AND o.status = 'approved'
         WHERE m.ended_at IS NULL
           AND ((o.account_id = $1 AND c.account_id = $2) OR (o.account_id = $2 AND c.account_id = $1))
         FOR UPDATE OF m",
        gate::LIVE_SQL
    ))
    .bind(account.id)
    .bind(other)
    .fetch_all(&mut *tx)
    .await?;
    for (claim_id, owner_claim_id, mine) in lines {
        clients::end(&mut *tx, claim_id, if mine { Ended::Ended } else { Ended::ByFirm }).await?;
        let (owner, grantee) = between(mine);
        let line = Audit {
            owner_account_id: Some(owner),
            grantee_account_id: Some(grantee),
            owner_claim_id: Some(owner_claim_id),
            grantee_claim_id: Some(claim_id),
            ..Audit::default()
        };
        sharing::audit(&mut *tx, "ended", line).await?;
        closed.shares += 1;
    }
    // Nor do returns filed before go to the other one's account.
    sqlx::query(
        "UPDATE tin_claims SET gives_owner_to = NULL
         WHERE (account_id = $1 AND gives_owner_to = $2) OR (account_id = $2 AND gives_owner_to = $1)",
    )
    .bind(account.id)
    .bind(other)
    .execute(&mut *tx)
    .await?;
    Ok(closed)
}

#[derive(sqlx::FromRow)]
struct Block {
    id: Uuid,
    email: Option<String>,
    firm_name: Option<String>,
    created_at: OffsetDateTime,
}

impl Block {
    fn json(self) -> Value {
        json!({
            "id": self.id,
            "email": self.email,
            "name": self.firm_name,
            "created_at": self.created_at.unix_timestamp(),
        })
    }
}

const BLOCKS: &str = "SELECT b.id, CASE WHEN b.named THEN a.email END AS email,
        CASE WHEN b.named THEN a.firm_name END AS firm_name, b.created_at
    FROM account_blocks b JOIN accounts a ON a.id = b.blocked_id WHERE b.account_id = $1";

/// `POST /api/blocks`: `201` with the block and how much it ended, which is not said of an
/// account without its address.
pub async fn add(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let account = &bearer.account;
    rules::check_offered(&state, account.id).await?;
    let thing = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with one id."))?;
    let (_, _, of) = Of::one(thing)?;
    let (other, named) = of.other(&state, account).await?;
    let mut tx = state.db.begin().await?;
    // Both accounts, so that nothing new starts between them meanwhile.
    let held: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM accounts WHERE id IN ($1, $2) ORDER BY id FOR UPDATE")
        .bind(account.id)
        .bind(other)
        .fetch_all(&mut *tx)
        .await?;
    if held.len() != 2 {
        return Err(ApiError::not_found());
    }
    // One known by its address and one known without it are two blocks, so that the second
    // does not say who the first is.
    sqlx::query(
        "INSERT INTO account_blocks (account_id, blocked_id, named) VALUES ($1, $2, $3)
         ON CONFLICT (account_id, blocked_id, named) DO NOTHING",
    )
    .bind(account.id)
    .bind(other)
    .bind(named)
    .execute(&mut *tx)
    .await?;
    let closed = close(&mut tx, &state.config.document_key, account, (other, named)).await?;
    let block: Block = sqlx::query_as(&format!("{BLOCKS} AND b.blocked_id = $2 AND b.named = $3"))
        .bind(account.id)
        .bind(other)
        .bind(named)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(account = %account.id, blocked = %other, "an account blocked");
    let ended =
        named.then(|| json!({ "requests": closed.requests, "invites": closed.invites, "shares": closed.shares }));
    Ok((StatusCode::CREATED, Json(json!({ "block": block.json(), "ended": ended }))).into_response())
}

/// `GET /api/blocks`, the newest first.
pub async fn list(State(state): State<AppState>, bearer: Bearer) -> Result<Json<Value>, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    rules::check_offered(&state, bearer.account.id).await?;
    let blocks: Vec<Block> = sqlx::query_as(&format!("{BLOCKS} ORDER BY b.created_at DESC, b.id"))
        .bind(bearer.account.id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(json!({ "blocks": blocks.into_iter().map(Block::json).collect::<Vec<_>>() })))
}

/// `DELETE /api/blocks/{id}`, in every setting. What the block ended stays ended.
pub async fn remove(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    bearer: Bearer,
) -> Result<StatusCode, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let gone = sqlx::query("DELETE FROM account_blocks WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(bearer.account.id)
        .execute(&state.db)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}
