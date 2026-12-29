//! Pictures of My TINs with made-up people: serves the real page until the
//! browser script says that it is done. Runs only with SHOTS set to a folder.
//! A throw-away: not meant for main.

mod common;

use buwiz_cloud::base::config::ReturnsOnline;
use serde_json::json;
use sqlx::PgPool;

use common::*;

#[sqlx::test(migrations = "./migrations")]
async fn pictures(db: PgPool) {
    let Ok(folder) = std::env::var("SHOTS") else { return };
    let site = Site::with_config(db.clone(), |config| config.returns_online = ReturnsOnline::On);
    let (ana, ana_cookie) = site.person("ana@example.test").await;
    sqlx::query("UPDATE accounts SET returns_online = true WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    let hers = add_claim(&db, ana, "000444001", "approved").await;
    let forms = ["1701Q".to_owned(), "2550Q".to_owned()];
    let mut ben_cookie = String::new();
    for (minutes, email, role, view, shown) in [
        (3, "ben@example.test", "file", "none", &forms[..0]),
        (2, "cora.dela.cruz@example.test", "file", "forms", &forms[..]),
        (1, "dan@example.test", "view", "all", &forms[..0]),
    ] {
        let (person, cookie) = site.person(email).await;
        let row = add_claim(&db, person, "000444001", "unverified").await;
        sqlx::query(
            "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, returns_view, returns_forms, created_at)
             VALUES ($1, $2, $3, $4, $5, now() - make_interval(mins => $6))",
        )
        .bind(hers)
        .bind(row)
        .bind(role)
        .bind(view)
        .bind(shown)
        .bind(minutes)
        .execute(&db)
        .await
        .unwrap();
        if role == "file" && view == "none" {
            ben_cookie = cookie;
        }
    }

    let scenes = json!({ "people": { "ana": ana_cookie, "ben": ben_cookie }, "ids": {} });
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3008").await.unwrap();
    let router = site.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(folder.join("scenes.json"), scenes.to_string()).unwrap();
    for _ in 0..600 {
        if folder.join("done").exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("the browser never said that it is done");
}
