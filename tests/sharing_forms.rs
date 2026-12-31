//! Sharing a TIN form by form (docs/relay-protocol.md, section 10): what a
//! share allows, who is told, and what a send of a form that is not allowed
//! meets at the ticket, at the spend and at the relay. Each test gets its own
//! database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use buwiz_cloud::account::profile_forms;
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

#[derive(Clone)]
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
        submissions::claim_for_relay(&db, people.firm, waiting, Deployment::Lab, Default::default()).await.unwrap()
    else {
        panic!("a form that is not allowed must not be relayed");
    };
    assert_eq!((status.as_str(), error), ("failed", Some(format!("{NOT_ALLOWED} (tin_view_only)"))));
    let again = call(&site, &people.firm_token, "POST", "/api/submissions", Some(v1("1701Qv2018"))).await;
    assert_not_allowed(&again, "1701Q");

    allow(&db, people.grant, &[("1701Q", "file")]).await;
    let (_, stored) = call(&site, &people.firm_token, "POST", "/api/submissions", Some(v1("1701Qv2018"))).await;
    let waiting: Uuid = stored["id"].as_str().unwrap().parse().unwrap();
    let start =
        submissions::claim_for_relay(&db, people.firm, waiting, Deployment::Lab, Default::default()).await.unwrap();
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
    assert!(
        by_form.contains("returns of these forms that you keep online")
            && by_form.contains("1701Q (file)")
            && !by_form.contains("Change to view only")
    );
}

/// Ana holds the TIN active, ben has it on his list: nothing is shared yet.
async fn unshared(site: &Site) -> Shared {
    let people = shared(site).await;
    sqlx::query("DELETE FROM claim_grants").execute(&site.db).await.unwrap();
    people
}

async fn ask(site: &Site, people: &Shared, body: Value) -> (u16, Value) {
    let path = format!("/api/tax-profiles/{}/access-request", people.firm_row);
    call(site, &people.firm_token, "POST", &path, Some(body)).await
}

async fn answer(site: &Site, people: &Shared, asked: &Value, body: Value) -> (u16, Value) {
    let path = format!("/api/access-requests/{}/answer", asked["request"]["id"].as_str().unwrap());
    call(site, &people.owner_token, "POST", &path, Some(body)).await
}

fn code((status, body): &(u16, Value)) -> (u16, &str) {
    (*status, body["error"]["code"].as_str().unwrap_or_default())
}

fn one(form: &str, level: &str) -> Value {
    json!([{ "form": form, "level": level }])
}

