//! Reports of accounts, and what staff see of them (docs/relay-protocol.md,
//! section 10). Each test gets its own database, as in tests/filing_site.rs.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::account::reports;
use buwiz_cloud::base::config::SharingForms;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444101";
const STAFF: &str = "helper@example.test";

struct World {
    site: Site,
    ana_token: String,
    ben: Uuid,
    ben_token: String,
    grant: Uuid,
    staff: String,
}

/// Ana's active TIN, managed by ben, and support's cookie.
async fn world(db: &PgPool) -> World {
    let site = Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On);
    let (_, staff) = site.staff_with_role(STAFF, "support").await;
    let (ana, _) = site.person("ana@example.test").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ana_row = add_claim(db, ana, ROOT, "approved").await;
    let ben_row = add_claim(db, ben, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, 'file', 'managed', true) RETURNING id",
    )
    .bind(ana_row)
    .bind(ben_row)
    .fetch_one(db)
    .await
    .unwrap();
    let (ana_token, ben_token) = (app_token(db, ana).await, app_token(db, ben).await);
    World { site, ana_token, ben, ben_token, grant, staff }
}

impl World {
    async fn report(&self, token: &str, body: Value) -> (u16, Value) {
        let request = Request::post("/api/reports")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.site.send(request).await;
        let status = response.status().as_u16();
        (status, serde_json::from_str(&text(response).await).unwrap_or_default())
    }

    async fn page(&self) -> String {
        text(self.site.get(&format!("/staff/users/{}?tab=account", self.ben), &self.staff).await).await
    }

