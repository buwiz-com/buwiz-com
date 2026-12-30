//! Tickets: the Gatekeeper's signed permission to send one return.
//!
//! `POST /api/tickets`, signed by a device, answers a compact JWS (`EdDSA`,
//! `typ: buwiz-ticket+jwt`) that expires in five minutes and binds the
//! account, device, TIN, form, period, the SHA-256 of the plaintext XML,
//! the confirmation email and a `jti`. The Sender checks it before it opens
//! the sealed return, and a ticket works once.

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use ed25519_dalek::{SigningKey, VerifyingKey};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::tin::Tin;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::devices::Signed;
use crate::filing::gate;
use crate::filing::jws;
use crate::filing::record;
use crate::filing::submissions::parse_filename;

pub const TYP: &str = "buwiz-ticket+jwt";
pub const AUDIENCE: &str = "buwiz-sender";
pub const TTL_SECONDS: i64 = 300;
/// Tickets per account (and per device) in an hour.
const HOURLY_QUOTA: i64 = 30;
/// Tickets per TIN in a day.
const DAILY_TIN_QUOTA: i64 = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketClaims {
    pub iss: String,
    pub aud: String,
    pub sub: Uuid,
    pub account_id: Uuid,
    pub device_id: Uuid,
    /// 14 digits: the 9-digit root and the 5-digit branch.
    pub tin: String,
    pub form: String,
    pub period: String,
    /// SHA-256 of the plaintext XML, lowercase hex.
    pub payload_sha256: String,
    pub email: String,
    pub jti: Uuid,
    pub iat: i64,
    pub exp: i64,
}

