//! The BIR app's papers API — section 8 of `docs/relay-protocol.md`, on
//! the binding server design in `docs/design/1.0.1-account-profiles.md`:
//! every endpoint hangs off `/api/tax-profiles/{id}`, `{id}` always one
//! of the caller's own rows. Add or replace a paper by kind, remove an
//! optional one, send the papers for review, read the row back with its
//! `verification` — and the one-time phone link (the hand-off) that lets a
//! desktop's owner photograph the papers with a phone.
//!
//! The endpoints are the BIR app's alone (`app` scope). Papers are bytes:
//! their type is sniffed, never the headers; `selfie` takes an image only,
//! every other kind an image or a PDF. A practice account reads but never
//! writes (`403 account_practice`); a test TIN takes no papers and no
//! hand-off (`400 test_tin`). Rate limits are per sign-in, in memory, as
//! the TIN list's own.

use std::net::IpAddr;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::claims::{self, ClaimKind, DocumentKind, Upload};
use crate::account::notice::Notice;
use crate::account::oauth::Bearer;
use crate::account::person::{self, Typed};
use crate::account::roles;
use crate::account::tin::Tin;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::ocr;
use crate::uptime::keys::RateLimiter;

/// A refusal, in the shape of every API error, with `Retry-After` where it
/// applies. Never cached. (As pin_reset's, which this mirrors.)
#[derive(Debug)]
pub enum Refusal {
    Api(ApiError),
}

