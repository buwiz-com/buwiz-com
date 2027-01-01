//! The HTTP surface: JSON and OAuth endpoints for the apps, form posts from
//! the account site, and the Topcoat pages as the fallback.

// Form handlers return early with the redirect or refusal to send, so
// `Result<_, Response>` is the point, not an accident.
#![allow(clippy::result_large_err)]

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{MethodRouter, any, delete, get, post, put};
use axum::{Form, Router};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use serde::Deserialize;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::account::accounts::{self, Account, CodeError, IssuedCode};
use crate::account::admin;
use crate::account::agents;
use crate::account::app_sign_in;
use crate::account::assets;
use crate::account::blocks;
use crate::account::claims::{
    self, By, ClaimKind, DecideError, Decision, DocumentKind, NewClaim, Papers, Resend, SubmitError, Upload,
};
use crate::account::client_letter;
use crate::account::deletion::{self, DeleteError};
use crate::account::firm_questions::{self, Answer, Answered};
use crate::account::firms;
use crate::account::guard::{Capped, Refused};
use crate::account::handoff;
use crate::account::mcp;
use crate::account::notice::Notice;
use crate::account::oauth;
use crate::account::person::Typed;
use crate::account::pin_reset;
use crate::account::profile_details;
use crate::account::profile_forms;
use crate::account::reports;
use crate::account::roles::{self, Power, Role, Staff};
use crate::account::rules;
use crate::account::sharing;
use crate::account::suggestions::Verdict;
use crate::account::tin::Tin;
use crate::account::tin_claims_api;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::devices;
use crate::filing::submissions;
use crate::filing::tickets;
use crate::filing::trust;
use crate::ocr;
use crate::sites::canonical::is_app_host;
use crate::sites::downloads::{self, Arch, File, Kind, Platform};
use crate::sites::seo;
use crate::uptime;

/// 200 rows of clients, each as long as it may be.
const CLIENTS_BODY_LIMIT: usize = 512 * 1024;
/// Room for the largest claim: 40 MB of files, plus form overhead. Each
/// file is also checked on its own (10 MB).
const CLAIM_BODY_LIMIT: usize = 41 * 1024 * 1024;
macro_rules! claim_total_mb {
    () => {
        40
    };
}
pub(crate) use claim_total_mb;
const CLAIM_TOTAL_BYTES: usize = claim_total_mb!() * 1024 * 1024;

/// From `BIR_UPTIME=public`, a signed-in route whose responses carry the
/// compact live BIR sign (`buwiz-bir`); below it, the route as it was.
fn signed(state: &AppState, route: MethodRouter<AppState>) -> MethodRouter<AppState> {
    if state.uptime.level.is_public() {
        route.layer(axum::middleware::from_fn_with_state(state.clone(), uptime::api::sign_header))
    } else {
        route
    }
}

/// As [`signed`], for a route that needs no sign-in: the sign of the last
/// 5-minute mark, so polling it cannot time a try.
fn signed_public(state: &AppState, route: MethodRouter<AppState>) -> MethodRouter<AppState> {
    if state.uptime.level.is_public() {
        route.layer(axum::middleware::from_fn_with_state(state.clone(), uptime::api::public_sign_header))
    } else {
        route
    }
}

/// How long a client is asked to wait when the server is stopping: a
/// restart takes a few seconds.
pub(crate) const STOPPING_RETRY_S: u32 = 30;

/// A route that starts a send (a ticket, a submission, the relay): while
/// the server is stopping it answers `503 restarting` with `Retry-After`
/// before anything starts, so a send never begins on a server about to
/// exit. Every other time, and every other method on the route, as it was.
fn starts_send(state: &AppState, route: MethodRouter<AppState>) -> MethodRouter<AppState> {
    route.layer(axum::middleware::from_fn_with_state(state.clone(), refuse_while_stopping))
}

