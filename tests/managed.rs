//! A managed share (docs/relay-protocol.md, section 10): the other account
//! writes the owner's tax profile, and the owner is told of each change. Each
//! test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::account::{changes_mail, managed};
use buwiz_cloud::base::config::{ChangesMail, SharingForms};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::macros::datetime;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555048";

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text(response).await).unwrap_or_default())
}

async fn run(db: &PgPool, sql: &str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(db).await.unwrap();
}

/// Ana's TIN, with details at version 1 and no list of forms, managed by Ben.
struct People {
    ana: String,
    ana_row: Uuid,
    ben: String,
    ben_row: Uuid,
    grant: Uuid,
}

async fn people(site: &Site) -> People {
    let (ana, _) = site.person("ana@example.test").await;
    let ana_row = add_claim(&site.db, ana, ROOT, "approved").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, 'file', 'managed', true) RETURNING id",
    )
    .bind(ana_row)
    .bind(ben_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (ana, ben) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    let people = People { ana, ana_row, ben, ben_row, grant };
    let details = json!({ "taxpayer_type": "individual", "rdo_code": "044", "first_name": "Ana", "gender": "female" });
    let written = people.owner(site, "PUT", "details", Some(json!({ "version": 0, "details": details }))).await;
    assert_eq!(written.0, 200, "{}", written.1);
    people
}

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On)
}

impl People {
    async fn owner(&self, site: &Site, method: &str, what: &str, body: Option<Value>) -> (u16, Value) {
        call(site, &self.ana, method, &format!("/api/tax-profiles/{}/{what}", self.ana_row), body).await
    }

    async fn firm(&self, site: &Site, method: &str, what: &str, body: Option<Value>) -> (u16, Value) {
        call(site, &self.ben, method, &format!("/api/tax-profiles/{}/{what}", self.ben_row), body).await
    }

