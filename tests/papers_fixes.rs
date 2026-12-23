//! The papers fixes: the resend's required-papers rule, the staff page's
//! one true selfie status, object deletes retried until the store confirms,
//! and readings of purged papers swept by the upkeep.
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in
//! (`docker compose up -d`, then the URL from `.env.example`).

mod common;

use axum::http::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::account::claims;
use common::Part::{File, Text};
use common::*;

/// The fix page's rule is the verify page's: a resend whose resulting papers
/// miss one the kind needs — here a personal TIN's selfie, purged from under
/// the claim — is refused before anything changes, even when it carries a
/// valid file and a name change; one that carries the missing paper goes
/// through.
#[sqlx::test(migrations = "./migrations")]
async fn a_resend_checks_the_required_papers(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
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
    let before_rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT kind, purged_at IS NULL FROM claim_documents WHERE claim_id = $1 ORDER BY kind")
            .bind(claim)
            .fetch_all(&site.db)
            .await
            .unwrap();
    let before_objects = objects.of_claim(claim);

    let resend = format!("/tins/claims/{claim}/resend");
    let fix_page = format!("/tins/claims/{claim}/fix");
    // Carrying a valid TIN ID and a name change, the fix is still refused:
    // no selfie. And nothing changes — not the name, not a row, not an
    // object.
    let carrying = [("registered_name", Text("SANTOS, ANA")), ("tin_id", File("new-id.png", PNG))];
    assert_eq!(location(&site.upload(&resend, &cookie, &carrying).await), format!("{fix_page}?notice=need_selfie"));
    assert_eq!(site.claim_status(claim).await, "needs_fix");
    let name: String = sqlx::query_scalar("SELECT registered_name FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(name, "Ana Santos", "the refused fix changed the name");
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT kind, purged_at IS NULL FROM claim_documents WHERE claim_id = $1 ORDER BY kind")
            .bind(claim)
            .fetch_all(&site.db)
            .await
            .unwrap();
    assert_eq!(rows, before_rows, "the refused fix changed the rows");
    assert_eq!(objects.of_claim(claim), before_objects, "the refused fix stored an object");

    // Papers first, as the app's send-for-review answers first: an entirely
    // unchanged fix on the same claim is refused with the paper it lacks,
    // not with fix_needs_change.
    let unchanged = [("registered_name", Text("Ana Santos"))];
    assert_eq!(location(&site.upload(&resend, &cookie, &unchanged).await), format!("{fix_page}?notice=need_selfie"));

    // Carrying the missing selfie, the same fix goes through.
    let fixed = [("registered_name", Text("SANTOS, ANA")), ("selfie", File("me2.png", PNG))];
    assert_eq!(location(&site.upload(&resend, &cookie, &fixed).await), "/tins?notice=claim_resent");
    assert_eq!(site.claim_status(claim).await, "pending");
}

/// The fix page asks the browser for a paper the kind needs only when none
/// is on file, as the resend's rule counts a kept one: with both papers
/// kept, the new TIN ID and selfie are optional; with the selfie purged,
/// the new selfie is required. The selfie's note and policy link are there.
#[sqlx::test(migrations = "./migrations")]
async fn the_fix_page_requires_only_the_papers_not_on_file(db: PgPool) {
    let (_objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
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

    let fix_page = format!("/tins/claims/{claim}/fix");
    let input = |page: &str, field: &str| {
        let at = page.find(&format!(r#"id="{field}""#)).unwrap_or_else(|| panic!("{field}: {page}"));
        let start = page[..at].rfind("<input").unwrap();
        page[start..start + page[start..].find('>').unwrap()].to_owned()
    };
    let page = text(site.get(&fix_page, &cookie).await).await;
    assert!(!input(&page, "tin_id").contains(" required"), "{}", input(&page, "tin_id"));
    assert!(!input(&page, "selfie").contains(" required"), "{}", input(&page, "selfie"));
    assert!(
        page.contains(
            "We ask for a selfie only so our staff can see that the TIN ID is yours. No face recognition is used."
        ),
        "{page}"
    );
    assert!(page.contains(r#"href="https://forms.buwiz.com/privacy""#), "{page}");

    sqlx::query(
        "UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE claim_id = $1 AND kind = 'selfie'",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();
    let page = text(site.get(&fix_page, &cookie).await).await;
    assert!(!input(&page, "tin_id").contains(" required"), "{}", input(&page, "tin_id"));
    assert!(input(&page, "selfie").contains(" required"), "{}", input(&page, "selfie"));
}

/// The same rule on a business claim: its Form 2303 and government ID are
/// what it needs, and a fix that would leave one out is refused with its
/// own notice.
#[sqlx::test(migrations = "./migrations")]
async fn a_business_resend_checks_the_required_papers(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let parts = [
        ("kind", Text("business")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("form_2303", File("2303.pdf", PDF)),
        ("government_id", File("id.png", PNG)),
    ];
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=blurry").await;
    assert_eq!(site.claim_status(claim).await, "needs_fix");
    sqlx::query(
        "UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE claim_id = $1 AND kind = 'form_2303'",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();

    let resend = format!("/tins/claims/{claim}/resend");
    let fix_page = format!("/tins/claims/{claim}/fix");
    let names_only = [("registered_name", Text("SANTOS, ANA"))];
    let refused = location(&site.upload(&resend, &cookie, &names_only).await);
    assert_eq!(refused, format!("{fix_page}?notice=need_2303"), "{refused}");
    assert_eq!(site.claim_status(claim).await, "needs_fix");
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
    let page = text(site.get(&format!("/staff/claims/{claim}"), &staff).await).await;
    assert!(page.contains("Selfie sent"), "{page}");
    assert!(!page.contains("No selfie"), "{page}");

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

    // An upkeep while the store is still down changes nothing: the objects
    // stay, the records stay.
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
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

/// The sweep is the backstop: a reading on a purged paper — written after
/// the purge here, so the purge's own trigger cannot have removed it — is
/// gone after the hourly upkeep, while a reading on a live paper survives.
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
    // The purge's own trigger removes the reading the upload queued, so a
    // reading that proves the sweep is written after the purge (an INSERT
    // fires no trigger): the state a race could still write directly.
    sqlx::query("UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE id = $1")
        .bind(document)
        .execute(&site.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO document_readings (id, document_id, status) VALUES ($1, $2, 'read')")
        .bind(Uuid::new_v4())
        .bind(document)
        .execute(&site.db)
        .await
        .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(document)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(before, 1, "the reading is there before the upkeep");

    // A reading on a live paper of the same claim survives the same upkeep.
    let live: Uuid = sqlx::query_scalar("SELECT id FROM claim_documents WHERE claim_id = $1 AND kind = 'selfie'")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO document_readings (id, document_id, status) VALUES ($1, $2, 'read')
                 ON CONFLICT (document_id) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(live)
    .execute(&site.db)
    .await
    .unwrap();

    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    let readings: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(document)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(readings, 0, "the purged paper's reading is swept");
    let surviving: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(live)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(surviving, 1, "the live paper's reading survives");
}

/// The FOR SHARE recheck: a purge in flight holds the queue's insert — the
/// reading is written neither before nor after. Two connections: one purges
/// without committing, the queue waits on the row lock, and once the purge
/// commits the insert rechecks and writes nothing.
#[sqlx::test(migrations = "./migrations")]
async fn a_queue_waits_for_a_purge_and_inserts_nothing(db: PgPool) {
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
    // No existing reading: with one in place, the ON CONFLICT path would
    // wait on the purge's delete of it either way.
    sqlx::query("DELETE FROM document_readings WHERE document_id = $1").bind(document).execute(&site.db).await.unwrap();

    // One connection purges the paper without committing.
    let mut tx = site.db.begin().await.unwrap();
    sqlx::query("UPDATE claim_documents SET purged_at = now(), ciphertext = NULL WHERE id = $1")
        .bind(document)
        .execute(&mut *tx)
        .await
        .unwrap();

    // The queue on another connection waits on the row lock.
    let state = site.state.clone();
    let queued = tokio::spawn(async move { buwiz_cloud::ocr::queue_document(&state, document).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!queued.is_finished(), "the insert did not wait for the purge");

    tx.commit().await.unwrap();
    queued.await.unwrap();
    let readings: i64 = sqlx::query_scalar("SELECT count(*) FROM document_readings WHERE document_id = $1")
        .bind(document)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(readings, 0, "the insert rechecked and wrote nothing");
}

/// A purge records the old keys in the same transaction: replacing a paper
/// while the store refuses deletes leaves one record per replaced key, and
/// the upkeep clears them once the store heals.
#[sqlx::test(migrations = "./migrations")]
async fn a_purges_failed_delete_is_retried_by_the_upkeep(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("blurry.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=blurry").await;

    // The resend replaces the TIN ID while the store refuses deletes: the
    // old object stays, its record lands in the resend's own transaction.
    objects.fail_deletes(true);
    let resend = format!("/tins/claims/{claim}/resend");
    let fixed = [("registered_name", Text("Ana Santos")), ("tin_id", File("sharp.png", PNG))];
    assert_eq!(location(&site.upload(&resend, &cookie, &fixed).await), "/tins?notice=claim_resent");
    assert_eq!(objects.of_claim(claim).len(), 3, "the old object is still in the store");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 1, "the replaced key's record");

    objects.fail_deletes(false);
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert_eq!(objects.of_claim(claim).len(), 2);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0);
}

/// The hourly upkeep deletes the entry of a replaced paper, whatever became
/// of the one that replaced it. What a decided claim keeps of its own papers
/// stays.
#[sqlx::test(migrations = "./migrations")]
async fn the_upkeep_deletes_a_replaced_papers_entry_and_keeps_a_decided_claims(db: PgPool) {
    let site = Site::new(db);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("sharp.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    // Purged an hour before sharp.png came, for a paper that is gone too.
    sqlx::query(
        "INSERT INTO claim_documents (claim_id, kind, filename, content_type, size_bytes, sha256, purged_at, created_at)
         SELECT claim_id, kind, 'blurry.png', content_type, size_bytes, sha256, created_at - interval '1 hour',
                created_at - interval '1 day'
         FROM claim_documents WHERE claim_id = $1 AND kind = 'tin_id'",
    )
    .bind(claim)
    .execute(&site.db)
    .await
    .unwrap();
    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=approve").await;

    let entries = async || {
        sqlx::query_as::<_, (String, bool)>(
            "SELECT filename, purged_at IS NOT NULL FROM claim_documents WHERE claim_id = $1 ORDER BY filename",
        )
        .bind(claim)
        .fetch_all(&site.db)
        .await
        .unwrap()
    };
    let deleted = |name: &str| (name.to_owned(), true);
    assert_eq!(entries().await, [deleted("blurry.png"), deleted("me.png"), deleted("sharp.png")]);
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert_eq!(entries().await, [deleted("me.png"), deleted("sharp.png")]);
}

/// The rollback cleanups write their failures into the retry table by hand —
/// they have no row for the trigger. Here a failing BEFORE INSERT trigger on
/// claim_documents rolls the transaction back after both papers' objects are
/// stored; both keys land in the table, and the upkeep clears them once the
/// store heals.
#[sqlx::test(migrations = "./migrations")]
async fn a_rollback_cleanups_failed_delete_is_retried(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (_ana, cookie) = site.person("ana@example.test").await;
    // The second paper's row insert fails, rolling the transaction back
    // after both objects were stored.
    sqlx::raw_sql(
        "CREATE FUNCTION fail_second_paper() RETURNS trigger AS $$
         BEGIN
             IF (SELECT count(*) FROM claim_documents WHERE claim_id = NEW.claim_id) >= 1 THEN
                 RAISE EXCEPTION 'injected failure';
             END IF;
             RETURN NEW;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER fail_second_paper BEFORE INSERT ON claim_documents FOR EACH ROW EXECUTE FUNCTION fail_second_paper()",
    )
    .execute(&site.db)
    .await
    .unwrap();
    objects.fail_deletes(true);
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    let response = site.upload("/tins/claims", &cookie, &parts).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(objects.of_claim_all().len(), 2, "both objects were stored before the rollback");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 2, "both keys recorded by the rollback cleanup");

    objects.fail_deletes(false);
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert_eq!(objects.of_claim_all().len(), 0);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0);
}

/// The fast path clears the record itself: a successful claim delete leaves
/// nothing in `document_object_retries` for the upkeep to re-delete.
#[sqlx::test(migrations = "./migrations")]
async fn a_successful_delete_leaves_no_record(db: PgPool) {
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

    site.post(&format!("/tins/claims/{claim}/delete"), &cookie, "").await;
    assert!(objects.of_claim(claim).is_empty());
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0, "the fast path cleared the records itself");
}

/// The rotation works across upkeeps: more stuck records than one batch
/// can't starve a newer one. The stuck keys keep failing, the newer key's
/// delete works: the first upkeep tries one batch of stuck keys, every one
/// fails, and the pass stops; the second upkeep — the newer record never
/// tried, so first in the rotation — clears the newer key while the stuck
/// ones remain.
#[sqlx::test(migrations = "./migrations")]
async fn a_newer_record_is_retried_behind_stuck_ones(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let mut stuck = Vec::new();
    for i in 0..110 {
        let key = format!("claims/stuck/{i:03}");
        sqlx::query("INSERT INTO document_object_retries (object_key) VALUES ($1)")
            .bind(&key)
            .execute(&site.db)
            .await
            .unwrap();
        stuck.push(key);
    }
    sqlx::query("INSERT INTO document_object_retries (object_key) VALUES ('claims/live/newer')")
        .execute(&site.db)
        .await
        .unwrap();
    objects.put("claims/live/newer");
    // The stuck keys keep failing whatever the store holds for them; the
    // newer key's delete works.
    objects.fail_keys(&stuck.iter().map(String::as_str).collect::<Vec<_>>());

    // The first upkeep tries one batch — a hundred stuck keys, every one
    // failing — and stops: the newer record is never tried.
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    let tried: i64 = sqlx::query_scalar("SELECT count(*) FROM document_object_retries WHERE tried_at IS NOT NULL")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(tried, 100, "one batch tried, all failed");
    let newer_tried: bool = sqlx::query_scalar(
        "SELECT tried_at IS NOT NULL FROM document_object_retries WHERE object_key = 'claims/live/newer'",
    )
    .fetch_one(&site.db)
    .await
    .unwrap();
    assert!(!newer_tried, "the pass stopped before the newer record");
    assert!(objects.has("claims/live/newer"));

    // The second upkeep retries the newer record first — never tried, it
    // leads the rotation — and its delete works; the stuck ones remain.
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert!(!objects.has("claims/live/newer"), "the newer object is deleted");
    let newer_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries WHERE object_key = 'claims/live/newer'")
            .fetch_one(&site.db)
            .await
            .unwrap();
    assert_eq!(newer_left, 0, "the newer record is cleared");
    let stuck_left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(stuck_left, 110, "the stuck records remain");
}

/// A key that names a live paper's object is never deleted — not by the
/// retry pass. The record is wrong and is cleared; the object stays.
#[sqlx::test(migrations = "./migrations")]
async fn a_live_papers_object_is_never_deleted(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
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
    let key = format!("claims/{claim}/{document}");
    assert!(objects.has(&key));
    sqlx::query("INSERT INTO document_object_retries (object_key) VALUES ($1)")
        .bind(&key)
        .execute(&site.db)
        .await
        .unwrap();
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert!(objects.has(&key), "the live paper's object was deleted");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0, "the wrong record is cleared");
}

/// Deleting the account cascades the claim's document rows: their keys land
/// in the retry table by the trigger, and the upkeep clears them once the
/// store heals.
#[sqlx::test(migrations = "./migrations")]
async fn an_account_deletions_failed_object_delete_is_retried(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store_mailbox(db, store);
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
    assert_eq!(objects.of_claim(claim).len(), 2);

    objects.fail_deletes(true);
    let asked = location(&site.post("/delete/code", &cookie, "").await);
    let codes = site.state.mailer.deletion_codes();
    assert!(!codes.is_empty(), "no code mailed, the ask went to {asked}");
    let (_, code) = codes.last().unwrap().clone();
    site.post("/delete/confirm", &cookie, &format!("code={code}")).await;
    assert_eq!(objects.of_claim(claim).len(), 2, "the objects stay while the store refuses");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 2, "the cascade's keys are recorded");

    objects.fail_deletes(false);
    claims::upkeep(&site.db, &site.state.documents).await.unwrap();
    assert_eq!(objects.of_claim(claim).len(), 0);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0);
}

/// A live-paper lookup error ends the retry pass with nothing deleted and
/// no record touched: better one upkeep skipped than a record lost without
/// a delete tried.
#[sqlx::test(migrations = "./migrations")]
async fn a_lookup_error_ends_the_retry_pass_untouched(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    // The key's last segment is a document id: the lookup runs.
    sqlx::query(
        "INSERT INTO document_object_retries (object_key) VALUES ('claims/x/00000000-0000-0000-0000-0000000000aa')",
    )
    .execute(&site.db)
    .await
    .unwrap();
    sqlx::raw_sql("ALTER TABLE claim_documents RENAME TO claim_documents_away").execute(&site.db).await.unwrap();
    let result = claims::retry_object_deletes(&site.db, &site.state.documents).await;
    sqlx::raw_sql("ALTER TABLE claim_documents_away RENAME TO claim_documents").execute(&site.db).await.unwrap();
    assert!(result.is_err(), "the lookup error ends the pass");
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(left, 1, "the record stays");
    let tried: i64 = sqlx::query_scalar("SELECT count(*) FROM document_object_retries WHERE tried_at IS NOT NULL")
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(tried, 0, "no record is touched");
    let _ = objects;
}

/// A live-paper lookup error in the rollback cleanup records every key for
/// the upkeep: whether a key names a live paper is unknown, so nothing is
/// deleted and every key is kept.
#[sqlx::test(migrations = "./migrations")]
async fn a_lookup_error_records_every_leftover_key(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let one = format!("claims/x/{}", Uuid::new_v4());
    let two = format!("claims/x/{}", Uuid::new_v4());
    objects.put(&one);
    objects.put(&two);
    sqlx::raw_sql("ALTER TABLE claim_documents RENAME TO claim_documents_away").execute(&site.db).await.unwrap();
    claims::delete_leftover_objects(&site.db, &site.state.documents, &[one.clone(), two.clone()]).await;
    sqlx::raw_sql("ALTER TABLE claim_documents_away RENAME TO claim_documents").execute(&site.db).await.unwrap();
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 2, "every key is recorded for the upkeep");
    assert!(objects.has(&one) && objects.has(&two), "nothing is deleted");
}

/// The healthy-store variant: the rollback cleanup deletes both objects and
/// records nothing — the retry table is only for failures.
#[sqlx::test(migrations = "./migrations")]
async fn a_rollback_cleanup_on_a_healthy_store_leaves_nothing(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (_ana, cookie) = site.person("ana@example.test").await;
    sqlx::raw_sql(
        "CREATE FUNCTION fail_second_paper() RETURNS trigger AS $$
         BEGIN
             IF (SELECT count(*) FROM claim_documents WHERE claim_id = NEW.claim_id) >= 1 THEN
                 RAISE EXCEPTION 'injected failure';
             END IF;
             RETURN NEW;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER fail_second_paper BEFORE INSERT ON claim_documents FOR EACH ROW EXECUTE FUNCTION fail_second_paper()",
    )
    .execute(&site.db)
    .await
    .unwrap();
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    let response = site.upload("/tins/claims", &cookie, &parts).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(objects.of_claim_all().is_empty(), "both objects deleted right after the rollback");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_object_retries").fetch_one(&site.db).await.unwrap();
    assert_eq!(recorded, 0, "nothing recorded: nothing failed");
}

/// The key is listed before its PUT: an answer lost on the wire — the
/// object stored, the PUT answering 500 — still leaves the key on the
/// cleanup list, so the cleanup deletes the object the store kept.
#[sqlx::test(migrations = "./migrations")]
async fn a_put_answer_lost_on_the_wire_still_cleans_the_object(db: PgPool) {
    let (objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
    let (_ana, cookie) = site.person("ana@example.test").await;
    objects.lose_put_answers(true);
    let parts = [
        ("kind", Text("personal")),
        ("tin", Text("123456789")),
        ("registered_name", Text("Ana Santos")),
        ("tin_id", File("id.png", PNG)),
        ("selfie", File("me.png", PNG)),
    ];
    let response = site.upload("/tins/claims", &cookie, &parts).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(objects.of_claim_all().is_empty(), "the stored objects went with the cleanup");
}

/// A failed store with the cleanup running finishes promptly, with a small
/// pool: the transaction and its row locks end before the cleanup runs, so
/// no request waits on a second connection while holding its first.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_upload_with_the_cleanup_finishes_promptly_on_a_small_pool(db: PgPool) {
    let small = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*db.connect_options()).clone())
        .await
        .unwrap();
    let (objects, store) = FakeObjects::start().await;
    let site = std::sync::Arc::new(Site::with_store(small, store));
    let (_ana, cookie) = site.person("ana@example.test").await;
    objects.fail_deletes(true);
    sqlx::raw_sql(
        "CREATE FUNCTION fail_second_paper() RETURNS trigger AS $$
         BEGIN
             IF (SELECT count(*) FROM claim_documents WHERE claim_id = NEW.claim_id) >= 1 THEN
                 RAISE EXCEPTION 'injected failure';
             END IF;
             RETURN NEW;
         END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER fail_second_paper BEFORE INSERT ON claim_documents FOR EACH ROW EXECUTE FUNCTION fail_second_paper()",
    )
    .execute(&site.db)
    .await
    .unwrap();
    // Bursts of failed uploads at once: each must finish, none waiting on a
    // connection another holds.
    let mut uploads = Vec::new();
    for _ in 0..4 {
        let site = site.clone();
        let cookie = cookie.clone();
        uploads.push(tokio::spawn(async move {
            let parts = [
                ("kind", Text("personal")),
                ("tin", Text("123456789")),
                ("registered_name", Text("Ana Santos")),
                ("tin_id", File("id.png", PNG)),
                ("selfie", File("me.png", PNG)),
            ];
            site.upload("/tins/claims", &cookie, &parts).await.status()
        }));
    }
    let finished = tokio::time::timeout(std::time::Duration::from_secs(20), async move {
        for upload in uploads {
            assert_eq!(upload.await.unwrap(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    })
    .await;
    assert!(finished.is_ok(), "a failed upload held the pool");
}

/// A fix sent back for a blurry photo or a wrong document must carry a new
/// file: a name change alone is refused with its own notice and changes
/// nothing; with a new file it goes through. Sent back for the name alone,
/// a new name is enough. (A file replaced on the files page since the send
/// back counts too: `tests/claims.rs`, the files page test.)
#[sqlx::test(migrations = "./migrations")]
async fn a_flagged_paper_needs_a_new_file(db: PgPool) {
    let (_objects, store) = FakeObjects::start().await;
    let site = Site::with_store(db, store);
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
    let decide = format!("/staff/claims/{claim}/decision");
    let resend = format!("/tins/claims/{claim}/resend");
    let fix_page = format!("/tins/claims/{claim}/fix");
    site.post(&decide, &staff, "decision=fix&reasons=wrong_document").await;

    let renamed = [("registered_name", Text("SANTOS, ANA"))];
    assert_eq!(
        location(&site.upload(&resend, &cookie, &renamed).await),
        format!("{fix_page}?notice=fix_needs_new_file")
    );
    assert_eq!(site.claim_status(claim).await, "needs_fix");
    let name: String = sqlx::query_scalar("SELECT registered_name FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(&site.db)
        .await
        .unwrap();
    assert_eq!(name, "Ana Santos", "the refused fix changed the name");
    let page = text(site.get(&format!("{fix_page}?notice=fix_needs_new_file"), &cookie).await).await;
    assert!(page.contains("A photo or document was flagged: upload a new file before sending it again."), "{page}");

    let fixed = [("registered_name", Text("SANTOS, ANA")), ("tin_id", File("right.png", PNG))];
    assert_eq!(location(&site.upload(&resend, &cookie, &fixed).await), "/tins?notice=claim_resent");

    site.post(&decide, &staff, "decision=fix&reasons=name_mismatch").await;
    assert_eq!(site.claim_status(claim).await, "needs_fix");
    let renamed = [("registered_name", Text("Ana Santos"))];
    assert_eq!(location(&site.upload(&resend, &cookie, &renamed).await), "/tins?notice=claim_resent");
}
