//! Pictures of the public pages: serves them until the browser script says that
//! it is done. Runs only with SHOTS set to a folder. A throw-away: not meant for main.

mod common;

use sqlx::PgPool;

use common::*;

#[sqlx::test(migrations = "./migrations")]
async fn pictures(db: PgPool) {
    let Ok(folder) = std::env::var("SHOTS") else { return };
    let site = Site::new(db);
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3008").await.unwrap();
    let router = site.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let paths: Vec<&str> = buwiz_cloud::sites::bir_forms::paths().collect();
    std::fs::write(folder.join("scenes.json"), serde_json::to_string(&paths).unwrap()).unwrap();
    for _ in 0..1_500 {
        if folder.join("done").exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("the browser never said that it is done");
}