impl From<ApiError> for Refusal {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        Self::Api(error.into())
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut response = match self {
            Self::Api(error) => error.into_response(),
        };
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

/// An answer that is not kept.
fn answer(body: Value) -> Response {
    let mut response = Json(body).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn too_many(wait: Duration) -> Refusal {
    ApiError::rate_limited(wait).into()
}

/// A write gate shared by papers, send-for-review and the hand-off: the
/// row is the caller's own (any other id `404`, never a `403` that says it
/// exists), a practice account never writes and a test TIN takes none of
/// this.
async fn own_row(db: &PgPool, state: &AppState, bearer: &Bearer, claim_id: Uuid) -> Result<(), Refusal> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT tin_root, branch_code FROM tin_claims WHERE id = $1 AND account_id = $2")
            .bind(claim_id)
            .bind(bearer.account.id)
            .fetch_optional(db)
            .await?;
    let Some((tin_root, branch_code)) = row else {
        return Err(ApiError::not_found().into());
    };
    let practice: bool =
        sqlx::query_scalar(&format!("SELECT {} FROM accounts a WHERE a.id = $1", roles::fixed_code_sql("a", "$2")))
            .bind(bearer.account.id)
            .bind(&state.config.admin_emails)
            .fetch_one(db)
            .await?;
    if practice {
        return Err(ApiError::Refused {
            status: StatusCode::FORBIDDEN,
            code: "account_practice",
            message: "Buwiz never reviews or shares papers for a practice account.".to_owned(),
        }
        .into());
    }
    let tin = Tin::parse_any(&tin_root, &branch_code).expect("stored TINs have the shape of one");
    if tin.is_test() {
        return Err(ApiError::bad_request("test_tin", "A test TIN takes no papers and no hand-off.").into());
    }
    Ok(())
}

/// The row's own check for reads, `404` alike for every id not the
/// caller's own.
async fn own_row_read(
    db: &PgPool,
    bearer: &Bearer,
    claim_id: Uuid,
) -> Result<(String, String, Vec<String>, Option<String>), Refusal> {
    let row: Option<(String, String, Vec<String>, Option<String>)> =
        sqlx::query_as("SELECT kind, status, fix_reasons, fix_note FROM tin_claims WHERE id = $1 AND account_id = $2")
            .bind(claim_id)
            .bind(bearer.account.id)
            .fetch_optional(db)
            .await?;
    Ok(row.ok_or(ApiError::not_found())?)
}

/// The `verification` object of a single-row read: the kinds the row's
/// kind of TIN requires (D18), `required_if_company` for a business row,
/// the papers present and the fix staff sent it back with.
async fn verification_json(
    db: &PgPool,
    claim_id: Uuid,
    kind: &str,
    status: &str,
    fix_reasons: &[String],
    fix_note: &Option<String>,
) -> sqlx::Result<Value> {
    let claim_kind = ClaimKind::parse(kind).expect("stored kinds are valid");
    let documents: Vec<(String, String, String, i32, String)> = sqlx::query_as(
        "SELECT kind, filename, content_type, size_bytes, encode(sha256, 'hex') FROM claim_documents
         WHERE claim_id = $1 AND purged_at IS NULL ORDER BY kind",
    )
    .bind(claim_id)
    .fetch_all(db)
    .await?;
    let fix = if status == "needs_fix" {
        json!({
            "reasons": fix_reasons
                .iter()
                .filter_map(|code| {
                    claims::fix_reason(code)
                        .map(|(label, message)| json!({ "code": code, "label": label, "message": message }))
                })
                .collect::<Vec<_>>(),
            "note": fix_note.clone().unwrap_or_default(),
        })
    } else {
        Value::Null
    };
    Ok(json!({
        "required": claim_kind.required().iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
        "required_if_company": if claim_kind == ClaimKind::Business { vec!["authority"] } else { vec![] },
        "documents": documents
            .iter()
            .map(|(kind, filename, content_type, size_bytes, sha256)| {
                json!({
                    "kind": kind,
                    "filename": filename,
                    "content_type": content_type,
                    "size_bytes": size_bytes,
                    "sha256": sha256,
                })
            })
            .collect::<Vec<_>>(),
        "fix": fix,
    }))
}

/// `GET /api/tax-profiles/{id}` — the row exactly as the TIN list shows
/// it, ended rows too, plus `verification` (section 8.1).
pub async fn get_profile(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    let mail_visible = crate::filing::tin_mail::address_visible(&state, &bearer).await?;
    let Some(mut profile) = claims::api_profile(
        &state.db,
        &state.config.document_key,
        bearer.account.id,
        claim_id,
        true,
        &state.config.account_origin,
        mail_visible,
    )
    .await?
    else {
        return Err(ApiError::not_found().into());
    };
    let (kind, status, fix_reasons, fix_note) = own_row_read(&state.db, &bearer, claim_id).await?;
    profile["verification"] = verification_json(&state.db, claim_id, &kind, &status, &fix_reasons, &fix_note).await?;
    let person = person::of_claim(&state.db, &state.config.document_key, claim_id).await.map_err(ApiError::Internal)?;
    profile["verification"]["person"] = json!(person);
    Ok(answer(json!({ "profile": profile })))
}

/// A document kind in the path: one of the six stored ones. Unknown reads
/// `404` alike with every id not the caller's own; `supporting` is known
/// but stays on the website, so it is `400 wrong_documents` (the review
/// of #97).
fn path_kind(raw: &str) -> Result<DocumentKind, Refusal> {
    match DocumentKind::parse(raw) {
        Some(DocumentKind::Supporting) => {
            Err(ApiError::bad_request("wrong_documents", Notice::WrongDocuments.message()).into())
        }
        Some(kind) => Ok(kind),
        None => Err(ApiError::not_found().into()),
    }
}

fn refusal(error: claims::SubmitError) -> Refusal {
    match error {
        claims::SubmitError::Invalid(notice) => notice_refusal(notice),
        claims::SubmitError::Internal(error) => Refusal::Api(ApiError::Internal(error)),
    }
}

fn notice_refusal(notice: Notice) -> Refusal {
    let status = match notice {
        Notice::ClaimMissing => return ApiError::not_found().into(),
        Notice::FileTooBig => StatusCode::PAYLOAD_TOO_LARGE,
        Notice::FilesLocked
        | Notice::ClaimAlreadyPending
        | Notice::FileRequired
        | Notice::FixNeedsChange
        | Notice::FixNeedsNewFile
        | Notice::PersonMissing
        | Notice::NeedTinId
        | Notice::NeedSelfie
        | Notice::Need2303
        | Notice::NeedId => StatusCode::CONFLICT,
        // A PDF selfie is a type refusal of the `file_type` family: the
        // closed list of section 8.7 knows no photos-only code.
        _ => StatusCode::BAD_REQUEST,
    };
    // Photos-only reads as file_type in the API's closed list, and a fix
    // that needs a new file as fix_needs_change, with its own sentence.
    let code = match notice {
        Notice::PhotosOnly => "file_type",
        Notice::FixNeedsNewFile => "fix_needs_change",
        _ => notice.code(),
    };
    Refusal::Api(ApiError::Refused { status, code, message: notice.message().to_owned() })
}

#[derive(Deserialize)]
pub struct UploadQuery {
    filename: Option<String>,
}

/// `PUT /api/tax-profiles/{id}/documents/{kind}` — add or replace one
/// paper, its bytes the body. Read with a cap of our own, so a body over
/// the limit answers `413 file_too_big` in the error shape, never axum's
/// plain text.
pub async fn put_document(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, kind)): Path<(Uuid, String)>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    let kind = path_kind(&kind)?;
    let bytes = to_bytes(body, claims::MAX_FILE_BYTES + 1).await.map_err(|_| notice_refusal(Notice::FileTooBig))?;
    own_row(&state.db, &state, &bearer, claim_id).await?;
    let filename = query.filename.filter(|name| !name.trim().is_empty()).unwrap_or_else(|| kind.as_str().to_owned());
    let upload = Upload { kind, filename, bytes: bytes.to_vec() };
    let (document_id, _) = claims::put_document(
        &state.db,
        &state.documents,
        &state.config.document_key,
        &bearer.account,
        claim_id,
        upload,
        "app",
    )
    .await
    .map_err(refusal)?;
    let claim: Option<(String,)> =
        sqlx::query_as("SELECT status FROM tin_claims WHERE id = $1").bind(claim_id).fetch_optional(&state.db).await?;
    let status = claim.map(|row| row.0).unwrap_or_default();
    if matches!(status.as_str(), "pending" | "needs_fix") {
        ocr::queue_claim(&state, claim_id).await;
    }
    let document: (String, String, String, i32, String) = sqlx::query_as(
        "SELECT kind, filename, content_type, size_bytes, encode(sha256, 'hex') FROM claim_documents WHERE id = $1",
    )
    .bind(document_id)
    .fetch_one(&state.db)
    .await?;
    Ok(answer(json!({
        "document": {
            "kind": document.0,
            "filename": document.1,
            "content_type": document.2,
            "size_bytes": document.3,
            "sha256": document.4,
        }
    })))
}

