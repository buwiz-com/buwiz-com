//! A photo is stored with only the picture in it: the place, the time and
//! the camera the phone wrote into the file are taken out as it arrives
//! (docs/accounts.md, "Stored files"), from the site's form as from the
//! app. What each kind of photo keeps is in src/account/photo.rs. Each test
//! gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use buwiz_cloud::base::crypto;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

/// A photo as a phone writes one: the camera, the time and the place in
/// front of the picture.
const PHOTO: &[u8] = b"\xFF\xD8\xFF\xE1\0\x4AExif\0\0MM\0*\0\0\0\x08\0\0\
    iPhone 17 Pro, 2026:12:23 10:15:30, 14.5995 N 120.9842 E\
    \xFF\xDA\0\x02the picture\xFF\xD9";
/// What is stored of it.
const PICTURE: &[u8] = b"\xFF\xD8\xFF\xDA\0\x02the picture\xFF\xD9";
const SCAN: &[u8] = b"%PDF-1.7\nscan, 14.5995 N 120.9842 E";

#[sqlx::test(migrations = "./migrations")]
async fn a_photo_is_stored_without_its_place_time_and_camera(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let form = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.jpg", PHOTO)),
        ("selfie", File("me.png", PNG)),
        ("national_id", File("id.pdf", SCAN)),
    ];
    assert_eq!(location(&site.upload("/tins/claims", &cookie, &form).await), "/tins?notice=claim_submitted");
    let claim = site.newest_claim(ana).await;

    // The app's answer describes the stored file.
    let app = app_token(&site.db, ana).await;
    let put = Request::put(format!("/api/tax-profiles/{claim}/documents/selfie"))
        .header(header::AUTHORIZATION, format!("Bearer {app}"))
        .body(Body::from(PHOTO))
        .unwrap();
    let response = site.send(put).await;
    assert_eq!(response.status(), StatusCode::OK);
    let answer: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(answer["document"]["size_bytes"], PICTURE.len(), "{answer}");
    assert_eq!(answer["document"]["sha256"], crypto::hex(&crypto::sha256(PICTURE)), "{answer}");

    let stored: Vec<(Uuid, String, i32, Vec<u8>)> =
        sqlx::query_as("SELECT id, kind, size_bytes, sha256 FROM claim_documents WHERE claim_id = $1 ORDER BY kind")
            .bind(claim)
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(stored.len(), 3);
    for (id, kind, size, sha256) in stored {
        // A PDF stays as it came.
        let kept = if kind == "national_id" { SCAN } else { PICTURE };
        let shown = bytes(site.get(&format!("/staff/documents/{id}"), &staff).await).await;
        assert_eq!(shown, kept, "{kind}");
        assert_eq!((size as usize, sha256), (kept.len(), crypto::sha256(kept)), "{kind}");
    }
}
