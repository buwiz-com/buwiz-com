//! The account site, rendered with Topcoat. Pages only read; every change
//! goes through a form post handled in [`crate::account::web`].

use std::collections::HashMap;
use std::fmt::Display;

use time::{Duration, OffsetDateTime, UtcOffset};
use topcoat::Result;
use topcoat::context::{Cx, app_context, memoize};
use topcoat::router::error::redirect;
use topcoat::router::request::{headers, uri};
use topcoat::router::{Router, Slot, layout, page};
use topcoat::view::{View, ViewExt, component, view};
use uuid::Uuid;

use crate::account::accounts::{self, Account};
use crate::account::agents::{self, AuthorizeProblem};
use crate::account::assets;
use crate::account::claims::{self, ClaimKind, ClaimRow, DocumentKind, DocumentRow};
use crate::account::guard;
use crate::account::notice::Notice;
use crate::account::oauth;
use crate::account::roles::{self, Power, Staff};
use crate::account::tin::Tin;
use crate::account::web::{link, safe_next, session_account};
use crate::base::state::AppState;
use crate::filing::devices;

mod app_check;
mod app_sign_in;
mod bir_status;
mod delete;
mod download;
mod handoff;
mod home;
mod mail;
mod not_my_accountant;
mod privacy;
mod rules;
mod staff;
mod support;
mod tins;

pub fn router(state: AppState) -> Router {
    // The BIR status page exists from `BIR_UPTIME=public`; below it the
    // address is the site's own 404, as before.
    let bir_status = state.uptime.level.is_public();
    let builder = Router::builder()
        .app_context(state)
        .layout(root_layout)
        .page(home::home_page)
        .page(download::download_page)
        .page(privacy::privacy_page)
        .page(rules::rules_page)
        .page(support::support_page)
        .page(support::delete_account_page)
        .page(login_page)
        .page(signup_page)
        .page(verify_page)
        .page(device_page)
        .page(tin_check_page)
        .page(app_sign_in::app_sign_in_page)
        .page(app_check::app_check_page)
        .page(app_check::app_check_done_page)
        .page(handoff::handoff_link_page)
        .page(handoff::handoff_page)
        .page(handoff::handoff_done_page)
        .page(not_my_accountant::not_my_accountant_page)
        .page(delete::delete_page)
        .page(authorize_page)
        .page(tins::tins_page)
        .page(tins::new_tin_page)
        .page(tins::claim_id::fix_page)
        .page(tins::claim_id::files_page)
        .page(tins::claim_id::verify_page)
        .page(mail::mail_page)
        .page(mail::box_id::box_page)
        .page(staff::overview_page)
        .page(staff::old_overview_page)
        .page(staff::search_page)
        .page(staff::claims_page)
        .page(staff::claim_id::claim_page)
        .page(staff::users_page)
        .page(staff::account_id::user_page);
    let builder = if bir_status { builder.page(bir_status::bir_status_page) } else { builder };
    builder.build()
}

fn state(cx: &Cx) -> &AppState {
    app_context::<AppState>(cx)
}

fn fail(error: impl Display) -> topcoat::Error {
    std::io::Error::other(error.to_string()).into()
}

