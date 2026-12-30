//! What a firm and the owner of a client's TIN are told, each thing once: the
//! firm's news and the mails to both (docs/relay-protocol.md, section 10). Each
//! test gets its own database from `#[sqlx::test]`.

mod common;

use axum::http::{Request, header};
use buwiz_cloud::account::client_notes;
use buwiz_cloud::base::config::{ManagedTins, SharingForms};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444201";
const ANA: &str = "ana@example.test";
const BEN: &str = "ben@example.test";

struct World {
    site: Site,
    db: PgPool,
    ana_token: String,
    /// The owner's row, its papers waiting.
    ana_row: Uuid,
    ben: Uuid,
    ben_token: String,
    /// The firm's row of the TIN, its client.
    client: Uuid,
}

impl World {
    async fn new(db: PgPool) -> Self {
        let site = Site::with_config(db.clone(), |config| {
            config.managed_tins = ManagedTins::On;
            config.sharing_forms = SharingForms::On;
        });
        let (ana, _) = site.person(ANA).await;
        let ana_row = add_claim(&db, ana, ROOT, "pending").await;
        let (ben, _) = site.person(BEN).await;
        let own = add_claim(&db, ben, "000444202", "approved").await;
        let client = add_claim(&db, ben, ROOT, "unverified").await;
        for (row, name) in [(own, "BEN AND CO"), (client, "Typed by Ben")] {
            sqlx::query("UPDATE tin_claims SET kind = 'business', registered_name = $2 WHERE id = $1")
                .bind(row)
                .bind(name)
                .execute(&db)
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO managed_tins (claim_id, firm_claim_id, taxpayer, opened_at, cor_due_at)
             VALUES ($1, $2, 'person', now(), now() + interval '30 days')",
        )
        .bind(client)
        .bind(own)
        .execute(&db)
        .await
        .unwrap();
        let (ana_token, ben_token) = (app_token(&db, ana).await, app_token(&db, ben).await);
        Self { site, db, ana_token, ana_row, ben, ben_token, client }
    }

    async fn exec(&self, sql: &str) {
        sqlx::raw_sql(sql).execute(&self.db).await.unwrap();
    }

    async fn approve(&self) {
        self.exec(
            "UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff' WHERE status = 'pending'",
        )
        .await;
    }

    /// The subjects mailed to this address so far, after one more round.
    async fn mailed(&self, to: &str) -> Vec<String> {
        client_notes::round(&self.site.state).await;
        let mails = self.site.state.mailer.notices();
        mails.iter().filter(|mail| mail.to == to).map(|mail| mail.subject.clone()).collect()
    }

    fn text(&self, subject: &str) -> String {
        self.site.state.mailer.notices().iter().find(|mail| mail.subject == subject).unwrap().text.clone()
    }

    async fn news(&self, token: &str) -> Vec<Value> {
        let page = app_get(&self.site, token, "/api/clients/news").await;
        let page: Value = serde_json::from_str(&text(page).await).unwrap();
        page["news"].as_array().unwrap_or_else(|| panic!("{page}")).clone()
    }

    async fn whats(&self) -> Vec<String> {
        self.news(&self.ben_token).await.iter().map(|news| news["what"].as_str().unwrap().to_owned()).collect()
    }

    async fn answer(&self, answer: Value) {
        let line: Uuid = sqlx::query_scalar("SELECT id FROM managed_tins").fetch_one(&self.db).await.unwrap();
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/tax-profiles/{}/firm-questions/{line}/answer", self.ana_row))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.ana_token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(answer.to_string().into())
            .unwrap();
        let response = self.site.send(request).await;
        assert_eq!(response.status().as_u16(), 200, "{}", text(response).await);
    }
}