async fn refuse_while_stopping(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let send = request.method() == Method::POST || request.uri().path().ends_with("/relay");
    if !(send && state.stopping.is_on()) {
        return next.run(request).await;
    }
    let refused = crate::base::error::ApiError::Client {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "restarting",
        message: "Buwiz is restarting. Nothing was sent; try again in a moment.",
    };
    let mut response = refused.into_response();
    let headers = response.headers_mut();
    headers.insert(header::RETRY_AFTER, HeaderValue::from(STOPPING_RETRY_S));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn router(state: AppState, pages: topcoat::router::Router) -> Router {
    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/assets/site.css", get(stylesheet))
        .route("/assets/fonts.css", get(fonts_stylesheet))
        .route("/assets/bot-fonts.css", get(bot_fonts_stylesheet))
        .route("/assets/home.css", get(home_stylesheet))
        .route("/assets/account.css", get(account_stylesheet))
        .route("/assets/mail.css", get(mail_stylesheet))
        .route("/assets/account.js", get(account_script))
        .route("/assets/app-check.js", get(app_check_script))
        .route("/assets/staff.css", get(staff_stylesheet))
        .route("/assets/staff.js", get(staff_script))
        .route("/assets/screens/{name}", get(screenshot))
        .route("/assets/demo.js", get(demo_script))
        .route("/assets/demo.css", get(demo_stylesheet))
        .route("/assets/{dir}/{name}", get(asset))
        // Search engines, browsers and home screens.
        .route("/favicon.ico", get(|| asset(Path(("brand".into(), "favicon.ico".into())))))
        .route("/site.webmanifest", get(seo::manifest))
        .route("/robots.txt", get(seo::robots))
        .route("/sitemap.xml", get(seo::sitemap))
        // The app's installers; `/download` itself is a page.
        .route("/download/{platform}", get(download))
        .route("/install-linux.sh", get(install_linux_script))
        // Desktop app sign-in (device flow) and tokens.
        .route("/auth/device/start", post(oauth::device_start))
        .route("/oauth/device/code", post(oauth::device_start))
        .route("/auth/device/poll", post(oauth::device_poll))
        .route("/oauth/token", post(oauth::token))
        .route("/me", get(oauth::me))
        .route("/api/account/firm-name", signed(&state, put(crate::account::firm_name::put)))
        .route("/api/auth/logout", post(oauth::logout))
        // The TIN list, and the BIR app's add of a TIN as not verified
        // (only from its "Activate this TIN to send" button).
        .route("/api/tax-profiles", signed(&state, get(claims::tax_profiles).post(claims::add_tax_profile)))
        // The BIR app's papers API (docs/relay-protocol.md, section 8):
        // every endpoint hangs off the caller's own tax-profile row.
        .route(
            "/api/tax-profiles/{claim_id}",
            signed(&state, get(tin_claims_api::get_profile).delete(tin_claims_api::delete_profile)),
        )
        .route(
            "/api/tax-profiles/{claim_id}/documents/{kind}",
            signed(&state, put(tin_claims_api::put_document).delete(tin_claims_api::delete_document)),
        )
        .route("/api/tax-profiles/{claim_id}/send-for-review", signed(&state, post(tin_claims_api::send_for_review)))
        .route(
            "/api/tax-profiles/{claim_id}/handoff",
            signed(&state, post(tin_claims_api::create_handoff).get(tin_claims_api::get_handoff)),
        )
        // The BIR-confirmation push from the mail server (relay-protocol.md
        // §11): HMAC-signed, the API host only, dark until TIN_PUSH_SECRET.
        .route("/hooks/bir-confirmations", post(crate::filing::confirmations::push))
        .route("/api/filings", signed(&state, get(crate::filing::filings::list)))
        .route("/api/filings/{id}/not-arrived", signed(&state, post(crate::filing::filings::not_arrived)))
        .route("/api/filings/to-hand-over", signed(&state, get(crate::filing::hand_over::list)))
        .route(
            "/api/filings/{id}/return",
            signed(&state, put(crate::filing::hand_over::give))
                .layer(DefaultBodyLimit::max(crate::filing::returns::BODY_LIMIT)),
        )
        .route("/api/tax-profiles/{id}/gives-owner", signed(&state, put(crate::filing::hand_over::agree)))
        .route("/api/tax-profiles/{id}/filings", signed(&state, get(crate::filing::filings::one_return)))
        .route(
            "/api/returns",
            signed(
                &state,
                get(crate::filing::returns::list)
                    .put(crate::filing::returns::choose)
                    .delete(crate::filing::returns::delete_all),
            ),
        )
        .route(
            "/api/returns/{id}",
            signed(
                &state,
                get(crate::filing::returns::show)
                    .put(crate::filing::returns::save)
                    .delete(crate::filing::returns::delete),
            )
            .layer(DefaultBodyLimit::max(crate::filing::returns::BODY_LIMIT)),
        )
        .route("/api/returns/from-firms", signed(&state, get(crate::filing::firm_drafts::list)))
        .route(
            "/api/returns/from-firms/{draft_id}",
            signed(&state, get(crate::filing::firm_drafts::show).delete(crate::filing::firm_drafts::delete)),
        )
        .route("/api/bir-confirmations", signed(&state, get(crate::filing::confirmations_feed::feed)))
        .route("/api/bir-confirmations/{id}", signed(&state, get(crate::filing::confirmations_feed::one)))
        .route("/api/bir-confirmations/{id}/raw", signed(&state, get(crate::filing::confirmations_feed::raw)))
        .route("/api/mail/boxes", signed(&state, get(crate::filing::mail_box::list)))
        .route("/api/mail/read", signed(&state, post(crate::filing::mail_box::read)))
        // The phone hand-off: the link's page is a Topcoat page (the
        // fallback) with only a "Continue on this phone" button; its post
        // — the one phone-page post carrying the token, no cookie — binds
        // the one phone. The other posts admit the binder cookie, never
        // the token.
        .route(client_letter::PAGE, post(client_letter::tell))
        .route("/handoff/bind", post(handoff::bind_link))
        .route("/handoff/documents", post(handoff::post_documents).layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)))
        .route("/handoff/done", post(handoff::post_done))
        .route(
            "/api/tax-profiles/{id}/details",
            signed(&state, get(profile_details::get_details).put(profile_details::put_details)),
        )
        .route("/api/tax-profiles/{id}/forms", get(profile_forms::get_forms).put(profile_forms::put_forms))
        .route(
            "/api/tax-profiles/{id}/year-facts",
            get(crate::account::year_facts::get_facts).put(crate::account::year_facts::put_facts),
        )
        // Sharing a TIN (docs/relay-protocol.md, section 10): asks to
        // file, grants and invites, all app scope only.
        .route("/api/tax-profiles/{id}/access-request", post(sharing::ask).delete(sharing::take_back))
        .route("/api/rules", get(rules::read).put(rules::put))
        .route("/api/blocks", get(blocks::list).post(blocks::add))
        .route("/api/blocks/{id}", delete(blocks::remove))
        .route("/api/reports", post(reports::add))
        .route("/api/access-requests", get(sharing::list_requests))
        .route("/api/access-requests/{request_id}/answer", post(sharing::answer))
        .route("/api/tax-profiles/{id}/firm-questions", get(firm_questions::list))
        .route("/api/tax-profiles/{id}/firm-questions/{question_id}/answer", post(firm_questions::answer_app))
        .route("/api/tax-profiles/{id}/grants", get(sharing::list_grants))
        .route("/api/tax-profiles/{id}/grants/{grant_id}", put(sharing::change_grant).delete(sharing::revoke_grant))
        .route("/api/tax-profiles/{id}/grants/{grant_id}/mail", put(sharing::change_mail))
        .route("/api/tax-profiles/{id}/grants/{grant_id}/access", put(sharing::change_access))
        .route("/api/tax-profiles/{id}/owner-returns", signed(&state, get(crate::filing::returns::list_shown)))
        .route(
            "/api/tax-profiles/{id}/owner-returns/{return_id}",
            signed(&state, get(crate::filing::returns::show_shown)),
        )
        .route(
            "/api/tax-profiles/{id}/suggestions",
            signed(&state, get(crate::account::suggestions::list).post(crate::account::suggestions::post)),
        )
        .route(
            "/api/tax-profiles/{id}/suggestions/{suggestion_id}",
            signed(&state, delete(crate::account::suggestions::take_back)),
        )
        .route(
            "/api/tax-profiles/{id}/suggestions/{suggestion_id}/answer",
            signed(&state, post(crate::account::suggestions::answer)),
        )
        .route(
            "/api/tax-profiles/{id}/owner-drafts/{draft_id}",
            signed(
                &state,
                get(crate::filing::firm_drafts::show_own)
                    .put(crate::filing::firm_drafts::save)
                    .delete(crate::filing::firm_drafts::take_back),
            )
            .layer(DefaultBodyLimit::max(crate::filing::returns::BODY_LIMIT)),
        )
        .route("/api/tax-profiles/{id}/grant", delete(sharing::leave_grant))
        .route("/api/tax-profiles/{id}/invites", post(sharing::create_invite).get(sharing::list_invites))
        .route("/api/tax-profiles/{id}/invites/{invite_id}", delete(sharing::revoke_invite))
        .route("/api/invites", get(sharing::my_invites))
        .route("/api/invites/{invite_id}/accept", post(sharing::accept_invite))
        .route("/api/invites/{invite_id}/decline", post(sharing::decline_invite))
        .route(
            "/api/tax-profiles/{id}/owner-details",
            get(sharing::owner_details).merge(signed(&state, put(crate::account::managed::put_details))),
        )
        .route("/api/tax-profiles/{id}/owner-forms", signed(&state, put(crate::account::managed::put_forms)))
        .route(
            "/api/clients",
            signed(&state, post(crate::account::client_list::add)).layer(DefaultBodyLimit::max(CLIENTS_BODY_LIMIT)),
        )
        .route(
            "/api/clients/check",
            signed(&state, post(crate::account::client_list::check)).layer(DefaultBodyLimit::max(CLIENTS_BODY_LIMIT)),
        )
        .route(
            "/api/clients/{id}/cor",
            signed(&state, get(crate::account::cor::read_client).post(crate::account::cor::add_client))
                .layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)),
        )
        .route("/api/clients/{id}/cor/pages/{page}", signed(&state, get(crate::account::cor::client_page)))
        .route("/api/clients/news", get(crate::account::client_notes::news))
        .route("/api/clients/word", get(crate::account::client_list::read_word))
        .route("/api/clients/{id}", signed(&state, delete(crate::account::client_list::stop)))
        .route("/api/tax-profiles/{id}/owner-year-facts", signed(&state, put(crate::account::managed::put_facts)))
        .route(
            "/api/tax-profiles/{id}/cor",
            signed(&state, get(crate::account::cor::list).post(crate::account::cor::add))
                .layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)),
        )
        .route("/api/tax-profiles/{id}/cor/years/{year}", signed(&state, put(crate::account::cor::put_year)))
        .route(
            "/api/tax-profiles/{id}/cor/{certificate_id}",
            signed(&state, axum::routing::delete(crate::account::cor::delete)),
        )
        .route(
            "/api/tax-profiles/{id}/cor/{certificate_id}/pages/{page}",
            signed(&state, get(crate::account::cor::page)),
        )
        .route(
            "/api/tax-profiles/{id}/owner-cor",
            signed(&state, get(crate::account::cor::list_owners).post(crate::account::cor::suggest))
                .layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)),
        )
        .route(
            "/api/tax-profiles/{id}/owner-cor/{certificate_id}/pages/{page}",
            signed(&state, get(crate::account::cor::owners_page)),
        )
        .route("/api/tax-profiles/{id}/changes", signed(&state, get(crate::account::managed::changes)))
        .route("/api/tax-profiles/{id}/changes/read", signed(&state, post(crate::account::managed::read)))
        // Submission relay.
        .route(
            "/api/submissions",
            starts_send(
                &state,
                signed(&state, post(submissions::create))
                    .get(submissions::list)
                    .layer(DefaultBodyLimit::max(submissions::BODY_LIMIT)),
            ),
        )
        .route("/api/submissions/{id}", get(submissions::show))
        .route("/api/submissions/{id}/relay", starts_send(&state, get(submissions::relay)))
        .route("/.well-known/jwks.json", get(submissions::jwks))
        // Submission v2: device keys, tickets, sealed returns.
        .route("/api/staff/claims/waiting", get(crate::account::tin_check::waiting))
        .route("/api/devices", post(devices::register).get(devices::list))
        .route("/api/devices/{id}/revoke", post(devices::revoke_api))
        .route("/api/sign-ins/{grant_id}/sign-out", post(devices::sign_out_api))
        // Resetting a forgotten app PIN by email code (the BIR app only).
        .route("/api/pin-reset/start", post(pin_reset::start))
        .route("/api/pin-reset/verify", post(pin_reset::verify))
        .route("/api/tickets", starts_send(&state, signed(&state, post(tickets::issue))))
        .route(
            "/api/v2/submissions",
            starts_send(
                &state,
                signed(&state, post(submissions::create_v2)).layer(DefaultBodyLimit::max(submissions::BODY_LIMIT)),
            ),
        )
        .route("/.well-known/buwiz-hpke.json", signed_public(&state, get(submissions::hpke_key)))
        // `public, max-age=300` as before: a cached copy carries an older
        // sign, whose `seq` tells a client to keep the newer one it has.
        .route("/.well-known/buwiz-trust.json", signed_public(&state, get(trust::list)))
        // MCP and OAuth for AI agents.
        .route("/mcp", post(mcp::handle))
        .route("/.well-known/oauth-protected-resource", get(agents::protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(agents::protected_resource))
        .route("/.well-known/oauth-authorization-server", get(agents::authorization_server))
        .route("/oauth/register", post(agents::register))
        .route("/oauth/authorize/decision", post(agents::decide))
        // Account site forms.
        // The same two paths take the apps' JSON (in-app sign-in,
        // [`app_sign_in`]) on the API host only; the web's form only on the
        // account host. `/auth/email/resend` is the apps' only.
        .route("/auth/email/start", post(email_start_or_app))
        .route("/auth/email/verify", post(email_verify_or_app))
        .route("/auth/email/resend", post(app_resend))
        .route("/logout", post(logout))
        .route("/delete/code", post(deletion_code))
        .route("/delete/confirm", post(delete_account))
        .route("/device/decision", post(device_decision))
        .route("/device/tin-check/decision", post(tin_check_decision))
        .route("/account", get(moved_to_tins))
        .route("/tins/claims", post(submit_claim).layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)))
        .route("/tins/claims/{claim_id}/withdraw", post(withdraw_claim))
        .route("/tins/claims/{claim_id}/resend", post(resend_claim).layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)))
        .route("/tins/claims/{claim_id}/papers", post(send_papers).layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)))
        .route("/tins/claims/{claim_id}/delete", post(delete_claim))
        .route("/tins/claims/{claim_id}/remove", post(remove_tin))
        .route("/tins/claims/{claim_id}/copy", post(copy_start))
        .route("/tins/claims/{claim_id}/copy/confirm", post(copy_confirm))
        .route("/tins/claims/{claim_id}/copy/off", post(copy_off))
        .route("/mail/read", post(mail_read))
        .route("/mail/search", post(mail_search))
        .route(
            "/tins/claims/{claim_id}/documents/{document_id}/replace",
            post(replace_document).layer(DefaultBodyLimit::max(CLAIM_BODY_LIMIT)),
        )
        .route("/tins/claims/{claim_id}/documents/{document_id}/remove", post(remove_document))
        // Staff. Everyone else gets a 404 (see `require_staff`).
        .route("/staff/claims", get(|| async { Redirect::permanent("/staff/queue") }))
        .route("/staff/claims/{claim_id}/decision", post(decide_claim))
        .route("/staff/claims/{claim_id}/delete", post(staff_delete_claim))
        .route("/staff/claims/{claim_id}/revoke", post(revoke_claim))
        .route("/staff/claims/{claim_id}/activate", post(activate_claim))
        .route("/staff/claims/{claim_id}/pause", post(pause_claim))
        .route("/staff/claims/{claim_id}/resume", post(resume_claim))
        .route("/staff/claims/{claim_id}/confirm", post(confirm_auto))
        .route("/staff/claims/{claim_id}/bir-check", post(bir_check))
        .route("/staff/documents/{document_id}", get(staff_document))
        .route("/staff/users/new", post(create_login))
        .route("/staff/users/{account_id}/sign-out", post(sign_out_user))
        .route("/staff/users/{account_id}/apps/{grant_id}/sign-out", post(sign_out_user_app))
        .route("/staff/users/{account_id}/devices/{device_id}/sign-out", post(sign_out_user_device))
        .route("/staff/users/{account_id}/role", post(change_role))
        .route("/staff/users/{account_id}/ban", post(ban_user))
        .route("/staff/users/{account_id}/unban", post(unban_user))
        .route("/staff/users/{account_id}/firm", post(decide_firm))
        .route("/staff/users/{account_id}/firm/clients/{letter_id}", post(look_at_firm_client))
        .route("/staff/users/{account_id}/firm/delete", post(delete_stopped_firm))
        .route("/staff/users/{account_id}/reports/{report_id}", post(report_looked_at))
        .route("/staff/users/{account_id}/test", post(mark_test))
        .route("/staff/users/{account_id}/test-tin", post(add_test_tin))
        .route("/staff/users/{account_id}/fixed-code", post(set_fixed_code))
        .route("/staff/users/{account_id}/fixed-code/clear", post(clear_fixed_code))
        .route("/admin", any(moved_to_staff))
        .route("/admin/{*rest}", any(moved_to_staff))
        .route("/devices/{device_id}/revoke", post(revoke_device))
        .route("/returns/delete", post(delete_returns))
        // Sharing a TIN, the owner side on My TINs: answer an ask to file,
        // change a role, revoke an access (docs/relay-protocol.md section 10).
        .route("/tins/claims/{claim_id}/requests/{request_id}/answer", post(answer_request_web))
        .route("/tins/claims/{claim_id}/firms/{question}/answer", post(answer_firm_web))
        .route("/tins/claims/{claim_id}/suggestions/{suggestion_id}/answer", post(answer_suggestion_web))
        .route("/tins/changes/read", post(read_changes_web))
        .route("/tins/claims/{claim_id}/grants/{grant_id}/revoke", post(revoke_grant_web))
        .route("/tins/claims/{claim_id}/grants/{grant_id}/role", post(change_grant_web))
        .route("/tins/claims/{claim_id}/grants/{grant_id}/mail", post(change_mail_web))
        .route("/apps/{grant_id}/sign-out", post(sign_out_own_app));
    // BIR uptime's reads exist from `public`; below it they are not routed,
    // so they answer the site's own 404 as before.
    let router = if state.uptime.level.is_public() {
        router
            .route("/api/bir/status", get(uptime::api::status))
            .route("/api/bir/status/mine", get(uptime::api::status_mine))
            .route("/api/bir/history", get(uptime::api::history))
            .route("/assets/bir-status.css", get(bir_status_stylesheet))
    } else {
        router
    };
    let pages_state = state.clone();
    router
        .fallback(move |request: axum::extract::Request| {
            let (pages, state) = (pages.clone(), pages_state.clone());
            async move { render_page(&pages, &state, request).await }
        })
        .layer(DefaultBodyLimit::max(64 * 1024))
        // The phone hand-off's pages tell where a visitor comes from by the
        // site's name alone (the server design, D22): the link's token must
        // never travel in a referrer, and a form post must still name its
        // origin, which `same_origin` asks for.
        .layer(axum::middleware::from_fn(|request: axum::extract::Request, next: axum::middleware::Next| async move {
            // The link in the mail to a firm's client is such an address too.
            let handoff =
                request.uri().path().starts_with("/handoff") || request.uri().path().starts_with(client_letter::PAGE);
            // The token and account answers outside /api carry the same:
            // /oauth/token and /auth/device/poll return tokens, /me and
            // /mcp read the account. Exact or with a trailing slash, never
            // a bare prefix (/media is not /me's). /.well-known is left
            // out: its answers are meant to be cached.
            let path = request.uri().path();
            let api = path.starts_with("/api/")
                || path.starts_with("/oauth/")
                || path.starts_with("/auth/device/")
                || path == "/me"
                || path.starts_with("/me/")
                || path == "/mcp"
                || path.starts_with("/mcp/");
            let mut response = next.run(request).await;
            if handoff {
                let headers = response.headers_mut();
                headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("strict-origin"));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
            }
            if api {
                // An endpoint's own header keeps winning (or_insert): the
                // public BIR status stays cacheable.
                response.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
            }
            response
        }))
        // The path only: a query can hold an email address or a TIN
        // (`/login?email=`, `/tins/new?tin=`), and logs carry neither. The
        // phone hand-off's token never reaches a log line either: its
        // address reads `/handoff/…` here.
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
            let path = request.uri().path();
            let path = match path {
                _ if path.starts_with("/handoff/") => "/handoff/…",
                _ if path.starts_with(client_letter::PAGE) => client_letter::PAGE,
                _ => path,
            };
            tracing::debug_span!("request", method = %request.method(), path = %path)
        }))
        .with_state(state)
}

async fn stylesheet() -> Response {
    serve(&assets::SITE_CSS)
}

async fn fonts_stylesheet() -> Response {
    serve(&assets::FONTS_CSS)
}

async fn bot_fonts_stylesheet() -> Response {
    serve(&assets::BOT_FONTS_CSS)
}

async fn home_stylesheet() -> Response {
    serve(&assets::HOME_CSS)
}

async fn account_stylesheet() -> Response {
    serve(&assets::ACCOUNT_CSS)
}

async fn mail_stylesheet() -> Response {
    serve(&assets::MAIL_CSS)
}

async fn bir_status_stylesheet() -> Response {
    serve(&assets::BIR_STATUS_CSS)
}

async fn account_script() -> Response {
    serve(&assets::ACCOUNT_JS)
}

async fn app_check_script() -> Response {
    serve(&assets::APP_CHECK_JS)
}

async fn staff_stylesheet() -> Response {
    serve(&assets::STAFF_CSS)
}

async fn staff_script() -> Response {
    serve(&assets::STAFF_JS)
}

async fn demo_script() -> Response {
    serve(&assets::DEMO_JS)
}

async fn demo_stylesheet() -> Response {
    serve(&assets::DEMO_CSS)
}

/// One of the pages' stylesheets or scripts, the same whatever query its
/// link carries ([`assets::href`]).
fn serve(asset: &'static assets::Asset) -> Response {
    text(asset.body, asset.content_type)
}

fn text(body: &'static str, content_type: &'static str) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=300"));
    response
}

