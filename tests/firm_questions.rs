//! The owner of a TIN answers for each firm that files for it as for a client
//! (docs/relay-protocol.md, section 10): when the question is there, what each answer
//! does, and that nobody learns of the firm before the TIN is active. Each test
//! gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::{ManagedTins, SharingForms};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444201";
const FIRM_ROOT: &str = "000444202";

struct Firm {
    account: Uuid,
    token: String,
    /// Its row of the client's TIN.
    client: Uuid,
}

struct World {
    site: Site,
    db: PgPool,
    ana: Uuid,
    ana_token: String,
    /// Ana's row of the TIN, its papers waiting.
    row: Uuid,
}

impl World {
    async fn new(db: PgPool) -> Self {
        Self::with(db, SharingForms::On).await
    }

    async fn with(db: PgPool, sharing: SharingForms) -> Self {
        let site = Site::with_config(db.clone(), |config| {
            config.managed_tins = ManagedTins::On;
            config.sharing_forms = sharing;
        });
        let (ana, _) = site.person("ana@example.test").await;
        let row = add_claim(&db, ana, ROOT, "pending").await;
        let ana_token = app_token(&db, ana).await;
        Self { site, db, ana, ana_token, row }
    }

    /// A firm that filed 1601C twice and 2550Q once for the TIN.
    async fn firm(&self, email: &str, own: &'static str) -> Firm {
        let (account, _) = self.site.person(email).await;
        let own = add_claim(&self.db, account, own, "approved").await;
        let client = add_claim(&self.db, account, ROOT, "unverified").await;
        sqlx::query("UPDATE tin_claims SET kind = 'business' WHERE id = $1").bind(own).execute(&self.db).await.unwrap();
        sqlx::query(
            "INSERT INTO managed_tins (claim_id, firm_claim_id, taxpayer, opened_at, cor_due_at)
             VALUES ($1, $2, 'person', now(), now() + interval '30 days')",
        )
        .bind(client)
        .bind(own)
        .execute(&self.db)
        .await
        .unwrap();
        for (form, period, state) in [
            ("1601C", "012026", "confirmed"),
            ("1601C", "022026", "filed"),
            ("2550Q", "122026Q1", "filed"),
            ("1701Q", "122026Q1", "not_filed"),
        ] {
            sqlx::query(
                "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, state, filed_at, managed_id)
                 SELECT $1, $2, $3, $4, $5, now(), id FROM managed_tins WHERE claim_id = $1",
            )
            .bind(client)
            .bind(account)
            .bind(form)
            .bind(period)
            .bind(state)
            .execute(&self.db)
            .await
            .unwrap();
        }
        Firm { account, token: app_token(&self.db, account).await, client }
    }

    async fn approve(&self) {
        self.exec("UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff' WHERE id = $1")
            .await;
    }

    /// Runs `sql` on Ana's row.
    async fn exec(&self, sql: &str) {
        sqlx::query(sql).bind(self.row).execute(&self.db).await.unwrap();
    }

    async fn call(&self, token: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = self.site.send(request).await;
        let status = response.status().as_u16();
        (status, serde_json::from_str(&text(response).await).unwrap_or_default())
    }

    async fn listed(&self, token: &str, row: Uuid) -> Value {
        let (_, list) = self.call(token, "GET", "/api/tax-profiles?include=all", None).await;
        list["profiles"].as_array().unwrap().iter().find(|profile| profile["id"] == json!(row)).unwrap().clone()
    }

    async fn questions(&self) -> Vec<Value> {
        let path = format!("/api/tax-profiles/{}/firm-questions", self.row);
        let (status, body) = self.call(&self.ana_token, "GET", &path, None).await;
        assert_eq!(status, 200, "{body}");
        body["questions"].as_array().unwrap().clone()
    }

    async fn answer(&self, question: &Value, answer: Value) -> (u16, Value) {
        let id = question["id"].as_str().unwrap();
        let path = format!("/api/tax-profiles/{}/firm-questions/{id}/answer", self.row);
        self.call(&self.ana_token, "POST", &path, Some(answer)).await
    }
}