fn host(cx: &Cx) -> &str {
    headers(cx).get(http::header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default()
}

/// `path` on the account host, for links that may be followed from
/// another host.
fn account_url(cx: &Cx, path: &str) -> String {
    format!("{}{path}", state(cx).config.account_origin)
}

/// A query parameter of the current request.
fn query(cx: &Cx, key: &str) -> Option<String> {
    let raw = uri(cx).query()?;
    form_urlencoded::parse(raw.as_bytes()).find(|(name, _)| name == key).map(|(_, value)| value.into_owned())
}

fn notice(cx: &Cx) -> Option<Notice> {
    query(cx, "notice").and_then(|code| Notice::from_code(&code))
}

/// The id at the end of the path (`/staff/claims/{id}`), or a 404.
fn path_id(cx: &Cx, segment_from_end: usize) -> Result<Uuid> {
    uri(cx)
        .path()
        .rsplit('/')
        .nth(segment_from_end)
        .and_then(|raw| raw.parse().ok())
        .ok_or_else(|| topcoat::router::error::not_found().into())
}

/// Who is asking: the signed-in account, and its staff role if it has one.
struct Viewer {
    account: Option<Account>,
    staff: Option<Staff>,
}

/// [`Viewer`], read once per request: the layout and the page both ask
/// (the layout for the header or the console's frame, the page for its
/// staff check), and the session and role lookups each run once.
#[memoize(as_ref)]
async fn viewer(cx: &Cx) -> Result<Viewer> {
    let account = session_account(state(cx), headers(cx)).await.map_err(fail)?;
    let staff = match &account {
        Some(account) => roles::staff(&state(cx).db, &state(cx).config, account).await.map_err(fail)?,
        None => None,
    };
    Ok(Viewer { account, staff })
}

async fn current(cx: &Cx) -> Result<Option<Account>> {
    Ok(viewer(cx).await?.account.clone())
}

/// The signed-in account, or a redirect to sign in and return here.
async fn signed_in(cx: &Cx) -> Result<Account> {
    match current(cx).await? {
        Some(account) => Ok(account),
        None => {
            let here = uri(cx).path_and_query().map_or("/tins", |path| path.as_str()).to_owned();
            Err(redirect(link("/login", Some(Notice::SignInFirst), &[("next", &here)])).into())
        }
    }
}

/// The signed-in account's staff role, if it has one.
async fn staff_role(cx: &Cx) -> Result<Option<Staff>> {
    Ok(viewer(cx).await?.staff.clone())
}

/// The staff sidebar's counts, read once per request: the console's frame
/// shows them and the queue's tabs reuse them.
#[memoize(as_ref)]
async fn staff_counts(cx: &Cx) -> Result<crate::account::staff::Counts> {
    crate::account::staff::counts(&state(cx).db, &state(cx).config.admin_emails).await.map_err(fail)
}

/// Staff with `power` only; signed-in people who are not get a 404.
async fn staff_member(cx: &Cx, power: Power) -> Result<Staff> {
    signed_in(cx).await?;
    match staff_role(cx).await? {
        Some(staff) if staff.can(power) => Ok(staff),
        _ => Err(topcoat::router::error::not_found().into()),
    }
}

/// Staff with at least one of `powers` (a page whose parts each ask for
/// their own); everyone else as [`staff_member`].
async fn staff_member_with_any(cx: &Cx, powers: &[Power]) -> Result<Staff> {
    signed_in(cx).await?;
    match staff_role(cx).await? {
        Some(staff) if powers.iter().any(|power| staff.can(*power)) => Ok(staff),
        _ => Err(topcoat::router::error::not_found().into()),
    }
}

#[layout("/")]
async fn root_layout(cx: &Cx, slot: Slot<'_>) -> Result<impl View> {
    let account = current(cx).await?;
    let staff = staff_role(cx).await?;
    let admin = staff.is_some();
    let path = uri(cx).path().to_owned();
    // Staff pages have their own document (staff/shell.rs): the console's
    // stylesheet, script and fonts, and none of the site's.
    let staff_area = admin && (path == "/staff" || path.starts_with("/staff/"));
    let counts = match &staff {
        Some(_) if staff_area => *staff_counts(cx).await?,
        _ => Default::default(),
    };
    let mut head = head_for(&path);
    if path == "/oauth/authorize" && query(cx, "client_id").is_some_and(|id| oauth::client_name(&id).is_some()) {
        head.title = "Sign in to Buwiz Forms · Buwiz";
    }
    // Search engines find the download page once there is something on it:
    // a live store link or any installer release, Android's APK included.
    if path == "/download" {
        let installer_release = state(cx).downloads.latest().await.is_some();
        if !state(cx).config.stores.any_live() && !installer_release {
            head.index = false;
        }
    }
    // The BIR status page (from `BIR_UPTIME=public`), and its look for the
    // My TINs banner.
    let public_bir = state(cx).uptime.level.is_public();
    if public_bir && path == "/bir-status" {
        head = Head { title: bir_status::TITLE, description: bir_status::DESCRIPTION, index: true };
    }
    let bir_styles =
        public_bir && (path == "/bir-status" || path == "/tins" && bir_status::banner_for(cx).await?.is_some());
    let url = format!("{}{path}", crate::sites::seo::public_origin(&state(cx).config, host(cx)));
    let forms_origin = state(cx).config.forms_origin.clone();
    let (sign_in, sign_up) = (account_url(cx, "/login"), account_url(cx, "/signup"));
    let console_admin = staff.as_ref().is_some_and(|staff| staff.can(Power::CreateLogin));
    // The app-check pages run in an app's web view: no header, so nothing
    // on them leads off the account host.
    let bare = path == "/app-check" || path == "/app-check/done";
    let new_mail = if staff_area || bare { None } else { mail::new_letters(cx).await? };
    Ok(view! {
        if staff_area {
            staff::shell::document(
                title: head.title,
                me: account.clone().expect("staff are signed in"),
                admin: console_admin,
                counts: counts,
                (slot)
            )
        } else {
            <!DOCTYPE html>
            <html lang="en">
                <head>
                    <meta charset="utf-8">
                    <meta name="viewport" content="width=device-width, initial-scale=1">
                    <title>(head.title)</title>
                    <meta name="description" content=(head.description)>
                    if head.index {
                        home::public_head(url: url, origin: forms_origin, title: head.title, description: head.description)
                    } else {
                        <meta name="robots" content="noindex">
                    }
                    <link rel="icon" type="image/svg+xml" href="/assets/brand/buwiz_favicon.svg">
                    <link rel="icon" href="/favicon.ico" sizes="48x48">
                    <link rel="apple-touch-icon" href="/assets/brand/apple-touch-icon.png">
                    <link rel="manifest" href="/site.webmanifest">
                    <meta name="theme-color" content="#f7f6f2" media="(prefers-color-scheme: light)">
                    <meta name="theme-color" content="#121416" media="(prefers-color-scheme: dark)">
                    <link rel="stylesheet" href=(assets::href(&assets::SITE_CSS))>
                    brand_styles()
                    <link rel="stylesheet" href=(assets::href(&assets::ACCOUNT_CSS))>
                    if bir_styles {
                        <link rel="stylesheet" href=(assets::href(&assets::BIR_STATUS_CSS))>
                    }
                    if new_mail.is_some() {
                        <link rel="stylesheet" href=(assets::href(&assets::MAIL_CSS))>
                    }
                    // Not deferred: it marks the page as scripted before the
                    // first paint, then sets itself up once the page is parsed.
                    <script src=(assets::href(&assets::ACCOUNT_JS))></script>
                </head>
                <body>
                    if !bare {
                        site_header(account: account.clone(), admin: admin, path: path.clone(), new_mail: new_mail, sign_in: sign_in, sign_up: sign_up)
                    }
                    (slot)
                </body>
            </html>
        }
    })
}

/// What a page puts in `<head>` about itself.
struct Head {
    title: &'static str,
    description: &'static str,
    /// Only the public pages (home, download, privacy, rules, support and account
    /// deletion) are for search engines;
    /// every other page asks not to be indexed.
    index: bool,
}

/// The description of every page but the home page.
const ACCOUNT_DESCRIPTION: &str = "Your Buwiz account: sign in, add your TINs and connect the Buwiz apps.";

/// The head of the page at `path`. The layout renders `<head>` before the
/// page, so pages are told apart here by their path.
fn head_for(path: &str) -> Head {
    let title = match path {
        "/" => return Head { title: home::TITLE, description: home::DESCRIPTION, index: true },
        "/download" => return Head { title: download::TITLE, description: download::DESCRIPTION, index: true },
        "/privacy" => return Head { title: privacy::TITLE, description: privacy::DESCRIPTION, index: true },
        "/rules" => return Head { title: rules::TITLE, description: rules::DESCRIPTION, index: true },
        "/support" => {
            return Head { title: support::SUPPORT_TITLE, description: support::SUPPORT_DESCRIPTION, index: true };
        }
        "/delete-account" => {
            return Head { title: support::DELETE_TITLE, description: support::DELETE_DESCRIPTION, index: true };
        }
        "/login" => "Sign in · Buwiz",
        "/signup" => "Create account · Buwiz",
        "/login/verify" => "Check your email · Buwiz",
        "/device" => "Sign in to the app · Buwiz",
        "/device/tin-check" => "Let the TIN check helper in · Buwiz",
        "/app-sign-in" => app_sign_in::TITLE,
        "/app-check" => app_check::TITLE,
        "/app-check/done" => app_check::DONE_TITLE,
        "/delete" => delete::TITLE,
        "/oauth/authorize" => "Connect an AI app · Buwiz",
        "/tins" => "My TINs · Buwiz",
        "/tins/new" => "Add a TIN · Buwiz",
        _ if path.starts_with("/tins/") && path.ends_with("/verify") => "Verify a TIN · Buwiz",
        _ if path.starts_with("/tins/") && path.ends_with("/files") => "Your files · Buwiz",
        _ if path.starts_with("/tins/") => "Fix and send again · Buwiz",
        "/mail" => "Mail · Buwiz",
        _ if path.starts_with("/mail/") => "Mail · Buwiz",
        "/staff" => "Overview · Staff · Buwiz",
        "/staff/queue" => "Staff · Buwiz",
        "/staff/users" => "Staff · Buwiz",
        "/staff/search" => "Search · Staff · Buwiz",
        _ if path.starts_with("/staff/claims/") => "Claim · Staff · Buwiz",
        _ if path.starts_with("/staff/users/") => "User · Staff · Buwiz",
        _ if path.starts_with("/staff/") => "Staff · Buwiz",
        _ => "Buwiz",
    };
    Head { title, description: ACCOUNT_DESCRIPTION, index: false }
}

/// Two letters for an account's avatar, from its email.
fn initials(email: &str) -> String {
    email.chars().filter(char::is_ascii_alphanumeric).take(2).collect::<String>().to_uppercase()
}

/// The light header of the account site. `new_mail` is the number of new
/// letters, for an account that has Mail. `sign_in` and `sign_up` are on
/// the account host (see [`account_url`]).
#[component]
async fn site_header(
    account: Option<Account>,
    admin: bool,
    path: String,
    new_mail: Option<usize>,
    sign_in: String,
    sign_up: String,
) -> Result<impl View> {
    let on_tins = path.starts_with("/tins");
    let on_mail = mail::is_mail(&path);
    Ok(view! {
        <header class="home top">
            <div class="top-in">
                <a class="top-brand" href="/" aria-label="Buwiz home">
                    brand_wordmark(height: 28)
                </a>
                if let Some(account) = account {
                    <nav class="top-nav" aria-label="Account">
                        <a href="/tins" class=(if on_tins { "on" } else { "" })>"My TINs"</a>
                        if let Some(new) = new_mail {
                            <a href="/mail" class=(if on_mail { "on" } else { "" })>
                                "Mail"
                                mail::new_count(new: new, of: "all".to_owned())
                            </a>
                        }
                    </nav>
                    account_menu(email: account.email.clone(), admin: admin, staff_area: false)
                } else {
                    <nav class="top-nav top-guest" aria-label="Account">
                        <a class="btn btn-ghost" href=(sign_in)>"Sign in"</a>
                        <a class="btn btn-solid" href=(sign_up)>"Create account"</a>
                    </nav>
                }
            </div>
        </header>
    })
}

/// The avatar button and its menu. A `<details>`, so it opens without
/// JavaScript.
#[component]
async fn account_menu(email: String, admin: bool, staff_area: bool) -> Result<impl View> {
    Ok(view! {
        <details class="top-menu">
            <summary aria-label=(format!("Account menu for {email}"))>
                <span class="avatar">(initials(&email))</span>
                icon(name: "expand_more")
            </summary>
            <div class="top-menu-panel">
                <p class="top-menu-email">(email)</p>
                if staff_area {
                    <a href="/tins">icon(name: "badge") "My TINs"</a>
                } else if admin {
                    <a href="/staff">icon(name: "shield_person") "Staff"</a>
                }
                <form method="post" action="/logout">
                    <button type="submit">icon(name: "logout") "Sign out"</button>
                </form>
            </div>
        </details>
    })
}

/// A notice above a page's content, with an icon for its tone.
#[component]
async fn page_notice(notice: Option<Notice>) -> Result<impl View> {
    Ok(view! {
        if let Some(notice) = notice {
            <p class=(if notice.is_error() { "notice-bar error" } else { "notice-bar" }) role="status">
                icon(name: if notice.is_error() { "error" } else { "check_circle" })
                <span>(notice.message())</span>
            </p>
        }
    })
}

/// The fonts and stylesheet of the home page's look, which every page
/// shares. The fonts are this server's own (`/assets/fonts.css`).
#[component]
async fn brand_styles() -> Result<impl View> {
    Ok(view! {
        <link rel="stylesheet" href=(assets::href(&assets::FONTS_CSS))>
        <link rel="stylesheet" href=(assets::href(&assets::HOME_CSS))>
    })
}

#[component]
async fn icon(name: &'static str) -> Result<impl View> {
    Ok(view! { <span class="icon" aria-hidden="true">(name)</span> })
}

/// The Buwiz mark, painted in the brand color of the current theme
/// (site.css masks it with /assets/brand/buwiz_mark.svg).
#[component]
async fn brand_mark(height: u32) -> Result<impl View> {
    Ok(view! { <span class="brand-mark" aria-hidden="true" style=(format!("--mark-h: {height}px"))></span> })
}

/// The Buwiz wordmark (the grin-hat mark, then the brushed "buwiz"), painted like
/// [`brand_mark`]. It names itself, for links with no other text.
#[component]
async fn brand_wordmark(height: u32) -> Result<impl View> {
    Ok(view! {
        <span class="brand-wordmark" role="img" aria-label="Buwiz" style=(format!("--mark-h: {height}px"))></span>
    })
}

/// The Buwiz wordmark at the top of a sign-in card.
#[component]
async fn auth_brand() -> Result<impl View> {
    Ok(view! {
        <a class="auth-brand" href="/" aria-label="Buwiz home">
            brand_wordmark(height: 32)
        </a>
    })
}

/// A notice on a sign-in card, with an icon for its tone.
#[component]
async fn auth_notice(notice: Option<Notice>) -> Result<impl View> {
    Ok(view! {
        if let Some(notice) = notice {
            <p class=(if notice.is_error() { "auth-notice error" } else { "auth-notice" }) role="status">
                icon(name: if notice.is_error() { "error" } else { "check_circle" })
                <span>(notice.message())</span>
            </p>
        }
    })
}

/// Turnstile's widget, inside a form that asks for a sign-in code
/// ([`crate::account::guard`]): nothing when Turnstile is off. It shows
/// only when it needs a click, and puts its token in the form.
#[component]
async fn human_check(cx: &Cx) -> Result<impl View> {
    let site_key = state(cx).sign_in_guard.site_key().map(str::to_owned);
    Ok(view! {
        if let Some(site_key) = site_key {
            <div class="cf-turnstile" data-sitekey=(site_key) data-appearance="interaction-only" data-action="sign-in"></div>
            <script src=(guard::WIDGET_SCRIPT) async=(true) defer=(true)></script>
            <noscript><p class="auth-notice error">"Turn on JavaScript to sign in: the form checks that you are not a robot."</p></noscript>
        }
    })
}

/// The BIR's ORUS site, where anyone with a TIN gets the free digital TIN ID.
const ORUS: &str = "https://orus.bir.gov.ph/";

/// Sign in and sign up: both email a code. `submit` labels the button,
/// `switch_*` links to the other; `orus` adds where to get a TIN ID
/// (sign-up).
#[component]
async fn email_form(
    cx: &Cx,
    title: &'static str,
    intro: &'static str,
    submit: &'static str,
    switch_prompt: &'static str,
    switch_label: &'static str,
    switch_path: &'static str,
    #[default] orus: bool,
) -> Result<impl View> {
    let next = safe_next(query(cx, "next").as_deref());
    let email = query(cx, "email").unwrap_or_default();
    let switch = link(switch_path, None, &[("next", &next)]);
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                auth_brand()
                <h1>(title)</h1>
                <p class="auth-lead">(intro)</p>
                auth_notice(notice: notice(cx))
                <form class="auth-form" method="post" action="/auth/email/start">
                    <input type="hidden" name="next" value=(next)>
                    <label class="auth-label" for="email">"Email address"</label>
                    <div class="auth-field">
                        icon(name: "mail")
                        <input
                            id="email"
                            type="email"
                            name="email"
                            value=(email)
                            placeholder="you@example.com"
                            autocomplete="email"
                            required=(true)
                            autofocus=(true)
                        >
                    </div>
                    human_check()
                    <button class="btn btn-solid auth-submit" type="submit">(submit) icon(name: "arrow_forward")</button>
                </form>
                <p class="auth-hint">icon(name: "lock") "Passwordless login"</p>
                if orus {
                    <p class="auth-hint">icon(name: "badge") <span>"No TIN ID yet? " <a href=(ORUS) target="_blank" rel="noopener">"Get the free digital TIN ID from ORUS"</a></span></p>
                }
                <p class="auth-switch">(switch_prompt) " " <a href=(switch)>(switch_label)</a></p>
            </section>
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    })
}

