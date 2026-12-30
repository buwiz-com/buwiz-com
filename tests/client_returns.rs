//! What a firm filed for a client before the TIN's owner was on Buwiz comes to the
//! owner (docs/relay-protocol.md, sections 5.5 and 5.6): on record from the first minute,
//! held against a second filing, and the returns themselves after the owner's
//! answer. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::{FilingRecord, HandOver, ManagedTins, ReturnsOnline, SharingForms};
use buwiz_cloud::base::crypto;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444201";
const SENT: &str = "<a made-up return>";

struct Person {
    account: Uuid,
    token: String,
    device: TestDevice,
    /// Its row of the client's TIN.
    row: Uuid,
}

struct World {
    site: Site,
    db: PgPool,
    /// The owner, whose papers wait.
    ana: Person,
}

impl World {
    async fn new(db: PgPool) -> Self {
        let site = Site::with_config(db.clone(), |config| {
            config.managed_tins = ManagedTins::On;
            config.sharing_forms = SharingForms::On;
            config.filing_record = FilingRecord::Warn;
            config.returns_online = ReturnsOnline::On;
            config.hand_over = HandOver::On;
        });
        let ana = person(&site, "ana@example.test", "pending").await;
        exec(&db, "UPDATE accounts SET returns_online = true WHERE id = $1", ana.account).await;
        Self { site, db, ana }
    }

    /// A firm with the TIN as its client.
    async fn firm(&self, email: &str, own: &str) -> Person {
        let firm = person(&self.site, email, "unverified").await;
        let own = add_claim(&self.db, firm.account, own, "approved").await;
        exec(&self.db, "UPDATE tin_claims SET kind = 'business' WHERE id = $1", own).await;
        sqlx::query(
            "INSERT INTO managed_tins (claim_id, firm_claim_id, taxpayer, opened_at, cor_due_at)
             VALUES ($1, $2, 'person', now(), now() + interval '30 days')",
        )
        .bind(firm.row)
        .bind(own)
        .execute(&self.db)
        .await
        .unwrap();
        exec(&self.db, "UPDATE tin_claims SET gives_owner_to = (SELECT id FROM accounts WHERE email = 'ana@example.test') WHERE id = $1", firm.row).await;
        firm
    }

    async fn approve(&self) {
        let sql = "UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff' WHERE id = $1";
        exec(&self.db, sql, self.ana.row).await;
    }

    async fn call(&self, who: &Person, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", who.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = self.site.send(request).await;
        let status = response.status().as_u16();
        (status, serde_json::from_str(&text(response).await).unwrap_or_default())
    }

    /// The warning beside a ticket for the original return of the quarter.
    async fn ticket(&self, who: &Person) -> Value {
        let body = json!({
            "tin": format!("{ROOT}00000"), "form": "1701Qv2018", "period": "2026Q1", "amended": false,
            "payload_sha256": "ab".repeat(32), "email": "ana@example.test",
            "idempotency_key": Uuid::new_v4().to_string(),
        });
        let response = who.device.post(&self.site, "/api/tickets", &body).await;
        let status = response.status().as_u16();
        let body: Value = serde_json::from_str(&text(response).await).unwrap();
        assert_eq!(status, 201, "{body}");
        body["warning"].clone()
    }

    /// A return of the quarter that the firm sent for its client.
    async fn filed(&self, firm: &Person) -> Uuid {
        let submission: Uuid = sqlx::query_scalar(
            "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status)
             VALUES (gen_random_uuid(), $1, $2, '1701Qv2018', '2026Q1', 'made-up.xml', $3, 'failed') RETURNING id",
        )
        .bind(firm.account)
        .bind(firm.row)
        .bind(crypto::sha256(SENT.as_bytes()))
        .fetch_one(&self.db)
        .await
        .unwrap();
        sqlx::query_scalar(
            "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, amended, state, submission_id,
                 filed_at, ticket_jti, managed_id)
             SELECT $1, $2, '1701Q', '2026Q1', false, 'filed', $3, now(), gen_random_uuid(), id
             FROM managed_tins WHERE claim_id = $1 RETURNING id",
        )
        .bind(firm.row)
        .bind(firm.account)
        .bind(submission)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    /// The filings of a list, each with who sent it.
    async fn list(&self, who: &Person, path: &str) -> Vec<(Value, Value)> {
        let (status, page) = self.call(who, "GET", path, None).await;
        assert_eq!(status, 200, "{page}");
        let filings = page["filings"].as_array().unwrap();
        filings.iter().map(|filing| (filing["id"].clone(), filing["by"].clone())).collect()
    }

    /// Ana's answer about the firm of this address.
    async fn answer(&self, email: &str, answer: Value) {
        let path = format!("/api/tax-profiles/{}/firm-questions", self.ana.row);
        let (_, asked) = self.call(&self.ana, "GET", &path, None).await;
        let asked = asked["questions"].as_array().unwrap();
        let question = asked.iter().find(|question| question["email"] == email).unwrap();
        let path = format!("{path}/{}/answer", question["id"].as_str().unwrap());
        let (status, body) = self.call(&self.ana, "POST", &path, Some(answer)).await;
        assert_eq!(status, 200, "{body}");
    }