/// Other files the pages load: the Buwiz logo (WebP for pages), mark and
/// wordmark (SVG masks), the wordmark as a PNG for the sign-in code email
/// (and the older email logo, for codes already sent), the icons and the
/// share card (also at /favicon.ico and in /site.webmanifest), and for the
/// home page's AI
/// agent demos the two printed 1601-C documents their Computer screen shows
/// and the font those use; and the fonts of the staff, owner, filing and Bot
/// pages. (path under /assets,
/// content type, bytes)
pub(crate) const ASSETS: &[(&str, &str, &[u8])] = &[
    ("brand/buwiz_logo_light.webp", "image/webp", include_bytes!("../assets/brand/buwiz_logo_light.webp")),
    ("brand/buwiz_logo_dark.webp", "image/webp", include_bytes!("../assets/brand/buwiz_logo_dark.webp")),
    ("brand/buwiz_mark.svg", "image/svg+xml", include_bytes!("../assets/brand/buwiz_mark.svg")),
    ("brand/buwiz_wordmark.svg", "image/svg+xml", include_bytes!("../assets/brand/buwiz_wordmark.svg")),
    ("brand/buwiz_favicon.svg", "image/svg+xml", include_bytes!("../assets/brand/buwiz_favicon.svg")),
    ("brand/buwiz_logo_email.png", "image/png", include_bytes!("../assets/brand/buwiz_logo_email.png")),
    ("brand/buwiz_wordmark_email.png", "image/png", include_bytes!("../assets/brand/buwiz_wordmark_email.png")),
    ("brand/favicon.ico", "image/x-icon", include_bytes!("../assets/brand/favicon.ico")),
    ("brand/icon-32.png", "image/png", include_bytes!("../assets/brand/icon-32.png")),
    ("brand/icon-192.png", "image/png", include_bytes!("../assets/brand/icon-192.png")),
    ("brand/icon-512.png", "image/png", include_bytes!("../assets/brand/icon-512.png")),
    ("brand/icon-maskable-512.png", "image/png", include_bytes!("../assets/brand/icon-maskable-512.png")),
    ("brand/apple-touch-icon.png", "image/png", include_bytes!("../assets/brand/apple-touch-icon.png")),
    ("brand/og-image.png", "image/png", include_bytes!("../assets/brand/og-image.png")),
    // Official store badges. Sources: Apple https://developer.apple.com/app-store/marketing/guidelines/images/badge-download-on-the-app-store.svg
    // and https://developer.apple.com/app-store/marketing/guidelines/images/badge-download-on-the-mac-app-store.svg; Microsoft https://get.microsoft.com/images/en-us%20dark.svg;
    // Google Play Partner Marketing Hub, asset Badge_GetItOnGP_enus_Digital_Fullcolor_GooglePlay from
    // https://partnermarketinghub.withgoogle.com/brands/google-play/google-play/lockups-icons-badges/.
    ("stores/app-store.svg", "image/svg+xml", include_bytes!("../assets/stores/app-store.svg")),
    ("stores/mac-app-store.svg", "image/svg+xml", include_bytes!("../assets/stores/mac-app-store.svg")),
    ("stores/microsoft-store.svg", "image/svg+xml", include_bytes!("../assets/stores/microsoft-store.svg")),
    ("stores/google-play.svg", "image/svg+xml", include_bytes!("../assets/stores/google-play.svg")),
    (
        "demo/1601c-october-2026.html",
        "text/html; charset=utf-8",
        include_bytes!("../assets/demo/1601c-october-2026.html"),
    ),
    (
        "demo/1601c-october-2026-confirmation.html",
        "text/html; charset=utf-8",
        include_bytes!("../assets/demo/1601c-october-2026-confirmation.html"),
    ),
    (
        "fonts/tinos-latin-400-normal.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/tinos-latin-400-normal.woff2"),
    ),
    // The staff pages' type (staff.css): Inter, variable, from rsms/inter
    // v4.1, and IBM Plex Mono's Latin-1 cut for TINs, from IBM/plex
    // (@ibm/plex-mono 2.5.0). Both are OFL; the licences sit beside them.
    ("fonts/inter-variable.woff2", "font/woff2", include_bytes!("../assets/fonts/inter-variable.woff2")),
    (
        "fonts/ibm-plex-mono-regular-latin1.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/ibm-plex-mono-regular-latin1.woff2"),
    ),
    (
        "fonts/ibm-plex-mono-medium-latin1.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/ibm-plex-mono-medium-latin1.woff2"),
    ),
    (
        "fonts/ibm-plex-mono-semibold-latin1.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/ibm-plex-mono-semibold-latin1.woff2"),
    ),
    // The owner pages', the filing site's and the Bot site's type (fonts.css,
    // bot-fonts.css), formerly from Google Fonts: Bricolage Grotesque,
    // Figtree, JetBrains Mono, Manrope and Space Grotesk, Latin, Latin
    // Extended and Vietnamese cuts, all OFL (licences beside them).
    (
        "fonts/bricolage-grotesque-latin.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/bricolage-grotesque-latin.woff2"),
    ),
    (
        "fonts/bricolage-grotesque-latin-ext.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/bricolage-grotesque-latin-ext.woff2"),
    ),
    (
        "fonts/bricolage-grotesque-vietnamese.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/bricolage-grotesque-vietnamese.woff2"),
    ),
    ("fonts/figtree-latin.woff2", "font/woff2", include_bytes!("../assets/fonts/figtree-latin.woff2")),
    ("fonts/figtree-latin-ext.woff2", "font/woff2", include_bytes!("../assets/fonts/figtree-latin-ext.woff2")),
    ("fonts/jetbrains-mono-latin.woff2", "font/woff2", include_bytes!("../assets/fonts/jetbrains-mono-latin.woff2")),
    (
        "fonts/jetbrains-mono-latin-ext.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/jetbrains-mono-latin-ext.woff2"),
    ),
    (
        "fonts/jetbrains-mono-vietnamese.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/jetbrains-mono-vietnamese.woff2"),
    ),
    ("fonts/manrope-latin.woff2", "font/woff2", include_bytes!("../assets/fonts/manrope-latin.woff2")),
    ("fonts/manrope-latin-ext.woff2", "font/woff2", include_bytes!("../assets/fonts/manrope-latin-ext.woff2")),
    ("fonts/manrope-vietnamese.woff2", "font/woff2", include_bytes!("../assets/fonts/manrope-vietnamese.woff2")),
    ("fonts/space-grotesk-latin.woff2", "font/woff2", include_bytes!("../assets/fonts/space-grotesk-latin.woff2")),
    (
        "fonts/space-grotesk-latin-ext.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/space-grotesk-latin-ext.woff2"),
    ),
    (
        "fonts/space-grotesk-vietnamese.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/space-grotesk-vietnamese.woff2"),
    ),
    // Material Symbols Outlined (Apache-2.0), variable (FILL, wght): the
    // subset of the icons the owner and filing pages use
    // (material-symbols-icons.txt), and the full font for the Bot site.
    (
        "fonts/material-symbols-outlined-subset.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/material-symbols-outlined-subset.woff2"),
    ),
    (
        "fonts/material-symbols-outlined.woff2",
        "font/woff2",
        include_bytes!("../assets/fonts/material-symbols-outlined.woff2"),
    ),
];

async fn asset(Path((dir, name)): Path<(String, String)>) -> Response {
    let path = format!("{dir}/{name}");
    let Some((_, content_type, bytes)) = ASSETS.iter().find(|(known, _, _)| *known == path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    response
}

/// Screenshots of the Buwiz app for the home page's tour, light and dark.
pub(crate) const SCREENSHOTS: &[(&str, &[u8])] = &[
    ("side_by_side_light.webp", include_bytes!("../assets/shell_side_by_side_light.webp")),
    ("side_by_side_dark.webp", include_bytes!("../assets/shell_side_by_side_dark.webp")),
    ("form_2550q_light.webp", include_bytes!("../assets/shell_form_2550q_light.webp")),
    ("form_2550q_dark.webp", include_bytes!("../assets/shell_form_2550q_dark.webp")),
    ("templates_light.webp", include_bytes!("../assets/shell_templates_light.webp")),
    ("templates_dark.webp", include_bytes!("../assets/shell_templates_dark.webp")),
    ("panel_profile_light.webp", include_bytes!("../assets/shell_panel_profile_light.webp")),
    ("panel_profile_dark.webp", include_bytes!("../assets/shell_panel_profile_dark.webp")),
    ("calendar_light.webp", include_bytes!("../assets/shell_calendar_light.webp")),
    ("calendar_dark.webp", include_bytes!("../assets/shell_calendar_dark.webp")),
    ("palette_light.webp", include_bytes!("../assets/shell_palette_light.webp")),
    ("palette_dark.webp", include_bytes!("../assets/shell_palette_dark.webp")),
];

async fn screenshot(Path(name): Path<String>) -> Response {
    let Some((_, bytes)) = SCREENSHOTS.iter().find(|(known, _)| *known == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400"));
    response
}

/// What the staff pages may load: only this site's own files, each for
/// what uses it: staff.js (`script-src`), staff.css (`style-src`), claim
/// documents, the favicon and the brand marks staff.css masks with
/// (`img-src`), the fonts (`font-src`), staff.js swapping the inspector in
/// (`connect-src`) and the staff forms (`form-action`). No inline script
/// or style, nothing from another host, no frames. The icons are inline SVG
/// in the page (`ui::sprite`), so they load nothing. Not sent with the 404
/// that everyone else gets there, which is the site's own page.
const STAFF_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
     font-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// The two static pages around in-app sign-in (`/app-sign-in`,
/// `/app-check/done`): the second's own script and the site's styles only. The
/// pages' style attributes (the wordmark's size) are allowed.
const STATIC_PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     style-src-attr 'unsafe-inline'; img-src 'self'; font-src 'self'; manifest-src 'self'; form-action 'self'; \
     base-uri 'none'; frame-ancestors 'none'";

/// [`STATIC_PAGE_CSP`] for Mail, whose script also reads the next box and
/// marks a letter as read (`connect-src`).
const MAIL_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     style-src-attr 'unsafe-inline'; img-src 'self'; font-src 'self'; connect-src 'self'; manifest-src 'self'; \
     form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// How long a public BIR status page with nothing per viewer may be kept by
/// any cache (the page itself changes only on 5-minute marks).
const BIR_STATUS_CACHE: &str = "public, max-age=60";

/// Hands a request to the Topcoat router and converts its response back.
/// From `BIR_UPTIME=public`, the BIR status page is limited per address
/// with the BIR reads, and, when the request carries no cookie (so the page
/// carries nothing per viewer), may be cached publicly for a minute.
async fn render_page(pages: &topcoat::router::Router, state: &AppState, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let staff = parts.uri.path() == "/staff" || parts.uri.path().starts_with("/staff/");
    let path = parts.uri.path().to_owned();
    let bir_status = state.uptime.level.is_public() && parts.uri.path() == crate::uptime::public::STATUS_PATH;
    if bir_status && let Err(wait) = uptime::api::check_ip(state, &parts.headers, time::OffsetDateTime::now_utc()) {
        return uptime::api::rate_limited(wait);
    }
    let shared = bir_status && !parts.headers.contains_key(header::COOKIE);
    let request = http::Request::from_parts(parts, topcoat::router::Body::new(body));
    let mut response = pages.handle(request).await.map(axum::body::Body::new);
    let ok = response.status().is_success();
    let headers = response.headers_mut();
    if shared && ok {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(BIR_STATUS_CACHE));
    }
    headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    if staff && response.status().is_success() {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(STAFF_CSP));
    }
    // The app-check pages hand out a Turnstile token: no other window may
    // keep a handle on them.
    if path == "/app-check" || path == "/app-check/done" {
        response.headers_mut().insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    }
    if (path == "/app-sign-in" || path == "/app-check/done") && response.status().is_success() {
        response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(STATIC_PAGE_CSP));
    }
    // Also the page that says a letter is gone, a 404.
    if path == "/mail" || path.starts_with("/mail/") {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(MAIL_CSP));
        headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    }
    if path == "/oauth/authorize" {
        no_frames(response.headers_mut());
    }
    response
}

/// `X-Frame-Options: DENY` and `frame-ancestors 'none'`, added to any
/// Content-Security-Policy already there: the sign-in and consent pages
/// and their answers are never shown in another site's frame, where a tap
/// could be tricked out of someone.
pub(crate) fn no_frames(headers: &mut HeaderMap) {
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    let policy = match headers.get(header::CONTENT_SECURITY_POLICY).and_then(|value| value.to_str().ok()) {
        Some(policy) if policy.contains("frame-ancestors") => return,
        Some(policy) if !policy.trim().is_empty() => {
            format!("{}; frame-ancestors 'none'", policy.trim().trim_end_matches(';'))
        }
        _ => "frame-ancestors 'none'".to_owned(),
    };
    if let Ok(value) = HeaderValue::from_str(&policy) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
}

/// The signed-in person on the account site, from the session cookie.
pub async fn session_account(state: &AppState, headers: &HeaderMap) -> anyhow::Result<Option<Account>> {
    let Some(token) = accounts::cookie(headers, state.config.session_cookie()) else {
        return Ok(None);
    };
    Ok(accounts::session_account(&state.db, token).await?)
}

/// The account of the website session, banned or not: only `/delete`
/// asks this way ([`accounts::deletion_session_account`]).
pub async fn deletion_account(state: &AppState, headers: &HeaderMap) -> anyhow::Result<Option<Account>> {
    let Some(token) = accounts::cookie(headers, state.config.session_cookie()) else {
        return Ok(None);
    };
    Ok(accounts::deletion_session_account(&state.db, token).await?)
}

/// Form posts must come from our own pages. Browsers send `Origin` on every
/// POST; `Sec-Fetch-Site` covers the rare case they leave it out.
pub(crate) fn same_origin(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let ok = match headers.get(header::ORIGIN).and_then(|value| value.to_str().ok()) {
        Some(origin) => state.config.is_own_origin(origin),
        None => headers.get("sec-fetch-site").is_some_and(|value| value == "same-origin"),
    };
    if ok { Ok(()) } else { Err((StatusCode::FORBIDDEN, "cross-site form post refused").into_response()) }
}

/// Only paths on this site, so `next` cannot send people elsewhere.
/// Printable ASCII only: browsers drop tabs and newlines from a
/// `Location`, which would turn `/\t/evil.example` into `//evil.example`.
pub fn safe_next(raw: Option<&str>) -> String {
    match raw {
        Some(next)
            if next.bytes().all(|byte| byte.is_ascii_graphic())
                && next.starts_with('/')
                && !next.starts_with("//")
                && !next.contains('\\') =>
        {
            next.to_owned()
        }
        _ => "/tins".to_owned(),
    }
}

