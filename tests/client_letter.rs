//! The one mail to a client whom a firm added, and its link by which the client says
//! that the firm is not theirs (docs/relay-protocol.md, section 10). Each test gets its
//! own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::account::client_notes;
use buwiz_cloud::base::config::{ManagedTins, SharingForms};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const JUANA: &str = "juana@example.test";
const ROOT: &str = "000444300";
const SUBJECT: &str = "An accountant files your taxes with Buwiz";

struct World {
    site: Site,
    db: PgPool,
    /// Support's cookie.
    staff: String,
}

impl World {
    async fn new(db: PgPool) -> Self {
        let site = Site::with_config(db.clone(), |config| {
            config.managed_tins = ManagedTins::On;
            config.sharing_forms = SharingForms::On;
        });
        let (_, staff) = site.staff_with_role("helper@example.test", "support").await;
        Self { site, db, staff }
    }

    /// A firm with its own active business TIN: its account and its app's token.
    async fn firm(&self, email: &str, root: &str, name: &str) -> (Uuid, String) {
        let (account, _) = self.site.person(email).await;
        let row = add_claim(&self.db, account, root, "approved").await;
        sqlx::query("UPDATE tin_claims SET kind = 'business', registered_name = $2 WHERE id = $1")
            .bind(row)
            .bind(name)
            .execute(&self.db)
            .await
            .unwrap();
        (account, app_token(&self.db, account).await)
    }

    async fn call(&self, token: &str, method: &str, path: &str, body: Option<Value>) -> Value {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = self.site.send(request).await;
        assert!(response.status().is_success(), "{path}: {}", response.status());
        serde_json::from_str(&text(response).await).unwrap_or_default()
    }

    /// Adds the client with this email and answers the firm's row of it.
    async fn add(&self, token: &str, root: &str, email: &str) -> String {
        let row = json!({ "ref": Uuid::new_v4().to_string(), "tin": root, "branch": "00000", "name": "Juana Santos",
                          "taxpayer": "person", "email": email });
        let body = json!({ "word": { "version": 1, "given": true }, "rows": [row] });
        let answer = self.call(token, "POST", "/api/clients", Some(body)).await;
        answer["rows"][0]["tax_profile_id"].as_str().unwrap_or_else(|| panic!("{answer}")).to_owned()
    }

    /// The letters to this address so far, after one more round.
    async fn letters(&self, to: &str) -> Vec<String> {
        client_notes::round(&self.site.state).await;
        let mails = self.site.state.mailer.notices();
        mails.iter().filter(|mail| mail.to == to && mail.subject == SUBJECT).map(|mail| mail.text.clone()).collect()
    }

    async fn state(&self, token: &str, row: &str) -> Value {
        self.call(token, "GET", &format!("/api/tax-profiles/{row}"), None).await["profile"]["managed"]["state"].clone()
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.db).await.unwrap()
    }
}