#[page("/login")]
async fn login_page(cx: &Cx) -> Result<impl View> {
    if current(cx).await?.is_some() {
        return Err(redirect(safe_next(query(cx, "next").as_deref())).into());
    }
    Ok(view! {
        email_form(
            title: "Sign in to Buwiz",
            intro: "Enter your email and we will send you a 6-digit code.",
            submit: "Sign in",
            switch_prompt: "New to Buwiz?",
            switch_label: "Create an account",
            switch_path: "/signup"
        )
    })
}

#[page("/signup")]
async fn signup_page(cx: &Cx) -> Result<impl View> {
    if current(cx).await?.is_some() {
        return Err(redirect(safe_next(query(cx, "next").as_deref())).into());
    }
    Ok(view! {
        email_form(
            title: "Create your Buwiz account",
            intro: "Enter your email and we will send you a 6-digit code.",
            submit: "Create account",
            switch_prompt: "Already have an account?",
            switch_label: "Sign in",
            switch_path: "/login",
            orus: true
        )
    })
}

#[page("/login/verify")]
async fn verify_page(cx: &Cx) -> Result<impl View> {
    let next = safe_next(query(cx, "next").as_deref());
    let email = query(cx, "email").unwrap_or_default();
    let restart = link("/login", None, &[("next", &next), ("email", &email)]);
    // When the code runs out, in ms since 1970 (for `Date` in account.js),
    // as /auth/email/start put it in the link. It comes from the link, not
    // the database, so the page tells nothing about codes sent to an email
    // someone typed in; editing it only changes this countdown. Without one
    // (the unused codes were at their limit) nobody knows whether a code was
    // sent, so nothing counts down, after a try at a code too.
    let now = OffsetDateTime::now_utc();
    let expires = query(cx, "expires")
        .and_then(|ms| ms.parse::<i128>().ok())
        .and_then(|ms| OffsetDateTime::from_unix_timestamp_nanos(ms * 1_000_000).ok())
        .map(|at| at.min(now + accounts::CODE_TTL));
    let left = expires.map_or(Duration::ZERO, |at| at - now);
    let expired = expires.is_some() && left.whole_seconds() <= 0;
    let expires_at = expires.map(|at| (at.unix_timestamp_nanos() / 1_000_000).to_string()).unwrap_or_default();
    let shown = notice(cx);
    // The unused codes are at their limit, so an address without an account
    // gets none: the page promises a mail only to someone who has one,
    // whoever reads it.
    let accounts_only = shown == Some(Notice::CodeForAccounts);
    let counting = expires.is_some() && !accounts_only;
    // Back here after a try, the page does not know which of the two it
    // said first, so it says neither.
    let sent = matches!(shown, None | Some(Notice::CodeSent));
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                auth_brand()
                <div class="auth-heading">
                    <span class="auth-badge">icon(name: "mark_email_unread")</span>
                    <h1>"Check your email"</h1>
                </div>
                if accounts_only {
                    <p class="auth-lead">"If " <strong>(email.clone())</strong> " has a Buwiz account, we sent it a 6-digit code."</p>
                } else if sent {
                    <p class="auth-lead">"We sent a 6-digit code to " <strong>(email.clone())</strong> "."</p>
                } else {
                    <p class="auth-lead">"Enter the 6-digit code for " <strong>(email.clone())</strong> "."</p>
                }
                auth_notice(notice: shown)
                <form class="auth-form" method="post" action="/auth/email/verify" data-code-form="">
                    <input type="hidden" name="next" value=(next.clone())>
                    <input type="hidden" name="email" value=(email.clone())>
                    <input type="hidden" name="expires" value=(expires_at.clone())>
                    <label class="auth-label" for="code">"Verification code"</label>
                    // One field without JavaScript; account.js splits it
                    // into six boxes and signs in on the last digit.
                    <input
                        id="code"
                        class="auth-code"
                        type="text"
                        name="code"
                        inputmode="numeric"
                        autocomplete="one-time-code"
                        maxlength="7"
                        placeholder="000000"
                        required=(true)
                        autofocus=(true)
                        data-code=""
                    >
                    if counting {
                        // The time the code has left, from when it was sent;
                        // account.js counts it down. Only its running out is
                        // announced, by the status line after it.
                        <p class=(if expired { "auth-hint code-timer expired" } else { "auth-hint code-timer" }) data-expires-at=(expires_at.clone())>
                            icon(name: "timer")
                            <span data-timer-text="">(code_timer_text(left))</span>
                        </p>
                        <p class="visually-hidden" role="status" data-timer-status=""></p>
                    } else {
                        <p class="auth-hint">icon(name: "timer") "A code works for 10 minutes."</p>
                    }
                    <button class="btn btn-solid auth-submit" type="submit">"Sign in" icon(name: "arrow_forward")</button>
                </form>
                <form class=(if expired { "auth-resend due" } else { "auth-resend" }) method="post" action="/auth/email/start">
                    <input type="hidden" name="next" value=(next)>
                    <input type="hidden" name="email" value=(email)>
                    human_check()
                    <span>(if counting { "No code? Check spam, or" } else { "Have an account and no code? Check spam, or" })</span>
                    <button class="auth-link" type="submit">"send a new one"</button>
                </form>
                <p class="auth-switch"><a href=(restart)>"Use a different email"</a></p>
            </section>
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    })
}

