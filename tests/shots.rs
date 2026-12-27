//! Pictures of the personal details and the staff page: serves the real pages
//! with made-up people until the browser script says that it is done. Runs
//! only with SHOTS set to a folder. A throw-away: not meant for main.

mod common;

use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

async fn personal(site: &Site, cookie: &str, account: Uuid, tin: &'static str, name: &'static str) -> Uuid {
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text(tin)),
        ("registered_name", Text(name)),
        ("tin_id", File("tin-id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", cookie, &parts).await;
    let claim = site.newest_claim(account).await;
    site.readings(claim).await;
    claim
}

async fn read_as(db: &PgPool, claim: Uuid, tin: &str, name: &str, birth: &str) {
    let fields = json!({ "kind": "tin_id", "tin": tin, "name": name, "trade_name": null, "birth_date": birth, "rdo": null });
    let sure = json!({ "tin": 0.97, "name": 0.95, "trade_name": null, "birth_date": 0.93, "rdo": null });
    sqlx::query(
        "UPDATE document_readings SET status = 'read', engine = 'paddleocr', engine_version = 'test', error = NULL,
             fields = $2, confidence = $3, read_at = now()
         WHERE document_id IN (SELECT id FROM claim_documents WHERE claim_id = $1 AND kind = 'tin_id')",
    )
    .bind(claim)
    .bind(fields)
    .bind(sure)
    .execute(db)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn pictures(db: PgPool) {
    let Ok(folder) = std::env::var("SHOTS") else { return };
    let site = Site::new(db.clone());
    let (_, staff) = site.staff_with_role("support@example.test", "support").await;
    let (ana, ana_cookie) = site.person("ana@example.test").await;
    let whole = personal(&site, &ana_cookie, ana, "123456789", "SANTOS, ANA MARIE REYES").await;
    read_as(&db, whole, "123-456-789-000", "SANTOS ANA MARIE REYES", "1990-01-15").await;
    let (ben, ben_cookie) = site.person("ben@example.test").await;
    let checked = personal(&site, &ben_cookie, ben, "223456789", "SANTOS, ANA MARIE REYES").await;
    read_as(&db, checked, "223-456-789-000", "SANTOS ANA MARIE", "1991-01-15").await;
    for result in ["result=differs", "result=match"] {
        site.post(&format!("/staff/claims/{checked}/bir-check"), &staff, result).await;
    }
    sqlx::query("UPDATE claim_audit SET created_at = now() - interval '2 days' WHERE action = 'bir_differs'")
        .execute(&db)
        .await
        .unwrap();
    let (cora, cora_cookie) = site.person("cora@example.test").await;
    let bare = personal(&site, &cora_cookie, cora, "323456789", "DELA CRUZ, CORA").await;
    sqlx::query("DELETE FROM claim_people WHERE claim_id = $1").bind(bare).execute(&db).await.unwrap();
    let business = add_claim(&db, cora, "423456789", "pending").await;
    let saved = add_claim(&db, ana, "523456789", "unverified").await;
    sqlx::query("UPDATE tin_claims SET kind = 'personal' WHERE id = $1").bind(saved).execute(&db).await.unwrap();
    let (dan, dan_cookie) = site.person("dan@example.test").await;
    let fix = personal(&site, &dan_cookie, dan, "623456789", "SANTOS, ANA MARIE REYES").await;
    site.post(&format!("/staff/claims/{fix}/decision"), &staff, "decision=fix&reasons=person_details_missing&note=Please+check+them.")
        .await;

    let scenes = json!({
        "people": { "staff": staff, "ana": ana_cookie, "dan": dan_cookie },
        "ids": { "whole": whole, "checked": checked, "bare": bare, "business": business, "saved": saved, "fix": fix },
    });
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3008").await.unwrap();
    let router = site.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(folder.join("scenes.json"), scenes.to_string()).unwrap();
    for _ in 0..1_500 {
        if folder.join("done").exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("the browser never said that it is done");
}
