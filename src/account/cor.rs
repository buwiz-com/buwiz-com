//! The certificates of registration (CORs) of a TIN, kept for its owner, and
//! which year uses which (relay-protocol.md, section 10); and the paper of a
//! firm's client, kept under the firm's own row of the TIN, so that no owner
//! who proves the TIN later reads it.
//!
//! They have a store of their own ([`AppState::cor`]). A paper's name there
//! has the TIN in it, so that the folders can be read; it is therefore never
//! logged, and the papers themselves are sealed.

use axum::Json;
use axum::body::Bytes;
use axum::extract::multipart::MultipartError;
use axum::extract::{Multipart, Path, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::claims::{MAX_FILE_BYTES, sniff};
use crate::account::clients;
use crate::account::managed;
use crate::account::oauth::Bearer;
use crate::account::profile_forms::check_year;
use crate::account::rules;
use crate::account::sharing::{OwnRow, own_row};
use crate::account::suggestions;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::base::storage::{DocumentStore, ObjectStore};
use crate::filing::firm_drafts::hold_accounts;
use crate::uptime::keys::RateLimiter;

const MAX_PAGES: usize = 10;
const MAX_CERTIFICATES: i64 = 30;
/// The pages of one certificate together.
const MAX_BYTES: usize = 40 * 1024 * 1024;

struct Page {
    content_type: &'static str,
    bytes: Vec<u8>,
}

struct Sealed {
    page: i32,
    content_type: &'static str,
    size: i32,
    nonce: Vec<u8>,
    ciphertext: Option<Vec<u8>>,
    object_key: Option<String>,
}

fn context(claim_id: Uuid, certificate_id: Uuid, page: i32) -> Vec<u8> {
    format!("cor/{claim_id}/{certificate_id}/{page}").into_bytes()
}

/// What a paper is and the year of its folder.
#[derive(Clone, Copy)]
struct Name {
    paper: &'static str,
    year: i32,
}

/// The paper's name in the store. The certificate's id keeps it from ever
/// being another's, whoever has the TIN later.
fn object_key(row: &OwnRow, name: Name, certificate_id: Uuid, page: i32, content_type: &str) -> String {
    let extension = match content_type {
        "application/pdf" => "pdf",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "heic",
    };
    let (Name { paper, year }, root, branch) = (name, &row.tin_root, &row.branch_code);
    format!("{root}/{branch}/{year}/{paper}-{certificate_id}-{page}.{extension}")
}

/// A key as the log may name it: without its folders, which have the TIN.
fn logged(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or_default()
}

fn off() -> ApiError {
    ApiError::forbidden("cor_off", "Certificates of registration are not kept for this account.")
}

fn try_again() -> ApiError {
    ApiError::conflict("try_again", "This certificate was just deleted. Send it again.")
}

fn too_large() -> ApiError {
    ApiError::Client {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "file_too_large",
        message: "A page is at most 10 MB, and a certificate at most 40 MB.",
    }
}

/// The store and the caller's own active TIN. Reading and deleting stay open
/// to an account that is no longer offered this.
async fn owned<'a>(
    state: &'a AppState,
    bearer: &Bearer,
    profile_id: Uuid,
    limit: &RateLimiter<Uuid>,
) -> Result<(&'a DocumentStore, OwnRow), ApiError> {
    bearer.require_app()?;
    limit.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let store = state.cor.as_ref().ok_or_else(off)?;
    let row = own_row(&state.db, bearer.account.id, profile_id).await?;
    if row.status == "approved" { Ok((store, row)) } else { Err(ApiError::not_found()) }
}

async fn check_offered(state: &AppState, account_id: Uuid) -> Result<(), ApiError> {
    if access::offered(state, account_id).await? { Ok(()) } else { Err(off()) }
}

/// Holds the TIN's row while its certificates change: false once it ended.
pub(crate) async fn hold(tx: &mut PgConnection, claim_id: Uuid) -> sqlx::Result<bool> {
    let held: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM tin_claims WHERE id = $1 AND status = 'approved' FOR UPDATE")
            .bind(claim_id)
            .fetch_optional(tx)
            .await?;
    Ok(held.is_some())
}

/// The certificates of a TIN, those that wait for an answer too, and which
/// year uses which.
pub(crate) struct Certificates {
    all: Vec<Certificate>,
    years: Vec<(i32, Uuid)>,
}

struct Certificate {
    id: Uuid,
    kept: bool,
    added_at: OffsetDateTime,
    pages: Value,
}