/// `DELETE /api/tax-profiles/{id}/documents/{kind}` — remove an optional
/// paper; a required kind is `409 file_required`.
pub async fn delete_document(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, kind)): Path<(Uuid, String)>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    let kind = path_kind(&kind)?;
    own_row(&state.db, &state, &bearer, claim_id).await?;
    claims::remove_document_by_kind(&state.db, &state.documents, &bearer.account, claim_id, kind)
        .await
        .map_err(refusal)?;
    Ok(answer(json!({ "removed": true })))
}

/// `DELETE /api/tax-profiles/{id}` — the way out of a wrong start (D41):
/// the caller's own row goes by My TINs' own rule (`claims::DELETABLE`),
/// its papers, phone links and asks with it, its live grants writing
/// `ended` first (D34). Thin over [`claims::delete`]: `204` when the row
/// went, `404` for an id that is not the caller's own, `409
/// claim_not_deletable` for a row that was ever active. A practice
/// account may delete as it may add.
pub async fn delete_profile(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    // The row is the caller's own (any other id `404`, never a `403` that
    // says it exists) — as the papers API reads it, minus its practice
    // and test-TIN rules, which are about papers, not the row.
    let own: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM tin_claims WHERE id = $1 AND account_id = $2")
        .bind(claim_id)
        .bind(bearer.account.id)
        .fetch_optional(&state.db)
        .await?;
    if own.is_none() {
        return Err(ApiError::not_found().into());
    }
    claims::delete(&state.db, &state.documents, claim_id, &bearer.account, claims::By::Owner).await.map_err(
        |error| match error {
            claims::DecideError::Refused(notice) => {
                if notice == Notice::ClaimNotDeletable || notice == Notice::ClaimKeepsReturns {
                    // One code, the notice's own sentence: "Remove the TIN
                    // instead" is wrong for a row that was never active —
                    // its own returns keep it.
                    Refusal::Api(ApiError::conflict("claim_not_deletable", notice.message()))
                } else {
                    notice_refusal(notice)
                }
            }
            claims::DecideError::Internal(error) => Refusal::Api(ApiError::Internal(error)),
        },
    )?;
    Ok((StatusCode::NO_CONTENT, [(header::CACHE_CONTROL, "no-store")]).into_response())
}

