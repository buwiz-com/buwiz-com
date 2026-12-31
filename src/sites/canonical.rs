//! Which host serves what. `www.` hosts redirect to the bare domain:
//! www.buwiz.com/x goes to https://buwiz.com/x, so every page has one
//! address. The bare domain is the Buwiz Bot site, and the filing site lives
//! on its own host (`FORMS_ORIGIN`); see [`Site`]. The account host's root
//! is the signed-in dashboard, and the API host's root says what it is.
//! Only the public sites are for search engines: everything on the account
//! and API hosts is sent with `X-Robots-Tag: noindex`.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use http::{HeaderValue, Method, StatusCode, Uri, header};
use serde_json::json;

use crate::base::state::AppState;
use crate::sites::bot_site;

/// The site a host serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// The Buwiz Bot page, on the bare domain.
    Bot,
    /// The filing (eBIRForms) site.
    Forms,
    Account,
    Api,
}

impl Site {
    /// Told apart by the first label. Every other host, the bare domain
    /// among them, is the Bot site.
    pub fn for_host(host: &str) -> Self {
        let host = host.to_ascii_lowercase();
        match host.split_once('.').map(|(label, _)| label) {
            Some("account") => Site::Account,
            Some("api") => Site::Api,
            Some("forms" | "ebirforms") => Site::Forms,
            _ => Site::Bot,
        }
    }
}

pub async fn bare_domain(request: Request, next: Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok());
    let target = host.and_then(|host| bare_domain_url(host, request.uri().path_and_query().map(|pq| pq.as_str())));
    match target {
        Some(target) => Redirect::permanent(&target).into_response(),
        None => next.run(request).await,
    }
}

/// Where a request to `host` should go instead, or `None` to serve it.
fn bare_domain_url(host: &str, path_and_query: Option<&str>) -> Option<String> {
    let bare = host.strip_prefix("www.").filter(|bare| bare.contains('.'))?;
    Some(format!("https://{bare}{}", path_and_query.unwrap_or("/")))
}

/// Serves `/` on the account and API hosts; every other request passes on.
/// The state is the account origin, e.g. `https://account.buwiz.com`.
pub async fn host_roots(State(account_origin): State<Arc<str>>, request: Request, next: Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    match root_for(host, request.uri().path()) {
        Some(Root::Account) => Redirect::to("/account").into_response(),
        Some(Root::Api) => Json(json!({
            "service": "Buwiz API",
            "sign_in": format!("{account_origin}/login"),
        }))
        .into_response(),
        None => next.run(request).await,
    }
}

/// On the Bot site, serves the Bot app's pages (`/`, `/mini-apps`) and its
/// bundle under `/bot/`
/// (see [`bot_site`]), and sends the filing site's pages to
/// [`Config::forms_origin`] and the sign-in pages to the account host, both
/// with a 301. The filing site sends the account's pages to the account host,
/// with a 301 too. Everything else passes on.
///
/// [`Config::forms_origin`]: crate::base::config::Config::forms_origin
pub async fn split_site(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let config = &state.config;
    let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let reading = request.method() == Method::GET || request.method() == Method::HEAD;
    let (site, path) = (Site::for_host(host), request.uri().path());
    if reading && site == Site::Forms && is_account_page(path) {
        return moved(&config.account_origin, request.uri());
    }
    if !reading || site != Site::Bot {
        return next.run(request).await;
    }
    if bot_site::is_page(path) {
        let (release, stars) = tokio::join!(state.bot_downloads.latest(), state.stars.count());
        return bot_site::index(config, path, release.as_deref(), stars);
    }
    if let Some(file) = path.strip_prefix("/bot/") {
        return bot_site::file(file);
    }
    // The BIR status page is the filing site's, from `BIR_UPTIME=public`.
    let bir_status = (path == "/bir-status" && state.uptime.level.is_public()).then_some(Site::Forms);
    let target = match moved_to(path).or(bir_status) {
        Some(Site::Forms) => &config.forms_origin,
        Some(_) => &config.account_origin,
        None => return next.run(request).await,
    };
    moved(target, request.uri())
}