/// `path?key=value&…`, with `notice` added when there is one.
pub fn link(path: &str, notice: Option<Notice>, params: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        query.append_pair(key, value);
    }
    if let Some(notice) = notice {
        query.append_pair("notice", notice.code());
    }
    let query = query.finish();
    match (query.is_empty(), path.contains('?')) {
        (true, _) => path.to_owned(),
        // `path` has a query already (a user page's `?tab=`): add to it.
        (false, true) => format!("{path}&{query}"),
        (false, false) => format!("{path}?{query}"),
    }
}

/// A user page to go back to after an action, on the tab the action came
/// from: one of the page's tabs, or none (the Account tab) for anything
/// else.
fn user_page(account_id: Uuid, tab: &str) -> String {
    match crate::account::staff::user_tab(tab) {
        "account" => format!("/staff/users/{account_id}"),
        tab => format!("/staff/users/{account_id}?tab={tab}"),
    }
}

fn see_other(location: String) -> Response {
    Redirect::to(&location).into_response()
}

/// Keeps the query, so an old link's notice still shows.
fn moved(uri: &Uri, path: &str) -> Response {
    let location = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    Redirect::permanent(&location).into_response()
}

#[derive(Deserialize)]
struct DownloadQuery {
    kind: Option<String>,
    arch: Option<String>,
}

/// A query value that is present and not empty. `?kind=` and `?arch=`
/// mean no choice, as the key's absence does.
fn present(value: Option<&String>) -> Option<&str> {
    match value {
        Some(value) if !value.is_empty() => Some(value.as_str()),
        _ => None,
    }
}

/// The released file a `/download/{platform}` query asks for: of `kind`
/// when given (a kind of another platform never matches), for `arch` when
/// given, `pick`'s choice otherwise. Used for the platforms whose files a
/// query can name exactly, without the Linux deb defaulting.
fn asked_file<'a>(
    release: &'a downloads::Release,
    platform: Platform,
    query: &DownloadQuery,
) -> Option<&'a downloads::File> {
    let kind = match present(query.kind.as_ref()) {
        None => None,
        Some(name) => Some(Kind::from_name(name).filter(|kind| kind.platform() == platform)?),
    };
    let arch = present(query.arch.as_ref()).and_then(Arch::from_name);
    release.pick(platform, kind, arch)
}

/// The platform's official store first, or its released installer when the
/// store is not live (or on Linux, which has none). `?kind=deb&arch=arm64`
/// and so on choose an installer explicitly, so the desktop page's
/// secondary installer links still download files while the bare platform
/// route goes to the store. An unknown processor is x64; on Linux a
/// missing one is too, and a missing or unknown kind is the deb. Nothing
/// released: the download page, which says what is coming. No such file:
/// the platform on that page, with the choice made there.
async fn download(
    State(state): State<AppState>,
    Path(platform): Path<String>,
    Query(query): Query<DownloadQuery>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let Some(platform) = Platform::from_slug(&platform).filter(|_| !is_app_host(host)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let installer_asked = present(query.kind.as_ref()).is_some() || present(query.arch.as_ref()).is_some();
    let phone = matches!(platform, Platform::Android | Platform::Ios);
    if (!installer_asked || phone)
        && let Some(store) = downloads::store_for(platform)
        && store.link(&state.config.stores).live
    {
        // A phone's live store has the app, and no file is handed out beside
        // it. An explicit APK ask never becomes a store click: it goes to the
        // card, which has the store's badge.
        let asks_apk =
            platform == Platform::Android && present(query.kind.as_ref()).and_then(Kind::from_name) == Some(Kind::Apk);
        if asks_apk {
            return found(&format!("/download#{}", platform.slug()));
        }
        // A store redirect never waits for `latest.json`. Count it under
        // the version already in memory; before one is known the version
        // field is empty, which means exactly that.
        let version = state.downloads.last_known_version().unwrap_or_default();
        return hand_out_store(&state, &method, &headers, &version, platform, store).await;
    }
    if phone {
        // iOS is store-only. Android hands out its APK while Google Play is
        // not live, and redirects to the card while there is no file.
        if platform == Platform::Android
            && let Some(release) = state.downloads.latest().await
            && let Some(file) = asked_file(&release, platform, &query)
        {
            return hand_out(&state, &method, &headers, &release.version, file).await;
        }
        return found(&format!("/download#{}", platform.slug()));
    }
    let Some(release) = state.downloads.latest().await else {
        return found("/download");
    };
    let linux = platform == Platform::Linux;
    let arch = match present(query.arch.as_ref()) {
        Some(name) => Some(Arch::from_name(name).filter(|arch| *arch != Arch::Universal).unwrap_or(Arch::X64)),
        None => linux.then_some(Arch::X64),
    };
    let asked =
        present(query.kind.as_ref()).map(|name| Kind::from_name(name).filter(|kind| kind.platform() == platform));
    // `None` when asked for a kind this platform has not got.
    let kind = match asked {
        _ if linux => Some(Some(asked.flatten().unwrap_or(Kind::Deb))),
        None => Some(None),
        Some(kind) => kind.map(Some),
    };
    match kind.and_then(|kind| release.pick(platform, kind, arch)) {
        Some(file) => hand_out(&state, &method, &headers, &release.version, file).await,
        None if linux => {
            let (kind, arch) = (kind.flatten().unwrap_or(Kind::Deb), arch.unwrap_or(Arch::X64));
            found(&format!("/download?kind={}&arch={}#linux", kind.name(), arch.name()))
        }
        None => found(&format!("/download#{}", platform.slug())),
    }
}

/// What `curl -fsSL https://buwiz.com/install-linux.sh | sh` runs: a 302,
/// not kept, to the released install script. While there is none, a
/// browser goes to the Linux downloads, and anything else (curl) gets a
/// 404, so a web page is never piped into `sh`.
async fn install_linux_script(State(state): State<AppState>, method: Method, headers: HeaderMap) -> Response {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if is_app_host(header(header::HOST)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let release = state.downloads.latest().await;
    let script =
        release.as_deref().and_then(|release| Some((release, release.pick(Platform::Linux, Some(Kind::Sh), None)?)));
    match script {
        Some((release, script)) => hand_out(&state, &method, &headers, &release.version, script).await,
        None if header(header::ACCEPT).contains("text/html") => found("/download#linux"),
        None => {
            (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")], "No Linux install script is released yet.\n")
                .into_response()
        }
    }
}

/// Sends the browser on to a platform's store, counting that the click went
/// to the store rather than to a file (see [`downloads::count_store`]).
async fn hand_out_store(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
    version: &str,
    platform: Platform,
    store: downloads::Store,
) -> Response {
    let agent = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if method != Method::HEAD
        && downloads::is_download(agent)
        && let Err(error) = downloads::count_store(&state.db, state.downloads.app(), version, platform, store).await
    {
        tracing::warn!(%error, store = ?store, "could not count a store download");
    }
    found(&store.link(&state.config.stores).url)
}

/// Sends the browser on to `file`, counting the download under the file's
/// own version label when it has one (see [`downloads::count`]) unless it is
/// a HEAD or a crawler. A count that fails is logged, never in the way of
/// the download.
async fn hand_out(state: &AppState, method: &Method, headers: &HeaderMap, version: &str, file: &File) -> Response {
    let agent = headers.get(header::USER_AGENT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let count_version = file.version_label.as_deref().unwrap_or(version);
    if method != Method::HEAD
        && downloads::is_download(agent)
        && let Err(error) = downloads::count(&state.db, state.downloads.app(), count_version, file).await
    {
        tracing::warn!(%error, file = file.name, "could not count a download");
    }
    found(&file.url)
}

/// A 302 the browser does not keep.
fn found(location: &str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, location), (header::CACHE_CONTROL, "no-store")]).into_response()
}

/// `/account` was the old name of My TINs.
async fn moved_to_tins(uri: Uri) -> Response {
    moved(&uri, "/tins")
}

/// `/admin/…` became `/staff/…`; the claims list is `/staff/queue`. A
/// permanent redirect keeps the method, so old forms still post.
async fn moved_to_staff(uri: Uri) -> Response {
    let rest = uri.path().strip_prefix("/admin").unwrap_or_default().trim_end_matches('/');
    let path = match rest {
        "" | "/claims" => "/staff/queue".to_owned(),
        rest => format!("/staff{rest}"),
    };
    moved(&uri, &path)
}

fn session_cookie(state: &AppState, value: &str, max_age: i64) -> HeaderValue {
    let secure = if state.config.secure_cookies { "; Secure" } else { "" };
    let cookie =
        format!("{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}", state.config.session_cookie());
    HeaderValue::from_str(&cookie).expect("cookie is ASCII")
}

pub(crate) fn internal(error: impl Into<anyhow::Error>) -> Response {
    tracing::error!(error = ?error.into(), "form post failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong. Try again.").into_response()
}

#[derive(Deserialize)]
struct EmailStart {
    email: String,
    next: Option<String>,
    /// Turnstile's token, when the form has its widget
    /// ([`crate::account::guard`]).
    #[serde(rename = "cf-turnstile-response")]
    human: Option<String>,
}

/// Which of the sign-in endpoints' two kinds a request to them is, by its
/// host: an app's JSON on the API host only, the web's form on the account
/// host only (where Cloudflare challenges the form; docs/deploy.md,
/// "Cloudflare rules for sign-in"). `None`: answered `404`, as if there
/// were no such path there.
///
/// Off a public deployment only (`secure_cookies` off: the account origin
/// is not https), a loopback host (`localhost`, `127.0.0.1`, `[::1]`, any
/// port) takes both: that is a developer's own machine, where one address
/// serves everything. On a public deployment a loopback host is any other
/// unknown host, so the allowance never rests on the `Host` header alone.
fn sign_in_kind(state: &AppState, headers: &HeaderMap) -> Option<bool> {
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let json = app_sign_in::is_json(headers);
    if !state.config.secure_cookies && is_loopback_host(host) {
        return Some(json);
    }
    let site = crate::sites::canonical::Site::for_host(host);
    let expected = if json { crate::sites::canonical::Site::Api } else { crate::sites::canonical::Site::Account };
    (site == expected).then_some(json)
}

/// Whether a `Host` header names this machine itself, whatever the port.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        // An IPv6 literal: up to its closing bracket.
        Some(rest) => rest.split_once(']').map_or("", |(address, _)| address),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    matches!(name.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1")
}

/// `POST /auth/email/start`: an app's JSON ([`app_sign_in::start`]) on the
/// API host, or the web's form on the account host.
async fn email_start_or_app(State(state): State<AppState>, request: axum::extract::Request) -> Response {
    match sign_in_kind(&state, request.headers()) {
        None => return StatusCode::NOT_FOUND.into_response(),
        Some(true) => return app_sign_in::start(state, request).await,
        Some(false) => {}
    }
    let headers = request.headers().clone();
    match Form::<EmailStart>::from_request(request, &state).await {
        Ok(form) => email_start(State(state), headers, form).await,
        Err(rejection) => rejection.into_response(),
    }
}

/// `POST /auth/email/verify`: an app's JSON ([`app_sign_in::verify`]), or
/// the web's form. Both count against the network's tries at a code
/// ([`crate::account::guard::SignInGuard::count_verify_try`]) before their
/// body is read, and share verify's places for the database work.
async fn email_verify_or_app(State(state): State<AppState>, request: axum::extract::Request) -> Response {
    match sign_in_kind(&state, request.headers()) {
        None => return StatusCode::NOT_FOUND.into_response(),
        Some(true) => return app_sign_in::verify(state, request).await,
        Some(false) => {}
    }
    let headers = request.headers().clone();
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    // Counted before the form is read; a refusal reads it only to send
    // the person back to their code page, and touches no database.
    let counted = state.sign_in_guard.count_verify_try(&headers);
    app_sign_in::alert_if_refused_many(&state);
    let form = match Form::<EmailVerify>::from_request(request, &state).await {
        Ok(Form(form)) => form,
        Err(rejection) => return rejection.into_response(),
    };
    if counted.is_err() {
        return back_to_code_page(form, Notice::CodeTriesTooMany);
    }
    email_verify(&state, form).await
}

/// Back to the code page with `notice`, keeping its address, next page and
/// countdown.
fn back_to_code_page(form: EmailVerify, notice: Notice) -> Response {
    let next = safe_next(form.next.as_deref());
    let email = accounts::normalize_email(&form.email).unwrap_or_default();
    let expires = form.expires.unwrap_or_default();
    see_other(link("/login/verify", Some(notice), &[("email", &email), ("next", &next), ("expires", &expires)]))
}

/// `POST /auth/email/resend`: the apps' only, JSON on the API host.
async fn app_resend(State(state): State<AppState>, request: axum::extract::Request) -> Response {
    if sign_in_kind(&state, request.headers()) != Some(true) {
        return StatusCode::NOT_FOUND.into_response();
    }
    app_sign_in::resend(state, request).await
}

/// Mails staff, at most once an hour ([`crate::account::guard`]), that
/// Turnstile answered without the hostname or action, so the web form took
/// its tokens unbound.
async fn unbound_alert(state: AppState) {
    let subject = "Sign-in: Turnstile's answers lack the hostname or action";
    let text = "Cloudflare Turnstile answered a sign-in form's check without the hostname or the action. \
                The web form lets such answers through, as before these fields were checked, so web sign-in \
                goes on; the apps' checks are refused until the fields are back.\n\n\
                This is mailed at most once an hour. See docs/accounts.md, \"The app check and the caps\".";
    app_sign_in::mail_staff(&state, subject, text).await;
}

async fn email_start(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<EmailStart>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let next = safe_next(form.next.as_deref());
    let email = match accounts::normalize_email(&form.email) {
        Ok(email) => email,
        Err(notice) => return see_other(link("/login", Some(notice), &[("next", &next)])),
    };
    let counted = state.sign_in_guard.check(&headers, form.human.as_deref()).await;
    if state.sign_in_guard.take_unbound_alert() {
        tokio::spawn(unbound_alert(state.clone()));
    }
    let counted = match counted {
        Ok(counted) => counted,
        Err(refused) => {
            let notice = match refused {
                Refused::NotHuman => Notice::NotHuman,
                Refused::NetworkTooMany => Notice::CodeNetworkTooMany,
            };
            return see_other(link("/login", Some(notice), &[("next", &next), ("email", &email)]));
        }
    };
    // For the code page's countdown, in ms. Taken before the code is stored,
    // so it never outlasts the code.
    let expires =
        ((time::OffsetDateTime::now_utc() + accounts::CODE_TTL).unix_timestamp_nanos() / 1_000_000).to_string();
    let issued = match accounts::issue_code(&state.db, &email, &state.config.admin_emails).await {
        Ok(issued) => Some(issued),
        Err(CodeError::TooMany) => {
            state.sign_in_guard.forgive(&counted);
            return see_other(link("/login", Some(Notice::CodeTooMany), &[("next", &next), ("email", &email)]));
        }
        // An address without an account, while the unused codes are at
        // their limit: nothing is mailed. The post counts against its
        // network all the same, as one for an address with an account does.
        Err(CodeError::Busy) => {
            app_sign_in::note_capped(&state, Capped::Web);
            None
        }
        Err(error) => return internal(anyhow::anyhow!(error)),
    };
    let full = issued.as_ref().is_none_or(|issued| issued.full);
    match issued.map(|issued| (issued.id, issued.code)) {
        // A test account with a fixed code: its holder has the code
        // already. Logs carry no address (docs/deploy.md#logs).
        Some((_, IssuedCode::Fixed)) => {
            tracing::info!("a code was asked for a test account with a fixed code: nothing is mailed");
        }
        Some((id, IssuedCode::Mail(code))) => {
            if let Err(error) = state.mailer.send_sign_in_code(&email, &code).await {
                accounts::take_back(&state.db, id).await;
                // At the limit no mail is tried for an address without an
                // account, so an error would tell that this one has one.
                if !full {
                    return internal(error);
                }
                tracing::error!(error = ?error, "web sign-in: a code could not be mailed, at the limit on unused codes");
            }
        }
        None => {}
    }
    // While that limit is reached everybody reads the same page, and it
    // promises a mail only to someone who has an account, with no expiry to
    // count down to. So a new address is not told to wait for a mail, and the
    // page tells nothing about which addresses have an account.
    see_other(if full {
        link("/login/verify", Some(Notice::CodeForAccounts), &[("email", &email), ("next", &next)])
    } else {
        link("/login/verify", Some(Notice::CodeSent), &[("email", &email), ("next", &next), ("expires", &expires)])
    })
}

#[derive(Deserialize)]
struct EmailVerify {
    email: String,
    code: String,
    next: Option<String>,
    /// The code page's countdown, passed back to it on a wrong code.
    expires: Option<String>,
}

/// The web form's verify, once [`email_verify_or_app`] counted it: in one
/// of verify's places for the database work (waited for at most two
/// seconds, else "try again in a moment"), held until the code is spent,
/// and in a transaction whose locks and connection are waited for at most
/// three.
async fn email_verify(state: &AppState, form: EmailVerify) -> Response {
    let next = safe_next(form.next.as_deref());
    let Ok(email) = accounts::normalize_email(&form.email) else {
        return see_other(link("/login", Some(Notice::EmailInvalid), &[("next", &next)]));
    };
    let Some(slot) = app_sign_in::verify_slot(state).await else {
        return back_to_code_page(form, Notice::SignInBusy);
    };
    let redeemed = match app_sign_in::begin_waiting(&state.db).await {
        Ok(tx) => accounts::redeem_code(tx, &state.config.document_key, &email, &form.code).await,
        Err(error) => Err(error.into()),
    };
    let (account, stopped) = match redeemed {
        Ok(redeemed) => redeemed,
        Err(CodeError::Invalid | CodeError::TooMany | CodeError::Busy) => {
            return back_to_code_page(form, Notice::CodeInvalid);
        }
        Err(CodeError::Internal(error))
            if error.downcast_ref::<sqlx::Error>().is_some_and(app_sign_in::is_lock_timeout) =>
        {
            tracing::warn!("web sign-in: a lock or a connection was not had in time; sent back to try again");
            return back_to_code_page(form, Notice::SignInBusy);
        }
        Err(CodeError::Internal(error)) => return internal(error),
    };
    // The code is spent: what follows is a signed-in person's, not a guess,
    // and needs no place.
    drop(slot);
    if stopped {
        firms::mail_returned(state, account.id);
    }
    // The code was right, but a banned account gets no session. Its code
    // was emailed like any other, so typing an email tells nothing. Only
    // to delete itself does it get one, which no page but `/delete` takes
    // ([`deletion_account`]).
    match accounts::is_banned(&state.db, account.id).await {
        Ok(false) => {}
        Ok(true) if next == DELETE_PAGE => {}
        Ok(true) => return see_other(link("/login", Some(Notice::AccountBanned), &[])),
        Err(error) => return internal(error),
    }
    let token = match accounts::start_session(&state.db, account.id).await {
        Ok(token) => token,
        Err(error) => return internal(error),
    };
    let mut response = see_other(next);
    response
        .headers_mut()
        .insert(header::SET_COOKIE, session_cookie(state, &token, accounts::SESSION_TTL.whole_seconds()));
    response
}

#[derive(Deserialize)]
struct LogoutForm {
    /// Where to come back to after signing in again: "Use another
    /// account" on an app's sign-in page sends its own address.
    #[serde(default)]
    next: Option<String>,
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Result<Form<LogoutForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    if let Some(token) = accounts::cookie(&headers, state.config.session_cookie())
        && let Err(error) = accounts::end_session(&state.db, token).await
    {
        return internal(error);
    }
    let next = form.ok().and_then(|Form(form)| form.next).map(|next| safe_next(Some(&next)));
    let params: Vec<(&str, &str)> = next.iter().map(|next| ("next", next.as_str())).collect();
    let mut response = see_other(link("/login", Some(Notice::SignedOut), &params));
    response.headers_mut().insert(header::SET_COOKIE, session_cookie(&state, "", 0));
    response
}

/// Signed-in account, or a redirect to sign in and come back to `back_to`.
async fn require_session(state: &AppState, headers: &HeaderMap, back_to: &str) -> Result<Account, Response> {
    match session_account(state, headers).await {
        Ok(Some(account)) => Ok(account),
        Ok(None) => Err(see_other(link("/login", Some(Notice::SignInFirst), &[("next", back_to)]))),
        Err(error) => Err(internal(error)),
    }
}

/// Where people delete their account.
pub const DELETE_PAGE: &str = "/delete";

/// The account of the session, banned or not, for deleting it; or a
/// redirect to sign in and come back to `/delete`.
async fn require_deletion_session(state: &AppState, headers: &HeaderMap) -> Result<Account, Response> {
    match deletion_account(state, headers).await {
        Ok(Some(account)) => Ok(account),
        Ok(None) => Err(see_other(link("/login", Some(Notice::SignInFirst), &[("next", DELETE_PAGE)]))),
        Err(error) => Err(internal(error)),
    }
}

/// The person asks for a code to delete their account. It is mailed now,
/// unless the account can't be deleted.
async fn deletion_code(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_deletion_session(&state, &headers).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let admins = &state.config.admin_emails;
    let notice = match deletion::send_code(&state.db, &state.mailer, admins, account.id, &account.email).await {
        Ok(()) => Notice::DeleteCodeSent,
        Err(DeleteError::Refused(notice)) => notice,
        Err(DeleteError::Code(CodeError::TooMany)) => Notice::CodeTooMany,
        Err(error) => return internal(anyhow::anyhow!(error)),
    };
    see_other(link(DELETE_PAGE, Some(notice), &[]))
}

#[derive(Deserialize)]
struct DeleteForm {
    code: String,
}

/// The person types the code: the account is deleted, and the browser
/// signed out.
async fn delete_account(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<DeleteForm>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_deletion_session(&state, &headers).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let admins = &state.config.admin_emails;
    match deletion::delete(&state.db, &state.documents, admins, account.id, &form.code).await {
        Ok(()) => {}
        Err(DeleteError::Refused(notice)) => return see_other(link(DELETE_PAGE, Some(notice), &[])),
        Err(DeleteError::Code(_)) => return see_other(link(DELETE_PAGE, Some(Notice::DeleteCodeInvalid), &[])),
        Err(DeleteError::Internal(error)) => return internal(error),
    }
    let mut response = see_other(link("/login", Some(Notice::AccountDeleted), &[]));
    response.headers_mut().insert(header::SET_COOKIE, session_cookie(&state, "", 0));
    response
}

#[derive(Deserialize)]
struct DeviceDecision {
    user_code: String,
    decision: String,
}

async fn device_decision(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<DeviceDecision>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/device").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let Some(user_code) = oauth::normalize_user_code(&form.user_code) else {
        return see_other(link("/device", Some(Notice::DeviceInvalid), &[]));
    };
    let approve = form.decision == "approve";
    match oauth::decide_device(&state.db, &user_code, account.id, approve, false).await {
        Ok(oauth::DeviceDecided::Done) => {
            let notice = if approve { Notice::DeviceApproved } else { Notice::DeviceDenied };
            see_other(link("/device", Some(notice), &[]))
        }
        Ok(oauth::DeviceDecided::Gone) => see_other(link("/device", Some(Notice::DeviceInvalid), &[])),
        Ok(oauth::DeviceDecided::Banned) => see_other(link("/device", Some(Notice::AccountBanned), &[])),
        Err(error) => internal(error),
    }
}

