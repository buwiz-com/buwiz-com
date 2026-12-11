//! The phone hand-off's working endpoints (docs/relay-protocol.md, "The
//! phone hand-off"). `GET /handoff/{token}` only renders a page with one
//! "Continue on this phone" button — never the TIN or a kind — so a chat
//! app's previewer or a scanner neither uses the link up nor learns
//! anything. The button's same-origin POST is the one phone-page post
//! that carries the token, with no cookie: it binds the link to this one
//! browser — a second secret in an `HttpOnly` cookie — and answers 303 to
//! `/handoff`, an address without the token. Every dead case lands on the
//! same dead page there, so unknown, used, expired and other-browser all
//! read alike. The other posts admit the binder cookie, never the token,
//! and check the same origin as every form of the site. No log line
//! carries the token: its addresses read `/handoff/…` in the trace span.

use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use time::OffsetDateTime;

use super::web::link;
use crate::account::claims::{self, DocumentKind};
use crate::account::notice::Notice;
use crate::base::crypto;
use crate::base::state::AppState;
use crate::uptime::keys::client_ip;

/// The cookie the first open of a link binds its one phone with. Strict
/// to the site, the `/handoff` paths only; the secret's SHA-256 alone is
/// stored.
pub const BINDER_COOKIE: &str = "buwiz_handoff";

fn binder_cookie(state: &AppState, value: &str, max_age: i64) -> HeaderValue {
    let secure = if state.config.secure_cookies { "; Secure" } else { "" };
    let cookie = format!("{BINDER_COOKIE}={value}; Path=/handoff; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}");
    HeaderValue::from_str(&cookie).expect("cookie is ASCII")
}

