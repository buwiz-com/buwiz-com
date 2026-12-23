//! An AI agent's sign-in (scope `mcp`) opens `POST /mcp` and its own
//! sign-out (`POST /api/auth/logout`): every other address that takes a token
//! answers it `403 insufficient_scope`. The addresses are read from the
//! router itself, so a new one is held to it from its first day.

mod common;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use sqlx::PgPool;

use common::*;

/// Every `/me` and `/api/…` in the router's source, each `{…}` part filled
/// with an id nothing has.
fn addresses() -> BTreeSet<String> {
    let filled = |part| if str::starts_with(part, '{') { "00000000-0000-4000-8000-000000000000" } else { part };
    include_str!("../src/account/web.rs")
        .split('"')
        .filter(|text| *text == "/me" || text.starts_with("/api/"))
        .map(|route| route.split('/').map(filled).collect::<Vec<_>>().join("/"))
        .collect()
}

async fn call(site: &Site, method: &Method, path: &str, token: Option<&str>, body: &'static str) -> Response {
    let mut request = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    site.send(request.body(Body::from(body)).unwrap()).await
}

#[sqlx::test(migrations = "./migrations")]
async fn an_agents_sign_in_opens_mcp_and_its_own_sign_out(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let agent = token(&site.db, ana, "an-agent", "mcp").await;
    let mut closed = BTreeSet::new();
    for path in addresses() {
        for method in [Method::GET, Method::POST, Method::PUT, Method::DELETE] {
            // Only those that ask for a token. An agent may end its own
            // sign-in, as below.
            let asks = call(&site, &method, &path, None, "{}").await.status() == StatusCode::UNAUTHORIZED;
            if !asks || path == "/api/auth/logout" {
                continue;
            }
            let (status, code, _) = refusal(call(&site, &method, &path, Some(&agent), "{}").await).await;
            assert_eq!((status, code.as_str()), (403, "insufficient_scope"), "{method} {path}");
            closed.insert(format!("{method} {path}"));
        }
    }
    for known in ["GET /me", "GET /api/devices", "GET /api/tax-profiles", "GET /api/submissions", "POST /api/tickets"] {
        assert!(closed.contains(known), "{known} was not asked: {closed:?}");
    }

    let tools = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    assert_eq!(call(&site, &Method::POST, "/mcp", Some(&agent), tools).await.status(), StatusCode::OK);
    assert_eq!(call(&site, &Method::POST, "/api/auth/logout", Some(&agent), "").await.status(), StatusCode::OK);
    assert_eq!(call(&site, &Method::POST, "/mcp", Some(&agent), tools).await.status(), StatusCode::UNAUTHORIZED);
}