impl Certificates {
    pub(crate) async fn read(tx: &mut PgConnection, claim_id: Uuid) -> sqlx::Result<Self> {
        #[derive(sqlx::FromRow)]
        struct Row {
            id: Uuid,
            kept: bool,
            added_at: OffsetDateTime,
            page: i32,
            content_type: String,
            size_bytes: i32,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT c.id, c.kept, c.added_at, p.page, p.content_type, p.size_bytes
             FROM cor_certificates c JOIN cor_pages p ON p.certificate_id = c.id
             WHERE c.claim_id = $1 AND c.paper = 'cor' ORDER BY c.added_at, c.id, p.page",
        )
        .bind(claim_id)
        .fetch_all(&mut *tx)
        .await?;
        let page = |row: &Row| json!({ "page": row.page, "content_type": row.content_type, "size": row.size_bytes });
        let all = rows
            .chunk_by(|a, b| a.id == b.id)
            .map(|pages| Certificate {
                id: pages[0].id,
                kept: pages[0].kept,
                added_at: pages[0].added_at,
                pages: pages.iter().map(page).collect(),
            })
            .collect();
        let years = sqlx::query_as("SELECT year, certificate_id FROM cor_years WHERE claim_id = $1 ORDER BY year")
            .bind(claim_id)
            .fetch_all(tx)
            .await?;
        Ok(Self { all, years })
    }

    /// Those that are kept, as the owner and a share read them.
    pub(crate) fn json(&self) -> Value {
        let certificate =
            |c: &Certificate| json!({ "id": c.id, "added_at": c.added_at.unix_timestamp(), "pages": c.pages });
        let year = |(year, certificate): &(i32, Uuid)| json!({ "year": year, "certificate": certificate });
        json!({
            "certificates": self.all.iter().filter(|c| c.kept).map(certificate).collect::<Vec<_>>(),
            "years": self.years.iter().map(year).collect::<Vec<_>>(),
        })
    }

    /// The id of the one a year uses, or null.
    pub(crate) fn of(&self, year: i32) -> Value {
        json!(self.years.iter().find(|(used, _)| *used == year).map(|(_, certificate)| certificate))
    }

    pub(crate) fn pages(&self, certificate: &Value) -> Option<&Value> {
        self.all.iter().find(|c| json!(c.id) == *certificate).map(|c| &c.pages)
    }
}

async fn listed(db: &PgPool, claim_id: Uuid) -> sqlx::Result<Value> {
    Ok(Certificates::read(&mut *db.acquire().await?, claim_id).await?.json())
}

fn no_store(status: StatusCode, answer: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(answer)).into_response()
}

/// `GET /api/tax-profiles/{id}/cor`.
pub async fn list(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (_, row) = owned(&state, &bearer, profile_id, &state.profile_limits.reads).await?;
    Ok(no_store(StatusCode::OK, listed(&state.db, row.id).await?))
}

/// The year and the pages of an upload.
async fn read_upload(multipart: Multipart) -> Result<(i32, Vec<Page>), ApiError> {
    const BAD: &str = "Send year, and each page as a file named page.";
    let (year, pages) = read_pages(multipart, "year", BAD).await?;
    let year = year.trim().parse().map_err(|_| ApiError::bad_request("bad_request", BAD))?;
    check_year(year)?;
    Ok((year, pages))
}