/// Before the TIN is active its owner is told nothing. Then both are told once,
/// again a week before the answer is due, and the firm when it is late.
#[sqlx::test(migrations = "./migrations")]
async fn both_are_told_until_the_owner_answers(db: PgPool) {
    let world = World::new(db).await;
    assert!(world.mailed(ANA).await.is_empty());
    assert!(world.mailed(BEN).await.is_empty());

    world.approve().await;
    let asked = "A firm has your TIN as its client: please decide";
    let claimed = "The owner of a client's TIN is now on Buwiz";
    for _ in 0..2 {
        assert_eq!(world.mailed(ANA).await, [asked]);
        assert_eq!(world.mailed(BEN).await, [claimed]);
    }
    let to_ana = world.text(asked);
    assert!(to_ana.contains("BEN AND CO") && to_ana.contains("***-***-201"), "{to_ana}");
    assert!(!to_ana.contains("Typed by Ben") && !to_ana.contains(ROOT) && !to_ana.contains(BEN), "{to_ana}");
    let to_ben = world.text(claimed);
    assert!(to_ben.contains("Typed by Ben") && !to_ben.contains(ANA) && !to_ben.contains(ROOT), "{to_ben}");
    let news = world.news(&world.ben_token).await;
    assert_eq!(
        (news.len(), &news[0]["what"], &news[0]["tax_profile_id"]),
        (1, &json!("claimed"), &json!(world.client))
    );
    assert!(news[0]["until"].is_i64());
    assert!(world.news(&world.ana_token).await.is_empty(), "the owner's notes are mails alone");

    world.exec("UPDATE managed_tins SET answer_due_at = now() + interval '5 days'").await;
    assert_eq!(world.mailed(ANA).await, [asked, "Your answer about a firm is due"]);
    assert_eq!(world.mailed(BEN).await, [claimed, "A client's owner has not answered yet"]);
    world.exec("UPDATE managed_tins SET answer_due_at = now() - interval '1 day'").await;
    assert_eq!(world.mailed(BEN).await.last().unwrap(), "Filing for a client waits for its owner");
    assert_eq!(world.whats().await, ["claimed", "answer_late"]);
}

/// The firm reads what was chosen, and of a firm that was never hired only that
/// it ended and that its sending is paused.
#[sqlx::test(migrations = "./migrations")]
async fn the_firm_is_told_the_answer(db: PgPool) {
    let world = World::new(db).await;
    world.approve().await;
    world.answer(json!({ "answer": "not_hired" })).await;
    // The answer started a round of its own, which may still have one of them in hand.
    let mut mails = world.mailed(BEN).await;
    for _ in 0..200 {
        if mails.len() > 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        mails = world.mailed(BEN).await;
    }
    assert!(mails.contains(&"Your firm no longer files for a client".to_owned()), "{mails:?}");
    assert!(mails.contains(&"Sending for clients and shared TINs is paused".to_owned()), "{mails:?}");
    let told = world.site.state.mailer.notices();
    assert!(told.iter().filter(|mail| mail.to == BEN).all(|mail| !mail.text.contains("hired")));
    let mut whats = world.whats().await;
    whats.sort();
    assert_eq!(whats, ["ended", "frozen"]);
    assert_eq!(world.mailed(BEN).await.len(), 2, "each once");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_paper_is_asked_for_before_it_is_late(db: PgPool) {
    let world = World::new(db).await;
    world.exec("UPDATE managed_tins SET cor_due_at = now() + interval '6 days'").await;
    assert_eq!(world.mailed(BEN).await, ["A client's certificate is due"]);
    assert!(world.whats().await.is_empty());
    world.exec("UPDATE managed_tins SET cor_due_at = now() - interval '1 day'").await;
    assert_eq!(world.mailed(BEN).await.last().unwrap(), "Filing for a client waits for its certificate");
    assert_eq!(world.whats().await, ["cor_late"]);
}

/// Nothing is told while the switch is off, nor to a banned account.
#[sqlx::test(migrations = "./migrations")]
async fn nothing_is_told_while_it_is_off(db: PgPool) {
    let world = World::new(db).await;
    world.approve().await;
    let off = Site::with_config(world.db.clone(), |config| config.managed_tins = ManagedTins::Off);
    client_notes::round(&off.state).await;
    assert!(off.state.mailer.notices().is_empty());
    let notes: i64 = sqlx::query_scalar("SELECT count(*) FROM client_notes").fetch_one(&world.db).await.unwrap();
    assert_eq!(notes, 0);

    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse' WHERE id = $1")
        .bind(world.ben)
        .execute(&world.db)
        .await
        .unwrap();
    assert!(world.mailed(BEN).await.is_empty());
    assert_eq!(world.mailed(ANA).await.len(), 1);
}

/// A mail that failed waits an hour, and is passed over once it no longer holds. A
/// TIN that is active again asks again.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_mail_is_tried_later_while_it_holds(db: PgPool) {
    let world = World::new(db).await;
    world.approve().await;
    let mailer = &world.site.state.mailer;
    mailer.fail_notices(true);
    assert!(world.mailed(ANA).await.is_empty());
    mailer.fail_notices(false);
    assert!(world.mailed(ANA).await.is_empty(), "not at once");
    world.exec("UPDATE client_notes SET try_at = now() WHERE what = 'firm_asks'").await;
    assert_eq!(world.mailed(ANA).await.len(), 1);

    // The TIN is not active any more before the firm's mail went.
    world
        .exec("UPDATE tin_claims SET status = 'revoked' WHERE registered_name NOT IN ('BEN AND CO', 'Typed by Ben')")
        .await;
    world.exec("UPDATE client_notes SET try_at = now()").await;
    assert!(world.mailed(BEN).await.is_empty());
    world
        .exec(
            "UPDATE tin_claims SET status = 'approved', decided_at = now() + interval '1 second'
             WHERE status = 'revoked'",
        )
        .await;
    assert_eq!(world.mailed(ANA).await.len(), 2);
    assert_eq!(world.mailed(BEN).await.len(), 1);
}