/// Staff approve or decline the TIN check helper's code. It is approved only
/// from where the helper itself runs ([`SignInGuard::helper_is_here`]), so a
/// code that somebody else sent lets nobody in.
///
/// [`SignInGuard::helper_is_here`]: crate::account::guard::SignInGuard::helper_is_here
async fn tin_check_decision(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<DeviceDecision>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let page = crate::account::tin_check::APPROVE_PAGE;
    let staff = match require_staff(&state, &headers, page, Power::Review).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let Some(user_code) = oauth::normalize_user_code(&form.user_code) else {
        return see_other(link(page, Some(Notice::DeviceInvalid), &[]));
    };
    let approve = form.decision == "approve";
    if approve {
        // Without the address there is nothing to compare: refused on a
        // public deployment.
        let known = !state.config.public_deployment() || crate::uptime::keys::client_ip(&headers).is_some();
        match state.sign_in_guard.helper_is_here(&headers, &user_code) {
            Some(true) if known => {}
            Some(_) => return see_other(link(page, Some(Notice::TinCheckElsewhere), &[])),
            None => return see_other(link(page, Some(Notice::DeviceInvalid), &[])),
        }
    }
    let notice = match oauth::decide_device(&state.db, &user_code, staff.account.id, approve, true).await {
        Ok(oauth::DeviceDecided::Done) if approve => Notice::TinCheckApproved,
        Ok(oauth::DeviceDecided::Done) => Notice::DeviceDenied,
        Ok(oauth::DeviceDecided::Gone) => Notice::DeviceInvalid,
        Ok(oauth::DeviceDecided::Banned) => Notice::AccountBanned,
        Err(error) => return internal(error),
    };
    see_other(link(page, Some(notice), &[]))
}

#[derive(Deserialize)]
struct SkipQuery {
    #[serde(default)]
    skip: Option<String>,
}

async fn submit_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SkipQuery>,
    multipart: Multipart,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins/new").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let back = |notice: Notice| see_other(link("/tins/new", Some(notice), &[]));
    // "Skip for now" says so in the link, before any file: files chosen
    // anyway are not read into memory.
    let skip_files = query.skip.as_deref() == Some("1");
    let form = match read_form(multipart, skip_files).await {
        Ok(form) => form,
        Err(notice) => return back(notice),
    };
    let Some(kind) = ClaimKind::parse(&form.kind) else {
        return back(Notice::KindMissing);
    };
    let tin = match Tin::parse_fields(&form.tin, &form.branch) {
        Ok(tin) => tin,
        Err(notice) => return back(notice),
    };
    let papers_later = skip_files || form.skip;
    // Saved for later, half-typed details are left out: they are asked for
    // with the papers.
    let person = match (kind, form.person.check()) {
        (ClaimKind::Business, _) => None,
        (ClaimKind::Personal, _) if !state.config.claim_person => None,
        (ClaimKind::Personal, Ok(person)) => Some(person),
        (ClaimKind::Personal, Err(_)) if papers_later => None,
        (ClaimKind::Personal, Err(_)) => return back(Notice::PersonMissing),
    };
    let claim = NewClaim {
        kind,
        tin,
        registered_name: form.registered_name,
        trade_name: form.trade_name,
        person,
        uploads: form.uploads,
        papers_later,
    };
    match claims::submit(&state.db, &state.documents, &state.config.document_key, account.id, claim).await {
        Ok(_) if papers_later => see_other(link("/tins", Some(Notice::TinSaved), &[])),
        Ok(claim_id) => {
            ocr::queue_claim(&state, claim_id).await;
            see_other(link("/tins", Some(Notice::ClaimSubmitted), &[]))
        }
        Err(SubmitError::Invalid(notice)) => back(notice),
        Err(SubmitError::Internal(error)) => internal(error),
    }
}

