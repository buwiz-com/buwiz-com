//! Sharing a TIN form by form (docs/relay-protocol.md, section 10): what a
//! share allows, who is told, and what a send of a form that is not allowed
//! meets at the ticket, at the spend and at the relay. Each test gets its own
//! database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::base::config::{FilingRecord, SharingForms};
use buwiz_cloud::filing::submissions::{self, Deployment, RelayStart};
use buwiz_cloud::relay::Control;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444101";
const NOT_ALLOWED: &str = "The owner of this TIN has not allowed you to file this form.";

fn site(db: &PgPool, setting: SharingForms) -> Site {
    Site::with_config(db.clone(), |config| config.sharing_forms = setting)
}

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text(response).await).unwrap_or_default())
}

struct Shared {
    owner: Uuid,
    owner_token: String,
    owner_row: Uuid,
    firm: Uuid,
    firm_token: String,
    firm_row: Uuid,
    grant: Uuid,
}

/// Ana's active TIN, shared with ben to file, as every share starts.
async fn shared(site: &Site) -> Shared {
    let (ana, _) = site.person("ana@example.test").await;
    let owner_row = add_claim(&site.db, ana, ROOT, "approved").await;
    let (firm, _) = site.person("ben@example.test").await;
    let firm_row = add_claim(&site.db, firm, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(owner_row)
    .bind(firm_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (owner_token, firm_token) = (app_token(&site.db, ana).await, app_token(&site.db, firm).await);
    Shared { owner: ana, owner_token, owner_row, firm, firm_token, firm_row, grant }
}

/// The share allows these forms from now on, and nothing else.
async fn allow(db: &PgPool, grant: Uuid, forms: &[(&str, &str)]) {
    sqlx::query("UPDATE claim_grants SET access = 'forms', profile = false WHERE id = $1")
        .bind(grant)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM grant_forms WHERE grant_id = $1").bind(grant).execute(db).await.unwrap();
    for (form, level) in forms {
        sqlx::query("INSERT INTO grant_forms (grant_id, form_family, level) VALUES ($1, $2, $3)")
            .bind(grant)
            .bind(form)
            .bind(level)
            .execute(db)
            .await
            .unwrap();
    }
}

fn ticket(form: &str, period: &str) -> Value {
    json!({
        "tin": format!("{ROOT}00000"), "form": form, "period": period, "payload_sha256": "ab".repeat(32),
        "email": "ben@example.test", "idempotency_key": Uuid::new_v4().to_string(),
    })
}

async fn post(site: &Site, device: &TestDevice, path: &str, body: &Value) -> (u16, Value) {
    let response = device.post(site, path, body).await;
    (response.status().as_u16(), serde_json::from_str(&text(response).await).unwrap_or_default())
}

/// The refusal of a form, whole.
fn assert_not_allowed((status, body): &(u16, Value), form: &str) {
    let error = json!({ "code": "tin_view_only", "message": NOT_ALLOWED });
    assert_eq!((*status, body), (403, &json!({ "error": error, "reason": "form_not_shared", "form": form })));
}

/// The `access` both sides read of the share: the firm's row, the owner's
/// list.
async fn read(site: &Site, people: &Shared) -> (Value, Value) {
    let list = call(site, &people.firm_token, "GET", "/api/tax-profiles?include=all", None).await.1;
    let path = format!("/api/tax-profiles/{}/grants", people.owner_row);
    let grants = call(site, &people.owner_token, "GET", &path, None).await.1;
    (list["profiles"][0]["shared"]["access"].clone(), grants["grants"][0]["access"].clone())
}

#[sqlx::test(migrations = "./migrations")]
async fn only_the_forms_at_file_are_sent(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let device = TestDevice::new(&db, people.firm).await;
    let vat = ("2550Qv2024", "122026Q1");

    // As every share starts: the whole TIN.
    let whole = json!({ "kind": "legacy", "profile": true });
    assert_eq!(read(&site, &people).await, (whole.clone(), whole));
    assert_eq!(post(&site, &device, "/api/tickets", &ticket(vat.0, vat.1)).await.0, 201);

    allow(&db, people.grant, &[("1701Q", "file"), ("2550Q", "prepare")]).await;
    let forms = json!({ "kind": "forms", "profile": false, "forms": [
        { "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "prepare" } ] });
    assert_eq!(read(&site, &people).await, (forms.clone(), forms));
    let (status, given) = post(&site, &device, "/api/tickets", &ticket("1701Qv2018", "2026Q1")).await;
    assert_eq!(status, 201, "{given}");
    assert_not_allowed(&post(&site, &device, "/api/tickets", &ticket(vat.0, vat.1)).await, "2550Q");
    assert_not_allowed(&post(&site, &device, "/api/tickets", &ticket("0619E", "012026")).await, "0619E");

    // A form taken away since the ticket is not sent with it.
    allow(&db, people.grant, &[("1701Q", "view"), ("2550Q", "file")]).await;
    let sealed = json!({ "ticket": given["ticket"], "envelope": { "kid": "k", "enc": "e", "ct": "c" } });
    assert_not_allowed(&post(&site, &device, "/api/v2/submissions", &sealed).await, "1701Q");
    let unused: bool = sqlx::query_scalar("SELECT used_at IS NULL FROM tickets WHERE jti = $1::uuid")
        .bind(given["jti"].as_str())
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(unused, "the ticket is not spent on a send that never happens");

    // Managed: every form.
    sqlx::query("DELETE FROM grant_forms").execute(&db).await.unwrap();
    sqlx::query("UPDATE claim_grants SET access = 'managed', profile = true").execute(&db).await.unwrap();
    let managed = json!({ "kind": "managed", "profile": true });
    assert_eq!(read(&site, &people).await, (managed.clone(), managed));
    assert_eq!(post(&site, &device, "/api/tickets", &ticket("1701Qv2018", "2026Q2")).await.0, 201);
}

/// A form taken away while its return waits: the relay does not start, and
/// the app reads why.
#[sqlx::test(migrations = "./migrations")]
async fn a_waiting_return_of_a_form_taken_away_is_not_relayed(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    allow(&db, people.grant, &[("1701Q", "file"), ("2550Q", "file")]).await;
    let v1 = |form: &str| {
        json!({
            "filename": format!("{ROOT}00000-{form}-2026Q1#ben@example.test#.xml"),
            "xml": iaf_return("frm1701q", &format!("{ROOT}00000"), "2026"),
        })
    };
    let (status, stored) = call(&site, &people.firm_token, "POST", "/api/submissions", Some(v1("1701Qv2018"))).await;
    assert_eq!(status, 201, "{stored}");
    let waiting: Uuid = stored["id"].as_str().unwrap().parse().unwrap();

    allow(&db, people.grant, &[("2550Q", "file")]).await;
    let RelayStart::Answer(Control::Result { status, error, .. }) =
        submissions::claim_for_relay(&db, people.firm, waiting, Deployment::Lab).await.unwrap()
    else {
        panic!("a form that is not allowed must not be relayed");
    };
    assert_eq!((status.as_str(), error), ("failed", Some(format!("{NOT_ALLOWED} (tin_view_only)"))));
    let again = call(&site, &people.firm_token, "POST", "/api/submissions", Some(v1("1701Qv2018"))).await;
    assert_not_allowed(&again, "1701Q");

    allow(&db, people.grant, &[("1701Q", "file")]).await;
    let (_, stored) = call(&site, &people.firm_token, "POST", "/api/submissions", Some(v1("1701Qv2018"))).await;
    let waiting: Uuid = stored["id"].as_str().unwrap().parse().unwrap();
    let start = submissions::claim_for_relay(&db, people.firm, waiting, Deployment::Lab).await.unwrap();
    assert!(matches!(start, RelayStart::Send(_)), "a form at file is relayed");
}

/// The tax profile has its own yes, and one word cannot change a share that is
/// set form by form.
#[sqlx::test(migrations = "./migrations")]
async fn the_profile_and_the_role_of_a_share_by_form(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let details = format!("/api/tax-profiles/{}/owner-details", people.firm_row);
    let listed = async || {
        let path = "/api/tax-profiles?include=all,details";
        call(&site, &people.firm_token, "GET", path, None).await.1["profiles"][0]["owner_details"].clone()
    };
    assert_eq!(call(&site, &people.firm_token, "GET", &details, None).await.0, 200);
    assert_ne!(listed().await, Value::Null);

    allow(&db, people.grant, &[("1701Q", "file")]).await;
    let (status, body) = call(&site, &people.firm_token, "GET", &details, None).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!("profile_not_shared")), "{body}");
    assert_eq!(listed().await, Value::Null);

    let path = format!("/api/tax-profiles/{}/grants/{}", people.owner_row, people.grant);
    let role = Some(json!({ "role": "view" }));
    let (status, body) = call(&site, &people.owner_token, "PUT", &path, role.clone()).await;
    assert_eq!((status, &body["error"]["code"]), (409, &json!("share_has_forms")), "{body}");
    let (status, _) = call(&site, &people.firm_token, "PUT", &path, role).await;
    assert_eq!(status, 404, "nobody else learns of it");
    let stored: String = sqlx::query_scalar("SELECT role FROM claim_grants").fetch_one(&db).await.unwrap();
    assert_eq!(stored, "file");
}

/// `SHARING_FORMS` decides who is told, never what holds: with it off a share
/// as every one starts reads as before, and one by form still allows its
/// forms alone.
#[sqlx::test(migrations = "./migrations")]
async fn the_setting_decides_who_is_told(db: PgPool) {
    let off = site(&db, SharingForms::Off);
    let people = shared(&off).await;
    let whole = json!({ "kind": "legacy", "profile": true });
    assert_eq!(read(&off, &people).await, (Value::Null, Value::Null));
    let test = site(&db, SharingForms::Test);
    assert_eq!(read(&test, &people).await, (Value::Null, Value::Null));
    sqlx::query("UPDATE accounts SET test_account = true WHERE id = $1").bind(people.firm).execute(&db).await.unwrap();
    assert_eq!(read(&test, &people).await, (whole, Value::Null), "the account with the test label alone");

    allow(&db, people.grant, &[("1701Q", "file")]).await;
    assert_eq!(read(&off, &people).await.0["kind"], "forms");
    let device = TestDevice::new(&db, people.firm).await;
    assert_not_allowed(&post(&off, &device, "/api/tickets", &ticket("2550Qv2024", "122026Q1")).await, "2550Q");
}

/// Only what the owner of today allows counts: a share of the owner before,
/// whose row ended, opens no form.
#[sqlx::test(migrations = "./migrations")]
async fn the_share_of_an_owner_before_allows_nothing(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1")
        .bind(people.owner_row)
        .execute(&db)
        .await
        .unwrap();
    let (cara, _) = site.person("cara@example.test").await;
    let row = add_claim(&db, cara, ROOT, "approved").await;
    let grant: Uuid = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(row)
    .bind(people.firm_row)
    .fetch_one(&db)
    .await
    .unwrap();
    allow(&db, grant, &[("1701Q", "file")]).await;
    let device = TestDevice::new(&db, people.firm).await;
    assert_eq!(post(&site, &device, "/api/tickets", &ticket("1701Qv2018", "2026Q1")).await.0, 201);
    assert_not_allowed(&post(&site, &device, "/api/tickets", &ticket("2550Qv2024", "122026Q1")).await, "2550Q");
}

/// A ticket for a form taken away since no longer holds the return back for
/// the owner.
#[sqlx::test(migrations = "./migrations")]
async fn a_ticket_for_a_form_taken_away_holds_nothing(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.sharing_forms = SharingForms::On;
        config.filing_record = FilingRecord::Warn;
    });
    let people = shared(&site).await;
    allow(&db, people.grant, &[("1701Q", "file"), ("2550Q", "file")]).await;
    let firms = TestDevice::new(&db, people.firm).await;
    let owners = TestDevice::new(&db, people.owner).await;
    let warned = async || {
        let (status, given) = post(&site, &owners, "/api/tickets", &ticket("1701Qv2018", "2026Q1")).await;
        assert_eq!(status, 201, "{given}");
        sqlx::query("DELETE FROM filed_returns WHERE filer_account_id = $1")
            .bind(people.owner)
            .execute(&db)
            .await
            .unwrap();
        given["warning"]["code"].clone()
    };
    assert_eq!(post(&site, &firms, "/api/tickets", &ticket("1701Qv2018", "2026Q1")).await.0, 201);
    allow(&db, people.grant, &[("2550Q", "file")]).await;
    assert_eq!(warned().await, Value::Null);
    allow(&db, people.grant, &[("1701Q", "file")]).await;
    assert_ne!(warned().await, Value::Null, "one that may still be sent does");
}

/// My TINs says that the share is by form, and offers no word that would
/// change it.
#[sqlx::test(migrations = "./migrations")]
async fn my_tins_offers_no_role_for_a_share_by_form(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let cookie = site.person_session(people.owner).await;
    let page = async || text(site.get("/tins", &cookie).await).await;
    assert!(page().await.contains("Change to view only"));
    allow(&db, people.grant, &[("1701Q", "file")]).await;
    let by_form = page().await;
    assert!(by_form.contains("the forms you chose, see them in the app") && !by_form.contains("Change to view only"));
}