    /// The owner's row in its list of TINs.
    async fn row(&self, site: &Site) -> Value {
        call(site, &self.ana, "GET", "/api/tax-profiles?include=all", None).await.1["profiles"][0].clone()
    }
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

#[sqlx::test(migrations = "./migrations")]
async fn the_firm_writes_and_the_owner_is_told(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let details = json!({ "taxpayer_type": "individual", "rdo_code": "045", "phone": "09171234567" });
    let (status, answer) =
        people.firm(&site, "PUT", "owner-details", Some(json!({ "version": 1, "details": details }))).await;
    assert_eq!((status, &answer["version"]), (200, &json!(2)), "{answer}");
    assert!(answer["details"].get("gender").is_none() && answer["details"]["first_name"] == "Ana", "{answer}");
    let own = people.owner(&site, "GET", "details", None).await.1;
    assert!(
        own["version"] == 2 && own["details"]["gender"] == "female" && own["details"]["rdo_code"] == "045",
        "{own}"
    );
    // The same again changes nothing.
    let again = people.firm(&site, "PUT", "owner-details", Some(json!({ "version": 2, "details": details }))).await;
    assert_eq!((again.0, &again.1["version"]), (200, &json!(2)));
    let years = json!([{ "year": 2026, "forms": ["1701Q", "2550Q"] }]);
    let forms = people.firm(&site, "PUT", "owner-forms", Some(json!({ "version": 0, "years": years }))).await;
    assert_eq!((forms.0, &forms.1["version"], &forms.1["years"]), (200, &json!(1), &years));

    let row = people.row(&site).await;
    assert_eq!((&row["unread_changes"], &row["open_suggestions"]), (&json!(4), &json!(0)), "{row}");
    let sealed: Vec<String> =
        sqlx::query_scalar("SELECT to_jsonb(p)::text FROM profile_changes p").fetch_all(&db).await.unwrap();
    assert!(!sealed.iter().any(|row| row.contains("0917")));
    let (_, told) = people.owner(&site, "GET", "changes", None).await;
    let list = told["changes"].as_array().unwrap();
    assert_eq!((list.len(), &told["more"]), (4, &json!(false)), "{told}");
    let rdo = list.iter().find(|change| change["field"] == "rdo_code").unwrap();
    assert_eq!(
        (&rdo["was"], &rdo["now"], &rdo["read"], &rdo["by"]),
        (
            &json!("044"),
            &json!("045"),
            &json!(false),
            &json!({ "grant_id": people.grant, "email": "ben@example.test" })
        )
    );
    let form = list.iter().find(|change| change["form"] == "2550Q").unwrap();
    assert_eq!((&form["year"], &form["was"], &form["now"]), (&json!(2026), &json!(false), &json!(true)));

    // Read up to the second newest: the newest is still news.
    let until = |at: usize| Some(json!({ "until": list[at]["id"] }));
    assert_eq!(people.owner(&site, "POST", "changes/read", until(1)).await.0, 204);
    assert_eq!(people.row(&site).await["unread_changes"], 1);
    let older = format!("changes?before={}", list[1]["id"].as_str().unwrap());
    let (_, older) = people.owner(&site, "GET", &older, None).await;
    assert_eq!((older["changes"].as_array().unwrap().len(), &older["changes"][0]["read"]), (2, &json!(true)));
    assert_eq!(people.firm(&site, "GET", "changes", None).await.0, 404, "the owner's to read");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owners_rules_hold_for_the_firm(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let put = async |version: i64, details: Value| {
        people.firm(&site, "PUT", "owner-details", Some(json!({ "version": version, "details": details }))).await
    };
    let behind = put(0, json!({ "rdo_code": "045" })).await;
    assert_eq!((code(&behind), &behind.1["current"]["version"]), ((409, "version_conflict"), &json!(1)));
    assert!(behind.1["current"]["details"].get("gender").is_none(), "{}", behind.1);
    assert_eq!(code(&put(1, json!({ "registered_name": "Other" })).await), (409, "name_locked"));
    assert_eq!(code(&put(1, json!({ "trade_name": "Other" })).await), (409, "name_locked"));
    assert_eq!(code(&put(1, json!({ "gender": "male" })).await), (400, "unknown_field"));
    assert_eq!(code(&put(1, json!({ "rdo_code": "999" })).await), (400, "bad_field"));
    // Without the type "individual" the owner's gender would go.
    for details in [json!({ "rdo_code": "045" }), json!({ "taxpayer_type": "corporation" })] {
        assert_eq!(code(&put(1, details).await), (409, "owner_must_approve"));
    }
    let forms = people.firm(&site, "PUT", "owner-forms", Some(json!({ "version": 3, "years": [] }))).await;
    assert_eq!(code(&forms), (409, "version_conflict"));
    assert_eq!(people.row(&site).await["unread_changes"], 0);
}

/// Changes of the same thing that wait are one, with the value from before
/// them all, and none once it is back; one that was read stays as it is.
#[sqlx::test(migrations = "./migrations")]
async fn what_waits_is_told_once(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let rdo = async |version: i64, code: &str| {
        let details = json!({ "taxpayer_type": "individual", "first_name": "Ana", "rdo_code": code });
        let body = Some(json!({ "version": version, "details": details }));
        assert_eq!(people.firm(&site, "PUT", "owner-details", body).await.0, 200);
        people.owner(&site, "GET", "changes", None).await.1["changes"].as_array().unwrap().clone()
    };
    rdo(1, "045").await;
    let told = rdo(2, "046").await;
    assert_eq!((told.len(), &told[0]["was"], &told[0]["now"]), (1, &json!("044"), &json!("046")));
    assert!(rdo(3, "044").await.is_empty(), "put back before it was read");
    let told = rdo(4, "045").await;
    people.owner(&site, "POST", "changes/read", Some(json!({ "until": told[0]["id"] }))).await;
    assert_eq!(rdo(5, "046").await.len(), 2);

    // A year without a form says that it has none.
    let put = async |version: i64, years: Value| {
        people.firm(&site, "PUT", "owner-forms", Some(json!({ "version": version, "years": years }))).await.1
    };
    put(0, json!([{ "year": 2025, "forms": ["1701Q"] }])).await;
    let years = json!([{ "year": 2025, "forms": ["1701Q"] }, { "year": 2026, "forms": [] }]);
    let written = put(1, years.clone()).await;
    assert_eq!((&written["version"], &written["years"]), (&json!(2), &years));
    let told = people.owner(&site, "GET", "changes", None).await.1["changes"][0].clone();
    assert!(told["year"] == 2026 && told["now"] == true && told.get("form").is_none(), "{told}");

    // Who changed it stays named when the firm removes its own entry.
    run(&db, "DELETE FROM tin_claims WHERE id = $1", people.ben_row).await;
    let (_, told) = people.owner(&site, "GET", "changes", None).await;
    let by = json!({ "grant_id": null, "email": "ben@example.test" });
    assert!(told["changes"].as_array().unwrap().iter().all(|change| change["by"] == by), "{told}");
}

/// Nothing changes for an owner whose app cannot tell what changed.
#[sqlx::test(migrations = "./migrations")]
async fn the_owner_must_be_offered_it_too(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    run(
        &db,
        "UPDATE accounts SET test_account = true WHERE id = (SELECT account_id FROM tin_claims WHERE id = $1)",
        people.ben_row,
    )
    .await;
    let test = Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::Test);
    let body = json!({ "version": 1, "details": { "taxpayer_type": "individual", "rdo_code": "045" } });
    let refused = people.firm(&test, "PUT", "owner-details", Some(body)).await;
    assert_eq!(code(&refused), (403, "sharing_forms_off"));
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_managed_share_writes(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let body = || Some(json!({ "version": 1, "details": { "taxpayer_type": "individual", "rdo_code": "045" } }));
    let off = Site::with_config(db.clone(), |_| {});
    assert_eq!(code(&people.firm(&off, "PUT", "owner-details", body()).await), (403, "sharing_forms_off"));
    assert!(people.row(&off).await.get("unread_changes").is_none());
    assert_eq!(people.owner(&site, "PUT", "owner-details", body()).await.0, 404, "not on an owner's own row");
    assert_eq!(people.firm(&site, "PUT", "owner-details", body()).await.0, 200);
    run(&db, "UPDATE claim_grants SET access = 'forms' WHERE id = $1", people.grant).await;
    for (what, body) in [("owner-details", body()), ("owner-forms", Some(json!({ "version": 0, "years": [] })))] {
        assert_eq!(code(&people.firm(&site, "PUT", what, body).await), (403, "not_managed"));
    }
    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    assert_eq!(people.firm(&site, "PUT", "owner-details", body()).await.0, 404);
    // What was changed stays told, also once the firm's account is gone.
    run(&db, "DELETE FROM accounts WHERE id = (SELECT account_id FROM tin_claims WHERE id = $1)", people.ben_row).await;
    let (_, told) = people.owner(&site, "GET", "changes", None).await;
    let by = json!({ "grant_id": null, "email": null });
    assert!(told["changes"].as_array().unwrap().iter().all(|change| change["by"] == by), "{told}");

    let left =
        async || -> i64 { sqlx::query_scalar("SELECT count(*) FROM profile_changes").fetch_one(&db).await.unwrap() };
    managed::upkeep(&db).await.unwrap();
    assert!(left().await > 0);
    run(
        &db,
        "UPDATE profile_changes SET read_at = now() - interval '91 days' WHERE $1::uuid IS NOT NULL",
        people.grant,
    )
    .await;
    managed::upkeep(&db).await.unwrap();
    assert_eq!(left().await, 0);
}

/// Once a day, between 8 in the morning and 8 in the evening in Manila, an owner is
/// mailed how many changes wait and whose they are, and never what changed.
#[sqlx::test(migrations = "./migrations")]
async fn the_owner_is_mailed_once_a_day(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.sharing_forms = SharingForms::On;
        config.changes_mail = ChangesMail::On;
    });
    let people = people(&site).await;
    let rdo = async |version: i64, code: &str| {
        let details = json!({ "taxpayer_type": "individual", "first_name": "Ana", "rdo_code": code });
        let body = Some(json!({ "version": version, "details": details }));
        assert_eq!(people.firm(&site, "PUT", "owner-details", body).await.0, 200);
    };
    let mails = || -> Vec<(String, String)> {
        let notices = site.state.mailer.notices().into_iter();
        notices.filter(|mail| mail.subject == "Changes to your tax profile").map(|mail| (mail.to, mail.text)).collect()
    };
    let morning = datetime!(2027-01-05 08:00 +8);
    changes_mail::round(&site.state, morning).await.unwrap();
    assert!(mails().is_empty(), "nothing changed");