/// The code page's countdown with `left` until the code runs out; the
/// same words as `timerText` in account.js.
fn code_timer_text(left: Duration) -> String {
    let seconds = left.whole_seconds();
    if seconds <= 0 { "Code expired".into() } else { format!("Code expires in {}:{:02}", seconds / 60, seconds % 60) }
}

/// Approves a sign-in from a Buwiz app (RFC 8628 device flow).
#[page("/device")]
async fn device_page(cx: &Cx) -> Result<impl View> {
    let shown = notice(cx);
    // A finished decision shows only its notice, and needs no session.
    let finished = matches!(shown, Some(Notice::DeviceApproved | Notice::DeviceDenied));
    // A code in the link is never used: someone else can send that link.
    // Only a code typed here, from the app, can be approved.
    let email = if finished { String::new() } else { signed_in(cx).await?.email };
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                auth_brand()
                <span class="auth-badge">icon(name: "devices")</span>
                <h1>"Sign in to the app"</h1>
                auth_notice(notice: shown)
                if !finished {
                    <p class="auth-lead">"Type the code the Buwiz app shows you."</p>
                    <form class="auth-form" method="post" action="/device/decision">
                        <label class="auth-label" for="user_code">"Code shown in the app"</label>
                        <input
                            id="user_code"
                            class="auth-code auth-code-letters"
                            type="text"
                            name="user_code"
                            placeholder="ABCD-EFGH"
                            autocomplete="off"
                            required=(true)
                            autofocus=(true)
                        >
                        <p class="auth-hint">icon(name: "shield_person") "Approve only if you started this sign-in yourself, in the app on your own device. Never type a code someone sent you. The app will act as " (email) "."</p>
                        <div class="auth-actions">
                            <button class="btn btn-solid" type="submit" name="decision" value="approve">icon(name: "check") "Approve"</button>
                            <button class="btn btn-ghost" type="submit" name="decision" value="deny">"Decline"</button>
                        </div>
                    </form>
                }
            </section>
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    })
}