/// The path of the letter's "Not your accountant?" link.
fn link(letter: &str) -> String {
    let at = letter.find("/not-my-accountant/").unwrap_or_else(|| panic!("{letter}"));
    letter[at..].split_whitespace().next().unwrap().to_owned()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_client_is_mailed_once_whichever_firm_adds_it(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    let (_, eva) = world.firm("eva@example.test", "000444203", "EVA AND CO").await;
    let row = world.add(&ben, ROOT, " Juana@Example.test ").await;
    let letters = world.letters(JUANA).await;
    assert_eq!(letters.len(), 1);
    let letter = &letters[0];
    assert!(letter.starts_with("BEN AND CO (ben@example.test) added your TIN ending in 300 "), "{letter}");
    assert!(letter.contains("Nothing is needed from you.") && letter.contains("/tins/new\n"), "{letter}");
    assert!(!letter.contains(ROOT) && !letter.contains("Juana Santos"), "{letter}");
    let kept = "SELECT count(*) FROM managed_tins WHERE email_ciphertext IS NOT NULL";
    assert_eq!(world.count(kept).await, 0, "the address goes with the mail");

    // Added again by the same firm, and by another one: no second mail.
    world.call(&ben, "DELETE", &format!("/api/clients/{row}"), None).await;
    world.add(&ben, ROOT, JUANA).await;
    world.add(&eva, ROOT, JUANA).await;
    assert_eq!(world.letters(JUANA).await.len(), 1);
    assert_eq!(world.count(kept).await, 0);
    // Another TIN is another mail.
    world.add(&ben, "000444301", JUANA).await;
    assert_eq!(world.letters(JUANA).await.len(), 2);
}

/// A client that waits for the look is mailed once it is open, and a mail that failed
/// is tried again later.
#[sqlx::test(migrations = "./migrations")]
async fn the_letter_waits_until_the_client_is_open(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    world.add(&ben, ROOT, JUANA).await;
    sqlx::query("UPDATE managed_tins SET opened_at = NULL").execute(&world.db).await.unwrap();
    assert!(world.letters(JUANA).await.is_empty());
    sqlx::query("UPDATE managed_tins SET opened_at = now()").execute(&world.db).await.unwrap();

    world.site.state.mailer.fail_notices(true);
    assert!(world.letters(JUANA).await.is_empty());
    world.site.state.mailer.fail_notices(false);
    assert!(world.letters(JUANA).await.is_empty(), "not at once");
    sqlx::query("UPDATE managed_tins SET letter_try_at = now()").execute(&world.db).await.unwrap();
    assert_eq!(world.letters(JUANA).await.len(), 1);
}

/// Where the one firm's mail does not go, another one's does; an address that never
/// takes a mail is deleted after the last try.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_letter_holds_no_other_firm_up(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    let (_, eva) = world.firm("eva@example.test", "000444203", "EVA AND CO").await;
    world.add(&ben, ROOT, JUANA).await;
    world.site.state.mailer.fail_notices(true);
    assert!(world.letters(JUANA).await.is_empty());
    world.site.state.mailer.fail_notices(false);
    world.add(&eva, ROOT, JUANA).await;
    let letters = world.letters(JUANA).await;
    assert!(letters.len() == 1 && letters[0].starts_with("EVA AND CO "), "{letters:?}");
    sqlx::query("UPDATE managed_tins SET letter_try_at = now()").execute(&world.db).await.unwrap();
    assert_eq!(world.letters(JUANA).await.len(), 1);
    let kept = "SELECT count(*) FROM managed_tins WHERE email_ciphertext IS NOT NULL";
    assert_eq!(world.count(kept).await, 0);

    world.add(&ben, "000444301", JUANA).await;
    world.site.state.mailer.fail_notices(true);
    for left in (0..20).rev().map(|left| i64::from(left > 0)) {
        assert_eq!(world.letters(JUANA).await.len(), 1);
        assert_eq!(world.count(kept).await, left);
        sqlx::query("UPDATE managed_tins SET letter_try_at = now()").execute(&world.db).await.unwrap();
    }
}