    async fn give(&self, firm: &Person, filing: Uuid) -> u16 {
        let content = json!({ "record": { "created_at": 1 }, "filed": { "submitted_at": 2, "submitted_payload": SENT },
            "form": { "name": "ANA SAMPLE" } });
        let path = format!("/api/filings/{filing}/return");
        self.call(firm, "PUT", &path, Some(json!({ "content": content }))).await.0
    }
}

async fn person(site: &Site, email: &str, status: &str) -> Person {
    let (account, _) = site.person(email).await;
    let row = add_claim(&site.db, account, ROOT, status).await;
    let token = app_token(&site.db, account).await;
    Person { account, token, device: TestDevice::new(&site.db, account).await, row }
}

async fn exec(db: &PgPool, sql: &str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(db).await.unwrap();
}

const FILINGS: &str = "/api/filings";
const TO_GIVE: &str = "/api/filings/to-hand-over";

/// The owner reads it all once the TIN is active, each firm only its own, and an
/// approval that staff take back changes nothing for the firms.
#[sqlx::test(migrations = "./migrations")]
async fn the_owner_reads_what_firms_filed_before(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", "000444202").await;
    let eve = world.firm("eve@example.test", "000444203").await;
    let bens = json!(world.filed(&ben).await);
    let eves = json!(world.filed(&eve).await);
    let (you, other) = (json!("you"), json!("another_account"));
    assert!(world.list(&world.ana, FILINGS).await.is_empty());

    world.approve().await;
    let mut all = world.list(&world.ana, FILINGS).await;
    all.sort_by_key(|(id, _)| *id != bens);
    assert_eq!(all, [(bens.clone(), other.clone()), (eves.clone(), other)]);
    for (firm, id) in [(&ben, &bens), (&eve, &eves)] {
        assert_eq!(world.list(firm, FILINGS).await, [(id.clone(), you.clone())]);
    }

    exec(&world.db, "UPDATE tin_claims SET status = 'revoked' WHERE id = $1", world.ana.row).await;
    assert!(world.list(&world.ana, FILINGS).await.is_empty());
    assert_eq!(world.list(&ben, FILINGS).await, [(bens, you)]);
}

/// Before the TIN is active no firm learns of another's filing; from then on a
/// second filing is warned of, whoever asks.
#[sqlx::test(migrations = "./migrations")]
async fn a_second_filing_is_warned_of_once_there_is_an_owner(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", "000444202").await;
    let eve = world.firm("eve@example.test", "000444203").await;
    assert_eq!(world.ticket(&ben).await, Value::Null);
    assert_eq!(world.ticket(&eve).await, Value::Null, "nothing tells of the other firm");

    world.approve().await;
    let warned = world.ticket(&world.ana).await;
    assert_eq!((&warned["code"], &warned["filing"]["by"]), (&json!("being_filed"), &json!("another_account")));
    sqlx::query("DELETE FROM filed_returns").execute(&world.db).await.unwrap();
    // The owner's own is held against the firm that still waits for its answer.
    assert_eq!(world.ticket(&world.ana).await, Value::Null);
    let warned = world.ticket(&ben).await;
    assert_eq!((&warned["code"], &warned["filing"]["by"]), (&json!("being_filed"), &json!("owner")), "{warned}");

    // And what the firm filed as for a client counts after the answer too.
    sqlx::query("DELETE FROM filed_returns").execute(&world.db).await.unwrap();
    world.filed(&ben).await;
    world.answer("ben@example.test", json!({ "answer": "manage" })).await;
    for who in [&ben, &world.ana] {
        assert_eq!(world.ticket(who).await["code"], "already_filed");
    }
}