/// Staff let the TIN check helper read the claims waiting for review
/// ([`crate::account::tin_check`]): a page of its own, so nobody approves the
/// helper while thinking of an app. Not found for anyone who does not review.
#[page("/device/tin-check")]
async fn tin_check_page(cx: &Cx) -> Result<impl View> {
    let account = staff_member(cx, Power::Review).await?.account;
    let shown = notice(cx);
    let finished = matches!(shown, Some(Notice::TinCheckApproved | Notice::DeviceDenied));
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                auth_brand()
                <span class="auth-badge">icon(name: "shield_person")</span>
                <h1>"Let the TIN check helper in"</h1>
                auth_notice(notice: shown)
                if !finished {
                    <p class="auth-lead">"Type the code the helper shows you. For 15 minutes it can read the TINs waiting for review, one at a time, with the person's details."</p>
                    <form class="auth-form" method="post" action="/device/tin-check/decision">
                        <label class="auth-label" for="user_code">"Code shown by the helper"</label>
                        <input
                            id="user_code"
                            class="auth-code auth-code-letters"
                            type="text"
                            name="user_code"
                            placeholder="ABCD-EFGH"
                            autocomplete="off"
                            required=(true)
                            autofocus=(true)
                        >
                        <p class="auth-hint">icon(name: "shield_person") "Approve only if you started the helper yourself, on your own computer. Never type a code someone sent you. The history names you, " (account.email) ", for every TIN it reads."</p>
                        <div class="auth-actions">
                            <button class="btn btn-solid" type="submit" name="decision" value="approve">icon(name: "check") "Approve"</button>
                            <button class="btn btn-ghost" type="submit" name="decision" value="deny">"Decline"</button>
                        </div>
                    </form>
                }
            </section>
            <p class="auth-foot"><a href="/staff/queue">"Back to the queue"</a></p>
        </main>
    })
}