/// The link opens a page and changes nothing. Its button holds this one client, also
/// once the firm adds it anew, until staff lift it.
#[sqlx::test(migrations = "./migrations")]
async fn a_client_says_that_the_firm_is_not_theirs(db: PgPool) {
    let world = World::new(db).await;
    let (account, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    let row = world.add(&ben, ROOT, JUANA).await;
    let other = world.add(&ben, "000444301", "pedro@example.test").await;
    let link = link(&world.letters(JUANA).await[0]);
    let token = link.rsplit('/').next().unwrap().to_owned();

    let page = world.site.get(&link, "").await;
    assert_eq!(page.headers()["referrer-policy"], "strict-origin");
    assert_eq!(page.headers()["x-robots-tag"], "noindex");
    let page = text(page).await;
    assert!(page.contains("BEN AND CO added the TIN ending in 300 as its client in Buwiz"), "{page}");
    assert!(!page.contains(ROOT) && !page.contains("Juana Santos"));
    assert_eq!(world.state(&ben, &row).await, "ok");

    for _ in 0..2 {
        let told = world.site.post("/not-my-accountant", "", &format!("token={token}")).await;
        assert_eq!(location(&told), link);
    }
    assert!(text(world.site.get(&link, "").await).await.contains("Thank you, we have it"));
    assert_eq!(world.state(&ben, &row).await, "reported");
    assert_eq!(world.state(&ben, &other).await, "ok");
    assert_eq!(world.count("SELECT count(*) FROM account_audit WHERE action = 'client_reported'").await, 1);
    let mailed = || {
        let mails = world.site.state.mailer.notices();
        mails.iter().filter(|mail| mail.to == STAFF && mail.subject == "A client says a firm is not theirs").count()
    };
    for _ in 0..200 {
        if mailed() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(mailed(), 1);

    // Stopped and added again, the client is still held.
    world.call(&ben, "DELETE", &format!("/api/clients/{row}"), None).await;
    assert!(!text(world.site.get("/staff", &world.staff).await).await.contains("Firms to look at"));
    let row = world.add(&ben, ROOT, JUANA).await;
    assert_eq!(world.state(&ben, &row).await, "reported");

    assert!(text(world.site.get("/staff", &world.staff).await).await.contains("1 client says it is not theirs"));
    let user = format!("/staff/users/{account}?tab=tins");
    let page = text(world.site.get(&user, &world.staff).await).await;
    assert!(page.contains("Says the firm is not theirs") && page.contains("***-***-300-00000"), "{page}");
    let letter: Uuid = sqlx::query_scalar("SELECT id FROM client_letters WHERE reported_at IS NOT NULL")
        .fetch_one(&world.db)
        .await
        .unwrap();
    let path = format!("/staff/users/{account}/firm/clients/{letter}");
    let kept = world.site.post(&path, &world.staff, "decision=keep&reason=They+called&tab=tins").await;
    assert_eq!(location(&kept), format!("{user}&notice=client_kept"));
    assert_eq!(world.state(&ben, &row).await, "reported");
    assert!(!text(world.site.get("/staff", &world.staff).await).await.contains("Firms to look at"));
    let lifted = world.site.post(&path, &world.staff, "decision=lift&reason=They+called&tab=tins").await;
    assert_eq!(location(&lifted), format!("{user}&notice=client_lifted"));
    assert_eq!(world.state(&ben, &row).await, "ok");
    let page = text(world.site.get(&user, &world.staff).await).await;
    assert!(page.contains("Buwiz held the sending for the client ***-***-300-00000"), "{page}");
    assert!(text(world.site.get(&link, "").await).await.contains("can send returns for your TIN again"));
    // The link was used once and holds nothing a second time.
    world.site.post("/not-my-accountant", "", &format!("token={token}")).await;
    assert_eq!(world.state(&ben, &row).await, "ok");
}

/// The link works also while the firm does not have the client: no second mail would
/// go once it adds it anew.
#[sqlx::test(migrations = "./migrations")]
async fn a_client_says_so_while_the_firm_stopped(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    let row = world.add(&ben, ROOT, JUANA).await;
    let link = link(&world.letters(JUANA).await[0]);
    world.call(&ben, "DELETE", &format!("/api/clients/{row}"), None).await;
    let form = format!("token={}", link.rsplit('/').next().unwrap());
    world.site.post("/not-my-accountant", "", &form).await;
    let row = world.add(&ben, ROOT, JUANA).await;
    assert_eq!(world.state(&ben, &row).await, "reported");
}

/// Once the owner shares the TIN with the firm, the old mail's link says that it holds
/// nothing.
#[sqlx::test(migrations = "./migrations")]
async fn the_link_holds_no_share(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    let row = world.add(&ben, ROOT, JUANA).await;
    let link = link(&world.letters(JUANA).await[0]);
    let (juana, _) = world.site.person("owner@example.test").await;
    let owner = add_claim(&world.db, juana, ROOT, "approved").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2::uuid, 'file')")
        .bind(owner)
        .bind(Uuid::parse_str(&row).unwrap())
        .execute(&world.db)
        .await
        .unwrap();
    assert!(text(world.site.get(&link, "").await).await.contains("This link stops nothing now"));
    let form = format!("token={}", link.rsplit('/').next().unwrap());
    world.site.post("/not-my-accountant", "", &form).await;
    let reported = "SELECT count(*) FROM client_letters WHERE reported_at IS NOT NULL";
    assert_eq!(world.count(reported).await, 0);

    // Not once the owner's TIN is not active any more: the share sends nothing then.
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1")
        .bind(owner)
        .execute(&world.db)
        .await
        .unwrap();
    world.site.post("/not-my-accountant", "", &form).await;
    assert_eq!(world.count(reported).await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_wrong_link_says_nothing(db: PgPool) {
    let world = World::new(db).await;
    for link in ["/not-my-accountant/x".to_owned(), format!("/not-my-accountant/bzl_{}", "a".repeat(43))] {
        assert!(text(world.site.get(&link, "").await).await.contains("This link no longer works"), "{link}");
    }
    let told = world.site.post("/not-my-accountant", "", "token=//evil.example").await;
    assert_eq!(location(&told), "/not-my-accountant/gone");
}

/// An address that no mail can go to is not kept: the TIN has an owner, or the client
/// waited for 90 days.
#[sqlx::test(migrations = "./migrations")]
async fn an_address_without_a_mail_is_deleted(db: PgPool) {
    let world = World::new(db).await;
    let (_, ben) = world.firm("ben@example.test", "000444202", "BEN AND CO").await;
    for root in [ROOT, "000444301", "000444302"] {
        world.add(&ben, root, JUANA).await;
    }
    sqlx::query("UPDATE managed_tins SET opened_at = NULL").execute(&world.db).await.unwrap();
    let (juana, _) = world.site.person("owner@example.test").await;
    add_claim(&world.db, juana, ROOT, "approved").await;
    sqlx::query(
        "UPDATE managed_tins SET started_at = now() - interval '91 days'
         WHERE claim_id = (SELECT id FROM tin_claims WHERE tin_root = '000444301')",
    )
    .execute(&world.db)
    .await
    .unwrap();
    client_notes::upkeep(&world.site.state).await.unwrap();
    assert_eq!(world.count("SELECT count(*) FROM managed_tins WHERE email_ciphertext IS NOT NULL").await, 1);
    assert!(world.letters(JUANA).await.is_empty());
}