/// The send-for-review body, parsed by hand so the three states of a name
/// stay apart: left out is unchanged, `trade_name` null or empty is none,
/// a string is set.
#[derive(Deserialize)]
pub struct SendBody {
    #[serde(default)]
    registered_name: Option<String>,
    #[serde(default, deserialize_with = "some_option")]
    trade_name: Option<Option<String>>,
    #[serde(default)]
    person: Option<Typed>,
}

/// serde reads a JSON `null` in an `Option<Option<String>>` as the outer
/// `None` — the same as a key left out — so a trade name could never be
/// cleared. Reading the inner option and wrapping it keeps null apart
/// from absent (the review of #97).
impl SendBody {
    #[cfg(test)]
    fn trade_name(&self) -> &Option<Option<String>> {
        &self.trade_name
    }
}

fn some_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// `POST /api/tax-profiles/{id}/send-for-review` — papers are never
/// "submitted": the row goes `unverified` or `needs_fix` to `pending`,
/// once every required paper is present, and on a `needs_fix` row only
/// when something changed.
pub async fn send_for_review(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Option<Json<SendBody>>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.submits.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    own_row(&state.db, &state, &bearer, claim_id).await?;
    let names = match body {
        Some(Json(names)) => claims::SubmitNames {
            registered_name: names.registered_name.filter(|name| !name.trim().is_empty()),
            person: names.person.map(claims::checked_person).transpose()?,
            trade_name: names.trade_name,
        },
        None => claims::SubmitNames::default(),
    };
    claims::submit_stored(&state.db, &state.config.document_key, bearer.account.id, claim_id, names)
        .await
        .map_err(refusal)?;
    ocr::queue_claim(&state, claim_id).await;
    let mail_visible = crate::filing::tin_mail::address_visible(&state, &bearer).await?;
    let Some(profile) = claims::api_profile(
        &state.db,
        &state.config.document_key,
        bearer.account.id,
        claim_id,
        true,
        &state.config.account_origin,
        mail_visible,
    )
    .await?
    else {
        return Err(ApiError::not_found().into());
    };
    Ok(answer(json!({ "profile": profile })))
}

#[derive(Deserialize)]
pub struct HandoffBody {
    kinds: Option<Vec<String>>,
}