fn binder(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == BINDER_COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// What a failure of ours answers: logged, never cached, the site's own
/// words for it.
fn internal(error: impl Into<anyhow::Error>) -> Response {
    super::web::internal(error)
}

/// The caller's network: an address without a caller IP (the tests'
/// loopback posts) counts as the loopback network.
fn network_of(headers: &HeaderMap) -> std::net::IpAddr {
    client_ip(headers).unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
}

/// The per-network gates of `/handoff/`: 30 opens and 60 posts in 10
/// minutes. Past them the answer is the same redirect to the dead-link
/// page as every dead case — never a `429`: the limit itself tells
/// nothing either (the review of #97).
fn opens_limited(state: &AppState, headers: &HeaderMap) -> bool {
    state.claim_limits.phone_opens.check(network_of(headers), OffsetDateTime::now_utc()).is_err()
}

fn posts_limited(state: &AppState, headers: &HeaderMap) -> bool {
    state.claim_limits.phone_posts.check(network_of(headers), OffsetDateTime::now_utc()).is_err()
}

/// `POST /handoff/bind` — the button of the link's page, the one
/// phone-page post that carries the token and no cookie. Live and
/// unopened: the link binds to this browser and the answer is a 303 to
/// `/handoff`. Every other case — unknown token, already bound (any
/// browser), used, expired — goes on to `/handoff` unbound, where the one
/// dead page waits, so a second phone's post reads exactly as a live
/// one's landing. The bind counts as an open in the per-network limit.
pub async fn bind_link(State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    if let Err(response) = super::web::same_origin(&state, &headers) {
        return response;
    }
    if opens_limited(&state, &headers) {
        return Redirect::to("/handoff").into_response();
    }
    let token = form_field(&body, "token").unwrap_or_default();
    // A live, never-opened link binds to this browser. The atomic update
    // decides: two first binds race, one wins, the other reads dead.
    match claims::handoff_by_token(&state.db, &token).await {
        Ok(Some(handoff)) if !handoff.opened => {
            let secret = crypto::new_token("bwb_");
            match claims::bind_handoff(&state.db, handoff.id, &secret).await {
                Ok(true) => {
                    let mut response = Redirect::to("/handoff").into_response();
                    response.headers_mut().insert(header::SET_COOKIE, binder_cookie(&state, &secret, 600));
                    return response;
                }
                Ok(false) => {}
                Err(error) => return internal(error),
            }
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(error = ?error, "a hand-off bind's token lookup failed");
            return internal(error);
        }
    }
    Redirect::to("/handoff").into_response()
}

/// One field of a urlencoded form body, the only shape the bind post has.
fn form_field(body: &[u8], wanted: &str) -> Option<String> {
    let body = std::str::from_utf8(body).ok()?;
    for pair in body.split('&') {
        let (key, value) = pair.split_once('=')?;
        if key == wanted {
            return Some(value.replace('+', " "));
        }
    }
    None
}

/// The live handoff of the phone's binder cookie, or the dead page. A
/// kind outside the link's kinds is never admitted, whatever the form
/// carries.
async fn live(state: &AppState, headers: &HeaderMap) -> Result<Option<claims::OpenHandoff>, Box<Response>> {
    let Some(binder) = binder(headers) else { return Ok(None) };
    claims::handoff_by_binder(&state.db, &binder).await.map_err(|error| Box::new(internal(error)))
}

/// `POST /handoff/documents` — the phone's photos, each field a document
/// kind the link was made for. Files land in the claim as the account's
/// own, audited from source `handoff`; OCR queues when the row is in
/// review. Back to the page with the outcome as a notice.
pub async fn post_documents(State(state): State<AppState>, headers: HeaderMap, multipart: Multipart) -> Response {
    if posts_limited(&state, &headers) {
        return Redirect::to("/handoff").into_response();
    }
    if let Err(response) = super::web::same_origin(&state, &headers) {
        return response;
    }
    let Some(handoff) = (match live(&state, &headers).await {
        Ok(live) => live,
        Err(response) => return *response,
    }) else {
        return Redirect::to("/handoff").into_response();
    };
    let account = match sqlx::query_as::<_, (uuid::Uuid, String)>("SELECT id, email FROM accounts WHERE id = $1")
        .bind(handoff.account_id)
        .fetch_optional(&state.db)
        .await
    {
        Ok(Some((id, email))) => crate::account::accounts::Account { id, email },
        Ok(None) => return Redirect::to("/handoff").into_response(),
        Err(error) => return internal(error),
    };
    let mut multipart = multipart;
    // No success notice until a paper has really landed: an empty post
    // must not read as received, and the link stays usable after it.
    let mut notice: Option<Notice> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                notice = Some(multipart_notice(&error));
                break;
            }
        };
        let Some(kind) = field.name().and_then(DocumentKind::parse) else { continue };
        if kind == DocumentKind::Supporting || !handoff.kinds.iter().any(|allowed| allowed == kind.as_str()) {
            notice = Some(Notice::WrongDocuments);
            continue;
        }
        let filename = field.file_name().map(str::to_owned);
        // A part is read in chunks and refused the moment it passes the
        // file's limit: a 41 MB body never buffers whole for a 10 MB file.
        let mut field = field;
        let mut bytes = Vec::new();
        let mut failed: Option<Notice> = None;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len() + chunk.len() > claims::MAX_FILE_BYTES {
                        failed = Some(Notice::FileTooBig);
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(error) => {
                    failed = Some(multipart_notice(&error));
                    break;
                }
            }
        }
        if let Some(failed) = failed {
            notice = Some(failed);
            continue;
        }
        if bytes.is_empty() {
            continue;
        }
        match claims::take_handoff_upload(&state.db, handoff.id).await {
            Ok(true) => {}
            Ok(false) => {
                notice = Some(Notice::LinkSpent);
                break;
            }
            Err(error) => return internal(error),
        }
        let filename = filename.unwrap_or_else(|| kind.as_str().to_owned());
        let upload = claims::Upload { kind, filename, bytes: bytes.to_vec() };
        match claims::put_document(
            &state.db,
            &state.documents,
            &state.config.document_key,
            &account,
            handoff.claim_id,
            upload,
            "handoff",
        )
        .await
        {
            Ok((_document_id, _)) => {
                notice = Some(Notice::FilesAdded);
                if let Err(error) = claims::note_handoff_received(&state.db, handoff.id, kind.as_str()).await {
                    tracing::warn!(error = ?error, "a phone upload's received kind was not noted");
                }
                let claim: Option<(String,)> = sqlx::query_as("SELECT status FROM tin_claims WHERE id = $1")
                    .bind(handoff.claim_id)
                    .fetch_optional(&state.db)
                    .await
                    .unwrap_or(None);
                let status = claim.map(|row| row.0).unwrap_or_default();
                if matches!(status.as_str(), "pending" | "needs_fix") {
                    crate::ocr::queue_claim(&state, handoff.claim_id).await;
                }
            }
            Err(claims::SubmitError::Invalid(failed)) => {
                // A refused file costs none of the link's 20 upload
                // slots: the slot goes back (the review of #97).
                if let Err(error) = claims::refund_handoff_upload(&state.db, handoff.id).await {
                    tracing::warn!(error = ?error, "a refused phone upload's slot was not given back");
                }
                notice = Some(failed);
            }
            Err(claims::SubmitError::Internal(error)) => return internal(error),
        }
    }
    Redirect::to(&link("/handoff", notice, &[])).into_response()
}

/// A multipart failure as the phone's notice: the size limit reads as
/// `file_too_big`, every other parse or read failure — a body cut off
/// mid-transfer among them — as the upload not finishing.
fn multipart_notice(error: &axum::extract::multipart::MultipartError) -> Notice {
    if error.status() == http::StatusCode::PAYLOAD_TOO_LARGE { Notice::FileTooBig } else { Notice::BadUpload }
}

/// `POST /handoff/done` — Done on the phone: the link never works again,
/// and the phone lands on the fixed Done page.
pub async fn post_done(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if posts_limited(&state, &headers) {
        return Redirect::to("/handoff").into_response();
    }
    if let Err(response) = super::web::same_origin(&state, &headers) {
        return response;
    }
    let Some(handoff) = (match live(&state, &headers).await {
        Ok(live) => live,
        Err(response) => return *response,
    }) else {
        return Redirect::to("/handoff").into_response();
    };
    match claims::use_handoff(&state.db, handoff.id).await {
        Ok(_) => {
            let mut response = Redirect::to("/handoff-done").into_response();
            response.headers_mut().insert(header::SET_COOKIE, binder_cookie(&state, "", 0));
            response
        }
        Err(error) => internal(error),
    }
}
