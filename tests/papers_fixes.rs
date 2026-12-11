//! The papers fixes: the resend's required-papers rule, the staff page's
//! one true selfie status, object deletes retried until the store confirms,
//! and readings of purged papers swept by the upkeep.
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in
//! (`docker compose up -d`, then the URL from `.env.example`).

mod common;

use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::account::claims;
use common::Part::{File, Text};
use common::*;

/// The fix page's rule is the verify page's: a resend whose resulting papers
/// miss one the kind needs — here a personal TIN's selfie, purged from under
/// the claim — is refused before anything changes; one that carries it goes
/// through.
#[sqlx::test(migrations = "./migrations")]
async fn a_resend_checks_the_required_papers(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=blurry").await;
    assert_eq!(site.claim_status(claim).await, "needs_fix");

    // The selfie goes missing (its paper purged): the claim now lacks one of
    // the papers a personal TIN needs.
    sqlx::query(
        "UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE claim_id = $1 AND kind = 'selfie'",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();
    let resend = format!("/tins/claims/{claim}/resend");
    let fix_page = format!("/tins/claims/{claim}/fix");
    let names_only = [("registered_name", Text("SANTOS, ANA"))];
    assert_eq!(location(&site.upload(&resend, &cookie, &names_only).await), format!("{fix_page}?notice=need_selfie"));
    assert_eq!(site.claim_status(claim).await, "needs_fix");

    // Carrying the missing selfie, the same fix goes through.
    let fixed = [("registered_name", Text("SANTOS, ANA")), ("selfie", File("me2.png", PNG))];
    assert_eq!(location(&site.upload(&resend, &cookie, &fixed).await), "/tins?notice=claim_resent");
    assert_eq!(site.claim_status(claim).await, "pending");
}

/// The staff page shows one true status for the selfie: required, so
/// "Selfie missing" — never the optional list's "No selfie (optional)" on
/// the same row.
#[sqlx::test(migrations = "./migrations")]
async fn the_staff_page_shows_one_selfie_status(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    sqlx::query(
        "UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE claim_id = $1 AND kind = 'selfie'",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();

    let page = text(site.get(&format!("/staff/claims/{claim}"), &staff).await).await;
    assert!(page.contains("Selfie missing"), "{page}");
    assert!(!page.contains("No selfie"), "{page}");
    // The truly optional National ID keeps its optional line.
    assert!(page.contains("No National ID (optional)"), "{page}");
}

/// A failed object delete keeps its record in `document_object_retries`
/// (written by the row-delete trigger in the same transaction), and the next
/// upkeep retries it: once the store answers, the object is gone and the
/// record drops.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_object_delete_is_retried_by_the_upkeep(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (ana, cookie) = site.person("ana@example.test").await;
    site.upload(
        "/tins/claims",
        &cookie,
        &[
            ("kind", Text("business")),
            ("tin", Text("123456789")),
            ("registered_name", Text("Ana Santos")),
            ("form_2303", File("2303.pdf", PDF)),
            ("government_id", File("id.png", PNG)),
        ],
    )
    .await;
    let claim = site.newest_claim(ana).await;
    assert_eq!(objects.of_claim(claim).len(), 2);

    // The store refuses deletes: the objects stay, and the retry records
    // land in the same transaction as the rows' delete.
    objects.fail_deletes(true);
    site.post(&format!("/tins/claims/{claim}/delete"), &cookie, "").await;
    assert_eq!(objects.of_claim(claim).len(), 2);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 2);

    // The store well again, the next upkeep deletes the objects and drops
    // the records.
    objects.fail_deletes(false);
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert!(objects.of_claim(claim).is_empty());
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0);
}

/// A reading on a purged paper — written before the FOR SHARE recheck, or in
/// the small window it cannot close — is swept by the hourly upkeep.
#[sqlx::test(migrations = "./migrations")]
async fn a_reading_on_a_purged_paper_is_gone_after_the_upkeep(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    site.upload(
        "/tins/claims",
        &cookie,
        &[
            ("kind", Text("personal")),
            ("tin", Text("123456789")),
            ("registered_name", Text("Ana Santos")),
            ("tin_id", File("id.png", PNG)),
            ("selfie", File("me.png", PNG)),
        ],
    )
    .await;
    let claim = site.newest_claim(ana).await;
    let document: Uuid = sqlx::query_scalar("SELECT id FROM claim_documents WHERE claim_id = $1 AND kind = 'tin_id'")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    // The upload already queued the file's reading; it outlives the purge
    // when nothing sweeps it.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(document)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(before, 1);
    sqlx::query("UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE id = $1")
        .bind(document)
        .execute(&site.db)
        .await
        .unwrap();

    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    let readings: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(document)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(readings, 0);
}