/// `POST /api/tax-profiles/{id}/handoff` — the one-time phone link: ten
/// minutes, one live link per row, its SHA-256 alone stored.
pub async fn create_handoff(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Option<Json<HandoffBody>>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.handoffs.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    own_row(&state.db, &state, &bearer, claim_id).await?;
    let kind: (String,) =
        sqlx::query_as("SELECT kind FROM tin_claims WHERE id = $1").bind(claim_id).fetch_one(&state.db).await?;
    let claim_kind = ClaimKind::parse(&kind.0).expect("stored kinds are valid");
    let kinds: Vec<DocumentKind> = match body.and_then(|Json(body)| body.kinds) {
        Some(list) => {
            let mut parsed = Vec::new();
            for raw in list {
                let document_kind = path_kind(&raw)?;
                if !claim_kind.accepts(document_kind) {
                    return Err(ApiError::bad_request("wrong_documents", Notice::WrongDocuments.message()).into());
                }
                parsed.push(document_kind);
            }
            parsed
        }
        None => Vec::new(),
    };
    let link =
        claims::create_handoff(&state.db, &bearer.account, bearer.grant_id, claim_id, kinds).await.map_err(refusal)?;
    let mut response = (
        StatusCode::CREATED,
        Json(json!({
            "handoff": {
                "url": format!("{}/handoff/{}", state.config.account_origin, link.token),
                "expires_at": link.expires_at.unix_timestamp(),
            }
        })),
    )
        .into_response();
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// `GET /api/tax-profiles/{id}/handoff` — where the row's latest link
/// stands: `waiting`, `opened`, `done` or `expired`; `404` when it never
/// had one.
pub async fn get_handoff(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, Refusal> {
    bearer.require_app()?;
    if let Err(wait) = state.claim_limits.handoff_reads.check(bearer.grant_id, OffsetDateTime::now_utc()) {
        return Err(too_many(wait));
    }
    own_row_read(&state.db, &bearer, claim_id).await?;
    let Some((state_word, expires_at, received)) = claims::handoff_status(&state.db, claim_id).await? else {
        return Err(ApiError::not_found().into());
    };
    Ok(answer(
        json!({ "handoff": { "state": state_word, "expires_at": expires_at.unix_timestamp(), "received": received } }),
    ))
}

/// The limits of this section, per sign-in (`grant_id`), plus the
/// per-network one the phone pages use. In memory, like the TIN list's.
pub struct ClaimLimits {
    pub creates: RateLimiter<Uuid>,
    pub writes: RateLimiter<Uuid>,
    pub submits: RateLimiter<Uuid>,
    pub handoffs: RateLimiter<Uuid>,
    /// The hand-off's own read, for the computer's polling: 300 in 10
    /// minutes per sign-in.
    pub handoff_reads: RateLimiter<Uuid>,
    /// The phone pages per network (the caller's address): 30 opens and
    /// 60 posts in 10 minutes, each answered with the dead-link page past
    /// them, so the limit tells nothing either.
    pub phone_opens: RateLimiter<IpAddr>,
    pub phone_posts: RateLimiter<IpAddr>,
}

impl ClaimLimits {
    pub fn new() -> Self {
        let per_sign_in =
            |limit: u32, seconds: i64| RateLimiter::with_overflow_budget(limit, Duration::seconds(seconds), 100);
        Self {
            creates: per_sign_in(10, 3600),
            writes: per_sign_in(60, 3600),
            submits: per_sign_in(10, 3600),
            handoffs: per_sign_in(5, 3600),
            handoff_reads: per_sign_in(300, 600),
            phone_opens: RateLimiter::with_overflow_budget(30, Duration::seconds(600), 100),
            phone_posts: RateLimiter::with_overflow_budget(60, Duration::seconds(600), 100),
        }
    }
}

impl Default for ClaimLimits {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::SendBody;

    #[test]
    fn trade_name_null_is_some_none() {
        let parsed: SendBody = serde_json::from_str(r#"{"trade_name": null}"#).unwrap();
        assert!(matches!(parsed.trade_name(), Some(None)), "null must read Some(None)");
        let parsed: SendBody = serde_json::from_str(r#"{"trade_name": "X"}"#).unwrap();
        assert!(matches!(parsed.trade_name(), Some(Some(_))));
        let parsed: SendBody = serde_json::from_str(r"{}").unwrap();
        assert!(parsed.trade_name().is_none());
    }
}