/// A 301 to the same path and query on `origin`. A phone link's address
/// holds its token, so its answer is not to be stored.
fn moved(origin: &str, uri: &Uri) -> Response {
    let path_and_query = uri.path_and_query().map_or("/", |pq| pq.as_str());
    let location = HeaderValue::from_str(&format!("{origin}{path_and_query}")).expect("an origin and a request path");
    let mut response = (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, location)]).into_response();
    if uri.path().starts_with("/handoff") {
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// Whether `path` is one of the account's pages. Their forms are taken on the
/// account host only, and a sign-in's cookie is that host's, so the filing
/// site sends them there. `/app-check` and `/app-sign-in` are not among them:
/// off the account host these answer 404 themselves.
fn is_account_page(path: &str) -> bool {
    let under = |page: &str| path.strip_prefix(page).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    ["/account", "/admin", "/delete", "/device", "/handoff", "/login", "/mail", "/signup", "/staff", "/tins"]
        .into_iter()
        .any(under)
        || ["/handoff-done", "/oauth/authorize"].contains(&path)
}

/// Which site a path on the Bot host belongs to, if it moved off it.
fn moved_to(path: &str) -> Option<Site> {
    let under = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}/"));
    if under("/download")
        || path == "/install-linux.sh"
        || path.starts_with("/assets/demo")
        || path.starts_with("/assets/screens/")
    {
        Some(Site::Forms)
    } else if path == "/login" || path == "/signup" || path == "/login/verify" || under("/tins") || under("/mail") {
        Some(Site::Account)
    } else {
        None
    }
}

/// Asks search engines not to index anything on the account and API hosts.
pub async fn no_index(request: Request, next: Next) -> Response {
    let app_host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).is_some_and(is_app_host);
    let mut response = next.run(request).await;
    if app_host {
        response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    }
    response
}

/// The account and API hosts, as opposed to the public site.
pub fn is_app_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host.starts_with("account.") || host.starts_with("api.")
}

#[derive(Debug, PartialEq)]
enum Root {
    Account,
    Api,
}