async fn resend_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    multipart: Multipart,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let fix_page = format!("/tins/claims/{claim_id}/fix");
    let account = match require_session(&state, &headers, &fix_page).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let back = |notice: Notice| see_other(link(&fix_page, Some(notice), &[]));
    let form = match read_claim_form(multipart).await {
        Ok(form) => form,
        Err(notice) => return back(notice),
    };
    let fix = Resend {
        registered_name: form.registered_name,
        trade_name: form.trade_name,
        person: form.person,
        uploads: form.uploads,
    };
    let (key, claim_person) = (&state.config.document_key, state.config.claim_person);
    match claims::resend(&state.db, &state.documents, key, account.id, claim_id, fix, claim_person).await {
        Ok(()) => {
            ocr::queue_claim(&state, claim_id).await;
            see_other(link("/tins", Some(Notice::ClaimResent), &[]))
        }
        Err(SubmitError::Invalid(notice @ (Notice::ClaimMissing | Notice::NotSentBack))) => {
            see_other(link("/tins", Some(notice), &[]))
        }
        Err(SubmitError::Invalid(notice)) => back(notice),
        Err(SubmitError::Internal(error)) => internal(error),
    }
}

/// The person sends the papers for a TIN saved without them, from its
/// verify page.
async fn send_papers(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    multipart: Multipart,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let verify_page = format!("/tins/claims/{claim_id}/verify");
    let account = match require_session(&state, &headers, &verify_page).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let back = |notice: Notice| see_other(link(&verify_page, Some(notice), &[]));
    let form = match read_claim_form(multipart).await {
        Ok(form) => form,
        Err(notice) => return back(notice),
    };
    let papers = Papers {
        registered_name: form.registered_name,
        trade_name: form.trade_name,
        person: form.person,
        uploads: form.uploads,
    };
    let (key, claim_person) = (&state.config.document_key, state.config.claim_person);
    match claims::send_papers(&state.db, &state.documents, key, account.id, claim_id, papers, claim_person).await {
        Ok(()) => {
            ocr::queue_claim(&state, claim_id).await;
            see_other(link("/tins", Some(Notice::ClaimSubmitted), &[]))
        }
        Err(SubmitError::Invalid(notice @ (Notice::ClaimMissing | Notice::NotUnverified))) => {
            see_other(link("/tins", Some(notice), &[]))
        }
        Err(SubmitError::Invalid(notice)) => back(notice),
        Err(SubmitError::Internal(error)) => internal(error),
    }
}

/// The fields of the add-a-TIN, verify and fix forms. Files arrive in
/// fields named after their [`DocumentKind`]; `skip` is step 3's "Skip for
/// now".
#[derive(Default)]
struct ClaimForm {
    kind: String,
    tin: String,
    branch: String,
    registered_name: String,
    trade_name: String,
    person: Typed,
    uploads: Vec<Upload>,
    skip: bool,
}

async fn read_claim_form(multipart: Multipart) -> Result<ClaimForm, Notice> {
    read_form(multipart, false).await
}

/// [`read_claim_form`]; with `skip_files`, file fields are passed over
/// unread (the body limit still holds).
async fn read_form(mut multipart: Multipart, skip_files: bool) -> Result<ClaimForm, Notice> {
    let mut form = ClaimForm::default();
    let mut total = 0usize;
    while let Some(field) = multipart.next_field().await.map_err(|_| Notice::BadUpload)? {
        let name = field.name().unwrap_or_default().to_owned();
        let text = match name.as_str() {
            "kind" => Some(&mut form.kind),
            "tin" => Some(&mut form.tin),
            "branch" => Some(&mut form.branch),
            "registered_name" => Some(&mut form.registered_name),
            "trade_name" => Some(&mut form.trade_name),
            "first_name" => Some(form.person.first_name.get_or_insert_default()),
            "middle_name" => Some(form.person.middle_name.get_or_insert_default()),
            "last_name" => Some(form.person.last_name.get_or_insert_default()),
            "name_suffix" => Some(form.person.name_suffix.get_or_insert_default()),
            "gender" => Some(form.person.gender.get_or_insert_default()),
            "birth_date" => Some(form.person.birth_date.get_or_insert_default()),
            _ => None,
        };
        if let Some(text) = text {
            *text = field.text().await.map_err(|_| Notice::BadUpload)?;
            continue;
        }
        if name == "no_middle_name" {
            form.person.no_middle_name = Some(field.text().await.map_err(|_| Notice::BadUpload)? == "1");
            continue;
        }
        if name == "skip" {
            form.skip = field.text().await.map_err(|_| Notice::BadUpload)? == "1";
            continue;
        }
        let Some(kind) = DocumentKind::parse(&name) else {
            continue;
        };
        if skip_files {
            continue;
        }
        let filename = field.file_name().unwrap_or_default().to_owned();
        let bytes = field.bytes().await.map_err(|_| Notice::FileTooBig)?;
        // An empty file input still sends a part with no name and no bytes.
        if bytes.is_empty() && filename.is_empty() {
            continue;
        }
        total += bytes.len();
        if bytes.len() > claims::MAX_FILE_BYTES || total > CLAIM_TOTAL_BYTES {
            return Err(Notice::FileTooBig);
        }
        form.uploads.push(Upload { kind, filename, bytes: bytes.to_vec() });
    }
    // The ticked box wins over a name left in the other.
    if form.person.no_middle_name == Some(true) {
        form.person.middle_name = None;
    }
    Ok(form)
}

async fn withdraw_claim(State(state): State<AppState>, headers: HeaderMap, Path(claim_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match claims::withdraw(&state.db, &state.documents, claim_id, account.id).await {
        Ok(true) => see_other(link("/tins", Some(Notice::ClaimWithdrawn), &[])),
        Ok(false) => see_other(link("/tins", Some(Notice::AlreadyDecided), &[])),
        Err(error) => internal(error),
    }
}

/// The claimant deletes a claim that never became active.
async fn delete_claim(State(state): State<AppState>, headers: HeaderMap, Path(claim_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match claims::delete(&state.db, &state.documents, claim_id, &account, By::Owner).await {
        Ok(notice) | Err(DecideError::Refused(notice)) => see_other(link("/tins", Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

/// The copy's session gate (§13.2): signed in, and the session signed
/// in within the last 10 minutes — a copy change is as sensitive as a
/// deletion. Otherwise a redirect: sign in (again) and come back.
async fn copy_session(state: &AppState, headers: &HeaderMap) -> Result<accounts::SessionDetails, Response> {
    let Some(token) = accounts::cookie(headers, state.config.session_cookie()) else {
        return Err(see_other(link("/login", Some(Notice::SignInFirst), &[("next", "/tins")])));
    };
    match accounts::session_details(&state.db, token).await {
        Err(error) => Err(internal(error)),
        Ok(None) => Err(see_other(link("/login", Some(Notice::SignInFirst), &[("next", "/tins")]))),
        Ok(Some(details)) => {
            let fresh = details.created_at > time::OffsetDateTime::now_utc() - time::Duration::minutes(10);
            if fresh {
                Ok(details)
            } else {
                Err(see_other(link("/login", Some(Notice::CopySignInFresh), &[("next", "/tins")])))
            }
        }
    }
}

/// The copy's row gate (§13.2): the caller's own approved row — paused
/// is approved — on no practice account (D7) and never a test TIN's
/// (D8); anything else answers as a row that does not exist.
async fn copy_row(state: &AppState, account_id: Uuid, claim_id: Uuid) -> Result<(), Response> {
    // The copy exists only where TIN_MAIL lets the account see
    // confirmations (§13), so never on a practice account; anywhere else,
    // as a row that does not exist.
    match crate::filing::tin_mail::visible(&state.db, &state.config, account_id).await {
        Err(error) => return Err(internal(error)),
        Ok(false) => return Err(see_other(link("/tins", Some(Notice::ClaimMissing), &[]))),
        Ok(true) => {}
    }
    let ok: bool = match sqlx::query_scalar::<_, String>(
        "SELECT tin_root FROM tin_claims WHERE id = $1 AND account_id = $2 AND status = 'approved'",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(&state.db)
    .await
    {
        Err(error) => return Err(internal(error)),
        Ok(None) => false,
        Ok(Some(root)) => !crate::account::tin::is_test_root(&root),
    };
    if ok { Ok(()) } else { Err(see_other(link("/tins", Some(Notice::ClaimMissing), &[]))) }
}

/// The copy start/change form: `email` is the new address.
#[derive(serde::Deserialize)]
struct CopyForm {
    email: String,
}

/// `POST /tins/claims/{id}/copy` — turning on or changing (§13.2): the
/// checks in order, then a random code to the new address. The answer
/// never says whether an account holds the address.
async fn copy_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<CopyForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let session = match copy_session(&state, &headers).await {
        Ok(session) => session,
        Err(redirect) => return redirect,
    };
    if let Err(redirect) = copy_row(&state, session.account.id, claim_id).await {
        return redirect;
    }
    let email = match accounts::normalize_email(&form.email) {
        Ok(email) => email,
        Err(notice) => return see_other(link("/tins", Some(notice), &[])),
    };
    // An @buwiz.com address is the TIN's own inbox or another's: never a
    // copy address.
    if email.ends_with("@buwiz.com") {
        return see_other(link("/tins", Some(Notice::EmailInvalid), &[]));
    }
    match crate::filing::copy::issue_code(&state.db, &email, session.session_id, claim_id).await {
        Ok(code) => {
            if let Err(error) = state.mailer.send_copy_code(&email, &code).await {
                tracing::error!(error = ?error, "copy code mail failed");
                return internal(error);
            }
        }
        Err(accounts::CodeError::TooMany) => return see_other(link("/tins", Some(Notice::CodeTooMany), &[])),
        // The form's own limits, the same for every address (§13.2).
        Err(accounts::CodeError::Busy) => return see_other(link("/tins", Some(Notice::CopyCodeBusy), &[])),
        Err(accounts::CodeError::Invalid) => {
            return see_other(link("/tins", Some(Notice::CodeInvalid), &[]));
        }
        Err(accounts::CodeError::Internal(error)) => return internal(error),
    }
    // To the TIN's own box, which now asks for the code.
    see_other(format!("{}#copy-{claim_id}", link("/tins", Some(Notice::CopyCodeSent), &[])))
}

/// The copy confirm form: the mailed code.
#[derive(serde::Deserialize)]
struct CopyConfirmForm {
    code: String,
}

/// `POST /tins/claims/{id}/copy/confirm` — the code, in the same web
/// session that asked (§13.2). Confirmed: the address is sealed, the 24
/// hours start, the notices go out (§13.3).
async fn copy_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<CopyConfirmForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let session = match copy_session(&state, &headers).await {
        Ok(session) => session,
        Err(redirect) => return redirect,
    };
    if let Err(redirect) = copy_row(&state, session.account.id, claim_id).await {
        return redirect;
    }
    let address = match crate::filing::copy::redeem_code(&state.db, session.session_id, claim_id, &form.code).await {
        Ok(Some(address)) => address,
        Ok(None) => return see_other(link("/tins", Some(Notice::CodeInvalid), &[])),
        Err(error) => return internal(error),
    };
    if let Err(error) =
        crate::filing::copy::confirm(&state.db, &state.config.document_key, claim_id, session.account.id, &address)
            .await
    {
        return internal(error);
    }
    // The notices (§13.3): to the account's own address and to the copy
    // address in force, if any — the new one is not in force yet. The
    // words name the new address's hint and where the copy is turned
    // off, never the TIN (D50). A mail failure never undoes the
    // confirmation.
    let hint = crate::filing::copy::hint(&address);
    let subject = "A copy of BIR confirmations is changing";
    let text = format!(
        "A copy of a TIN's BIR confirmations was set to go to {hint}. The change takes effect 24 hours \
         from now; a new change in that time starts the 24 hours again.\n\n\
         The copy is changed or turned off on My TINs at {origin}/tins.\n\nBuwiz",
        origin = state.config.account_origin
    );
    let mut recipients = vec![session.account.email.clone()];
    if let Ok(Some(settings)) = crate::filing::copy::settings_of(&state.db, &state.config.document_key, claim_id).await
        && let Ok(Some(current)) = settings.address(&state.config.document_key, claim_id)
    {
        recipients.push(current);
    }
    for recipient in recipients {
        if let Err(error) = state.mailer.send_notice(&recipient, subject, &text).await {
            tracing::error!(error = ?error, "copy notice mail failed");
        }
    }
    see_other(link("/tins", Some(Notice::CopyStarted), &[]))
}

#[derive(Deserialize)]
struct MailReadForm {
    letter: Uuid,
}

/// `POST /mail/read` — marks the letter that Mail opened by itself, once a
/// person sees it (account.js).
async fn mail_read(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<MailReadForm>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/mail").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match crate::filing::mail_box::mark_read(&state.db, &state.config, account.id, &[form.letter]).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => internal(error),
    }
}

#[derive(Deserialize)]
struct MailSearchForm {
    at: String,
    branch: Option<String>,
    q: Option<String>,
    find: Option<String>,
}

/// `POST /mail/search` — back to the page of Mail it came from, with what was
/// typed sealed in the address: it can be a TIN, and an address stays in the
/// browser's history.
async fn mail_search(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<MailSearchForm>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/mail").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let at = match form.at.strip_prefix("/mail/").and_then(|id| id.parse::<Uuid>().ok()) {
        Some(id) => format!("/mail/{id}"),
        None => "/mail".to_owned(),
    };
    let mut params = Vec::new();
    if let Some(branch) = form.branch {
        params.push(("branch", branch));
    }
    for (name, typed) in [("q", form.q), ("find", form.find)] {
        match crate::filing::mail_box::seal_search(&state.config, account.id, typed.as_deref().unwrap_or_default()) {
            Ok(Some(sealed)) => params.push((name, sealed)),
            Ok(None) => {}
            Err(error) => return internal(error),
        }
    }
    let params: Vec<(&str, &str)> = params.iter().map(|(name, value)| (*name, value.as_str())).collect();
    see_other(link(&at, None, &params))
}

/// `POST /tins/claims/{id}/copy/off` — off at once (§13.1): a waiting
/// change is dropped with it.
async fn copy_off(State(state): State<AppState>, headers: HeaderMap, Path(claim_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let session = match copy_session(&state, &headers).await {
        Ok(session) => session,
        Err(redirect) => return redirect,
    };
    if let Err(redirect) = copy_row(&state, session.account.id, claim_id).await {
        return redirect;
    }
    match crate::filing::copy::turn_off(&state.db, claim_id, session.account.id).await {
        Ok(()) => see_other(link("/tins", Some(Notice::CopyStopped), &[])),
        Err(error) => internal(error),
    }
}

/// The owner gives up an active TIN.
async fn remove_tin(State(state): State<AppState>, headers: HeaderMap, Path(claim_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match claims::end_ownership(&state.db, claim_id, &account, By::Owner).await {
        Ok(notice) | Err(DecideError::Refused(notice)) => see_other(link("/tins", Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

/// Where a file change goes back to: the claim's files page, or My TINs
/// when the claim is gone or no longer open.
fn after_file_change(claim_id: Uuid, notice: Notice) -> Response {
    match notice {
        Notice::ClaimMissing | Notice::FilesLocked => see_other(link("/tins", Some(notice), &[])),
        notice => see_other(link(&format!("/tins/claims/{claim_id}/files"), Some(notice), &[])),
    }
}

/// One new file in the field named after the old file's kind.
async fn replace_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, document_id)): Path<(Uuid, Uuid)>,
    multipart: Multipart,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, &format!("/tins/claims/{claim_id}/files")).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let mut uploads = match read_claim_form(multipart).await {
        Ok(form) => form.uploads,
        Err(notice) => return after_file_change(claim_id, notice),
    };
    let Some(upload) = uploads.pop().filter(|_| uploads.is_empty()) else {
        return after_file_change(claim_id, Notice::ChooseFile);
    };
    let key = &state.config.document_key;
    match claims::replace_document(&state.db, &state.documents, key, &account, claim_id, document_id, upload).await {
        Ok(new_id) => {
            // The old file's reading went with its row; read the new one.
            ocr::queue_document(&state, new_id).await;
            after_file_change(claim_id, Notice::FileReplaced)
        }
        Err(SubmitError::Invalid(notice)) => after_file_change(claim_id, notice),
        Err(SubmitError::Internal(error)) => internal(error),
    }
}

async fn remove_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, document_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, &format!("/tins/claims/{claim_id}/files")).await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match claims::remove_document(&state.db, &state.documents, &account, claim_id, document_id).await {
        Ok(()) => after_file_change(claim_id, Notice::FileRemoved),
        Err(SubmitError::Invalid(notice)) => after_file_change(claim_id, notice),
        Err(SubmitError::Internal(error)) => internal(error),
    }
}

async fn revoke_device(State(state): State<AppState>, headers: HeaderMap, Path(device_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match devices::revoke(&state.db, account.id, device_id).await {
        Ok(true) => see_other(link("/tins", Some(Notice::DeviceRevoked), &[])),
        Ok(false) => see_other(link("/tins", None, &[])),
        Err(error) => internal(error),
    }
}

/// My TINs: the person deletes all returns kept on the account, as the app's
/// `DELETE /api/returns` does. For who has no device left with the app.
async fn delete_returns(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    // No app's sign-in did it.
    match crate::filing::returns::drop_all(&state, account.id, Uuid::nil()).await {
        Ok(_) => see_other(link("/tins", Some(Notice::ReturnsDeleted), &[])),
        Err(crate::base::error::ApiError::Internal(error)) => internal(error),
        // Another change of the account held its turn.
        Err(_) => see_other(link("/tins", Some(Notice::ReturnsBusy), &[])),
    }
}

/// My TINs, the asks to file: the owner answers Decline, Allow view or
/// Allow filing. Allowing makes the grant joining the two rows, exactly as
/// the app's answer endpoint does (docs/relay-protocol.md section 10).
async fn answer_request_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, request_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<AnswerRequestForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    if !["decline", "view", "file"].contains(&form.answer.as_str()) {
        return see_other(link("/tins", Some(Notice::ShareGone), &[]));
    }
    if let Err(refused) = sharing::practice_check(&state.db, account.id).await {
        return refused.into_response();
    }
    if form.answer != "decline" {
        match accept_rules(&state, account.id, form.rules).await {
            Ok(true) => {}
            Ok(false) => return see_other(link("/tins", Some(Notice::RulesFirst), &[])),
            Err(error) => return internal(error),
        }
    }
    let notice = match sharing::answer_web(&state.db, account.id, claim_id, request_id, &form.answer).await {
        Ok(sharing::WebAnswer::Done) => {
            crate::account::client_notes::soon(&state);
            Notice::ShareAnswered
        }
        Ok(sharing::WebAnswer::Gone) => Notice::ShareGone,
        Ok(sharing::WebAnswer::TooMany) => Notice::ShareTooMany,
        Ok(sharing::WebAnswer::InApp) => Notice::ShareInApp,
        Err(error) => return internal(error),
    };
    see_other(link("/tins", Some(notice), &[]))
}

/// My TINs, a firm that files for the owner: what it may do, as the app's answer
/// says it ([`firm_questions`]).
async fn answer_firm_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, question)): Path<(Uuid, Uuid)>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    if let Err(refused) = sharing::practice_check(&state.db, account.id).await {
        return refused.into_response();
    }
    let shown = fields.iter().find(|(name, _)| name == "rules").and_then(|(_, version)| version.parse().ok());
    let answer = match firm_questions::read_web(fields) {
        Ok(answer) => answer,
        Err(ApiError::Internal(error)) => return internal(error),
        Err(_) => return see_other(link("/tins", Some(Notice::FirmNothing), &[])),
    };
    if matches!(answer, Answer::Manage | Answer::Forms(_)) {
        match accept_rules(&state, account.id, shown).await {
            Ok(true) => {}
            Ok(false) => return see_other(link("/tins", Some(Notice::RulesFirst), &[])),
            Err(error) => return internal(error),
        }
    }
    let notice = match firm_questions::answer(&state, &account, claim_id, question, &answer, None).await {
        Ok(Answered::Done(_)) if answer == Answer::NotHired => Notice::FirmNotHired,
        Ok(Answered::Done(_)) => Notice::FirmAnswered,
        Ok(Answered::Before(_) | Answered::Gone) => Notice::ShareGone,
        Ok(Answered::TooMany) => Notice::ShareTooMany,
        Err(ApiError::Internal(error)) => return internal(error),
        // The page was drawn before the forms or the switch changed.
        Err(_) => Notice::ShareGone,
    };
    see_other(link("/tins", Some(notice), &[]))
}