    rdo(1, "045").await;
    changes_mail::round(&site.state, datetime!(2027-01-05 07:59 +8)).await.unwrap();
    changes_mail::round(&site.state, datetime!(2027-01-05 20:00 +8)).await.unwrap();
    assert!(mails().is_empty(), "not at night");
    changes_mail::round(&site.state, morning).await.unwrap();
    let first = mails();
    assert_eq!((first.len(), first[0].0.as_str()), (1, "ana@example.test"));
    assert!(first[0].1.contains(": 1 change by ben@example.test\n"), "{}", first[0].1);
    for secret in [ROOT, "045", "044", "rdo"] {
        assert!(!first[0].1.contains(secret), "{secret}: {}", first[0].1);
    }

    // Another change of the day waits for the next one, and what was mailed is not mailed again.
    let years = json!([{ "year": 2026, "forms": ["1701Q", "2550Q"] }]);
    let forms = people.firm(&site, "PUT", "owner-forms", Some(json!({ "version": 0, "years": years }))).await;
    assert_eq!(forms.0, 200);
    changes_mail::round(&site.state, datetime!(2027-01-05 19:59 +8)).await.unwrap();
    assert_eq!(mails().len(), 1);
    let next = datetime!(2027-01-06 08:00 +8);
    changes_mail::round(&site.state, next).await.unwrap();
    changes_mail::round(&site.state, next).await.unwrap();
    let second = mails();
    assert_eq!(second.len(), 2);
    assert!(second[1].1.contains(": 2 changes by ben@example.test\n"), "{}", second[1].1);
    changes_mail::round(&site.state, datetime!(2027-01-07 08:00 +8)).await.unwrap();
    assert_eq!(mails().len(), 2, "nothing new");