impl TicketClaims {
    /// The eBIRForms file name the ticket allows.
    pub fn filename(&self) -> String {
        format!("{}-{}-{}#{}#.xml", self.tin, self.form, self.period, self.email)
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TicketError {
    #[error("the ticket is not valid: {0}")]
    Invalid(String),
    #[error("the ticket expired; ask for a new one")]
    Expired,
}

pub fn sign(key: &SigningKey, claims: &TicketClaims) -> String {
    jws::sign(key, TYP, &serde_json::to_value(claims).expect("claims serialize"))
}

/// Signature, type, audience and expiry. Single use is the caller's.
pub fn verify(keys: &[VerifyingKey], ticket: &str, now: i64) -> Result<TicketClaims, TicketError> {
    let value = jws::verify(keys, TYP, ticket).map_err(|error| TicketError::Invalid(error.to_string()))?;
    let claims: TicketClaims =
        serde_json::from_value(value).map_err(|_| TicketError::Invalid("claims are missing".into()))?;
    if claims.aud != AUDIENCE || claims.sub != claims.account_id {
        return Err(TicketError::Invalid("wrong audience".into()));
    }
    if claims.exp <= now {
        return Err(TicketError::Expired);
    }
    Ok(claims)
}

#[derive(Deserialize)]
pub struct TicketRequest {
    tin: String,
    form: String,
    period: String,
    payload_sha256: String,
    email: String,
    idempotency_key: String,
    /// Whether the return is marked amended. Apps from before the filing
    /// record leave it out.
    amended: Option<bool>,
}

#[derive(sqlx::FromRow)]
struct Previous {
    jti: Uuid,
    device_id: Uuid,
    claim_id: Uuid,
    /// The TIN was the asked one, whichever of the account's rows held it.
    same_tin: bool,
    form_type: String,
    period: String,
    payload_sha256: Vec<u8>,
    email: String,
    jws: String,
    expires_at: OffsetDateTime,
    submission_status: Option<String>,
    used_at: Option<OffsetDateTime>,
    set_aside: bool,
}

/// `POST /api/tickets`.
pub async fn issue(State(state): State<AppState>, signed: Signed<TicketRequest>) -> Result<Response, ApiError> {
    let Signed { bearer, device, body: request } = signed;
    // A test TIN too: the gate lets it through, and the Sender dry-runs it.
    let tin = Tin::parse_combined_any(&request.tin)
        .map_err(|_| ApiError::bad_request("bad_tin", "tin must be the 9-digit root and the branch code"))?;
    let tin_digits = format!("{}{}", tin.root(), tin.branch());
    let filename = format!("{tin_digits}-{}-{}#{}#.xml", request.form, request.period, request.email);
    parse_filename(&filename)
        .map_err(|_| ApiError::bad_request("bad_return", "form, period or email is not valid for a BIR return"))?;
    let sha = request.payload_sha256.to_ascii_lowercase();
    let digest = (sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| (0..32).map(|i| u8::from_str_radix(&sha[2 * i..2 * i + 2], 16).expect("hex")).collect::<Vec<u8>>())
        .ok_or(ApiError::bad_request("bad_payload_sha256", "payload_sha256 must be 64 hex digits"))?;
    let key = request.idempotency_key.as_str();
    if key.is_empty() || key.len() > 100 {
        return Err(ApiError::bad_request("bad_idempotency_key", "idempotency_key must be 1 to 100 characters"));
    }

    gate::account_sends(&state.db, bearer.account.id).await?;
    let claim_id = gate::own(&state.db, bearer.account.id, &tin, state.config.managed_tins).await?.sendable()?;
    access::check_form(&state.db, claim_id, &request.form).await?;

    let previous: Option<Previous> = sqlx::query_as(
        "SELECT t.jti, t.device_id, t.claim_id, c.tin_root = $3 AND c.branch_code = $4 AS same_tin,
                t.form_type, t.period, t.payload_sha256, t.email, t.jws, t.expires_at,
                s.status AS submission_status, t.used_at,
                EXISTS (SELECT 1 FROM filed_returns f WHERE f.ticket_jti = t.jti AND f.state = 'not_filed') AS set_aside
         FROM tickets t JOIN tin_claims c ON c.id = t.claim_id LEFT JOIN submissions s ON s.id = t.submission_id
         WHERE t.account_id = $1 AND t.idempotency_key = $2 ORDER BY t.created_at DESC LIMIT 1",
    )
    .bind(bearer.account.id)
    .bind(key)
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_optional(&state.db)
    .await?;
    // The unused ticket of a row that ended, once the TIN was added again.
    let mut left_over = None;
    if let Some(previous) = previous {
        let same = previous.same_tin
            && previous.form_type == request.form
            && previous.period == request.period
            && previous.payload_sha256 == digest
            && previous.email == request.email;
        if !same {
            return Err(ApiError::conflict(
                "idempotency_mismatch",
                "This return changed since it was last sent. Open it, save it and send it again.",
            ));
        }
        let live = previous.expires_at > OffsetDateTime::now_utc();
        // A send that failed, expired, or never started before its ticket
        // ran out may be tried again with a new ticket, and so may one the
        // filing record set aside: its unused ticket was taken over, or the
        // person said that a send which broke off never arrived. Anything
        // else may have reached BIR.
        let retryable = match previous.submission_status.as_deref() {
            Some("failed" | "expired") => true,
            Some("ready") => !live,
            Some("unknown") => previous.set_aside,
            Some(_) => false,
            None => previous.used_at.is_none() || previous.set_aside,
        };
        if !retryable {
            return Err(already_submitted());
        }
        let same_row = previous.claim_id == claim_id;
        if previous.used_at.is_none() && !same_row {
            left_over = Some(previous.jti);
        }
        if previous.used_at.is_none() && live && same_row && previous.device_id == device.id {
            return Ok(Json(ticket_answer(&previous.jws, previous.expires_at, None)).into_response());
        }
    }

    let quotas: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE account_id = $1 AND created_at > now() - interval '1 hour'),
                count(*) FILTER (WHERE device_id = $2 AND created_at > now() - interval '1 hour'),
                count(*) FILTER (WHERE claim_id = $3 AND created_at > now() - interval '1 day')
         FROM tickets WHERE account_id = $1 AND created_at > now() - interval '1 day'",
    )
    .bind(bearer.account.id)
    .bind(device.id)
    .bind(claim_id)
    .fetch_one(&state.db)
    .await?;
    if quotas.0 >= HOURLY_QUOTA || quotas.1 >= HOURLY_QUOTA || quotas.2 >= DAILY_TIN_QUOTA {
        return Err(ApiError::Client {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "quota_exceeded",
            message: "too many sends in a short time; try again later",
        });
    }

