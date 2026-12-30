//! v1 sends (`POST /api/submissions`, the open-XML path) are retired on a
//! public deployment (`secure_cookies`: an https account origin): the POST
//! answers `410 v1_retired`, a leftover row's relay never locks it and fails
//! it with the reason, and the next upkeep drops its XML. A lab deployment
//! (no secure cookies) still takes v1, and the v2 path is untouched
//! everywhere. Made-up data and the local test database only.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use buwiz_cloud::filing::submissions::{self, Deployment, RelayStart, V1_RETIRED_MESSAGE};
use buwiz_cloud::relay::Control;
use common::*;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn post_v1(site: &Site, token: &str) -> axum::response::Response {
    let xml = iaf_return("frm1701q", "00012345300000", "2026");
    let body = json!({ "filename": "00012345300000-1701Qv2018-2026Q1#ana@example.test#.xml", "xml": xml });
    let request = Request::post("/api/submissions")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    site.send(request).await
}

/// A v1 row, `ready` with open XML, made directly (a leftover from before
/// the retirement: the POST that made these is what is retired).
async fn v1_leftover(db: &PgPool, account: Uuid, claim: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status,
             xml_nonce, xml_ciphertext)
         VALUES ($1, $2, '1701Qv2018', '2026Q1', 'f.xml', decode('00', 'hex'), 'ready',
             decode('01', 'hex'), decode('02', 'hex'))
         RETURNING id",
    )
    .bind(account)
    .bind(claim)
    .fetch_one(db)
    .await
    .unwrap()
}

/// A v2 row, sealed and `ready`: an envelope, and no XML.
async fn v2_row(db: &PgPool, account: Uuid, claim: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status, envelope)
         VALUES ($1, $2, '1701Qv2018', '2026Q1', 'f.xml', decode('00', 'hex'), 'ready',
             '{\"kid\":\"k\",\"enc\":\"e\",\"ct\":\"c\"}')
         RETURNING id",
    )
    .bind(account)
    .bind(claim)
    .fetch_one(db)
    .await
    .unwrap()
}

/// A public deployment refuses the v1 POST with `410` and the `v1_retired`
/// code, and stores nothing.
#[sqlx::test(migrations = "./migrations")]
async fn a_public_deployment_refuses_a_v1_send_with_the_code(db: PgPool) {
    let site = Site::secure(db);
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&site.db, ana, "000123453", "approved").await;
    let token = app_token(&site.db, ana).await;

    let response = post_v1(&site, &token).await;
    assert_eq!(response.status(), StatusCode::GONE);
    let body: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(body["error"]["code"], "v1_retired");
    assert_eq!(body["error"]["message"].as_str().unwrap(), V1_RETIRED_MESSAGE, "{body}");
    assert!(V1_RETIRED_MESSAGE.contains("Send it again from Buwiz Forms"));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM submissions").fetch_one(&site.db).await.unwrap();
    assert_eq!(rows, 0);
}

/// A non-public deployment (the lab, the tests) still takes v1.
#[sqlx::test(migrations = "./migrations")]
async fn a_lab_deployment_still_takes_a_v1_send(db: PgPool) {
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    add_claim(&site.db, ana, "000123453", "approved").await;
    let token = app_token(&site.db, ana).await;

    let response = post_v1(&site, &token).await;
    assert_eq!(response.status(), StatusCode::CREATED);

    // The lab upkeep does not touch v1 rows: the XML stays, and the relay
    // still locks the row for a send.
    submissions::upkeep(&site.db, Deployment::Lab).await.unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM submissions WHERE account_id = $1")
        .bind(ana)
        .fetch_one(&site.db)
        .await
        .unwrap();
    let xml_kept: bool = sqlx::query_scalar("SELECT xml_ciphertext IS NOT NULL FROM submissions WHERE id = $1")
        .bind(id)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert!(xml_kept);
    assert!(matches!(
        submissions::claim_for_relay(&site.db, ana, id, Deployment::Lab, Default::default()).await.unwrap(),
        RelayStart::Send(_)
    ));
}

