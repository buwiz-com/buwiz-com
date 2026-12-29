mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;

use common::*;

#[sqlx::test]
async fn filings_is_a_404_signed_in_and_signed_out(db: PgPool) {
    let site = Site::new(db.clone());
    let (id, _) = site.person("ana@example.test").await;
    let token = app_token(&db, id).await;
    for path in ["/api/filings", "/api/filings?since=abc"] {
        let answer = app_get(&site, &token, path).await;
        println!("signed in {path}: {}", answer.status());
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
        let answer = site.send(Request::get(path).body(Body::empty()).unwrap()).await;
        println!("signed out {path}: {}", answer.status());
        assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    }
}

#[sqlx::test]
async fn a_ticket_request_may_name_amended(db: PgPool) {
    let site = Site::new(db.clone());
    let (id, _) = site.person("ana@example.test").await;
    add_claim(&db, id, "000111001", "approved").await;
    let device = TestDevice::new(&db, id).await;
    let body = |key: &str| json!({
        "tin": "00011100100000", "form": "1701Qv2018", "period": "2026Q1",
        "payload_sha256": "00".repeat(32), "email": "ana@example.test", "idempotency_key": key,
    });
    for (key, amended) in [("k0", None), ("k1", Some(true)), ("k2", Some(false))] {
        let mut asked = body(key);
        if let Some(amended) = amended {
            asked["amended"] = json!(amended);
        }
        let answer = device.post(&site, "/api/tickets", &asked).await;
        println!("amended {amended:?}: {}", answer.status());
        assert_eq!(answer.status(), StatusCode::CREATED);
        let first: Value = serde_json::from_str(&text(answer).await).unwrap();
        // The same send again, without the field: the same ticket.
        let again = device.post(&site, "/api/tickets", &body(key)).await;
        assert_eq!(again.status(), StatusCode::OK);
        let again: Value = serde_json::from_str(&text(again).await).unwrap();
        assert_eq!(first["jti"], again["jti"]);
        assert_eq!(first["ticket"], again["ticket"]);
    }
}