    let now = OffsetDateTime::now_utc();
    let jti = Uuid::new_v4();
    let claims = TicketClaims {
        iss: state.config.account_origin.clone(),
        aud: AUDIENCE.to_owned(),
        sub: bearer.account.id,
        account_id: bearer.account.id,
        device_id: device.id,
        tin: tin_digits,
        form: request.form.clone(),
        period: request.period.clone(),
        payload_sha256: sha,
        email: request.email.clone(),
        jti,
        iat: now.unix_timestamp(),
        exp: now.unix_timestamp() + TTL_SECONDS,
    };
    let ticket = sign(&state.ticket_key, &claims);
    let expires_at = OffsetDateTime::from_unix_timestamp(claims.exp).expect("valid time");
    // The ticket and its grant audit write in one transaction: neither
    // lands without the other.
    let mut tx = state.db.begin().await?;
    if let Some(old) = left_over
        && !record::let_go(&mut tx, old).await?
    {
        return Err(already_submitted());
    }
    let warning = record::hold(
        &mut tx,
        &state.config,
        &record::Asked {
            account_id: bearer.account.id,
            device_id: device.id,
            claim_id,
            tin: &tin,
            form: &request.form,
            period: &request.period,
            amended: request.amended,
            jti,
            expires_at,
        },
    )
    .await?;
    sqlx::query(
        "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
             idempotency_key, jws, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(jti)
    .bind(bearer.account.id)
    .bind(device.id)
    .bind(claim_id)
    .bind(&request.form)
    .bind(&request.period)
    .bind(&digest)
    .bind(&request.email)
    .bind(key)
    .bind(&ticket)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    // A ticket made under a grant (D34): the claim is the sender's own row,
    // so a grant made the send possible exactly when that row is not itself
    // approved. The audit names both accounts and both rows, ids only.
    if let Some(grant) = crate::account::sharing::live_file_grant(&mut *tx, claim_id).await? {
        let own_row: Option<String> = sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1")
            .bind(claim_id)
            .fetch_optional(&mut *tx)
            .await?;
        if own_row.as_deref() != Some("approved") {
            let owner_account: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1")
                .bind(grant.owner_claim_id)
                .fetch_optional(&mut *tx)
                .await?;
            crate::account::sharing::audit(
                &mut *tx,
                "filed",
                crate::account::sharing::Audit {
                    owner_account_id: owner_account,
                    grantee_account_id: Some(bearer.account.id),
                    owner_claim_id: Some(grant.owner_claim_id),
                    grantee_claim_id: Some(claim_id),
                    grant_id: Some(grant.id),
                    ticket_jti: Some(jti),
                    ..crate::account::sharing::Audit::default()
                },
            )
            .await?;
        }
    }
    tx.commit().await?;
    tracing::info!(%jti, account = %bearer.account.id, device = %device.id, form = %request.form, "ticket issued");
    Ok((StatusCode::CREATED, Json(ticket_answer(&ticket, expires_at, warning))).into_response())
}

fn already_submitted() -> ApiError {
    ApiError::conflict(
        "already_submitted",
        "This return was already sent, or may have been. Check for the BIR's confirmation email first.",
    )
}

fn ticket_answer(ticket: &str, expires_at: OffsetDateTime, warning: Option<serde_json::Value>) -> serde_json::Value {
    let claims = jws::claims_unverified(ticket).unwrap_or_default();
    let mut answer = json!({ "ticket": ticket, "jti": claims["jti"], "expires_at": expires_at.unix_timestamp() });
    if let Some(warning) = warning {
        answer["warning"] = warning;
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(exp: i64) -> TicketClaims {
        let account = Uuid::new_v4();
        TicketClaims {
            iss: "http://localhost".into(),
            aud: AUDIENCE.into(),
            sub: account,
            account_id: account,
            device_id: Uuid::new_v4(),
            tin: "00012345300000".into(),
            form: "1701Qv2018".into(),
            period: "2026Q1".into(),
            payload_sha256: "00".repeat(32),
            email: "juana@example.com".into(),
            jti: Uuid::new_v4(),
            iat: exp - TTL_SECONDS,
            exp,
        }
    }

    #[test]
    fn tickets_expire_and_bind_their_file_name() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let fresh = claims(2_000);
        let ticket = sign(&key, &fresh);
        assert_eq!(verify(&[key.verifying_key()], &ticket, 1_000).unwrap(), fresh);
        assert_eq!(verify(&[key.verifying_key()], &ticket, 2_000), Err(TicketError::Expired));
        assert!(parse_filename(&fresh.filename()).is_ok(), "{}", fresh.filename());
        let other = SigningKey::from_bytes(&[2; 32]);
        assert!(matches!(verify(&[other.verifying_key()], &ticket, 1_000), Err(TicketError::Invalid(_))));
    }
}
