//! What staff see and decide about a firm that files for clients: the look that
//! opens it for more, and the stop that holds everything but its own TINs. Each
//! test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::ManagedTins;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const FIRM_ROOT: &str = "000444202";
const SHARED: &str = "000444203";

struct Firm {
    site: Site,
    account: Uuid,
    token: String,
    /// Support's cookie.
    staff: String,
}

impl Firm {
    async fn new(db: &PgPool) -> Self {
        let site = Site::with_config(db.clone(), |config| config.managed_tins = ManagedTins::On);
        let (_, staff) = site.staff_with_role("helper@example.test", "support").await;
        let (account, _) = site.person("ben@example.test").await;
        add_claim(db, account, FIRM_ROOT, "approved").await;
        let token = app_token(db, account).await;
        Self { site, account, token, staff }
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        let response = self.site.send(request).await;
        assert_eq!(response.status().as_u16(), 200);
        serde_json::from_str(&text(response).await).unwrap()
    }

    /// Adds the clients with these numbers and answers how many were opened.
    async fn add(&self, numbers: std::ops::Range<usize>) -> usize {
        let rows: Vec<Value> = numbers
            .map(|n| {
                json!({ "ref": format!("r{n}"), "tin": format!("000445{n:03}"), "branch": "00000",
                        "name": "Juana Santos", "taxpayer": "person" })
            })
            .collect();
        let body = json!({ "word": { "version": 1, "given": true }, "rows": rows });
        let answer = self.call("POST", "/api/clients", Some(body)).await;
        answer["rows"].as_array().unwrap().iter().filter(|row| row["state"] == "added").count()
    }

    async fn decide(&self, decision: &str) -> String {
        let path = format!("/staff/users/{}/firm", self.account);
        let response = self.site.post(&path, &self.staff, &format!("decision={decision}&reason=Looked&tab=tins")).await;
        location(&response)
    }