/// `GET /api/submissions/{id}` answers for a v2 row on a public deployment:
/// 1.0.0 polls it.
#[sqlx::test(migrations = "./migrations")]
async fn the_show_endpoint_answers_for_a_v2_row_on_a_public_deployment(db: PgPool) {
    let site = Site::secure(db);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(&site.db, ana, "000123453", "approved").await;
    let token = app_token(&site.db, ana).await;
    let id = v2_row(&site.db, ana, claim).await;

    let request = Request::get(format!("/api/submissions/{id}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = site.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let view: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(view["status"], "ready");
}

/// On a public deployment the relay locks a v2 row as before, while a
/// leftover v1 row is never locked: opening its relay fails it with
/// `v1_retired`, so the app takes it back to a draft, and the next upkeep
/// drops the XML it can never send.
#[sqlx::test(migrations = "./migrations")]
async fn the_relay_sends_v2_and_fails_a_leftover_v1_row_on_a_public_deployment(db: PgPool) {
    let site = Site::new(db);
    let db = &site.db;
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(db, ana, "000123453", "approved").await;

    // The v2 send still works: its row is locked for the send.
    let v2 = v2_row(db, ana, claim).await;
    assert!(matches!(
        submissions::claim_for_relay(db, ana, v2, Deployment::Public, Default::default()).await.unwrap(),
        RelayStart::Send(_)
    ));

    // The leftover v1 row is not locked; its relay fails it with the reason.
    let v1 = v1_leftover(db, ana, claim).await;
    let start = submissions::claim_for_relay(db, ana, v1, Deployment::Public, Default::default()).await.unwrap();
    let RelayStart::Answer(Control::Result { status, error, receipt: None }) = start else { panic!("not a refusal") };
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("(v1_retired)"));
    let (now, xml_kept): (String, bool) =
        sqlx::query_as("SELECT status, xml_ciphertext IS NOT NULL FROM submissions WHERE id = $1")
            .bind(v1)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(now, "failed");
    assert!(xml_kept, "the failure itself does not drop the XML; the upkeep does");

    // The next upkeep drops the XML, whatever the row's age.
    submissions::upkeep(db, Deployment::Public).await.unwrap();
    let xml_kept: bool = sqlx::query_scalar("SELECT xml_ciphertext IS NOT NULL FROM submissions WHERE id = $1")
        .bind(v1)
        .fetch_one(db)
        .await
        .unwrap();
    assert!(!xml_kept);

    // On a lab deployment the same row would have been locked for a send.
    let lab = v1_leftover(db, ana, claim).await;
    assert!(matches!(
        submissions::claim_for_relay(db, ana, lab, Deployment::Lab, Default::default()).await.unwrap(),
        RelayStart::Send(_)
    ));
}

/// The upkeep-first ordering: the upkeep runs before the app ever opens the
/// relay. The row ends `failed` with the v1_retired reason — not `ready`
/// with nothing to send — and opening the relay then answers failed with
/// that reason, because a leftover v1 row is one without an envelope and a
/// ticket, whatever its XML's state.
#[sqlx::test(migrations = "./migrations")]
async fn a_leftover_v1_row_is_failed_by_the_upkeep_and_the_relay_answers_the_reason(db: PgPool) {
    let site = Site::new(db);
    let db = &site.db;
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(db, ana, "000123453", "approved").await;

    let v1 = v1_leftover(db, ana, claim).await;
    submissions::upkeep(db, Deployment::Public).await.unwrap();
    let (status, error, xml_kept): (String, Option<String>, bool) =
        sqlx::query_as("SELECT status, error, xml_ciphertext IS NOT NULL FROM submissions WHERE id = $1")
            .bind(v1)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("(v1_retired)"));
    assert!(!xml_kept);

    // Opening the relay after the upkeep answers failed with the same
    // reason: the row can never be sent here.
    let start = submissions::claim_for_relay(db, ana, v1, Deployment::Public, Default::default()).await.unwrap();
    let RelayStart::Answer(Control::Result { status, error, receipt: None }) = start else { panic!("not a refusal") };
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("(v1_retired)"));
}

/// A replay comes first even on a public deployment: a v1 row stored before
/// the retirement keeps its answer, so the app never takes one the BIR may
/// have back to a draft. The same idempotency key replays the stored row
/// and stores nothing new.
#[sqlx::test(migrations = "./migrations")]
async fn a_replay_is_answered_first_on_a_public_deployment(db: PgPool) {
    let site = Site::secure(db);
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(&site.db, ana, "000123453", "approved").await;
    let token = app_token(&site.db, ana).await;
    let stored: Uuid = sqlx::query_scalar(
        "INSERT INTO submissions (account_id, claim_id, idempotency_key, form_type, period, filename, xml_sha256,
             status, xml_nonce, xml_ciphertext)
         VALUES ($1, $2, 'key-1', '1701Qv2018', '2026Q1', 'f.xml', decode('00', 'hex'), 'ready',
             decode('01', 'hex'), decode('02', 'hex'))
         RETURNING id",
    )
    .bind(ana)
    .bind(claim)
    .fetch_one(&site.db)
    .await
    .unwrap();

    let xml = iaf_return("frm1701q", "00012345300000", "2026");
    let body = json!({
        "filename": "00012345300000-1701Qv2018-2026Q1#ana@example.test#.xml",
        "xml": xml,
        "idempotency_key": "key-1",
    });
    let request = Request::post("/api/submissions")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = site.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let view: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(view["id"], stored.to_string());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM submissions").fetch_one(&site.db).await.unwrap();
    assert_eq!(rows, 1, "nothing new stored");
}

/// The public upkeep leaves a row mid-send alone (`status <> 'sending'`):
/// its send decides its outcome, the upkeep neither drops its XML nor fails
/// it.
#[sqlx::test(migrations = "./migrations")]
async fn the_public_upkeep_leaves_a_sending_row_alone(db: PgPool) {
    let site = Site::new(db);
    let db = &site.db;
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(db, ana, "000123453", "approved").await;
    let v1 = v1_leftover(db, ana, claim).await;
    sqlx::query("UPDATE submissions SET status = 'sending', sending_since = now() WHERE id = $1")
        .bind(v1)
        .execute(db)
        .await
        .unwrap();

    submissions::upkeep(db, Deployment::Public).await.unwrap();
    let (status, xml_kept): (String, bool) =
        sqlx::query_as("SELECT status, xml_ciphertext IS NOT NULL FROM submissions WHERE id = $1")
            .bind(v1)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(status, "sending");
    assert!(xml_kept);
}