/// An AI agent asks to read the account (OAuth consent), or a Buwiz Forms
/// app asks to sign in ("Sign in with Buwiz", [`app_authorize`]).
#[page("/oauth/authorize")]
async fn authorize_page(cx: &Cx) -> Result<impl View> {
    let params: HashMap<String, String> =
        uri(cx).query().map(|raw| form_urlencoded::parse(raw.as_bytes()).into_owned().collect()).unwrap_or_default();
    let config = &state(cx).config;
    let (request, problem) = match agents::check_authorize(&state(cx).db, config, &params).await {
        Ok(request) => (Some(request), ""),
        Err(problem @ AuthorizeProblem::Redirect { .. }) => {
            let location = agents::problem_redirect(&problem, &config.account_origin).expect("redirect problem");
            return Err(redirect(location).into());
        }
        Err(AuthorizeProblem::Untrusted(message)) => (None, message),
    };
    let fields: Vec<(String, String)> = [
        "client_id",
        "redirect_uri",
        "response_type",
        "code_challenge",
        "code_challenge_method",
        "state",
        "scope",
        "resource",
        "install_id",
        "platform",
    ]
    .iter()
    .filter_map(|name| params.get(*name).map(|value| ((*name).to_owned(), value.clone())))
    .collect();
    let email = signed_in(cx).await?.email;
    let app = params.get("client_id").is_some_and(|id| oauth::client_name(id).is_some());
    if let Some(platform) = request.as_ref().and_then(|request| request.app.as_ref()).map(|app| app.platform) {
        let here = uri(cx).path_and_query().map_or("/oauth/authorize", |path| path.as_str()).to_owned();
        return Ok(
            view! { app_authorize(platform: platform.label(), email: email, fields: fields, here: here) }.boxed()
        );
    }
    let redirect_origin =
        request.as_ref().map(|request| agents::redirect_origin(&request.redirect_uri)).unwrap_or_default();
    Ok(view! {
        <main class="home auth">
            if let Some(request) = request {
                <section class="auth-card consent">
                    <div class="consent-pair" aria-hidden="true">
                        <span class="consent-app">icon(name: "smart_toy")</span>
                        icon(name: "sync_alt")
                        <span class="consent-buwiz">
                            brand_mark(height: 32)
                        </span>
                    </div>
                    <p class="consent-unverified">icon(name: "error") "Unverified app"</p>
                    <h1>"An app calling itself " <q>(request.client_name.clone())</q> " wants to read your Buwiz account"</h1>
                    <p class="consent-who">"Signed in as " <strong>(email)</strong></p>
                    <div class="consent-origin">
                        <p>"Buwiz has not checked who made this app. Any app can choose its name, so judge it by where it sends you:"</p>
                        <p class="consent-origin-url"><strong>(redirect_origin.clone())</strong></p>
                        <p>"Allow only if you started this connection yourself and you know this address."</p>
                    </div>
                    <div class="consent-lists">
                        <div class="consent-can">
                            <p class="consent-head">icon(name: "visibility") "It can see"</p>
                            <ul>
                                <li>"Your account's email address, and the list of your devices and sign-ins"</li>
                                <li>"Your active TINs, with only the last three digits and the branch code shown"</li>
                                <li>"Your TIN claims: the registered name, the review status and the reason one was sent back or rejected"</li>
                                <li>"Returns you sent through Buwiz, without their receipts"</li>
                            </ul>
                        </div>
                        <div class="consent-cannot">
                            <p class="consent-head">icon(name: "block") "It can't"</p>
                            <ul>
                                <li>"File or send a return"</li>
                                <li>"Change your account or your TINs"</li>
                                <li>"See your uploaded documents"</li>
                            </ul>
                        </div>
                    </div>
                    <p class="auth-hint">icon(name: "desktop_windows") "Returns are filed only from the Buwiz app, after you confirm them there."</p>
                    <form class="auth-form" method="post" action="/oauth/authorize/decision">
                        for (name, value) in fields {
                            <input type="hidden" name=(name) value=(value)>
                        }
                        <div class="auth-actions">
                            <button class="btn btn-ghost" type="submit" name="decision" value="deny">"Deny"</button>
                            <button class="btn btn-solid" type="submit" name="decision" value="approve">"Allow"</button>
                        </div>
                    </form>
                    <p class="consent-back">"After you answer, you go back to " <strong>(redirect_origin)</strong></p>
                </section>
            } else {
                <section class="auth-card">
                    auth_brand()
                    <span class="auth-badge">icon(name: "link_off")</span>
                    <h1>"This sign-in request cannot be used"</h1>
                    <p class="auth-notice error" role="status">icon(name: "error") <span>(problem)</span></p>
                    if app {
                        <p class="auth-lead">"Go back to the app and sign in again."</p>
                    } else {
                        <p class="auth-lead">"Go back to the AI app and connect to Buwiz again."</p>
                    }
                </section>
            }
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    }
    .boxed())
}