/// The returns follow the owner's answer: with a share, whatever it covers, and
/// without one, but not from a firm that the owner never hired.
#[sqlx::test(migrations = "./migrations")]
async fn the_returns_come_after_the_answer(db: PgPool) {
    let world = World::new(db).await;
    let forms = json!({ "answer": "forms", "forms": [{ "form": "1701Q", "level": "view" }], "profile": false });
    let firms = [
        ("ben@example.test", "000444202", json!({ "answer": "manage" }), true),
        ("cora@example.test", "000444203", forms, true),
        ("dan@example.test", "000444204", json!({ "answer": "end" }), true),
        ("eve@example.test", "000444205", json!({ "answer": "not_hired" }), false),
    ];
    let mut filed = Vec::new();
    for (email, own, answer, comes) in firms {
        let firm = world.firm(email, own).await;
        let filing = world.filed(&firm).await;
        filed.push((email, firm, filing, answer, comes));
    }
    world.approve().await;
    for (email, firm, filing, answer, comes) in &filed {
        assert!(world.list(firm, TO_GIVE).await.is_empty(), "{email}: before the answer");
        assert_eq!(world.give(firm, *filing).await, 404);
        world.answer(email, answer.clone()).await;
        // The question reads the same after every answer.
        let (_, rows) = world.call(firm, "GET", "/api/tax-profiles?include=all", None).await;
        let row = rows["profiles"].as_array().unwrap().iter().find(|row| row["id"] == json!(firm.row)).unwrap();
        assert_eq!(row["gives_owner"], true, "{email}: {row}");
        assert_eq!(world.list(firm, TO_GIVE).await.len(), usize::from(*comes), "{email}");
        assert_eq!(world.give(firm, *filing).await, if *comes { 200 } else { 404 }, "{email}");
        assert!(world.list(firm, TO_GIVE).await.is_empty(), "{email}: once");
    }
    // What the owner reads of the firm that is not theirs says so.
    let (_, list) = world.call(&world.ana, "GET", FILINGS, None).await;
    let marked: Vec<&Value> =
        list["filings"].as_array().unwrap().iter().filter(|filing| filing["not_hired"] == true).collect();
    assert_eq!(marked.len(), 1, "{list}");
    assert_eq!(marked[0]["id"], json!(filed[3].2));
    let (_, kept) = world.call(&world.ana, "GET", "/api/returns", None).await;
    let kept = kept["returns"].as_array().unwrap();
    assert_eq!(kept.len(), 3);
    assert!(kept.iter().all(|kept| kept["handed_over"] == true && kept["tax_profile_id"] == json!(world.ana.row)));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_record_stays_when_the_firm_deletes_its_account(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", "000444202").await;
    let filing = json!(world.filed(&ben).await);
    world.approve().await;
    let cookie = world.site.person_session(ben.account).await;
    world.site.post("/delete/code", &cookie, "").await;
    let code = world.site.state.mailer.deletion_codes().pop().unwrap().1;
    world.site.post("/delete/confirm", &cookie, &format!("code={code}")).await;
    assert_eq!(world.list(&world.ana, FILINGS).await, [(filing, json!("another_account"))]);
}

/// The answer holds for the owner who gave it, also when that account removed the
/// TIN and has it active again.
#[sqlx::test(migrations = "./migrations")]
async fn the_answer_outlives_the_owners_row(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", "000444202").await;
    let filing = world.filed(&ben).await;
    world.approve().await;
    world.answer("ben@example.test", json!({ "answer": "end" })).await;
    // The firm still reads what it agreed to, and can take it back.
    let (_, list) = world.call(&ben, "GET", "/api/tax-profiles?include=all", None).await;
    let row = list["profiles"].as_array().unwrap().iter().find(|row| row["id"] == json!(ben.row)).unwrap();
    assert_eq!(row["gives_owner"], true, "{row}");
    exec(&world.db, "UPDATE tin_claims SET status = 'removed' WHERE id = $1", world.ana.row).await;
    assert!(world.list(&ben, TO_GIVE).await.is_empty());
    let (eve, _) = world.site.person("eve@example.test").await;
    let hers = add_claim(&world.db, eve, ROOT, "approved").await;
    exec(&world.db, "UPDATE accounts SET returns_online = true WHERE id = $1", eve).await;
    assert!(world.list(&ben, TO_GIVE).await.is_empty(), "another owner gave no answer");
    exec(&world.db, "UPDATE tin_claims SET status = 'removed' WHERE id = $1", hers).await;
    add_claim(&world.db, world.ana.account, ROOT, "approved").await;
    assert_eq!(world.list(&ben, TO_GIVE).await.len(), 1);
    assert_eq!(world.give(&ben, filing).await, 200);
}

/// What a firm filed once the TIN was its own is not the next owner's, and a
/// ticket of a firm that was stopped keeps nobody back.
#[sqlx::test(migrations = "./migrations")]
async fn only_what_was_filed_for_a_client_counts(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", "000444202").await;
    assert_eq!(world.ticket(&ben).await, Value::Null);
    sqlx::query("INSERT INTO managing_firms (account_id, frozen_at) VALUES ($1, now())")
        .bind(ben.account)
        .execute(&world.db)
        .await
        .unwrap();
    world.approve().await;
    assert_eq!(world.ticket(&world.ana).await, Value::Null);

    exec(&world.db, "UPDATE tin_claims SET status = 'revoked' WHERE id = $1", world.ana.row).await;
    let own = "UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff' WHERE id = $1";
    exec(&world.db, own, ben.row).await;
    sqlx::query("DELETE FROM filed_returns").execute(&world.db).await.unwrap();
    assert_eq!(world.ticket(&ben).await, Value::Null);
    exec(&world.db, "UPDATE tin_claims SET status = 'revoked' WHERE id = $1", ben.row).await;
    world.approve().await;
    assert!(world.list(&world.ana, FILINGS).await.is_empty());
    assert_eq!(world.ticket(&world.ana).await, Value::Null);
}