/// Hosts are told apart by their first label, so a local server on one
/// host keeps the home page at its root.
fn root_for(host: &str, path: &str) -> Option<Root> {
    if path != "/" {
        return None;
    }
    let host = host.to_ascii_lowercase();
    if host.starts_with("account.") {
        Some(Root::Account)
    } else if host.starts_with("api.") {
        Some(Root::Api)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn www_goes_to_the_bare_domain_keeping_the_path() {
        assert_eq!(
            bare_domain_url("www.buwiz.com", Some("/login?next=%2Faccount")).unwrap(),
            "https://buwiz.com/login?next=%2Faccount"
        );
        assert_eq!(bare_domain_url("www.buwiz.com", None).unwrap(), "https://buwiz.com/");
    }

    #[test]
    fn other_hosts_are_served() {
        for host in ["buwiz.com", "account.buwiz.com", "localhost:3008", "www.", "wwwbuwiz.com"] {
            assert_eq!(bare_domain_url(host, Some("/")), None, "{host}");
        }
    }

    #[test]
    fn the_account_and_api_roots_are_not_the_home_page() {
        assert_eq!(root_for("account.buwiz.com", "/"), Some(Root::Account));
        assert_eq!(root_for("Account.Buwiz.com", "/"), Some(Root::Account));
        assert_eq!(root_for("api.buwiz.com", "/"), Some(Root::Api));
        assert_eq!(root_for("buwiz.com", "/"), None);
        assert_eq!(root_for("account.buwiz.com", "/login"), None);
        assert_eq!(root_for("api.buwiz.com", "/oauth/device/code"), None);
        // A local server keeps the home page at its root.
        assert_eq!(root_for("localhost:3008", "/"), None);
    }

    #[test]
    fn hosts_name_their_site() {
        assert_eq!(Site::for_host("account.buwiz.com"), Site::Account);
        assert_eq!(Site::for_host("API.buwiz.com"), Site::Api);
        assert_eq!(Site::for_host("forms.buwiz.com"), Site::Forms);
        assert_eq!(Site::for_host("ebirforms.buwiz.com"), Site::Forms);
        assert_eq!(Site::for_host("forms.localhost:3008"), Site::Forms);
        // Every other host is the Bot site.
        for host in ["buwiz.com", "localhost:3008", "", "accounting.buwiz.com"] {
            assert_eq!(Site::for_host(host), Site::Bot, "{host}");
        }
    }

    #[test]
    fn the_filing_and_sign_in_pages_move_off_the_bot_site() {
        for path in [
            "/download",
            "/download/mac",
            "/install-linux.sh",
            "/assets/demo.js",
            "/assets/demo.css",
            "/assets/screens/palette_dark.webp",
        ] {
            assert_eq!(moved_to(path), Some(Site::Forms), "{path}");
        }
        for path in ["/login", "/signup", "/login/verify", "/tins", "/tins/new", "/tins/claims", "/mail", "/mail/7f3a"]
        {
            assert_eq!(moved_to(path), Some(Site::Account), "{path}");
        }
        for path in [
            "/",
            "/downloads",
            "/api/devices",
            "/mcp",
            "/oauth/authorize",
            "/.well-known/jwks.json",
            "/auth/email/start",
            "/device",
            "/assets/site.css",
            "/assets/brand/icon-512.png",
            "/robots.txt",
        ] {
            assert_eq!(moved_to(path), None, "{path}");
        }
    }

    /// The path of every page of the server, from the `#[page("…")]` above it.
    fn pages(dir: &std::path::Path) -> Vec<String> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()) {
            if entry.is_dir() {
                found.extend(pages(&entry));
            } else if entry.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(entry).unwrap();
                let marked =
                    source.lines().filter_map(|line| line.trim().strip_prefix("#[page(\"")?.strip_suffix("\")]"));
                found.extend(marked.map(str::to_owned));
            }
        }
        found
    }

    #[test]
    fn a_page_is_the_filing_sites_or_the_accounts() {
        let filing = [
            "/",
            "/bir-deadlines",
            "/bir-forms",
            "/bir-forms/{code}",
            "/bir-status",
            "/delete-account",
            "/download",
            "/ebirforms-mac-iphone-android",
            "/privacy",
            "/support",
        ];
        let not_found_elsewhere = ["/app-check", "/app-check/done", "/app-sign-in"];
        let pages = pages(concat!(env!("CARGO_MANIFEST_DIR"), "/src/account").as_ref());
        let served = include_str!("../account/pages.rs").matches(".page(").count();
        assert_eq!(pages.len(), served, "every page that is served is read here: {pages:?}");
        for page in &pages {
            let stays = filing.contains(&page.as_str()) || not_found_elsewhere.contains(&page.as_str());
            assert_ne!(is_account_page(page), stays, "{page}: which host has it?");
        }
        // Not pages, and pages whose names begin alike.
        for path in
            ["/api/devices", "/auth/email/start", "/me", "/mcp", "/oauth/token", "/devices", "/loginx", "/tins-a"]
        {
            assert!(!is_account_page(path), "{path}");
        }
        for path in ["/account", "/admin", "/admin/claims", "/login/verify", "/staff/documents/7f3a"] {
            assert!(is_account_page(path), "{path}");
        }
    }

    #[test]
    fn only_the_account_and_api_hosts_are_app_hosts() {
        assert!(is_app_host("account.buwiz.com"));
        assert!(is_app_host("API.buwiz.com"));
        assert!(!is_app_host("buwiz.com"));
        assert!(!is_app_host("localhost:3008"));
    }
}