/// Until the TIN is active nothing that its future owner reads says that a firm
/// files for it, to the byte.
#[sqlx::test(migrations = "./migrations")]
async fn nothing_shows_before_the_tin_is_active(db: PgPool) {
    let world = World::new(db).await;
    let before = world.listed(&world.ana_token, world.row).await.to_string();
    let firm = world.firm("ben@example.test", FIRM_ROOT).await;
    assert_eq!(world.listed(&world.ana_token, world.row).await.to_string(), before);
    assert!(world.questions().await.is_empty());
    let line: Uuid = sqlx::query_scalar("SELECT id FROM managed_tins").fetch_one(&world.db).await.unwrap();
    assert_eq!(world.answer(&json!({ "id": line }), json!({ "answer": "end" })).await.0, 404);

    world.approve().await;
    assert_eq!(world.listed(&world.ana_token, world.row).await["firm_questions"], 1);
    let row = world.listed(&firm.token, firm.client).await;
    assert_eq!((&row["managed"]["state"], &row["can_send"]), (&json!("owner_asked"), &json!(true)));

    // Staff take the approval back: the firm goes on as before.
    world.exec("UPDATE tin_claims SET status = 'revoked', decided_at = now() WHERE id = $1").await;
    assert!(world.questions().await.is_empty());
    let row = world.listed(&firm.token, firm.client).await;
    assert_eq!((&row["managed"]["state"], &row["can_send"]), (&json!("ok"), &json!(true)));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_firm_goes_on_with_everything(db: PgPool) {
    let world = World::new(db).await;
    let firm = world.firm("ben@example.test", FIRM_ROOT).await;
    sqlx::query("UPDATE accounts SET firm_name = 'Ben and Co' WHERE id = $1")
        .bind(firm.account)
        .execute(&world.db)
        .await
        .unwrap();
    world.approve().await;
    let questions = world.questions().await;
    let question = &questions[0];
    assert_eq!((questions.len(), &question["firm_name"]), (1, &json!("Ben and Co")));
    assert_eq!(question["email"], "ben@example.test");
    assert!(question["registered_name"].is_string());
    assert_eq!(question["filed"], json!([{ "form": "1601C", "count": 2 }, { "form": "2550Q", "count": 1 }]));
    let days = (question["answer_due_at"].as_i64().unwrap() - question["since"].as_i64().unwrap()) / 86_400;
    assert!((29..=30).contains(&days), "{question}");

    let (status, body) = world.answer(question, json!({ "answer": "manage" })).await;
    assert_eq!((status, &body["grant"]["access"]["kind"]), (200, &json!("managed")), "{body}");
    let row = world.listed(&firm.token, firm.client).await;
    assert_eq!((&row["shared"]["access"]["kind"], &row["can_send"]), (&json!("managed"), &json!(true)));
    assert!(row.get("managed").is_none());
    assert!(world.listed(&world.ana_token, world.row).await.get("firm_questions").is_none());
    assert!(world.questions().await.is_empty());

    let (status, again) = world.answer(question, json!({ "answer": "not_hired" })).await;
    assert_eq!(
        (status, &again["error"]["code"], &again["answer"]),
        (409, &json!("already_answered"), &json!("manage"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_chooses_form_by_form(db: PgPool) {
    let world = World::new(db).await;
    let firm = world.firm("ben@example.test", FIRM_ROOT).await;
    world.approve().await;
    let path = format!("/api/tax-profiles/{}/forms", world.row);
    let forms = json!({ "version": 0, "years": [{ "year": 2026, "forms": ["1701Q"] }] });
    let (status, body) = world.call(&world.ana_token, "PUT", &path, Some(forms)).await;
    assert_eq!(status, 200, "{body}");
    let question = &world.questions().await[0];
    let choose =
        |form: &str| json!({ "answer": "forms", "forms": [{ "form": form, "level": "file" }], "profile": false });
    let (status, body) = world.answer(question, choose("2551Q")).await;
    assert_eq!((status, &body["error"]["code"]), (400, &json!("form_not_in_profile")), "{body}");
    for wrong in
        [json!({ "answer": "forms" }), json!({ "answer": "forms", "managed": true }), json!({ "answer": "yes" })]
    {
        assert_eq!(world.answer(question, wrong).await.0, 400);
    }
    // Not in the profile, but the firm filed it.
    let (status, body) = world.answer(question, choose("1601C")).await;
    assert_eq!((status, &body["grant"]["access"]["forms"][0]["form"]), (200, &json!("1601C")), "{body}");
    let ended: String = sqlx::query_scalar("SELECT ended_as FROM managed_tins").fetch_one(&world.db).await.unwrap();
    assert_eq!(ended, "forms");
    assert_eq!(world.listed(&firm.token, firm.client).await["shared"]["access"]["kind"], "forms");
}

/// Each firm is a question of its own, and ending one leaves the other. A firm
/// that is not theirs is stopped for everybody until staff looked.
#[sqlx::test(migrations = "./migrations")]
async fn one_is_ended_and_one_was_never_hired(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", FIRM_ROOT).await;
    let eve = world.firm("eve@example.test", "000444203").await;
    world.approve().await;
    let questions = world.questions().await;
    assert_eq!(world.listed(&world.ana_token, world.row).await["firm_questions"], 2);
    let of = |email: &str| questions.iter().find(|question| question["email"] == email).unwrap();

    // Nobody else answers for the owner.
    let path = format!(
        "/api/tax-profiles/{}/firm-questions/{}/answer",
        world.row,
        of("ben@example.test")["id"].as_str().unwrap()
    );
    assert_eq!(world.call(&ben.token, "POST", &path, Some(json!({ "answer": "manage" }))).await.0, 404);

    assert_eq!(world.answer(of("ben@example.test"), json!({ "answer": "end" })).await, (200, json!({ "grant": null })));
    assert_eq!(world.listed(&ben.token, ben.client).await["can_send"], false);
    assert_eq!(world.questions().await.len(), 1);
    let frozen = "SELECT account_id FROM managing_firms WHERE frozen_at IS NOT NULL";
    assert!(sqlx::query_scalar::<_, Uuid>(frozen).fetch_all(&world.db).await.unwrap().is_empty());

    assert_eq!(world.answer(of("eve@example.test"), json!({ "answer": "not_hired" })).await.0, 200);
    assert_eq!(sqlx::query_scalar::<_, Uuid>(frozen).fetch_all(&world.db).await.unwrap(), [eve.account]);
    let actor: Uuid = sqlx::query_scalar("SELECT actor_id FROM account_audit WHERE action = 'firm_frozen'")
        .fetch_one(&world.db)
        .await
        .unwrap();
    assert_eq!(actor, eve.account, "the line does not say whose TIN it was");
    let mut mailed = false;
    for _ in 0..200 {
        mailed = world
            .site
            .state
            .mailer
            .notices()
            .iter()
            .any(|mail| mail.to == STAFF && mail.text.contains(&eve.account.to_string()));
        if mailed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(mailed);
    // Neither answer keeps the owner from deleting the account.
    let answers: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM grant_audit WHERE owner_account_id = $1 ORDER BY detail")
            .bind(world.ana)
            .fetch_all(&world.db)
            .await
            .unwrap();
    assert_eq!(answers, ["ended", "not_hired"]);
}

/// What a firm asked for beside the question is answered with it, so nothing is
/// left to allow later.
#[sqlx::test(migrations = "./migrations")]
async fn an_answer_settles_what_the_firm_asked_for(db: PgPool) {
    let world = World::new(db).await;
    let ben = world.firm("ben@example.test", FIRM_ROOT).await;
    let eve = world.firm("eve@example.test", "000444203").await;
    world.approve().await;
    for firm in [&ben, &eve] {
        let path = format!("/api/tax-profiles/{}/access-request", firm.client);
        let (status, body) = world.call(&firm.token, "POST", &path, None).await;
        assert_eq!(status, 201, "{body}");
    }
    let questions = world.questions().await;
    let of = |email: &str| questions.iter().find(|question| question["email"] == email).unwrap();
    assert_eq!(world.answer(of("ben@example.test"), json!({ "answer": "manage" })).await.0, 200);
    assert_eq!(world.answer(of("eve@example.test"), json!({ "answer": "not_hired" })).await.0, 200);
    let asks: Vec<(Uuid, String, bool)> =
        sqlx::query_as("SELECT claim_id, state, grant_id IS NOT NULL FROM claim_access_requests ORDER BY state DESC")
            .fetch_all(&world.db)
            .await
            .unwrap();
    assert_eq!(asks, [(ben.client, "file".to_owned(), true), (eve.client, "declined".to_owned(), false)]);
}

/// An owner who is not offered sharing by form ends it, and shares nothing here.
#[sqlx::test(migrations = "./migrations")]
async fn without_sharing_by_form_the_owner_only_ends_it(db: PgPool) {
    let world = World::with(db, SharingForms::Off).await;
    world.firm("ben@example.test", FIRM_ROOT).await;
    world.approve().await;
    let question = &world.questions().await[0];
    let forms = json!({ "answer": "forms", "forms": [{ "form": "1601C", "level": "file" }], "profile": false });
    for share in [json!({ "answer": "manage" }), forms] {
        let (status, body) = world.answer(question, share).await;
        assert_eq!((status, &body["error"]["code"]), (403, &json!("sharing_forms_off")), "{body}");
    }
    assert_eq!(world.answer(question, json!({ "answer": "end" })).await.0, 200);
}

/// The same answers on My TINs, for an owner without the app.
#[sqlx::test(migrations = "./migrations")]
async fn an_owner_answers_on_my_tins(db: PgPool) {
    let world = World::new(db).await;
    let cookie = world.site.person_session(world.ana).await;
    let page = async || text(world.site.get("/tins", &cookie).await).await;
    let ben = world.firm("ben@example.test", FIRM_ROOT).await;
    let eva = world.firm("eva@example.test", "000444203").await;
    let dan = world.firm("dan@example.test", "000444204").await;
    assert!(!page().await.contains("A firm files for you"), "nothing before the TIN is active");
    world.approve().await;
    let shown = page().await;
    assert!(shown.contains("A firm files for you") && shown.contains("Filed: 1601C (2), 2550Q (1)"), "{shown}");
    assert!(shown.contains("It can send for you until ") && shown.contains("name=\"form_1701Q\""), "{shown}");
    assert!(shown.contains("ben@example.test") && shown.contains("name=\"form_1601C\""), "{shown}");

    let answer = async |firm: &Firm, form: &str| {
        let line: Uuid = sqlx::query_scalar("SELECT id FROM managed_tins WHERE claim_id = $1")
            .bind(firm.client)
            .fetch_one(&world.db)
            .await
            .unwrap();
        let path = format!("/tins/claims/{}/firms/{line}/answer", world.row);
        location(&world.site.post(&path, &cookie, form).await)
    };
    assert_eq!(answer(&ben, "answer=forms&form_1601C=&form_2550Q=").await, "/tins?notice=firm_nothing");
    assert_eq!(answer(&ben, "answer=maybe").await, "/tins?notice=firm_nothing");
    assert_eq!(answer(&ben, "answer=forms&form_1601C=file&form_2550Q=&profile=on").await, "/tins?notice=firm_answered");
    let access = &world.listed(&ben.token, ben.client).await["shared"]["access"];
    assert_eq!((&access["kind"], &access["profile"]), (&json!("forms"), &json!(true)), "{access}");
    assert_eq!(access["forms"], json!([{ "form": "1601C", "level": "file" }]));
    assert_eq!(answer(&ben, "answer=end").await, "/tins?notice=share_gone", "answered before");

    assert_eq!(answer(&eva, "answer=manage").await, "/tins?notice=firm_answered");
    assert_eq!(world.listed(&eva.token, eva.client).await["shared"]["access"]["kind"], "managed");
    sqlx::query("UPDATE managed_tins SET cor_due_at = now()").execute(&world.db).await.unwrap();
    assert!(page().await.contains("It can send nothing for you now."));
    assert_eq!(answer(&dan, "answer=not_hired").await, "/tins?notice=firm_not_hired");
    let frozen = "SELECT count(*) FROM managing_firms WHERE frozen_at IS NOT NULL AND account_id = $1";
    let frozen: i64 = sqlx::query_scalar(frozen).bind(dan.account).fetch_one(&world.db).await.unwrap();
    assert_eq!(frozen, 1);
    assert!(!page().await.contains("A firm files for you"));
}

/// A firm reads its clients as such on My TINs, not as TINs to verify.
#[sqlx::test(migrations = "./migrations")]
async fn a_firm_sees_its_client_on_my_tins(db: PgPool) {
    let world = World::new(db).await;
    let firm = world.firm("ben@example.test", FIRM_ROOT).await;
    let cookie = world.site.person_session(firm.account).await;
    let shown = text(world.site.get("/tins", &cookie).await).await;
    assert!(shown.contains("Your client") && shown.contains("You file for this client from the Buwiz app."), "{shown}");
    assert!(!shown.contains("Verify to send"), "{shown}");
}

/// Of two accounts of which one blocked the other, the firm asks nothing for a TIN that
/// becomes active later, and sends nothing for it.
#[sqlx::test(migrations = "./migrations")]
async fn a_blocked_firm_asks_nothing(db: PgPool) {
    let world = World::new(db).await;
    let firm = world.firm("ben@example.test", FIRM_ROOT).await;
    let other = world.firm("eva@example.test", "000444203").await;
    for (by, of) in [(world.ana, firm.account), (other.account, world.ana)] {
        sqlx::query("INSERT INTO account_blocks (account_id, blocked_id, named) VALUES ($1, $2, true)")
            .bind(by)
            .bind(of)
            .execute(&world.db)
            .await
            .unwrap();
    }
    world.approve().await;
    assert!(world.questions().await.is_empty());
    let listed = world.listed(&firm.token, firm.client).await;
    assert_eq!((&listed["can_send"], &listed["managed"]["state"]), (&json!(false), &json!("answer_late")));
    let due = listed["managed"]["answer_due_at"].as_i64().unwrap();
    assert!(due <= time::OffsetDateTime::now_utc().unix_timestamp(), "a day ahead would tell of the block");
    let line: Uuid = sqlx::query_scalar("SELECT id FROM managed_tins WHERE claim_id = $1")
        .bind(firm.client)
        .fetch_one(&world.db)
        .await
        .unwrap();
    assert_eq!(world.answer(&json!({ "id": line }), json!({ "answer": "manage" })).await.0, 404);
    sqlx::query("DELETE FROM account_blocks").execute(&world.db).await.unwrap();
    assert_eq!(world.questions().await.len(), 2);
    assert_eq!(world.listed(&firm.token, firm.client).await["can_send"], true);
}