    fn mails(&self) -> usize {
        let notices = self.site.state.mailer.notices();
        notices.iter().filter(|mail| mail.to == STAFF && mail.subject == "An account was reported").count()
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_see_a_report_and_take_it_off_the_list(db: PgPool) {
    let world = world(&db).await;
    assert!(!world.page().await.contains("Reported by others"));
    let words = "He <b>says</b> he is my accountant.";
    let body = json!({ "grant": world.grant, "why": "pretends", "text": words });
    let (status, made) = world.report(&world.ana_token, body).await;
    assert_eq!(status, 201, "{made}");
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM account_reports").fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("accountant"));
    for _ in 0..200 {
        if world.mails() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // A second one of an account that waits already sends no second mail.
    assert_eq!(world.report(&world.ana_token, json!({ "grant": world.grant, "why": "spam" })).await.0, 201);
    let overview = text(world.site.get("/staff", &world.staff).await).await;
    assert!(overview.contains("Reported accounts") && overview.contains("2 reports wait"), "{overview}");
    let page = world.page().await;
    for part in ["Reported by others", "It pretends to be somebody else, about a share, by", "ana@example.test"] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(page.contains("is my accountant.") && !page.contains("<b>says</b>"), "{page}");

    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM account_reports ORDER BY created_at").fetch_all(&db).await.unwrap();
    let user = format!("/staff/users/{}", world.ben);
    let path = format!("{user}/reports/{}", ids[0]);
    let none = world.site.post(&path, &world.staff, "reason=+&tab=account").await;
    assert!(location(&none).contains("notice=reason_missing"), "{}", location(&none));
    let done = world.site.post(&path, &world.staff, "reason=Looked&tab=account").await;
    assert!(location(&done).contains("notice=report_done"), "{}", location(&done));
    let page = world.page().await;
    for part in ["It pretends to be somebody else", "Looked at by helper@example.test on", ": Looked"] {
        assert!(page.contains(part), "{part}: {page}");
    }
    let overview = text(world.site.get("/staff", &world.staff).await).await;
    assert!(overview.contains("1 report waits"), "{overview}");
    // One that cannot be opened leaves the page readable, and a ban empties the list.
    sqlx::query("UPDATE account_reports SET ciphertext = nonce WHERE id = $1").bind(ids[0]).execute(&db).await.unwrap();
    assert!(world.page().await.contains("This text could not be read."));
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Looked' WHERE id = $1")
        .bind(world.ben)
        .execute(&db)
        .await
        .unwrap();
    let overview = text(world.site.get("/staff", &world.staff).await).await;
    assert!(!overview.contains("Reported accounts"), "{overview}");
    assert_eq!(world.mails(), 1);

    sqlx::query("UPDATE account_reports SET created_at = now() - interval '13 months'").execute(&db).await.unwrap();
    reports::upkeep(&db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM account_reports").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0);
}

/// Staff who are reported read nothing of it: not by mail, nor on their own page.
#[sqlx::test(migrations = "./migrations")]
async fn reported_staff_are_not_told(db: PgPool) {
    let world = world(&db).await;
    sqlx::query("UPDATE accounts SET role = 'support' WHERE id = $1").bind(world.ben).execute(&db).await.unwrap();
    let ben = world.site.person_session(world.ben).await;
    assert_eq!(world.report(&world.ana_token, json!({ "grant": world.grant, "why": "abuse" })).await.0, 201);
    for _ in 0..200 {
        if world.mails() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(world.mails(), 1);
    assert!(world.site.state.mailer.notices().iter().all(|mail| mail.to != "ben@example.test"));
    for path in [format!("/staff/users/{}?tab=account", world.ben), "/staff".to_owned()] {
        let page = text(world.site.get(&path, &ben).await).await;
        assert!(!page.contains("Reported"), "{path}: {page}");
    }
    assert!(world.page().await.contains("ana@example.test"));
}

/// How many accounts blocked it shows a pattern; which ones is not said.
#[sqlx::test(migrations = "./migrations")]
async fn staff_see_how_many_blocked_an_account(db: PgPool) {
    let world = world(&db).await;
    sqlx::query(
        "INSERT INTO account_blocks (account_id, blocked_id, named)
         SELECT id, $1, true FROM accounts WHERE email = 'ana@example.test'",
    )
    .bind(world.ben)
    .execute(&db)
    .await
    .unwrap();
    let page = world.page().await;
    assert!(page.contains("Accounts that blocked it"), "{page}");
    assert!(!page.contains("ana@example.test"), "{page}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_report_names_something_of_the_other_account(db: PgPool) {
    let world = world(&db).await;
    let draft = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO firm_drafts (account_id, id, firm_id, tin_root, branch_code, form_type, period, form_family,
                                  version, size_bytes, nonce, ciphertext)
         SELECT id, $1, $2, $3, '00000', '1701Qv2018', '2026Q1', '1701Q', 1, 1, decode(repeat('01', 12), 'hex'), decode('00', 'hex')
         FROM accounts WHERE email = 'ana@example.test'",
    )
    .bind(draft)
    .bind(world.ben)
    .bind(ROOT)
    .execute(&db)
    .await
    .unwrap();
    let certificate = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO cor_certificates (id, claim_id, digest)
         SELECT $1, owner_claim_id, decode(repeat('02', 32), 'hex') FROM claim_grants",
    )
    .bind(certificate)
    .execute(&db)
    .await
    .unwrap();
    let about = async |token: &str, body: Value| world.report(token, body).await.0;
    assert_eq!(about(&world.ana_token, json!({ "draft": draft, "why": "false_data" })).await, 201);
    assert_eq!(about(&world.ben_token, json!({ "certificate": certificate, "why": "other" })).await, 201);
    // Not one's own, not what is not there, and one thing at a time.
    assert_eq!(about(&world.ben_token, json!({ "draft": draft, "why": "other" })).await, 404);
    assert_eq!(about(&world.ana_token, json!({ "certificate": certificate, "why": "other" })).await, 404);
    assert_eq!(about(&world.ana_token, json!({ "grant": Uuid::new_v4(), "why": "other" })).await, 404);
    for body in [
        json!({ "why": "other" }),
        json!({ "grant": world.grant, "draft": draft, "why": "other" }),
        json!({ "grant": world.grant }),
        json!({ "grant": world.grant, "why": "bored" }),
        json!({ "grant": world.grant, "why": "other", "text": "x".repeat(1_001) }),
    ] {
        assert_eq!(about(&world.ana_token, body.clone()).await, 400, "{body}");
    }
    for _ in 0..9 {
        assert_eq!(about(&world.ana_token, json!({ "grant": world.grant, "why": "other" })).await, 201);
    }
    assert_eq!(about(&world.ana_token, json!({ "grant": world.grant, "why": "other" })).await, 429);
}