    /// Whether the list says that this TIN can be sent for, and the reason if not.
    async fn sends(&self, root: &str) -> (bool, Value) {
        let list = self.call("GET", "/api/tax-profiles?include=all", None).await;
        let tin = format!("{root}00000");
        let row = list["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tin"].as_str().unwrap().replace('-', "") == tin)
            .unwrap_or_else(|| panic!("{tin} in {list}"))
            .clone();
        (row["can_send"].as_bool().unwrap(), row["message"].clone())
    }

    async fn page(&self) -> String {
        text(self.site.get(&format!("/staff/users/{}?tab=tins", self.account), &self.staff).await).await
    }

    async fn overview(&self) -> String {
        text(self.site.get("/staff", &self.staff).await).await
    }

    fn look_mails(&self) -> usize {
        self.site
            .state
            .mailer
            .notices()
            .iter()
            .filter(|mail| mail.to == STAFF && mail.subject == "A firm waits for a look")
            .count()
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn one_look_opens_a_firm_for_more(db: PgPool) {
    let firm = Firm::new(&db).await;
    assert_eq!(firm.add(0..20).await, 20);
    assert!(!firm.overview().await.contains("Firms to look at"));
    assert_eq!(firm.add(20..21).await, 0);
    let overview = firm.overview().await;
    assert!(overview.contains("Firms to look at") && overview.contains("1 client waits"), "{overview}");
    for _ in 0..200 {
        if firm.look_mails() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(firm.add(21..23).await, 0);
    let page = firm.page().await;
    assert!(page.contains("23 (3 waiting for a look)") && page.contains("0 kept, 0 late"), "{page}");

    // Not now: off the list, and nothing else changes.
    let done = format!("/staff/users/{}?tab=tins&notice=firm_refused", firm.account);
    assert_eq!(firm.decide("refuse").await, done);
    assert!(!firm.overview().await.contains("Firms to look at"));
    assert!(firm.sends("000445019").await.0);
    assert!(!firm.sends("000445020").await.0);

    firm.decide("open").await;
    firm.decide("open").await;
    assert!(firm.sends("000445022").await.0);
    assert_eq!(firm.add(23..25).await, 2);
    assert_eq!(firm.look_mails(), 1, "one mail, for the first that waited");
    let lines: Vec<(String, String)> =
        sqlx::query_as("SELECT action, reason FROM account_audit WHERE account_id = $1 ORDER BY created_at")
            .bind(firm.account)
            .fetch_all(&db)
            .await
            .unwrap();
    let actions: Vec<&str> = lines.iter().map(|(action, _)| action.as_str()).collect();
    assert_eq!(actions, ["firm_refused", "firm_opened"], "a second press writes nothing");
    assert!(lines.iter().all(|(_, reason)| reason == "Looked"));
}

/// Stopped, the firm sends for nobody else, shared TINs too; its own go on.
#[sqlx::test(migrations = "./migrations")]
async fn a_stopped_firm_sends_for_its_own_tins_only(db: PgPool) {
    let firm = Firm::new(&db).await;
    firm.add(0..1).await;
    let (ana, _) = firm.site.person("ana@example.test").await;
    let owner = add_claim(&db, ana, SHARED, "approved").await;
    let row = add_claim(&db, firm.account, SHARED, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner)
        .bind(row)
        .execute(&db)
        .await
        .unwrap();
    let device = TestDevice::new(&db, firm.account).await;
    let ticket = async || {
        let body = json!({
            "tin": format!("{SHARED}00000"), "form": "2550Qv2024", "period": "122026Q1",
            "payload_sha256": "ab".repeat(32), "email": "ben@example.test",
            "idempotency_key": Uuid::new_v4().to_string(),
        });
        let response = device.post(&firm.site, "/api/tickets", &body).await;
        let status = response.status().as_u16();
        (status, serde_json::from_str::<Value>(&text(response).await).unwrap())
    };
    let (status, given) = ticket().await;
    assert_eq!(status, 201, "{given}");

    firm.decide("freeze").await;
    let paused = json!("Sending for clients and for TINs shared with you is paused. Write to support@buwiz.com.");
    assert_eq!(firm.sends("000445000").await, (false, paused.clone()));
    assert_eq!(firm.sends(SHARED).await, (false, paused));
    assert!(firm.sends(FIRM_ROOT).await.0);
    let (status, refused) = ticket().await;
    assert_eq!((status, &refused["reason"]), (403, &json!("frozen")), "{refused}");
    let sealed = json!({ "ticket": given["ticket"], "envelope": { "kid": "k", "enc": "e", "ct": "c" } });
    assert_eq!(device.post(&firm.site, "/api/v2/submissions", &sealed).await.status().as_u16(), 403);
    assert!(firm.page().await.contains("Sending stopped"));

    firm.decide("lift").await;
    assert!(firm.sends("000445000").await.0);
    assert!(firm.sends(SHARED).await.0);
    assert_eq!(ticket().await.0, 201);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_decision_needs_a_reason_and_is_never_about_oneself(db: PgPool) {
    let firm = Firm::new(&db).await;
    firm.add(0..1).await;
    let user = format!("/staff/users/{}", firm.account);
    let path = format!("{user}/firm");
    let none = firm.site.post(&path, &firm.staff, "decision=freeze&reason=+").await;
    assert_eq!(location(&none), format!("{user}?notice=reason_missing"));
    let odd = firm.site.post(&path, &firm.staff, "decision=close&reason=Looked").await;
    assert_eq!(odd.status().as_u16(), 400);

    sqlx::query("UPDATE accounts SET role = 'admin' WHERE id = $1").bind(firm.account).execute(&db).await.unwrap();
    let own = firm.site.person_session(firm.account).await;
    let response = firm.site.post(&path, &own, "decision=open&reason=Mine").await;
    assert_eq!(location(&response), format!("{user}?notice=own_account"));
    assert!(!text(firm.site.get(&format!("{user}?tab=tins"), &own).await).await.contains("act-firm-"));
}

/// A client whose TIN the firm proved itself waits for nothing, and a "not now" that
/// comes after the opening changes nothing.
#[sqlx::test(migrations = "./migrations")]
async fn only_what_waits_is_listed_and_an_opened_firm_stays_open(db: PgPool) {
    let firm = Firm::new(&db).await;
    firm.add(0..21).await;
    assert!(firm.overview().await.contains("Firms to look at"));
    sqlx::query("UPDATE tin_claims SET status = 'approved', decided_at = now(), verified_by = 'staff' WHERE tin_root = '000445020'")
        .execute(&db)
        .await
        .unwrap();
    assert!(!firm.overview().await.contains("Firms to look at"));
    assert!(firm.page().await.contains("20 (0 waiting for a look)"));

    firm.decide("open").await;
    assert!(firm.decide("refuse").await.ends_with("notice=firm_opened"));
    assert!(firm.page().await.contains("Open for more"));
}

/// Staff read of a return that two accounts sent as an original, one of them for its
/// client; the firms hear nothing of each other.
#[sqlx::test(migrations = "./migrations")]
async fn a_return_sent_twice_is_listed_for_staff(db: PgPool) {
    const TITLE: &str = "Returns sent twice";
    let ben = Firm::new(&db).await;
    let site = Site::with_config(db.clone(), |config| config.managed_tins = ManagedTins::On);
    let (account, _) = site.person("carla@example.test").await;
    add_claim(&db, account, "000444204", "approved").await;
    let carla = Firm { site, account, token: app_token(&db, account).await, staff: ben.staff.clone() };
    assert_eq!((ben.add(0..1).await, carla.add(0..1).await), (1, 1));
    let sent = async |firm: &Firm, form: &str, instead: Option<&str>, amended: bool, state: &str| {
        sqlx::query(
            "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, amended, state, filed_at,
                 instead, instead_year, managed_id)
             SELECT c.id, c.account_id, $2, '2026', $3, $4, now(), $5, CASE WHEN $5 IS NULL THEN NULL ELSE '2026' END, m.id
             FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id WHERE c.account_id = $1",
        )
        .bind(firm.account)
        .bind(form)
        .bind(amended)
        .bind(state)
        .bind(instead)
        .execute(&db)
        .await
        .unwrap();
    };

    // One firm's own second send, an amended return, a failed one, and a form filed for
    // each payment are none.
    sent(&ben, "1604C", None, false, "filed").await;
    sent(&ben, "1604C", None, false, "filed").await;
    sent(&carla, "1604C", None, true, "filed").await;
    sent(&carla, "1604C", None, false, "not_filed").await;
    sent(&ben, "0605", None, false, "filed").await;
    sent(&carla, "0605", None, false, "filed").await;
    assert!(!ben.overview().await.contains(TITLE));

    // The other yearly form in place of the first is one.
    sent(&ben, "1701", Some("person"), false, "confirmed").await;
    sent(&carla, "1701A", Some("person"), false, "maybe").await;
    let overview = ben.overview().await;
    assert!(overview.contains(TITLE) && !overview.contains("1604C 2026"), "{overview}");
    assert!(overview.contains("1701 2026") && overview.contains("1701A 2026"), "{overview}");
    assert!(overview.contains("ben@example.test") && overview.contains("carla@example.test"), "{overview}");
    assert!(!overview.contains("000-445-000"), "{overview}");

    // The record of a removed TIN is shown to nobody.
    let set = async |status: &str| {
        let sql = "UPDATE tin_claims SET status = $2, decided_at = now(),
                       verified_by = CASE WHEN $2 = 'removed' THEN 'staff' END
                   WHERE account_id = $1 AND tin_root = '000445000'";
        sqlx::query(sql).bind(carla.account).bind(status).execute(&db).await.unwrap();
    };
    set("rejected").await;
    assert!(ben.overview().await.contains(TITLE));
    set("removed").await;
    assert!(!ben.overview().await.contains(TITLE));
    // Added again, the TIN is a new row of the account and the record counts again.
    add_claim(&db, carla.account, "000445000", "unverified").await;
    sqlx::query("UPDATE filed_returns SET amended = NULL WHERE form_family = '1701A'").execute(&db).await.unwrap();
    let overview = ben.overview().await;
    assert!(overview.contains(TITLE) && overview.contains("1701A 2026 (maybe amended)"), "{overview}");

    sqlx::query("UPDATE filed_returns SET filed_at = now() - interval '31 days'").execute(&db).await.unwrap();
    assert!(!ben.overview().await.contains(TITLE));
}

/// The stop is on a row of the account, so the account stays while it lasts.
#[sqlx::test(migrations = "./migrations")]
async fn a_stopped_firm_can_not_delete_its_account(db: PgPool) {
    let firm = Firm::new(&db).await;
    firm.add(0..1).await;
    firm.decide("freeze").await;
    let own = firm.site.person_session(firm.account).await;
    let ask = async || location(&firm.site.post("/delete/code", &own, "").await);
    assert_eq!(ask().await, "/delete?notice=delete_firm_frozen");
    firm.decide("lift").await;
    assert_ne!(ask().await, "/delete?notice=delete_firm_frozen");
}

/// An Admin does it for the person who asked, only while the firm is stopped, with its
/// own address, and not while a return is being sent.
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_deletes_a_stopped_firms_account(db: PgPool) {
    let firm = Firm::new(&db).await;
    firm.add(0..2).await;
    let (admin_id, admin) = firm.site.staff_with_role("boss@example.test", "admin").await;
    let user = format!("/staff/users/{}", firm.account);
    let delete = async |form: &str| {
        location(&firm.site.post(&format!("{user}/firm/delete"), &admin, &format!("tab=tins&{form}")).await)
    };
    let own = "email=Ben%40example.test&reason=Asked";
    assert_eq!(delete(own).await, format!("{user}?tab=tins&notice=delete_not_stopped"));
    let shown = async |cookie: &str| {
        text(firm.site.get(&format!("{user}?tab=tins"), cookie).await).await.contains("act-firm-delete")
    };
    assert!(!shown(&admin).await);
    firm.decide("freeze").await;
    assert!(shown(&admin).await && !shown(&firm.staff).await);

    assert_eq!(delete("email=ben%40example.test&reason=+").await, format!("{user}?tab=tins&notice=reason_missing"));
    let other = delete("email=carla%40example.test&reason=Asked").await;
    assert_eq!(other, format!("{user}?tab=tins&notice=delete_other_address"));
    sqlx::query("UPDATE accounts SET role = 'support' WHERE id = $1").bind(firm.account).execute(&db).await.unwrap();
    assert_eq!(delete(own).await, format!("{user}?tab=tins&notice=delete_held"));
    sqlx::query("UPDATE accounts SET role = NULL WHERE id = $1").bind(firm.account).execute(&db).await.unwrap();

    assert_eq!(delete(own).await, "/staff/users?notice=account_deleted_staff");
    assert_eq!(delete(own).await, "/staff/users?notice=account_missing");
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM accounts WHERE id = $1) + (SELECT count(*) FROM tin_claims WHERE account_id = $1)
              + (SELECT count(*) FROM managed_tins)",
    )
    .bind(firm.account)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(left, 0);
    let line: (Uuid, String, Option<String>) = sqlx::query_as(
        "SELECT actor_id, actor_email, reason FROM account_audit WHERE account_id = $1 AND action = 'deleted'",
    )
    .bind(firm.account)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(line, (admin_id, "boss@example.test".to_owned(), Some("Asked".to_owned())));
    let overview = text(firm.site.get("/staff", &admin).await).await;
    assert!(overview.contains("deleted the account of a stopped firm:"), "{overview}");
}