    // What the owner read is not mailed.
    rdo(2, "046").await;
    let told = people.owner(&site, "GET", "changes", None).await.1;
    people.owner(&site, "POST", "changes/read", Some(json!({ "until": told["changes"][0]["id"] }))).await;
    changes_mail::round(&site.state, datetime!(2027-01-08 08:00 +8)).await.unwrap();
    assert_eq!(mails().len(), 2);

    // A mail begun on a day and never sent, as when the server stops, is made up the next.
    rdo(3, "047").await;
    run(&db, "UPDATE change_mails SET day = '2027-01-09' WHERE $1::uuid IS NOT NULL", people.grant).await;
    changes_mail::round(&site.state, datetime!(2027-01-09 09:00 +8)).await.unwrap();
    assert_eq!(mails().len(), 2);
    let tries = async || sqlx::query_scalar::<_, i32>("SELECT tries FROM change_mails").fetch_one(&db).await.unwrap();
    run(&db, "UPDATE change_mails SET tries = 3 WHERE $1::uuid IS NOT NULL", people.grant).await;
    changes_mail::round(&site.state, datetime!(2027-01-10 08:00 +8)).await.unwrap();
    assert_eq!((mails().len(), tries().await), (3, 0));
}

/// Off it mails nobody, on test the label alone, and never a banned or a practice account.
#[sqlx::test(migrations = "./migrations")]
async fn the_daily_mail_goes_by_its_switch(db: PgPool) {
    let switched = |changes: ChangesMail, sharing: SharingForms| {
        Site::with_config(db.clone(), move |config| {
            config.sharing_forms = sharing;
            config.changes_mail = changes;
        })
    };
    let site = switched(ChangesMail::Off, SharingForms::On);
    let people = people(&site).await;
    let details = json!({ "taxpayer_type": "individual", "rdo_code": "045" });
    let body = Some(json!({ "version": 1, "details": details }));
    assert_eq!(people.firm(&site, "PUT", "owner-details", body).await.0, 200);
    let mailed = async |changes: ChangesMail, sharing: SharingForms| {
        run(&db, "DELETE FROM change_mails WHERE $1::uuid IS NOT NULL", people.grant).await;
        run(&db, "UPDATE profile_changes SET mailed_at = NULL WHERE $1::uuid IS NOT NULL", people.grant).await;
        let site = switched(changes, sharing);
        changes_mail::round(&site.state, datetime!(2027-01-05 09:00 +8)).await.unwrap();
        site.state.mailer.notices().len()
    };
    assert_eq!(mailed(ChangesMail::Off, SharingForms::On).await, 0);
    assert_eq!(mailed(ChangesMail::On, SharingForms::Off).await, 0);
    assert_eq!(mailed(ChangesMail::Test, SharingForms::On).await, 0, "no test label");
    assert_eq!(mailed(ChangesMail::On, SharingForms::Test).await, 0, "no test label");
    assert_eq!(mailed(ChangesMail::On, SharingForms::On).await, 1);
    let owner = "UPDATE accounts SET {} WHERE id = (SELECT account_id FROM tin_claims WHERE id = $1)";
    let set = async |what: &str| run(&db, &owner.replace("{}", what), people.ana_row).await;
    set("test_account = true").await;
    assert_eq!(mailed(ChangesMail::Test, SharingForms::On).await, 1);
    set("fixed_code_hash = sha256('x'), fixed_code_set_by = id, fixed_code_set_at = now()").await;
    assert_eq!(mailed(ChangesMail::On, SharingForms::On).await, 0, "a practice account");
    set("fixed_code_hash = NULL, fixed_code_set_by = NULL, fixed_code_set_at = NULL").await;
    set("banned_at = now(), banned_by = id, ban_reason = 'test'").await;
    assert_eq!(mailed(ChangesMail::On, SharingForms::On).await, 0, "a banned account");
}
