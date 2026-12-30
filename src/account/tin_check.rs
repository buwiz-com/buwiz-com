//! What the staff's TIN check helper reads: the TIN claims waiting for
//! review, one a call, oldest first, with what the BIR's own TIN
//! verification asks for. It decides nothing: approving, rejecting and
//! sending back stay on the claim's staff page. See docs/accounts.md, "The
//! TIN check helper".

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use http::header::CACHE_CONTROL;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::account::claims::{self, CLAIM_COLUMNS, ClaimRow};
use crate::account::oauth::{BANNED_MESSAGE, SCOPE_TIN_CHECK, SigningOut};
use crate::account::person;
use crate::account::roles::{self, Power};
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::ocr;

/// Where staff approve the helper's sign-in.
pub const APPROVE_PAGE: &str = "/device/tin-check";

/// The queue's own order ([`crate::account::staff::QueueFilter::Waiting`]).
const WAITING_SINCE: &str = "coalesce(c.resent_at, c.submitted_at, c.created_at)";

#[derive(Deserialize)]
pub struct Waiting {
    /// The claim after this one, for a claim the helper leaves for later.
    #[serde(default)]
    after: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct Next {
    #[sqlx(flatten)]
    claim: ClaimRow,
    test_account: bool,
}

/// `GET /api/staff/claims/waiting`: how many claims wait, and the oldest one
/// (or the one after `after`), or `null`. The person who approved the
/// sign-in must still be staff who review claims at every read, and each
/// claim given out leaves a line in `claim_audit` that names them. Never a
/// paper: the claim's page, which shows them, is linked.
pub async fn waiting(
    State(state): State<AppState>,
    SigningOut { bearer, banned }: SigningOut,
    Query(query): Query<Waiting>,
) -> Result<Response, ApiError> {
    if bearer.scope != SCOPE_TIN_CHECK {
        return Err(ApiError::forbidden("insufficient_scope", "Only the TIN check helper reads the waiting TINs."));
    }
    if banned {
        return Err(ApiError::forbidden("account_banned", BANNED_MESSAGE));
    }
    if !state.config.claim_person {
        return Err(ApiError::forbidden("tin_check_off", "The TIN check helper is not in use yet."));
    }
    let mut tx = state.db.begin().await?;
    if !roles::may(&mut tx, &state.config, bearer.account.id, Power::Review).await? {
        return Err(ApiError::forbidden("not_staff", "Only Buwiz staff who review TINs can read these."));
    }
    let waiting: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tin_claims WHERE status = 'pending'").fetch_one(&mut *tx).await?;
    if let Some(after) = query.after {
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tin_claims WHERE id = $1)")
            .bind(after)
            .fetch_one(&mut *tx)
            .await?;
        if !known {
            return Err(ApiError::not_found_msg("claim_not_found", "That claim is gone. Ask again without `after`."));
        }
    }
    // Locked, so a claim decided meanwhile is not given out.
    let next: Option<Next> = sqlx::query_as(&format!(
        "SELECT {CLAIM_COLUMNS}, a.test_account
         FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.status = 'pending'
           AND ($1::uuid IS NULL OR ({WAITING_SINCE}, c.id) > (SELECT {WAITING_SINCE}, c.id FROM tin_claims c WHERE c.id = $1))
         ORDER BY {WAITING_SINCE}, c.id
         LIMIT 1
         FOR UPDATE OF c"
    ))
    .bind(query.after)
    .fetch_optional(&mut *tx)
    .await?;
    let claim = match next {
        Some(next) => {
            let person = person::of_claim(&mut *tx, &state.config.document_key, next.claim.id)
                .await
                .map_err(ApiError::Internal)?;
            let reading = ocr::for_claim(&mut *tx, next.claim.id).await?;
            claims::audit_tin_check(&mut tx, next.claim.id, &bearer.account).await?;
            Some(claim_json(&state.config.account_origin, &next, person.as_ref(), reading.as_ref()))
        }
        None => None,
    };
    tx.commit().await?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(json!({ "waiting": waiting, "claim": claim }))).into_response())
}

fn claim_json(
    origin: &str,
    Next { claim, test_account }: &Next,
    person: Option<&person::Person>,
    reading: Option<&ocr::Reading>,
) -> Value {
    let read = reading.and_then(|reading| {
        let fields = &reading.fields.as_ref()?.0;
        Some(json!({
            "document": reading.document_kind,
            "tin": fields.tin,
            "name": fields.name,
            "birth_date": fields.birth_date,
        }))
    });
    json!({
        "id": claim.id,
        "kind": claim.kind,
        "tin": claim.tin().to_string(),
        "registered_name": claim.registered_name,
        "waiting_since": claim.resent_at.or(claim.submitted_at).unwrap_or(claim.created_at).unix_timestamp(),
        "test_account": test_account,
        "person": person,
        "read": read,
        "page": format!("{origin}/staff/claims/{}", claim.id),
    })
}