fn forms_of(forms: Value, profile: bool) -> Value {
    json!({ "kind": "forms", "profile": profile, "forms": forms })
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_asks_for_forms_and_the_owner_allows_some(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    let wanted = json!([{ "form": "2550Q", "level": "file" }, { "form": "1701Q", "level": "file" }]);
    for (body, refused) in [
        (json!({ "forms": [] }), "nothing_asked"),
        (json!({ "profile": false }), "nothing_asked"),
        (json!({ "forms": one("1701Qv2018", "file") }), "bad_form"),
        (json!({ "forms": [{ "form": "1701Q", "level": "view" }, { "form": "1701Q", "level": "file" }] }), "bad_form"),
    ] {
        assert_eq!(code(&ask(&site, &people, body.clone()).await), (400, refused), "{body}");
    }
    // Each try counts to the limit of the sign-in: this is the fifth.
    let (status, asked) = ask(&site, &people, json!({ "forms": wanted, "profile": true })).await;
    let whole = forms_of(json!([{ "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "file" }]), true);
    assert_eq!((status, &asked["request"]["asked"]), (201, &whole), "{asked}");
    let list = call(&site, &people.owner_token, "GET", "/api/access-requests", None).await.1;
    assert_eq!((&list["requests"][0]["asked"], &list["requests"][0]["more"]), (&whole, &json!(false)), "{list}");

    for (body, refused) in [
        (json!({ "answer": "allow" }), "nothing_allowed"),
        (json!({ "answer": "allow", "forms": one("0619E", "view") }), "above_what_was_asked"),
        (json!({ "answer": "allow", "managed": true }), "above_what_was_asked"),
        (json!({ "answer": "allow", "forms": one("1701Q", "own") }), "bad_level"),
    ] {
        assert_eq!(code(&answer(&site, &people, &asked, body.clone()).await), (400, refused), "{body}");
    }
    let some = json!({ "answer": "allow", "forms": one("1701Q", "prepare"), "profile": true });
    let (status, answered) = answer(&site, &people, &asked, some.clone()).await;
    let allowed = forms_of(one("1701Q", "prepare"), true);
    assert_eq!(status, 200, "{answered}");
    assert_eq!((&answered["request"]["state"], &answered["request"]["allowed"]), (&json!("view"), &allowed));
    assert_eq!(read(&site, &people).await, (allowed.clone(), allowed.clone()));
    assert_eq!(code(&answer(&site, &people, &asked, some).await), (409, "request_already_answered"));

    // The firm reads what it got.
    let list = call(&site, &people.firm_token, "GET", "/api/tax-profiles?include=all", None).await.1;
    let row = &list["profiles"][0];
    assert_eq!((&row["sharing"], &row["access_request"]["allowed"]), (&json!(2), &allowed), "{row}");
    assert_eq!((&row["shared"]["role"], &row["can_send"]), (&json!("view"), &json!(false)));
}

/// While a share by form lives an ask is for more: only what is above it, and
/// an answer adds and never lowers. What was refused waits seven days, the
/// rest does not.
#[sqlx::test(migrations = "./migrations")]
async fn asking_for_more(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let forms = json!([{ "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "file" }]);
    assert_eq!(code(&ask(&site, &people, json!({ "forms": forms })).await), (409, "share_exists"), "the whole TIN");
    allow(&db, people.grant, &[("1701Q", "file"), ("2550Q", "view")]).await;
    assert_eq!(code(&ask(&site, &people, json!({ "forms": one("2550Q", "view") })).await), (409, "already_allowed"));

    let (status, asked) = ask(&site, &people, json!({ "forms": forms, "profile": true })).await;
    assert_eq!((status, &asked["request"]["asked"]), (201, &forms_of(one("2550Q", "file"), true)), "{asked}");
    let list = call(&site, &people.owner_token, "GET", "/api/access-requests", None).await.1;
    assert_eq!(list["requests"][0]["more"], true, "{list}");
    let (status, _) = answer(&site, &people, &asked, json!({ "answer": "allow", "profile": true })).await;
    assert_eq!(status, 200);
    let now = forms_of(json!([{ "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "view" }]), true);
    assert_eq!(read(&site, &people).await.0, now, "added, nothing lowered");

    assert_eq!(code(&ask(&site, &people, json!({ "forms": one("2550Q", "file") })).await), (409, "request_too_soon"));
    let (status, asked) = ask(&site, &people, json!({ "forms": one("0619E", "view") })).await;
    assert_eq!(status, 201, "another form does not wait: {asked}");
}

/// The answers of apps that do not know forms.
#[sqlx::test(migrations = "./migrations")]
async fn one_word_answers(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    let cookie = site.person_session(people.owner).await;
    let forms = json!({ "forms": one("1701Q", "file"), "profile": true });
    let whole = json!({ "kind": "legacy", "profile": true });
    for (asked, word, role, access) in [
        (json!({}), "file", "file", whole.clone()),
        (forms.clone(), "file", "file", forms_of(one("1701Q", "file"), true)),
        (forms, "view", "view", forms_of(one("1701Q", "view"), true)),
        (json!({ "managed": true }), "view", "view", whole),
    ] {
        for web in [false, true] {
            sqlx::query("DELETE FROM claim_access_requests").execute(&db).await.unwrap();
            sqlx::query("DELETE FROM claim_grants").execute(&db).await.unwrap();
            // A new sign-in: asks are limited for each.
            let people = Shared { firm_token: app_token(&db, people.firm).await, ..people.clone() };
            let (status, made) = ask(&site, &people, asked.clone()).await;
            assert_eq!(status, 201, "{made}");
            let id = made["request"]["id"].as_str().unwrap();
            let page = format!("/tins/claims/{}/requests/{id}/answer", people.owner_row);
            if asked["managed"] == true {
                let (status, _) = answer(&site, &people, &made, json!({ "answer": "file" })).await;
                assert_eq!(status, 400, "one word never makes a share managed");
                assert!(location(&site.post(&page, &cookie, "answer=file").await).contains("share_in_app"));
            }
            if web {
                assert!(
                    location(&site.post(&page, &cookie, &format!("answer={word}")).await).contains("share_answered")
                );
            } else {
                assert_eq!(answer(&site, &people, &made, json!({ "answer": word })).await.0, 200);
            }
            assert_eq!(read(&site, &people).await, (access.clone(), access.clone()), "{asked} {word} {web}");
            let stored: String = sqlx::query_scalar("SELECT role FROM claim_grants").fetch_one(&db).await.unwrap();
            assert_eq!(stored, role);
        }
    }
}

/// The owner says all of what a share allows, and it holds at the next ticket.
#[sqlx::test(migrations = "./migrations")]
async fn the_owner_changes_what_a_share_allows(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let device = TestDevice::new(&db, people.firm).await;
    let path = format!("/api/tax-profiles/{}/grants/{}/access", people.owner_row, people.grant);
    let set = async |body: Value| call(&site, &people.owner_token, "PUT", &path, Some(body)).await;
    for body in [
        json!({ "kind": "legacy" }),
        json!({ "kind": "forms" }),
        json!({ "kind": "forms", "profile": false, "forms": [] }),
        json!({ "kind": "forms", "managed": true }),
    ] {
        assert_eq!(set(body.clone()).await.0, 400, "{body}");
    }
    for body in [forms_of(one("1701Q", "file"), false), json!({ "kind": "managed", "profile": true })] {
        let (status, answer) = set(body.clone()).await;
        assert_eq!((status, &answer["grant"]["access"]), (200, &body), "{answer}");
        assert_eq!(read(&site, &people).await.0, body);
    }
    assert_eq!(set(forms_of(one("2550Q", "file"), false)).await.0, 200);
    assert_not_allowed(&post(&site, &device, "/api/tickets", &ticket("1701Qv2018", "2026Q1")).await, "1701Q");
    assert_eq!(set(forms_of(one("2550Q", "file"), false)).await.0, 200, "again, which writes no line");
    let lines: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM grant_audit WHERE action = 'role_changed' ORDER BY created_at")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(lines, ["1701Q:file", "managed", "2550Q:file"]);
    let theirs = call(&site, &people.firm_token, "PUT", &path, Some(forms_of(one("1701Q", "file"), true))).await;
    assert_eq!(theirs.0, 404, "the owner alone");
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(set(forms_of(one("1701Q", "file"), true)).await.0, 404);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_shares_first(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    let invites = format!("/api/tax-profiles/{}/invites", people.owner_row);
    let email = "ben@example.test";
    let both = json!({ "email": email, "role": "file", "forms": one("1701Q", "file") });
    assert_eq!(call(&site, &people.owner_token, "POST", &invites, Some(both)).await.0, 400);
    let offer = json!({ "email": email, "forms": one("1701Q", "prepare"), "profile": true });
    let (status, made) = call(&site, &people.owner_token, "POST", &invites, Some(offer)).await;
    let offered = forms_of(one("1701Q", "prepare"), true);
    assert_eq!(
        (status, &made["invite"]["offered"], &made["invite"]["role"]),
        (201, &offered, &json!("view")),
        "{made}"
    );
    let (status, asked) = ask(&site, &people, json!({ "managed": true })).await;
    assert_eq!(status, 201, "{asked}");

    let mine = call(&site, &people.firm_token, "GET", "/api/invites", None).await.1;
    assert_eq!(mine["invites"][0]["offered"], offered, "{mine}");
    let accept = format!("/api/invites/{}/accept", made["invite"]["id"].as_str().unwrap());
    let (status, grant) = call(&site, &people.firm_token, "POST", &accept, None).await;
    assert_eq!((status, &grant["grant"]["access"]), (201, &offered), "{grant}");
    assert_eq!(read(&site, &people).await, (offered.clone(), offered.clone()));
    let answered: (String, Value) =
        sqlx::query_as("SELECT state, allowed FROM claim_access_requests").fetch_one(&db).await.unwrap();
    assert_eq!(answered, ("view".to_owned(), offered), "the open ask is answered by it");
}

/// With `SHARING_FORMS` off no call that names forms is taken, and the ones of
/// apps that do not know them work as before.
#[sqlx::test(migrations = "./migrations")]
async fn without_the_setting_no_call_names_forms(db: PgPool) {
    let site = site(&db, SharingForms::Off);
    let people = shared(&site).await;
    let grants = format!("/api/tax-profiles/{}/grants/{}/access", people.owner_row, people.grant);
    let invites = format!("/api/tax-profiles/{}/invites", people.owner_row);
    let managed = json!({ "kind": "managed", "managed": true, "email": "cara@example.test" });
    let off = (403, "sharing_forms_off");
    assert_eq!(code(&call(&site, &people.owner_token, "PUT", &grants, Some(managed.clone())).await), off);
    assert_eq!(code(&call(&site, &people.owner_token, "POST", &invites, Some(managed.clone())).await), off);
    // Taking away works in every setting, giving does not.
    allow(&db, people.grant, &[("1701Q", "file"), ("2550Q", "file")]).await;
    let less = forms_of(one("1701Q", "view"), false);
    let (status, lower) = call(&site, &people.owner_token, "PUT", &grants, Some(less.clone())).await;
    assert_eq!((status, &lower["grant"]["access"]), (200, &less), "{lower}");
    let more = forms_of(one("1701Q", "file"), false);
    assert_eq!(code(&call(&site, &people.owner_token, "PUT", &grants, Some(more)).await), off);
    sqlx::query("DELETE FROM claim_grants").execute(&db).await.unwrap();
    assert_eq!(code(&ask(&site, &people, managed).await), off);
    let (status, asked) = ask(&site, &people, json!({})).await;
    assert_eq!((status, &asked["request"]["asked"]), (201, &Value::Null), "{asked}");
    let allow = json!({ "answer": "allow", "forms": one("1701Q", "file") });
    assert_eq!(code(&answer(&site, &people, &asked, allow).await), off);
    assert_eq!(answer(&site, &people, &asked, json!({ "answer": "file" })).await.0, 200);
    let list = call(&site, &people.firm_token, "GET", "/api/tax-profiles?include=all", None).await.1;
    assert_eq!(list["profiles"][0]["sharing"], Value::Null);
    assert_eq!(list["profiles"][0]["shared"]["role"], "file");
}

/// What was refused waits seven days, also asked for in another way; an
/// invite that answered an ask refused nothing.
#[sqlx::test(migrations = "./migrations")]
async fn what_was_refused_waits(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let mut people = shared(&site).await;
    allow(&db, people.grant, &[("1701Q", "file")]).await;
    let asked = ask(&site, &people, json!({ "forms": one("2550Q", "file") })).await.1;
    assert_eq!(answer(&site, &people, &asked, json!({ "answer": "decline" })).await.0, 200);
    let everything = json!({ "managed": true });
    assert_eq!(code(&ask(&site, &people, everything.clone()).await), (409, "request_too_soon"));

    // Everything asked, the whole TIN to view answered.
    for table in ["claim_access_requests", "claim_grants"] {
        sqlx::query(&format!("DELETE FROM {table}")).execute(&db).await.unwrap();
    }
    let asked = ask(&site, &people, everything.clone()).await.1;
    assert_eq!(answer(&site, &people, &asked, json!({ "answer": "view" })).await.0, 200);
    assert_eq!(code(&ask(&site, &people, everything).await), (409, "request_too_soon"));

    for table in ["claim_access_requests", "claim_grants"] {
        sqlx::query(&format!("DELETE FROM {table}")).execute(&db).await.unwrap();
    }
    people.firm_token = app_token(&db, people.firm).await;
    let both = json!([{ "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "file" }]);
    assert_eq!(ask(&site, &people, json!({ "forms": both })).await.0, 201);
    let invites = format!("/api/tax-profiles/{}/invites", people.owner_row);
    let offer = json!({ "email": "ben@example.test", "forms": one("1701Q", "prepare") });
    let made = call(&site, &people.owner_token, "POST", &invites, Some(offer)).await.1;
    let accept = format!("/api/invites/{}/accept", made["invite"]["id"].as_str().unwrap());
    assert_eq!(call(&site, &people.firm_token, "POST", &accept, None).await.0, 201);
    let (status, asked) = ask(&site, &people, json!({ "forms": one("2550Q", "file") })).await;
    assert_eq!(status, 201, "the owner never refused it: {asked}");
}

/// Everything asked where the whole TIN is shared: forms are chosen on the
/// share itself, and the ask stays open until it is allowed or declined.
#[sqlx::test(migrations = "./migrations")]
async fn everything_asked_on_a_share_of_the_whole_tin(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let asked = ask(&site, &people, json!({ "managed": true })).await.1;
    let some = json!({ "answer": "allow", "forms": one("1701Q", "file") });
    assert_eq!(code(&answer(&site, &people, &asked, some).await), (409, "share_exists"));
    assert_eq!(code(&answer(&site, &people, &asked, json!({ "answer": "view" })).await), (409, "share_exists"));
    let (status, answered) = answer(&site, &people, &asked, json!({ "answer": "allow", "managed": true })).await;
    assert_eq!((status, &answered["request"]["allowed"]["kind"]), (200, &json!("managed")), "still open: {answered}");
    assert_eq!(read(&site, &people).await.0["kind"], "managed");
}

/// An invite made again for the same address offers what the owner said last.
#[sqlx::test(migrations = "./migrations")]
async fn the_last_offer_counts(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    let invites = format!("/api/tax-profiles/{}/invites", people.owner_row);
    let invite = async |body: Value| call(&site, &people.owner_token, "POST", &invites, Some(body)).await;
    let first = invite(json!({ "email": "ben@example.test", "role": "file" })).await.1;
    let (status, second) = invite(json!({ "email": "ben@example.test", "forms": one("1701Q", "view") })).await;
    let offered = forms_of(one("1701Q", "view"), false);
    assert_eq!((status, &second["invite"]["id"]), (201, &first["invite"]["id"]), "{second}");
    assert_eq!((&second["invite"]["offered"], &second["invite"]["role"]), (&offered, &json!("view")));
    let accept = format!("/api/invites/{}/accept", first["invite"]["id"].as_str().unwrap());
    assert_eq!(call(&site, &people.firm_token, "POST", &accept, None).await.0, 201);
    assert_eq!(read(&site, &people).await.0, offered);
}

/// My TINs says what is asked, and offers only the words that can answer it.
#[sqlx::test(migrations = "./migrations")]
async fn my_tins_says_what_is_asked(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    let cookie = site.person_session(people.owner).await;
    let page = async || text(site.get("/tins", &cookie).await).await;
    let asked = ask(&site, &people, json!({ "forms": one("1701Q", "view"), "profile": true })).await.1;
    let by_form = page().await;
    assert!(by_form.contains("for 1701Q (view), the tax profile") && by_form.contains("Allow what is asked"));
    assert!(!by_form.contains(">Allow filing<"));
    assert_eq!(answer(&site, &people, &asked, json!({ "answer": "file" })).await.0, 200);
    sqlx::query("DELETE FROM claim_grants").execute(&db).await.unwrap();
    assert_eq!(ask(&site, &people, json!({ "managed": true })).await.0, 201);
    let everything = page().await;
    assert!(everything.contains("for every form and the tax profile") && !everything.contains("Allow what is asked"));
}

async fn put_list(site: &Site, people: &Shared, version: i64, years: Value) -> (u16, Value) {
    let path = format!("/api/tax-profiles/{}/forms", people.owner_row);
    call(site, &people.owner_token, "PUT", &path, Some(json!({ "version": version, "years": years }))).await
}

/// The forms of the tax profile by year: written at the version that was
/// read, and read by the other account beside the details.
#[sqlx::test(migrations = "./migrations")]
async fn the_forms_of_a_tax_profile(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = shared(&site).await;
    let path = format!("/api/tax-profiles/{}/forms", people.owner_row);
    let theirs = format!("/api/tax-profiles/{}/owner-details", people.firm_row);
    let empty = json!({ "version": 0, "updated_at": null, "years": [], "began": 0 });
    assert_eq!(call(&site, &people.owner_token, "GET", &path, None).await, (200, empty.clone()));
    assert_eq!(call(&site, &people.firm_token, "GET", &theirs, None).await.1["owner_forms"], Value::Null);

    for (years, refused) in [
        (json!([{ "year": 2026, "forms": ["1701Qv2018"] }]), "bad_form"),
        (json!([{ "year": 2026, "forms": ["1701Q", "1701Q"] }]), "bad_form"),
        (json!([{ "year": 2026, "forms": [] }, { "year": 2026, "forms": [] }]), "bad_field"),
        (json!([{ "year": 26, "forms": [] }]), "bad_field"),
        (json!((1990..2021).map(|year| json!({ "year": year, "forms": [] })).collect::<Vec<_>>()), "bad_field"),
        (json!([{ "year": 2026 }]), "bad_request"),
    ] {
        assert_eq!(code(&put_list(&site, &people, 0, years.clone()).await), (400, refused), "{years}");
    }
    let sent = json!([{ "year": 2026, "forms": ["2550Q", "1701Q"] }, { "year": 2025, "forms": [] }]);
    let (status, written) = put_list(&site, &people, 0, sent.clone()).await;
    let years = json!([{ "year": 2025, "forms": [] }, { "year": 2026, "forms": ["1701Q", "2550Q"] }]);
    assert_eq!((status, &written["version"], &written["years"]), (200, &json!(1), &years), "{written}");
    assert_eq!(call(&site, &people.owner_token, "GET", &path, None).await, (200, written.clone()));
    for version in [0, 2] {
        let refused = put_list(&site, &people, version, json!([])).await;
        assert_eq!((code(&refused), &refused.1["current"]), ((409, "version_conflict"), &written));
    }

    // A share from before shows none of it, a managed one does.
    let listed = "/api/tax-profiles?include=all,details";
    assert_eq!(call(&site, &people.firm_token, "GET", &theirs, None).await.1["owner_forms"], Value::Null);
    let list = call(&site, &people.firm_token, "GET", listed, None).await.1;
    assert_eq!(list["profiles"][0]["owner_details"]["owner_forms"], Value::Null);
    sqlx::query("UPDATE claim_grants SET access = 'managed', role = 'file' WHERE id = $1")
        .bind(people.grant)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(call(&site, &people.firm_token, "GET", &theirs, None).await.1["owner_forms"], written);
    let list = call(&site, &people.firm_token, "GET", listed, None).await.1;
    assert_eq!(list["profiles"][0]["owner_details"]["owner_forms"], written);
    allow(&db, people.grant, &[("1701Q", "file")]).await;
    assert_eq!(code(&call(&site, &people.firm_token, "GET", &theirs, None).await), (403, "profile_not_shared"));

    // Only its own account's row, and gone with the last live one.
    assert_eq!(call(&site, &people.firm_token, "GET", &path, None).await.0, 404);
    assert_eq!(profile_forms::upkeep(&db).await.unwrap(), 0);
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1")
        .bind(people.owner_row)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(call(&site, &people.owner_token, "GET", &path, None).await.0, 404);
    assert_eq!(profile_forms::upkeep(&db).await.unwrap(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn without_the_setting_no_forms_are_kept(db: PgPool) {
    let site = site(&db, SharingForms::Off);
    let people = shared(&site).await;
    assert_eq!(code(&put_list(&site, &people, 0, json!([])).await), (403, "sharing_forms_off"));
}

/// The owner allows only forms of its tax profile, once its app sent them.
#[sqlx::test(migrations = "./migrations")]
async fn only_forms_of_the_tax_profile_are_allowed(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let people = unshared(&site).await;
    assert_eq!(put_list(&site, &people, 0, json!([{ "year": 2025, "forms": ["1701Q"] }])).await.0, 200);
    let both = json!([{ "form": "1701Q", "level": "file" }, { "form": "2550Q", "level": "file" }]);
    let (status, asked) = ask(&site, &people, json!({ "forms": both })).await;
    assert_eq!((status, &asked["request"]["asked"]), (201, &forms_of(both.clone(), false)), "the asker is not told");
    let marked = json!([
        { "form": "1701Q", "level": "file" },
        { "form": "2550Q", "level": "file", "in_profile": false },
    ]);
    let list = call(&site, &people.owner_token, "GET", "/api/access-requests", None).await.1;
    assert_eq!(list["requests"][0]["asked"]["forms"], marked, "{list}");
    let refused = answer(&site, &people, &asked, json!({ "answer": "allow", "forms": both })).await;
    assert_eq!((code(&refused), &refused.1["form"]), ((400, "form_not_in_profile"), &json!("2550Q")));
    for word in ["file", "view"] {
        assert_eq!(code(&answer(&site, &people, &asked, json!({ "answer": word })).await), (400, "bad_request"));
    }
    let cookie = site.person_session(people.owner).await;
    let page =
        format!("/tins/claims/{}/requests/{}/answer", people.owner_row, asked["request"]["id"].as_str().unwrap());
    assert!(location(&site.post(&page, &cookie, "answer=file").await).contains("share_in_app"));
    let some = json!({ "answer": "allow", "forms": one("1701Q", "file") });
    let (status, answered) = answer(&site, &people, &asked, some).await;
    let allowed = forms_of(one("1701Q", "file"), false);
    assert_eq!((status, &answered["request"]["allowed"]), (200, &allowed), "still open: {answered}");
    assert_eq!(answered["request"]["asked"]["forms"], marked);

    let invites = format!("/api/tax-profiles/{}/invites", people.owner_row);
    let offer = json!({ "email": "cara@example.test", "forms": one("2550Q", "view") });
    let refused = call(&site, &people.owner_token, "POST", &invites, Some(offer)).await;
    assert_eq!(code(&refused), (400, "form_not_in_profile"));

    // One that is shared may stay when it leaves the profile.
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM claim_grants").fetch_one(&db).await.unwrap();
    let path = format!("/api/tax-profiles/{}/grants/{grant}/access", people.owner_row);
    let set = async |forms: Value| {
        call(&site, &people.owner_token, "PUT", &path, Some(json!({ "kind": "forms", "forms": forms }))).await
    };
    assert_eq!(code(&set(both).await), (400, "form_not_in_profile"));
    assert_eq!(put_list(&site, &people, 1, json!([])).await.0, 200);
    for (level, status) in [("file", 200), ("view", 200), ("prepare", 400)] {
        assert_eq!(set(one("1701Q", level)).await.0, status, "{level}: it may stay or go lower");
    }
    // Everything had it too, so the owner can go down to it.
    sqlx::query("UPDATE claim_grants SET access = 'managed', profile = true, role = 'file'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(set(one("2550Q", "file")).await.0, 200);
}

/// The name an account gave itself reads beside its email, never without it.
#[sqlx::test(migrations = "./migrations")]
async fn an_owner_reads_a_firms_name_beside_its_email(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let shared = shared(&site).await;
    let put = async |name: Value| {
        call(&site, &shared.firm_token, "PUT", "/api/account/firm-name", Some(json!({ "name": name }))).await
    };
    let grants = format!("/api/tax-profiles/{}/grants", shared.owner_row);
    let (_, list) = call(&site, &shared.owner_token, "GET", &grants, None).await;
    assert!(list["grants"][0].get("grantee_name").is_none(), "{list}");
    assert_eq!(put(json!("  Cruz &  Reyes ")).await, (200, json!({ "firm_name": "Cruz & Reyes" })));
    assert_eq!(call(&site, &shared.firm_token, "GET", "/me", None).await.1["firm_name"], "Cruz & Reyes");
    assert!(call(&site, &shared.owner_token, "GET", "/me", None).await.1.get("firm_name").is_none());

    let (_, list) = call(&site, &shared.owner_token, "GET", &grants, None).await;
    let grant = &list["grants"][0];
    assert_eq!((&grant["grantee_email"], &grant["grantee_name"]), (&json!("ben@example.test"), &json!("Cruz & Reyes")));
    // An ask of another account that gave itself a name.
    let (carl, _) = site.person("carl@example.test").await;
    let carl_row = add_claim(&db, carl, ROOT, "unverified").await;
    sqlx::query("UPDATE accounts SET firm_name = 'Carl <b>Books</b>' WHERE id = $1")
        .bind(carl)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO claim_access_requests (claim_id, owner_claim_id) VALUES ($1, $2)")
        .bind(carl_row)
        .bind(shared.owner_row)
        .execute(&db)
        .await
        .unwrap();
    let (_, asks) = call(&site, &shared.owner_token, "GET", "/api/access-requests", None).await;
    let ask = &asks["requests"][0];
    assert_eq!(
        (&ask["requester_email"], &ask["requester_name"]),
        (&json!("carl@example.test"), &json!("Carl <b>Books</b>"))
    );

    let cookie = site.person_session(shared.owner).await;
    let page = text(site.get("/tins", &cookie).await).await;
    assert!(page.contains("ben@example.test") && page.contains("Cruz &amp; Reyes"), "{page}");
    assert!(page.contains("Buwiz has not checked this name.") && !page.contains("<b>Books</b>"), "{page}");

    for bad in [json!("A"), json!("ana@example.test"), json!("Cruz\u{202e}")] {
        let (status, answer) = put(bad).await;
        assert_eq!((status, &answer["error"]["code"]), (400, &json!("bad_name")), "{answer}");
    }
    assert_eq!(call(&site, &shared.firm_token, "PUT", "/api/account/firm-name", Some(json!({}))).await.0, 400);
    assert_eq!(put(Value::Null).await, (200, json!({ "firm_name": null })));
    let (_, list) = call(&site, &shared.owner_token, "GET", &grants, None).await;
    assert!(list["grants"][0].get("grantee_name").is_none(), "{list}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firms_name_is_offered_where_sharing_by_form_is(db: PgPool) {
    let site = site(&db, SharingForms::Off);
    let shared = shared(&site).await;
    // One that was given before still shows, and can be taken away.
    sqlx::query("UPDATE accounts SET firm_name = 'Cruz & Reyes' WHERE id = $1")
        .bind(shared.firm)
        .execute(&db)
        .await
        .unwrap();
    let none = Some(json!({ "name": null }));
    assert_eq!(call(&site, &shared.firm_token, "PUT", "/api/account/firm-name", none).await.0, 200);
    assert!(call(&site, &shared.firm_token, "GET", "/me", None).await.1.get("firm_name").is_none());
    let name = Some(json!({ "name": "Cruz & Reyes" }));
    let (status, answer) = call(&site, &shared.firm_token, "PUT", "/api/account/firm-name", name).await;
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("sharing_forms_off")));
}

/// Without `SHARING_WORDS` an owner reads the email address alone: no name of the
/// account's own, no note, and the app is told so.
#[sqlx::test(migrations = "./migrations")]
async fn words_of_ones_own_have_a_switch(db: PgPool) {
    let site = site(&db, SharingForms::On);
    let shared = shared(&site).await;
    let quiet = Site::with_config(db.clone(), |config| {
        config.sharing_forms = SharingForms::On;
        config.sharing_words = false;
    });
    for (site, told) in [(&site, json!(true)), (&quiet, Value::Null)] {
        let (_, list) = call(site, &shared.firm_token, "GET", "/api/tax-profiles?include=all", None).await;
        assert_eq!(
            (&list["profiles"][0]["sharing"], &list["profiles"][0]["sharing_words"]),
            (&json!(2), &told),
            "{list}"
        );
    }
    let named = async |name: Value| {
        call(&quiet, &shared.firm_token, "PUT", "/api/account/firm-name", Some(json!({ "name": name }))).await
    };
    let (status, answer) = named(json!("Cruz & Reyes")).await;
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("words_off")));
    assert_eq!(named(Value::Null).await.0, 200, "taking it away always works");
    let path = format!("/api/tax-profiles/{}/suggestions", shared.firm_row);
    let items = json!([{ "field": "rdo_code", "value": "044" }]);
    let body = json!({ "details_version": 0, "note": "As printed", "items": items });
    let (status, answer) = call(&quiet, &shared.firm_token, "POST", &path, Some(body)).await;
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("words_off")));
}