/// The TINs a firm looked up go after 31 days.
#[sqlx::test(migrations = "./migrations")]
async fn old_looks_are_deleted(db: PgPool) {
    let world = World::new(db).await;
    for age in [0, 31, 32] {
        sqlx::query(
            "INSERT INTO client_looks (account_id, day, tin_root, branch_code, owned)
             VALUES ($1, current_date - $2::int, '000444301', '00000', false)",
        )
        .bind(world.ben)
        .bind(age)
        .execute(&world.db)
        .await
        .unwrap();
    }
    client_notes::upkeep(&world.site.state).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM client_looks").fetch_one(&world.db).await.unwrap();
    assert_eq!(left, 2);
}

/// "Stopped" is not mailed any more once the firm was lifted, nor a note of days ago.
#[sqlx::test(migrations = "./migrations")]
async fn a_late_mail_that_is_no_longer_true_is_not_sent(db: PgPool) {
    let world = World::new(db).await;
    world.exec("DELETE FROM client_notes").await;
    sqlx::query(
        "INSERT INTO client_notes (account_id, what, about, at)
         VALUES ($1, 'frozen', gen_random_uuid(), now()), ($1, 'lifted', gen_random_uuid(), now()),
                ($1, 'lifted', gen_random_uuid(), now() - interval '4 days')",
    )
    .bind(world.ben)
    .execute(&world.db)
    .await
    .unwrap();
    assert_eq!(world.mailed(BEN).await, ["Sending for clients and shared TINs goes on"]);
}

/// Notes that failed before wait behind those never tried.
#[sqlx::test(migrations = "./migrations")]
async fn a_note_never_tried_goes_first(db: PgPool) {
    let world = World::new(db).await;
    world.exec("DELETE FROM client_notes").await;
    sqlx::query(
        "INSERT INTO client_notes (account_id, what, about, at, tries)
         VALUES ($1, 'allowed_all', gen_random_uuid(), now() - interval '1 day', 1),
                ($1, 'ended', gen_random_uuid(), now(), 0)",
    )
    .bind(world.ben)
    .execute(&world.db)
    .await
    .unwrap();
    let mailed = world.mailed(BEN).await;
    assert_eq!(mailed.len(), 2);
    let first: String = sqlx::query_scalar("SELECT what FROM client_notes ORDER BY mailed_at LIMIT 1")
        .fetch_one(&world.db)
        .await
        .unwrap();
    assert_eq!(first, "ended");
}