/// A Buwiz Forms app's sign-in: Buwiz's own app, so no consent wording,
/// but never approved without the tap, even with a session. "Use another
/// account" signs the website out and comes back here after signing in.
#[component]
async fn app_authorize(
    platform: &'static str,
    email: String,
    fields: Vec<(String, String)>,
    here: String,
) -> Result<impl View> {
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                auth_brand()
                <span class="auth-badge">icon(name: "devices")</span>
                <h1>"Sign in to Buwiz Forms on " (platform)</h1>
                <p class="auth-lead">"Continue only if you are signing in to Buwiz Forms yourself, on your own device."</p>
                <div class="consent-lists">
                    <div class="consent-can">
                        <p class="consent-head">icon(name: "check_circle") "Buwiz Forms on this device can"</p>
                        <ul>
                            <li>"File and send returns for your TINs through Buwiz"</li>
                            <li>"See your TINs and the returns you sent, with their receipts"</li>
                            <li>"See your devices and sign-ins, and remove them"</li>
                        </ul>
                    </div>
                </div>
                <form class="auth-form" method="post" action="/oauth/authorize/decision">
                    for (name, value) in fields {
                        <input type="hidden" name=(name) value=(value)>
                    }
                    <div class="auth-actions">
                        <button class="btn btn-solid" type="submit" name="decision" value="approve">"Continue as " (email)</button>
                        <button class="btn btn-ghost" type="submit" name="decision" value="deny">"Cancel"</button>
                    </div>
                </form>
                <form class="auth-switch" method="post" action="/logout">
                    <input type="hidden" name="next" value=(here)>
                    <button class="auth-link" type="submit">"Use another account"</button>
                </form>
            </section>
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    })
}

/// Times people read are Philippine time (UTC+8, no daylight saving).
fn local(at: OffsetDateTime) -> OffsetDateTime {
    at.to_offset(UtcOffset::from_hms(8, 0, 0).expect("valid offset"))
}

/// `October 29, 2026`
fn date(at: OffsetDateTime) -> String {
    let date = local(at).date();
    format!("{} {}, {}", date.month(), date.day(), date.year())
}

/// `Oct 29, 2026`
fn short_date(at: OffsetDateTime) -> String {
    let date = local(at).date();
    format!("{:.3} {}, {}", date.month().to_string(), date.day(), date.year())
}