/// Allowing on My TINs is the yes to the rules, which the page says beside it where they
/// are for the account. False where they are and the page did not name those of today
/// (`shown`), unless they were accepted before.
async fn accept_rules(state: &AppState, account_id: Uuid, shown: Option<i32>) -> anyhow::Result<bool> {
    if !rules::offered(state, account_id).await? || rules::accepted(&state.db, account_id).await? {
        return Ok(true);
    }
    if shown != Some(rules::VERSION) {
        return Ok(false);
    }
    rules::accept(&state.db, account_id).await?;
    Ok(true)
}

#[derive(Deserialize)]
pub struct AnswerRequestForm {
    answer: String,
    /// The rules for sharing that the page named, by their version.
    rules: Option<i32>,
}

/// My TINs: the owner answers a suggestion for the tax profile.
async fn answer_suggestion_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, suggestion_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<AnswerRequestForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    if let Err(redirect) = require_session(&state, &headers, "/tins").await {
        return redirect;
    }
    let token = accounts::cookie(&headers, state.config.session_cookie()).unwrap_or_default();
    let session = match accounts::session_details(&state.db, token).await {
        Ok(Some(session)) => session,
        Ok(None) => return see_other(link("/login", Some(Notice::SignInFirst), &[("next", "/tins")])),
        Err(error) => return internal(error),
    };
    let verdict = match form.answer.as_str() {
        "approve" => Verdict::Approve,
        "decline" => Verdict::Decline,
        _ => return see_other(link("/tins", Some(Notice::ShareGone), &[])),
    };
    let which = (claim_id, suggestion_id);
    let answered =
        crate::account::suggestions::decide(&state, session.account.id, which, verdict, session.session_id).await;
    let notice = match answered {
        Ok(_) if verdict == Verdict::Approve => Notice::SuggestionApproved,
        Ok(_) => Notice::SuggestionDeclined,
        Err(ApiError::WithFields { code: "suggestion_stale", .. }) => Notice::SuggestionStale,
        Err(
            ApiError::Client { code: "bad_field", .. }
            | ApiError::Refused { code: "bad_field", .. }
            | ApiError::WithFields { code: "bad_field", .. },
        ) => Notice::SuggestionNeedsOther,
        Err(ApiError::Client { code: "not_found" | "already_answered", .. }) => Notice::ShareGone,
        Err(ApiError::Client { .. } | ApiError::Refused { .. } | ApiError::WithFields { .. }) => {
            Notice::SuggestionInApp
        }
        Err(error) => return internal(error),
    };
    see_other(link("/tins", Some(notice), &[]))
}

/// My TINs: the owner has read the changes that the page showed, each a
/// `change` of the form.
async fn read_changes_web(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let changes: Vec<Uuid> = form_urlencoded::parse(body.as_bytes())
        .filter(|(name, _)| name == "change")
        .filter_map(|(_, id)| id.parse().ok())
        .collect();
    match crate::account::managed::mark_read(&state.db, account.id, &changes).await {
        Ok(()) => see_other(link("/tins", Some(Notice::ChangesRead), &[])),
        Err(error) => internal(error),
    }
}

/// My TINs, the People section: the owner revokes an access.
async fn revoke_grant_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let notice = match sharing::revoke_web(&state.db, account.id, claim_id, grant_id).await {
        Ok(true) => Notice::ShareRevoked,
        Ok(false) => Notice::ShareGone,
        Err(error) => return internal(error),
    };
    see_other(link("/tins", Some(notice), &[]))
}

/// My TINs, the People section: the owner changes an access's role.
async fn change_grant_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<ChangeGrantForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    if !["view", "file"].contains(&form.role.as_str()) {
        return see_other(link("/tins", Some(Notice::ShareGone), &[]));
    }
    if let Err(refused) = sharing::practice_check(&state.db, account.id).await {
        return refused.into_response();
    }
    let notice = match sharing::change_role_web(&state.db, account.id, claim_id, grant_id, &form.role).await {
        Ok(true) => Notice::ShareRoleChanged,
        Ok(false) => Notice::ShareGone,
        Err(error) => return internal(error),
    };
    see_other(link("/tins", Some(notice), &[]))
}

#[derive(Deserialize)]
pub struct ChangeGrantForm {
    role: String,
}