/// The one word named `about` and the pages of an upload, each page checked as it
/// comes in. `usage` is said of an upload that is not that.
async fn read_pages(
    mut multipart: Multipart,
    about: &str,
    usage: &'static str,
) -> Result<(String, Vec<Page>), ApiError> {
    let bad = |error: MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            too_large()
        } else {
            ApiError::bad_request("bad_request", usage)
        }
    };
    let (mut word, mut pages, mut total) = (None, Vec::new(), 0);
    while let Some(mut field) = multipart.next_field().await.map_err(bad)? {
        match field.name() {
            Some(name) if name == about => word = Some(field.text().await.map_err(bad)?),
            Some("page") => {
                if pages.len() == MAX_PAGES {
                    return Err(ApiError::bad_request("bad_file", "A certificate has at most 10 pages."));
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(bad)? {
                    total += chunk.len();
                    if bytes.len() + chunk.len() > MAX_FILE_BYTES || total > MAX_BYTES {
                        return Err(too_large());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let content_type = sniff(&bytes).ok_or_else(|| {
                    ApiError::bad_request("bad_file", "A page is a PDF, JPEG, PNG, WebP or HEIC file.")
                })?;
                pages.push(Page { content_type, bytes });
            }
            _ => return Err(ApiError::bad_request("bad_request", usage)),
        }
    }
    match word {
        Some(word) if !pages.is_empty() => Ok((word, pages)),
        _ => Err(ApiError::bad_request("bad_request", usage)),
    }
}

/// The certificate of the same pages, if the TIN has it, else whether there is
/// room for one more.
async fn known(db: impl sqlx::PgExecutor<'_>, claim_id: Uuid, digest: &[u8]) -> Result<Option<Uuid>, ApiError> {
    let (known, count): (Option<Uuid>, i64) = sqlx::query_as(
        "SELECT (SELECT id FROM cor_certificates WHERE claim_id = $1 AND digest = $2 AND paper = 'cor'),
                (SELECT count(*) FROM cor_certificates WHERE claim_id = $1 AND kept)",
    )
    .bind(claim_id)
    .bind(digest)
    .fetch_one(db)
    .await?;
    if known.is_none() && count >= MAX_CERTIFICATES {
        return Err(too_many());
    }
    Ok(known)
}

fn too_many() -> ApiError {
    ApiError::conflict("too_many_certificates", "A TIN keeps at most 30 certificates. Delete one first.")
}

/// Makes a certificate of the TIN one that is kept, and the one `year` uses.
/// The TIN's row is held.
pub(crate) async fn use_for(
    tx: &mut PgConnection,
    claim_id: Uuid,
    year: i32,
    certificate_id: Uuid,
) -> Result<(), ApiError> {
    let kept = sqlx::query("UPDATE cor_certificates SET kept = true WHERE id = $1 AND claim_id = $2")
        .bind(certificate_id)
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    if kept.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM cor_certificates WHERE claim_id = $1 AND kept")
        .bind(claim_id)
        .fetch_one(&mut *tx)
        .await?;
    if count > MAX_CERTIFICATES {
        return Err(too_many());
    }
    set_year(tx, claim_id, year, certificate_id).await?;
    Ok(())
}

/// Deletes what no open suggestion offers any more and the owner did not take.
/// The TIN's row is held, so that no suggestion of the same paper comes in
/// between.
pub(crate) async fn drop_unkept(tx: &mut PgConnection, claim_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM cor_certificates c WHERE NOT c.kept AND c.claim_id = $1
           AND NOT EXISTS (SELECT 1 FROM profile_suggestions s WHERE s.certificate_id = c.id AND s.state = 'open')",
    )
    .bind(claim_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// Seals the pages and, with an object store, puts them there. Their names are
/// written down first, so what is left of an upload that fails is deleted.
async fn put_pages(
    state: &AppState,
    store: &DocumentStore,
    row: &OwnRow,
    (certificate_id, name): (Uuid, Name),
    pages: Vec<Page>,
) -> Result<Vec<Sealed>, ApiError> {
    let mut sealed = Vec::with_capacity(pages.len());
    for (page, Page { content_type, bytes }) in (1..).zip(pages) {
        let (nonce, ciphertext) =
            crypto::seal(&state.config.document_key, &context(row.id, certificate_id, page), &bytes)?;
        let object_key = store.is_objects().then(|| object_key(row, name, certificate_id, page, content_type));
        let size = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
        sealed.push(Sealed { page, content_type, size, nonce, ciphertext: Some(ciphertext), object_key });
    }
    let DocumentStore::Objects(objects) = store else { return Ok(sealed) };
    let keys: Vec<&str> = sealed.iter().filter_map(|page| page.object_key.as_deref()).collect();
    sqlx::query(
        "INSERT INTO cor_object_deletes (object_key, due_at) SELECT unnest($1::text[]), now() + interval '1 hour'",
    )
    .bind(&keys)
    .execute(&state.db)
    .await?;
    for page in &mut sealed {
        if let (Some(key), Some(ciphertext)) = (&page.object_key, page.ciphertext.take()) {
            objects.put(key, ciphertext).await?;
        }
    }
    Ok(sealed)
}

async fn set_year(tx: &mut PgConnection, claim_id: Uuid, year: i32, certificate_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO cor_years (claim_id, year, certificate_id) VALUES ($1, $2, $3)
         ON CONFLICT (claim_id, year) DO UPDATE SET certificate_id = EXCLUDED.certificate_id",
    )
    .bind(claim_id)
    .bind(year)
    .bind(certificate_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// `POST /api/tax-profiles/{id}/cor`: a certificate, used for `year`. The same
/// pages again are the certificate that is there.
pub async fn add(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    let (store, row) = owned(&state, &bearer, profile_id, &state.profile_limits.writes).await?;
    check_offered(&state, bearer.account.id).await?;
    let (year, pages) = read_upload(multipart).await?;
    let digest: Vec<u8> = pages.iter().flat_map(|page| crypto::sha256(&page.bytes)).collect();
    let digest = crypto::sha256(&digest);
    let new_id = Uuid::new_v4();
    let sealed = match known(&state.db, row.id, &digest).await? {
        Some(_) => None,
        None => Some(put_pages(&state, store, &row, (new_id, Name { paper: "cor", year }), pages).await?),
    };
    let mut tx = state.db.begin().await?;
    if !hold(&mut tx, row.id).await? {
        return Err(ApiError::not_found());
    }
    let (certificate_id, status) = match (known(&mut *tx, row.id, &digest).await?, sealed) {
        (Some(there), _) => (there, StatusCode::OK),
        (None, Some(sealed)) => {
            insert(&mut tx, row.id, (new_id, true), &digest, sealed).await?;
            (new_id, StatusCode::CREATED)
        }
        (None, None) => return Err(try_again()),
    };
    use_for(&mut tx, row.id, year, certificate_id).await?;
    tx.commit().await?;
    let mut answer = listed(&state.db, row.id).await?;
    answer["certificate"] = json!(certificate_id);
    Ok(no_store(status, answer))
}

async fn insert(
    tx: &mut PgConnection,
    claim_id: Uuid,
    (certificate_id, kept): (Uuid, bool),
    digest: &[u8],
    pages: Vec<Sealed>,
) -> sqlx::Result<()> {
    // The same pages that the firm sent as a TIN ID before it proved the TIN.
    sqlx::query("DELETE FROM cor_certificates WHERE claim_id = $1 AND digest = $2 AND paper <> 'cor'")
        .bind(claim_id)
        .bind(digest)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO cor_certificates (id, claim_id, digest, kept) VALUES ($1, $2, $3, $4)")
        .bind(certificate_id)
        .bind(claim_id)
        .bind(digest)
        .bind(kept)
        .execute(&mut *tx)
        .await?;
    for page in pages {
        sqlx::query("DELETE FROM cor_object_deletes WHERE object_key = $1")
            .bind(&page.object_key)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO cor_pages (certificate_id, page, content_type, size_bytes, nonce, ciphertext, object_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(certificate_id)
        .bind(page.page)
        .bind(page.content_type)
        .bind(page.size)
        .bind(page.nonce)
        .bind(page.ciphertext)
        .bind(page.object_key)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct YearBody {
    /// Named in every body: one left out is no wish for none.
    #[serde(deserialize_with = "Option::deserialize")]
    certificate: Option<Uuid>,
}

/// `PUT /api/tax-profiles/{id}/cor/years/{year}`: the year uses this
/// certificate of the TIN, or with null none.
pub async fn put_year(
    State(state): State<AppState>,
    Path((profile_id, year)): Path<(Uuid, i32)>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (_, row) = owned(&state, &bearer, profile_id, &state.profile_limits.writes).await?;
    check_year(year)?;
    let YearBody { certificate } = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send certificate, the id of one, or null."))?;
    if certificate.is_some() {
        check_offered(&state, bearer.account.id).await?;
    }
    let mut tx = state.db.begin().await?;
    if !hold(&mut tx, row.id).await? {
        return Err(ApiError::not_found());
    }
    if let Some(certificate) = certificate {
        let there: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM cor_certificates WHERE id = $1 AND claim_id = $2 AND kept")
                .bind(certificate)
                .bind(row.id)
                .fetch_optional(&mut *tx)
                .await?;
        set_year(&mut tx, row.id, year, there.ok_or_else(ApiError::not_found)?).await?;
    } else {
        sqlx::query("DELETE FROM cor_years WHERE claim_id = $1 AND year = $2")
            .bind(row.id)
            .bind(year)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(no_store(StatusCode::OK, listed(&state.db, row.id).await?))
}

/// `DELETE /api/tax-profiles/{id}/cor/{certificate_id}`: one that no year uses.
pub async fn delete(
    State(state): State<AppState>,
    Path((profile_id, certificate_id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (store, row) = owned(&state, &bearer, profile_id, &state.profile_limits.writes).await?;
    let mut tx = state.db.begin().await?;
    if !hold(&mut tx, row.id).await? {
        return Err(ApiError::not_found());
    }
    let years: Vec<i32> =
        sqlx::query_scalar("SELECT year FROM cor_years WHERE claim_id = $1 AND certificate_id = $2 ORDER BY year")
            .bind(row.id)
            .bind(certificate_id)
            .fetch_all(&mut *tx)
            .await?;
    if !years.is_empty() {
        let error = json!({ "code": "cor_in_use", "message": "A year still uses this certificate." });
        return Ok(no_store(StatusCode::CONFLICT, json!({ "error": error, "years": years })));
    }
    let keys: Vec<Option<String>> = sqlx::query_scalar("SELECT object_key FROM cor_pages WHERE certificate_id = $1")
        .bind(certificate_id)
        .fetch_all(&mut *tx)
        .await?;
    // One that an open suggestion offers waits for its answer as before.
    let offered = sqlx::query(
        "UPDATE cor_certificates c SET kept = false WHERE c.id = $1 AND c.claim_id = $2 AND c.kept
           AND EXISTS (SELECT 1 FROM profile_suggestions s WHERE s.certificate_id = c.id AND s.state = 'open')",
    )
    .bind(certificate_id)
    .bind(row.id)
    .execute(&mut *tx)
    .await?;
    if offered.rows_affected() == 1 {
        tx.commit().await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let gone = sqlx::query("DELETE FROM cor_certificates WHERE id = $1 AND claim_id = $2 AND kept")
        .bind(certificate_id)
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    tx.commit().await?;
    // It is gone for the owner; the store may take its time.
    if store.is_objects() {
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = delete_objects(&state, keys).await {
                tracing::warn!(error = ?error, "a certificate's pages are left to the upkeep");
            }
        });
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/tax-profiles/{id}/cor/{certificate_id}/pages/{page}`: the paper.
pub async fn page(
    State(state): State<AppState>,
    Path((profile_id, certificate_id, page)): Path<(Uuid, Uuid, i32)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (store, row) = owned(&state, &bearer, profile_id, &state.profile_limits.cor_pages).await?;
    paper(&state, store, row.id, certificate_id, page).await
}

async fn paper(
    state: &AppState,
    store: &DocumentStore,
    claim_id: Uuid,
    certificate_id: Uuid,
    page: i32,
) -> Result<Response, ApiError> {
    let (content_type, bytes) =
        open(state, store, claim_id, certificate_id, page).await?.ok_or_else(ApiError::not_found)?;
    let headers = [
        (header::CONTENT_TYPE, content_type.as_str()),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    Ok((headers, bytes).into_response())
}

/// The most of one share that wait for the owner.
const MAX_SUGGESTED: i64 = 5;

/// The share of the caller's row that shows the owner's tax profile, and the
/// owner's row.
async fn shared<'a>(
    state: &'a AppState,
    bearer: &Bearer,
    profile_id: Uuid,
    limit: &RateLimiter<Uuid>,
) -> Result<(&'a DocumentStore, Uuid, Uuid), ApiError> {
    bearer.require_app()?;
    limit.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let store = state.cor.as_ref().ok_or_else(off)?;
    check_offered(state, bearer.account.id).await?;
    let (grant_id, owner) = suggestions::share(&mut *state.db.acquire().await?, bearer.account.id, profile_id).await?;
    Ok((store, grant_id, owner))
}

/// `GET /api/tax-profiles/{id}/owner-cor`: the owner's, read by an account the
/// tax profile is shared with.
pub async fn list_owners(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (_, _, owner) = shared(&state, &bearer, profile_id, &state.profile_limits.reads).await?;
    Ok(no_store(StatusCode::OK, listed(&state.db, owner).await?))
}

/// `GET /api/tax-profiles/{id}/owner-cor/{certificate_id}/pages/{page}`: of one
/// that is kept, or that this share suggested.
pub async fn owners_page(
    State(state): State<AppState>,
    Path((profile_id, certificate_id, page)): Path<(Uuid, Uuid, i32)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (store, grant_id, owner) = shared(&state, &bearer, profile_id, &state.profile_limits.cor_pages).await?;
    let shown: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM cor_certificates c WHERE c.id = $1 AND (c.kept OR EXISTS (
             SELECT 1 FROM profile_suggestions s WHERE s.certificate_id = c.id AND s.grant_id = $2 AND s.state = 'open')))",
    )
    .bind(certificate_id)
    .bind(grant_id)
    .fetch_one(&state.db)
    .await?;
    if !shown {
        return Err(ApiError::not_found());
    }
    paper(&state, store, owner, certificate_id, page).await
}

/// `POST /api/tax-profiles/{id}/owner-cor`: a certificate for a year of the
/// owner's TIN. On a managed share it is kept at once and the owner is told;
/// else it is a suggestion, which the owner answers.
pub async fn suggest(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    let (store, _, owner) = shared(&state, &bearer, profile_id, &state.profile_limits.writes).await?;
    let owner_id: Uuid =
        sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1").bind(owner).fetch_one(&state.db).await?;
    check_offered(&state, owner_id).await?;
    let row = own_row(&state.db, owner_id, owner).await?;
    let (year, pages) = read_upload(multipart).await?;
    let digest: Vec<u8> = pages.iter().flat_map(|page| crypto::sha256(&page.bytes)).collect();
    rules::check(&state.db, bearer.account.id).await?;
    let digest = crypto::sha256(&digest);
    let new_id = Uuid::new_v4();
    let sealed = match known(&state.db, owner, &digest).await? {
        Some(_) => None,
        None => Some(put_pages(&state, store, &row, (new_id, Name { paper: "cor", year }), pages).await?),
    };

    let key = &state.config.document_key;
    let firm = bearer.account.id;
    let mut tx = state.db.begin().await?;
    hold_accounts(&mut tx, owner_id, firm).await?;
    if !hold(&mut tx, owner).await? {
        return Err(ApiError::not_found());
    }
    let (grant_id, still) = suggestions::share(&mut tx, firm, profile_id).await?;
    if still != owner {
        return Err(ApiError::not_found());
    }
    let managed: bool = sqlx::query_scalar("SELECT access = 'managed' FROM claim_grants WHERE id = $1")
        .bind(grant_id)
        .fetch_one(&mut *tx)
        .await?;
    let certificate_id = match (known(&mut *tx, owner, &digest).await?, sealed) {
        (Some(there), _) => there,
        (None, Some(sealed)) => {
            insert(&mut tx, owner, (new_id, managed), &digest, sealed).await?;
            new_id
        }
        (None, None) => return Err(try_again()),
    };
    let was = Certificates::read(&mut tx, owner).await?.of(year);
    if was == json!(certificate_id) {
        // A repeat of one that is kept already, as with the owner's own.
        if managed {
            let mut answer = Certificates::read(&mut tx, owner).await?.json();
            answer["certificate"] = was;
            return Ok(no_store(StatusCode::OK, answer));
        }
        return Err(ApiError::bad_request("no_change", "The year uses this certificate already."));
    }
    if managed {
        use_for(&mut tx, owner, year, certificate_id).await?;
        let profile = (owner_id, row.tin_root.as_str(), row.branch_code.as_str());
        managed::tell_cor(&mut tx, key, (firm, grant_id), profile, year, (was, json!(certificate_id))).await?;
        let mut answer = Certificates::read(&mut tx, owner).await?.json();
        answer["certificate"] = json!(certificate_id);
        tx.commit().await?;
        return Ok(no_store(StatusCode::CREATED, answer));
    }
    let id = suggestions::suggest_cor(&mut tx, key, grant_id, year, certificate_id, was).await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM profile_suggestions WHERE grant_id = $1 AND state = 'open' AND field = 'cor'",
    )
    .bind(grant_id)
    .fetch_one(&mut *tx)
    .await?;
    if open > MAX_SUGGESTED {
        return Err(ApiError::conflict(
            "too_many_suggestions",
            "5 certificates for this TIN wait for the owner. Take one back first.",
        ));
    }
    drop_unkept(&mut tx, owner).await?;
    tx.commit().await?;
    Ok(no_store(StatusCode::CREATED, json!({ "suggestions": [{ "id": id }], "certificate": certificate_id })))
}

/// The caller's own row of a client. Reading stays open while the switch is off.
async fn client<'a>(
    state: &'a AppState,
    bearer: &Bearer,
    profile_id: Uuid,
    limit: &RateLimiter<Uuid>,
) -> Result<(&'a DocumentStore, OwnRow), ApiError> {
    bearer.require_app()?;
    limit.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let store = state.cor.as_ref().ok_or_else(off)?;
    let row = own_row(&state.db, bearer.account.id, profile_id).await?;
    let line = clients::of_claim(&state.db, row.id, state.config.managed_tins).await?;
    if line.is_some_and(|line| line.is_live()) { Ok((store, row)) } else { Err(ApiError::not_found()) }
}

/// The paper of a client, null where there is none.
async fn client_paper(db: &PgPool, claim_id: Uuid) -> sqlx::Result<Value> {
    let paper: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'id', c.id, 'paper', c.paper, 'added_at', extract(epoch FROM c.added_at)::bigint,
             'pages', (SELECT jsonb_agg(jsonb_build_object('page', p.page, 'content_type', p.content_type,
                                                           'size', p.size_bytes) ORDER BY p.page)
                       FROM cor_pages p WHERE p.certificate_id = c.id))
         FROM cor_certificates c WHERE c.claim_id = $1 ORDER BY c.added_at DESC, c.id LIMIT 1",
    )
    .bind(claim_id)
    .fetch_optional(db)
    .await?;
    Ok(json!({ "paper": paper }))
}

/// `GET /api/clients/{id}/cor`.
pub async fn read_client(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (_, row) = client(&state, &bearer, profile_id, &state.profile_limits.reads).await?;
    Ok(no_store(StatusCode::OK, client_paper(&state.db, row.id).await?))
}

/// `GET /api/clients/{id}/cor/pages/{page}`.
pub async fn client_page(
    State(state): State<AppState>,
    Path((profile_id, page)): Path<(Uuid, i32)>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    let (store, row) = client(&state, &bearer, profile_id, &state.profile_limits.cor_pages).await?;
    let there: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM cor_certificates WHERE claim_id = $1 ORDER BY added_at DESC, id LIMIT 1")
            .bind(row.id)
            .fetch_optional(&state.db)
            .await?;
    paper(&state, store, row.id, there.ok_or_else(ApiError::not_found)?, page).await
}

/// `POST /api/clients/{id}/cor`: the client's paper, in place of the one before.
pub async fn add_client(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    const BAD: &str = "Send paper, cor or tin_id, and each page as a file named page.";
    let (store, row) = client(&state, &bearer, profile_id, &state.profile_limits.writes).await?;
    if !clients::offered(&state.db, bearer.account.id, state.config.managed_tins).await? {
        return Err(ApiError::forbidden("clients_off", clients::Hold::Off.message()));
    }
    let (word, pages) = read_pages(multipart, "paper", BAD).await?;
    let (kind, paper) = match word.trim() {
        "cor" => ("cor", "cor"),
        "tin_id" => ("tin_id", "tin-id"),
        _ => return Err(ApiError::bad_request("bad_request", BAD)),
    };
    let digest: Vec<u8> = pages.iter().flat_map(|page| crypto::sha256(&page.bytes)).collect();
    let digest = crypto::sha256(&digest);
    let new_id = Uuid::new_v4();
    let name = Name { paper, year: OffsetDateTime::now_utc().year() };
    let sealed = put_pages(&state, store, &row, (new_id, name), pages).await?;
    let mut tx = state.db.begin().await?;
    // Holds the row and its line: uploads at once follow one another, and a
    // client that ended or that the firm proved in the meantime takes no paper.
    let taxpayer: Option<String> = sqlx::query_scalar(
        "SELECT m.taxpayer FROM managed_tins m JOIN tin_claims t ON t.id = m.claim_id
         WHERE t.id = $1 AND m.ended_at IS NULL AND t.status IN ('unverified', 'pending', 'needs_fix')
         FOR UPDATE",
    )
    .bind(row.id)
    .fetch_optional(&mut *tx)
    .await?;
    let taxpayer = taxpayer.ok_or_else(ApiError::not_found)?;
    if kind == "tin_id" && taxpayer != "person" {
        return Err(ApiError::bad_request("cor_needed", "A company needs its certificate of registration."));
    }
    sqlx::query("DELETE FROM cor_certificates WHERE claim_id = $1").bind(row.id).execute(&mut *tx).await?;
    insert(&mut tx, row.id, (new_id, true), &digest, sealed).await?;
    sqlx::query("UPDATE cor_certificates SET paper = $2 WHERE id = $1")
        .bind(new_id)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(no_store(StatusCode::CREATED, client_paper(&state.db, row.id).await?))
}

async fn open(
    state: &AppState,
    store: &DocumentStore,
    claim_id: Uuid,
    certificate_id: Uuid,
    page: i32,
) -> anyhow::Result<Option<(String, Vec<u8>)>> {
    type Row = (String, Vec<u8>, Option<Vec<u8>>, Option<String>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT p.content_type, p.nonce, p.ciphertext, p.object_key
         FROM cor_pages p JOIN cor_certificates c ON c.id = p.certificate_id
         WHERE c.id = $1 AND c.claim_id = $2 AND p.page = $3",
    )
    .bind(certificate_id)
    .bind(claim_id)
    .bind(page)
    .fetch_optional(&state.db)
    .await?;
    let Some((content_type, nonce, ciphertext, object_key)) = row else { return Ok(None) };
    let ciphertext = match (ciphertext, object_key, store) {
        (Some(ciphertext), ..) => ciphertext,
        (None, Some(key), DocumentStore::Objects(objects)) => objects
            .get(&key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("a certificate's page is not in the store: {}", logged(&key)))?,
        _ => anyhow::bail!("a certificate's page is in the object store, which is not set"),
    };
    let bytes =
        crypto::open(&state.config.document_key, &context(claim_id, certificate_id, page), &nonce, &ciphertext)?;
    Ok(Some((content_type, bytes)))
}

/// Deletes one object that is written down as left, and the line on it. A
/// store that refuses is asked again in an hour. False then.
async fn delete_object(db: &PgPool, store: &ObjectStore, key: &str) -> sqlx::Result<bool> {
    if let Err(error) = store.delete(key).await {
        let attempts: Option<i32> = sqlx::query_scalar(
            "UPDATE cor_object_deletes SET attempts = attempts + 1, due_at = now() + interval '1 hour'
             WHERE object_key = $1 RETURNING attempts",
        )
        .bind(key)
        .fetch_optional(db)
        .await?;
        tracing::warn!(paper = logged(key), ?attempts, error = ?error, "could not delete a certificate's page; the upkeep tries again");
        return Ok(false);
    }
    sqlx::query("DELETE FROM cor_object_deletes WHERE object_key = $1").bind(key).execute(db).await?;
    Ok(true)
}

/// The pages of a certificate just deleted, up to the first that is refused.
async fn delete_objects(state: &AppState, keys: Vec<Option<String>>) -> sqlx::Result<()> {
    let Some(DocumentStore::Objects(store)) = &state.cor else { return Ok(()) };
    for key in keys.iter().flatten() {
        if !delete_object(&state.db, store, key).await? {
            break;
        }
    }
    Ok(())
}

/// The hourly upkeep: certificates go once their TIN's row ended, a client's paper
/// 30 days after the firm stopped working for it, and the objects that are left to
/// delete.
pub async fn upkeep(state: &AppState) -> sqlx::Result<()> {
    let db = &state.db;
    // A certificate waits 30 days for the owner's answer.
    sqlx::query(
        "DELETE FROM profile_suggestions WHERE field = 'cor' AND state = 'open' AND created_at < now() - interval '30 days'",
    )
    .execute(db)
    .await?;
    let waiting: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT claim_id FROM cor_certificates WHERE NOT kept").fetch_all(db).await?;
    for claim_id in waiting {
        let mut tx = db.begin().await?;
        hold(&mut tx, claim_id).await?;
        drop_unkept(&mut tx, claim_id).await?;
        tx.commit().await?;
    }
    sqlx::query(
        "DELETE FROM cor_certificates c
         WHERE NOT EXISTS (SELECT 1 FROM tin_claims t WHERE t.id = c.claim_id AND t.status = 'approved' AND c.paper = 'cor')
           AND NOT EXISTS (SELECT 1 FROM managed_tins m JOIN tin_claims t ON t.id = m.claim_id
                           WHERE m.claim_id = c.claim_id AND t.status IN ('unverified', 'pending', 'needs_fix')
                             AND (m.ended_at IS NULL OR m.ended_at > now() - interval '30 days'))",
    )
    .execute(db)
    .await?;
    let Some(DocumentStore::Objects(store)) = &state.cor else {
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM cor_object_deletes").fetch_one(db).await?;
        if left > 0 {
            tracing::error!(left, "files of certificates are left to delete, and their store is not set");
        }
        return Ok(());
    };
    // A page that is kept is never deleted, whatever is written down.
    sqlx::query(
        "DELETE FROM cor_object_deletes d WHERE EXISTS (SELECT 1 FROM cor_pages p WHERE p.object_key = d.object_key)",
    )
    .execute(db)
    .await?;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(240);
    while std::time::Instant::now() < end {
        let key: Option<String> = sqlx::query_scalar(
            "SELECT object_key FROM cor_object_deletes WHERE due_at <= now() ORDER BY due_at LIMIT 1",
        )
        .fetch_optional(db)
        .await?;
        let Some(key) = key else { break };
        delete_object(db, store, &key).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_logged_without_the_tin() {
        let row = OwnRow {
            id: Uuid::nil(),
            tin_root: "000555049".into(),
            branch_code: "00000".into(),
            kind: "business".into(),
            registered_name: "A".into(),
            trade_name: None,
            status: "approved".into(),
            paused: false,
        };
        let key = object_key(&row, Name { paper: "cor", year: 2026 }, Uuid::nil(), 2, "image/jpeg");
        assert_eq!(key, "000555049/00000/2026/cor-00000000-0000-0000-0000-000000000000-2.jpg");
        assert_eq!(logged(&key), "cor-00000000-0000-0000-0000-000000000000-2.jpg");
    }
}