/// `Oct 29, 2026 · 4:12 PM`
fn date_time(at: OffsetDateTime) -> String {
    let local = local(at);
    let (hour, minute) = (local.hour(), local.minute());
    let half = if hour < 12 { "AM" } else { "PM" };
    let hour = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    format!("{} · {hour}:{minute:02} {half}", short_date(at))
}

/// How long ago: `5 minutes`, `2 hours`, `3 days`.
fn span_since(at: OffsetDateTime) -> String {
    let elapsed = OffsetDateTime::now_utc() - at;
    let (count, unit) = if elapsed.whole_days() >= 1 {
        (elapsed.whole_days(), "day")
    } else if elapsed.whole_hours() >= 1 {
        (elapsed.whole_hours(), "hour")
    } else {
        (elapsed.whole_minutes().max(1), "minute")
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// `2 hours ago`, or `never`.
fn ago(at: Option<OffsetDateTime>) -> String {
    match at {
        Some(at) if OffsetDateTime::now_utc() - at < time::Duration::minutes(1) => "just now".to_owned(),
        Some(at) => format!("{} ago", span_since(at)),
        None => "never".to_owned(),
    }
}

/// A claim's status as people read it: (label, icon, CSS tone).
fn status_look(status: &str) -> (&'static str, &'static str, &'static str) {
    match status {
        "unverified" => ("Not verified", "help", "unverified"),
        "pending" => ("Being checked", "schedule", "waiting"),
        "needs_fix" => ("Needs a fix", "error", "fix"),
        "approved" => ("Active", "check_circle", "active"),
        "paused" => ("Paused", "pause_circle", "paused"),
        "rejected" => ("Not approved", "cancel", "rejected"),
        "removed" => ("Removed", "remove_circle", "withdrawn"),
        "revoked" => ("Revoked", "block", "rejected"),
        _ => ("Withdrawn", "undo", "withdrawn"),
    }
}

/// A rounded label with an icon.
#[component]
async fn pill(label: String, icon_name: &'static str, tone: String) -> Result<impl View> {
    Ok(view! {
        <span class=(format!("tagpill {tone}"))>icon(name: icon_name) (label)</span>
    })
}

/// A form that ends or erases something. `data-confirm…` makes
/// `account.js` ask first in the site's own dialog: `question`, then
/// `detail` saying what happens, and `confirm` on the red button. Staff
/// actions also carry a required reason.
#[component]
async fn confirm_form(
    label: &'static str,
    action: String,
    question: String,
    detail: String,
    confirm: &'static str,
    #[default] reason: bool,
) -> Result<impl View> {
    Ok(view! {
        <form
            class=(if reason { "end-form" } else { "" })
            method="post"
            action=(action)
            data-confirm=(question)
            data-confirm-detail=(detail)
            data-confirm-label=(confirm)
            data-confirm-tone="danger"
        >
            if reason {
                <label class="decision-label">
                    "Reason"
                    <textarea name="reason" rows="2" maxlength="500" required=(true) placeholder="Kept in the account's history."></textarea>
                </label>
                <button class="btn btn-danger" type="submit">(label)</button>
            } else {
                <button class="btn btn-quiet btn-small" type="submit">(label)</button>
            }
        </form>
    })
}

/// Personal or business, as a pill.
#[component]
async fn kind_pill(kind: String) -> Result<impl View> {
    let personal = kind == "personal";
    Ok(view! {
        pill(
            label: ClaimKind::label(&kind).to_owned(),
            icon_name: if personal { "person" } else { "storefront" },
            tone: (if personal { "kind-personal" } else { "kind-business" }).to_owned()
        )
    })
}

/// The masked or full TIN in the monospace face.
#[component]
async fn tin_text(tin: String) -> Result<impl View> {
    Ok(view! { <span class="mono tin-number">(tin)</span> })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_in_philippine_time() {
        let at = OffsetDateTime::from_unix_timestamp(1_793_262_720).unwrap(); // 2026-10-29 08:32 UTC
        assert_eq!(date(at), "October 29, 2026");
        assert_eq!(short_date(at), "Oct 29, 2026");
        assert_eq!(date_time(at), "Oct 29, 2026 · 4:32 PM");
    }

    #[test]
    fn only_the_home_page_is_indexed() {
        assert!(head_for("/").index);
        assert_eq!(head_for("/").title, "Buwiz: Philippine tax filing, made modern");
        for (path, title) in [
            ("/login", "Sign in · Buwiz"),
            ("/tins", "My TINs · Buwiz"),
            ("/tins/claims/0b6e/fix", "Fix and send again · Buwiz"),
            ("/tins/claims/0b6e/verify", "Verify a TIN · Buwiz"),
            ("/tins/claims/0b6e/files", "Your files · Buwiz"),
            ("/mail", "Mail · Buwiz"),
            ("/mail/7f3a", "Mail · Buwiz"),
            ("/staff", "Overview · Staff · Buwiz"),
            ("/staff/queue", "Staff · Buwiz"),
            ("/staff/users", "Staff · Buwiz"),
            ("/nowhere", "Buwiz"),
        ] {
            let head = head_for(path);
            assert_eq!(head.title, title, "{path}");
            assert!(!head.index, "{path}");
        }
    }

    #[test]
    fn avatars_use_two_letters_of_the_email() {
        assert_eq!(initials("ana@example.com"), "AN");
        assert_eq!(initials("a.b@example.com"), "AB");
    }
}