/// My TINs, the People section: the owner turns "Can read mail" on or off.
async fn change_mail_web(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((claim_id, grant_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<ChangeMailForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    let on = match form.read.as_str() {
        "on" => true,
        "off" => false,
        _ => return see_other(link("/tins", Some(Notice::ShareGone), &[])),
    };
    // A practice account shares nothing new, but may always take it back.
    if on && let Err(refused) = sharing::practice_check(&state.db, account.id).await {
        return refused.into_response();
    }
    let notice = match sharing::set_mail(&state, account.id, claim_id, grant_id, on).await {
        Ok(true) if on => Notice::ShareMailOn,
        Ok(true) => Notice::ShareMailOff,
        Ok(false) => Notice::ShareGone,
        Err(error) => return internal(error),
    };
    see_other(link("/tins", Some(notice), &[]))
}

#[derive(Deserialize)]
pub struct ChangeMailForm {
    read: String,
}

/// The person logs out one of their app sign-ins that has no device yet
/// (My TINs, "Signed in · not added as a device yet").
async fn sign_out_own_app(State(state): State<AppState>, headers: HeaderMap, Path(grant_id): Path<Uuid>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let account = match require_session(&state, &headers, "/tins").await {
        Ok(account) => account,
        Err(redirect) => return redirect,
    };
    match devices::sign_out_grant(&state.db, account.id, grant_id).await {
        Ok(true) => see_other(link("/tins", Some(Notice::AppSignedOut), &[])),
        Ok(false) => see_other(link("/tins", None, &[])),
        Err(error) => internal(error),
    }
}

/// A signed-in staff member with `power`, or the response to send instead:
/// a 404 for everyone who is not staff, as if the page did not exist; for
/// staff without the power, back to `back_to` with `admin_only` and nothing
/// changed.
async fn require_staff(state: &AppState, headers: &HeaderMap, back_to: &str, power: Power) -> Result<Staff, Response> {
    let account = require_session(state, headers, back_to).await?;
    match roles::staff(&state.db, &state.config, &account).await {
        Ok(Some(staff)) if staff.can(power) => Ok(staff),
        Ok(Some(_)) => Err(see_other(link(back_to, Some(Notice::AdminOnly), &[]))),
        Ok(None) => Err((StatusCode::NOT_FOUND, "not found").into_response()),
        Err(error) => Err(internal(error)),
    }
}

/// Where a staff action goes back to with its notice.
fn staff_outcome(back_to: &str, outcome: Result<Notice, DecideError>) -> Response {
    match outcome {
        Ok(notice) | Err(DecideError::Refused(notice)) => see_other(link(back_to, Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

/// `decision` (approve, fix or reject), `note`, and for a fix any number
/// of `reasons`, so the body is read by hand: a form struct cannot hold a
/// repeated field.
async fn decide_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    body: Bytes,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let reviewer = match require_staff(&state, &headers, &back_to, Power::Review).await {
        Ok(staff) => staff.account,
        Err(response) => return response,
    };
    let (mut decision, mut note, mut reasons) = (String::new(), String::new(), Vec::new());
    for (key, value) in form_urlencoded::parse(&body) {
        match key.as_ref() {
            "decision" => decision = value.into_owned(),
            "note" => note = value.into_owned(),
            "reasons" => reasons.push(value.into_owned()),
            _ => {}
        }
    }
    let decision = match decision.as_str() {
        "approve" => Decision::Approve,
        "reject" => Decision::Reject,
        "fix" => Decision::SendBack(reasons),
        _ => return (StatusCode::BAD_REQUEST, "unknown decision").into_response(),
    };
    match claims::decide(&state.db, &state.config, &state.documents, claim_id, &reviewer, &decision, &note).await {
        Ok(notice) => see_other(link("/staff/queue", Some(notice), &[])),
        Err(DecideError::Refused(notice)) => see_other(link(&back_to, Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

#[derive(Deserialize)]
struct StaffReason {
    #[serde(default)]
    reason: String,
    /// On a user page, the tab the form is on ([`user_page`]).
    #[serde(default)]
    tab: String,
}

/// Staff delete a claim that never became active.
async fn staff_delete_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::DeleteClaim).await {
        Ok(staff) => staff.account,
        Err(response) => return response,
    };
    let by = By::Staff { reason: &form.reason, config: &state.config };
    match claims::delete(&state.db, &state.documents, claim_id, &staff, by).await {
        Ok(notice) => see_other(link("/staff/queue", Some(notice), &[])),
        Err(DecideError::Refused(notice)) => see_other(link(&back_to, Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

/// Staff end an approved claim's ownership.
async fn revoke_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::EndOwnership).await {
        Ok(staff) => staff.account,
        Err(response) => return response,
    };
    let by = By::Staff { reason: &form.reason, config: &state.config };
    match claims::end_ownership(&state.db, claim_id, &staff, by).await {
        Ok(notice) | Err(DecideError::Refused(notice)) => see_other(link(&back_to, Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

/// An Admin activates a TIN without its papers, with a reason.
async fn activate_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::ActivateWithoutPapers).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome = claims::activate_without_papers(
        &state.db,
        &state.config,
        &state.documents,
        claim_id,
        &staff.account,
        &form.reason,
    )
    .await;
    staff_outcome(&back_to, outcome)
}

/// An Admin pauses an active TIN, with a reason the owner reads.
async fn pause_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::Pause).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, claims::pause(&state.db, &state.config, claim_id, &staff.account, &form.reason).await)
}

/// An Admin resumes a paused TIN, with a reason.
async fn resume_claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::Pause).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, claims::resume(&state.db, &state.config, claim_id, &staff.account, &form.reason).await)
}

/// Support or an Admin confirms an automatic activation after checking its
/// papers, which are then deleted. A paused one is an Admin's, with a
/// reason when it lifts Buwiz's pause.
async fn confirm_auto(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::ConfirmAuto).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome = crate::account::verify::confirm(
        &state.db,
        &state.config,
        &state.documents,
        claim_id,
        &staff.account,
        &form.reason,
    )
    .await;
    staff_outcome(&back_to, outcome)
}

#[derive(Deserialize)]
struct BirCheck {
    /// `match` or `differs`.
    result: String,
}

/// Support or an Admin says what a check of the claim with the BIR found, by
/// `CLAIM_PERSON`.
async fn bir_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id): Path<Uuid>,
    Form(form): Form<BirCheck>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = format!("/staff/claims/{claim_id}");
    let staff = match require_staff(&state, &headers, &back_to, Power::Review).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    if !state.config.claim_person {
        return StatusCode::NOT_FOUND.into_response();
    }
    let matched = match form.result.as_str() {
        "match" => true,
        "differs" => false,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    staff_outcome(&back_to, claims::record_bir_check(&state.db, &state.config, claim_id, &staff.account, matched).await)
}

/// A claim document, shown inline to staff only.
async fn staff_document(State(state): State<AppState>, headers: HeaderMap, Path(document_id): Path<Uuid>) -> Response {
    if let Err(response) = require_staff(&state, &headers, "/staff", Power::Review).await {
        return response;
    }
    let document =
        match claims::open_document(&state.db, &state.documents, &state.config.document_key, document_id).await {
            Ok(Some(document)) => document,
            Ok(None) => return (StatusCode::GONE, "This document was deleted when its claim ended.").into_response(),
            Err(error) => return internal(error),
        };
    let disposition = format!("inline; filename=\"{}\"", document.filename);
    let mut response = document.bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(&document.content_type).expect("sniffed type"));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&disposition).expect("clean filename"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("content-security-policy", HeaderValue::from_static("sandbox; default-src 'none'"));
    response
}

/// Staff end every sign-in of an account, with a reason.
async fn sign_out_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::SignOut).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, admin::sign_out(&state.db, &state.config, &staff, account_id, &form.reason).await)
}

/// Staff end one app's or agent's sign-in, with a reason.
async fn sign_out_user_app(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((account_id, grant_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::SignOut).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome = admin::sign_out_app(&state.db, &state.config, &staff, account_id, grant_id, &form.reason).await;
    staff_outcome(&back_to, outcome)
}

/// Staff log out one of an account's devices, with a reason.
async fn sign_out_user_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((account_id, device_id)): Path<(Uuid, Uuid)>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::SignOut).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome = admin::sign_out_device(&state.db, &state.config, &staff, account_id, device_id, &form.reason).await;
    staff_outcome(&back_to, outcome)
}

/// An Admin bans an account, with a reason.
async fn ban_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::Ban).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, admin::ban(&state.db, &state.config, &staff, account_id, &form.reason).await)
}

/// An Admin lifts a ban, with a reason.
async fn unban_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::Ban).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, admin::unban(&state.db, &state.config, &staff, account_id, &form.reason).await)
}

#[derive(Deserialize)]
struct TestForm {
    #[serde(default)]
    test: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

#[derive(Deserialize)]
struct FirmForm {
    #[serde(default)]
    decision: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// Staff decide about a firm that files for clients (`decision`: open, refuse,
/// freeze or lift), with a reason.
async fn decide_firm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<FirmForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::ManageFirms).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let Some(decision) = firms::Decision::parse(&form.decision) else {
        return (StatusCode::BAD_REQUEST, "decision must be open, refuse, freeze or lift").into_response();
    };
    let outcome = firms::decide(&state.db, &state.config, &staff, account_id, decision, &form.reason).await;
    crate::account::client_notes::soon(&state);
    staff_outcome(&back_to, outcome)
}

#[derive(Deserialize)]
struct DeleteFirmForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// An Admin deletes the account of a firm whose sending is stopped, with its address
/// typed and a reason.
async fn delete_stopped_firm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<DeleteFirmForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::DeleteAccount).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let (db, store, config) = (&state.db, &state.documents, &state.config);
    let outcome = deletion::delete_stopped_firm(db, store, config, &staff, account_id, &form.email, &form.reason).await;
    // An account that is gone, now or by an earlier try, has no page to go back to.
    let gone = matches!(outcome, Ok(_) | Err(DecideError::Refused(Notice::AccountMissing)));
    let back_to = if gone { "/staff/users" } else { &back_to };
    staff_outcome(back_to, outcome)
}

/// Staff looked at a client that said a firm is not theirs (`decision`: lift or keep).
async fn look_at_firm_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((account_id, letter)): Path<(Uuid, Uuid)>,
    Form(form): Form<FirmForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::ManageFirms).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let lift = match &*form.decision {
        "lift" => true,
        "keep" => false,
        _ => return (StatusCode::BAD_REQUEST, "decision must be lift or keep").into_response(),
    };
    let outcome = firms::look_at_client(&state.db, &state.config, &staff, account_id, letter, lift, &form.reason).await;
    staff_outcome(&back_to, outcome)
}

#[derive(Deserialize)]
struct ReportForm {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// Staff looked at a report of an account, with a note.
async fn report_looked_at(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((account_id, report)): Path<(Uuid, Uuid)>,
    Form(form): Form<ReportForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::ManageFirms).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome = reports::done(&state.db, &state.config, &staff, (account_id, report), &form.reason).await;
    staff_outcome(&back_to, outcome)
}

/// An Admin puts the test-account label on (`test=on`) or takes it off.
async fn mark_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<TestForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::MarkTest).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let test = match form.test.as_str() {
        "on" => true,
        "off" => false,
        _ => return (StatusCode::BAD_REQUEST, "test must be on or off").into_response(),
    };
    staff_outcome(&back_to, admin::mark_test(&state.db, &state.config, &staff, account_id, test, &form.reason).await)
}

#[derive(Deserialize)]
struct FixedCodeForm {
    #[serde(default)]
    code: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// Not derived: the form holds the code, which nothing prints.
impl std::fmt::Debug for FixedCodeForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedCodeForm").field("code", &"[hidden]").field("tab", &self.tab).finish_non_exhaustive()
    }
}

/// An Admin sets or changes a test account's fixed sign-in code, with a
/// reason.
async fn set_fixed_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<FixedCodeForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::FixedCode).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let outcome =
        admin::set_fixed_code(&state.db, &state.config, &staff, account_id, form.code.trim(), &form.reason).await;
    staff_outcome(&back_to, outcome)
}

/// An Admin clears an account's fixed sign-in code, with a reason.
async fn clear_fixed_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<StaffReason>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::FixedCode).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    staff_outcome(&back_to, admin::clear_fixed_code(&state.db, &state.config, &staff, account_id, &form.reason).await)
}

#[derive(Deserialize)]
struct TestTinForm {
    #[serde(default)]
    tin: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    registered_name: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// An Admin adds a test TIN (a reserved root, at any branch) to a test
/// account, active at once.
async fn add_test_tin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<TestTinForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::ActivateWithoutPapers).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let Some(kind) = ClaimKind::parse(&form.kind) else {
        return see_other(link(&back_to, Some(Notice::KindMissing), &[]));
    };
    let entry =
        claims::NewTestTin { tin: &form.tin, kind, registered_name: &form.registered_name, reason: &form.reason };
    staff_outcome(&back_to, claims::add_test_tin(&state.db, &state.config, &staff.account, account_id, &entry).await)
}

#[derive(Deserialize)]
struct NewLoginForm {
    #[serde(default)]
    email: String,
    /// `on` when the box is ticked.
    #[serde(default)]
    test: String,
    #[serde(default)]
    reason: String,
}

/// An Admin makes a login: an email, maybe the test label, and a reason (no
/// role: one is given after the person's first sign-in). It opens the new
/// account's page.
async fn create_login(State(state): State<AppState>, headers: HeaderMap, Form(form): Form<NewLoginForm>) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = "/staff/users";
    let staff = match require_staff(&state, &headers, back_to, Power::CreateLogin).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let login = admin::NewLogin { email: &form.email, test: form.test == "on", reason: &form.reason };
    match admin::create_login(&state.db, &state.config, &staff, &login).await {
        Ok((id, notice)) => see_other(link(&format!("/staff/users/{id}"), Some(notice), &[])),
        Err(DecideError::Refused(notice)) => see_other(link(back_to, Some(notice), &[])),
        Err(DecideError::Internal(error)) => internal(error),
    }
}

#[derive(Deserialize)]
struct RoleForm {
    #[serde(default)]
    role: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    tab: String,
}

/// An Admin changes an account's staff role: `admin`, `support` or `none`.
async fn change_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<Uuid>,
    Form(form): Form<RoleForm>,
) -> Response {
    if let Err(refused) = same_origin(&state, &headers) {
        return refused;
    }
    let back_to = user_page(account_id, &form.tab);
    let staff = match require_staff(&state, &headers, &back_to, Power::ChangeRole).await {
        Ok(staff) => staff,
        Err(response) => return response,
    };
    let role = match form.role.as_str() {
        "none" => None,
        raw => match Role::parse(raw) {
            Some(role) => Some(role),
            None => return see_other(link(&back_to, Some(Notice::RoleUnknown), &[])),
        },
    };
    staff_outcome(&back_to, admin::change_role(&state.db, &state.config, &staff, account_id, role, &form.reason).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_stays_on_this_site() {
        assert_eq!(safe_next(Some("/device?user_code=BCDF-GHJK")), "/device?user_code=BCDF-GHJK");
        assert_eq!(safe_next(Some("//evil.example")), "/tins");
        assert_eq!(safe_next(Some("https://evil.example")), "/tins");
        assert_eq!(safe_next(Some("/\\evil.example")), "/tins");
        assert_eq!(safe_next(None), "/tins");
        for sneaky in
            ["/\t/evil.example", "/\n/evil.example", "/\r/evil.example", "/ /evil.example", "/\u{7f}/evil.example"]
        {
            assert_eq!(safe_next(Some(sneaky)), "/tins", "{sneaky:?}");
        }
        let decoded = form_urlencoded::parse(b"next=%2F%09%2Fevil.example").next().unwrap().1;
        assert_eq!(safe_next(Some(&decoded)), "/tins");
        assert_eq!(safe_next(Some("/tins/new?tin=000123491&branch=00000")), "/tins/new?tin=000123491&branch=00000");
    }

    #[test]
    fn links_encode_params_and_notice() {
        assert_eq!(link("/login", None, &[]), "/login");
        assert_eq!(
            link("/login", Some(Notice::SignInFirst), &[("next", "/device?user_code=A B")]),
            "/login?next=%2Fdevice%3Fuser_code%3DA+B&notice=sign_in_first"
        );
    }
}