/// A stopped firm does not start afresh from its address once its account is deleted.
#[sqlx::test(migrations = "./migrations")]
async fn a_deleted_firm_comes_back_stopped(db: PgPool) {
    let mut firm = Firm::new(&db).await;
    firm.add(0..1).await;
    let (_, admin) = firm.site.staff_with_role("boss@example.test", "admin").await;
    let delete = async |firm: &Firm| {
        firm.decide("freeze").await;
        let path = format!("/staff/users/{}/firm/delete", firm.account);
        firm.site.post(&path, &admin, "email=ben%40example.test&reason=Asked").await;
    };
    let again = async |firm: &mut Firm| {
        let (account, _) = firm.site.person("ben@example.test").await;
        add_claim(&db, account, FIRM_ROOT, "approved").await;
        firm.token = app_token(&db, account).await;
        firm.account = account;
    };
    let kept =
        async || -> i64 { sqlx::query_scalar("SELECT count(*) FROM stopped_firms").fetch_one(&db).await.unwrap() };
    let ask = async |firm: &Firm| {
        let request = Request::builder()
            .method("POST")
            .uri("/api/clients/check")
            .header(header::AUTHORIZATION, format!("Bearer {}", firm.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "rows": [{ "ref": "a", "tin": "000445900", "branch": "00000" }] }).to_string()))
            .unwrap();
        let response = firm.site.send(request).await;
        let status = response.status().as_u16();
        let body: Value = serde_json::from_str(&text(response).await).unwrap();
        (status, body["error"]["code"].clone())
    };
    delete(&firm).await;
    assert_eq!(kept().await, 1);
    again(&mut firm).await;
    let (status, code) = ask(&firm).await;
    assert_eq!(code, "firm_frozen", "{status}");
    assert_eq!(ask(&firm).await.1, "firm_frozen");
    assert!(firm.page().await.contains("Sending stopped"));
    let why: Vec<Option<String>> =
        sqlx::query_scalar("SELECT reason FROM account_audit WHERE account_id = $1 AND action = 'firm_frozen'")
            .bind(firm.account)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        why,
        [Some("The account that this address had before was deleted while its firm was stopped.".to_owned())]
    );

    // Staff lift it: it goes on, and nothing is remembered.
    firm.decide("lift").await;
    assert_eq!((ask(&firm).await.0, kept().await), (200, 0));

    // It is forgotten after 12 months, by the read and by the upkeep.
    delete(&firm).await;
    sqlx::query("UPDATE stopped_firms SET deleted_at = now() - interval '12 months 1 day'").execute(&db).await.unwrap();
    again(&mut firm).await;
    assert_eq!((ask(&firm).await.0, kept().await), (200, 1));
    buwiz_cloud::account::firms::upkeep(&db).await.unwrap();
    assert_eq!(kept().await, 0);

    // Signing in is enough: the new account is stopped before it asks for anything, so
    // it sends for no TIN shared with it either. A second sign-in stops nothing anew.
    delete(&firm).await;
    for _ in 0..2 {
        sqlx::query("UPDATE email_codes SET created_at = now() - interval '2 hours'").execute(&db).await.unwrap();
        firm.site.post("/auth/email/start", "", "email=ben%40example.test").await;
        let (_, code) = firm.site.state.mailer.sign_in_codes().last().unwrap().clone();
        let form = format!("email=ben%40example.test&code={code}");
        assert_eq!(firm.site.post("/auth/email/verify", "", &form).await.status().as_u16(), 303);
    }
    let stops: (bool, i64) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = a.id AND f.frozen_at IS NOT NULL),
                (SELECT count(*) FROM account_audit h WHERE h.account_id = a.id AND h.action = 'firm_frozen')
         FROM accounts a WHERE a.email = 'ben@example.test'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(stops, (true, 1));

    // Its person may delete it, and the stop is still remembered.
    let new: Uuid =
        sqlx::query_scalar("SELECT id FROM accounts WHERE email = 'ben@example.test'").fetch_one(&db).await.unwrap();
    let mut connection = db.acquire().await.unwrap();
    let refused = buwiz_cloud::account::deletion::refusal(&mut connection, &[], new, "ben@example.test").await.unwrap();
    assert!(refused.is_none());
    assert_eq!(kept().await, 1);
}
