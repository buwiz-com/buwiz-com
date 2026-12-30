//! What an account of a share suggests for the owner's tax profile
//! (docs/relay-protocol.md, section 10). Each test gets its own database from
//! `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::account::suggestions;
use buwiz_cloud::base::config::SharingForms;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555047";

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

/// Ana's TIN with details at version 1 and a list of forms at version 1,
/// shared with Ben by form, with the tax profile.
struct People {
    ana: String,
    ana_row: Uuid,
    ben: String,
    ben_row: Uuid,
    grant: Uuid,
}

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On)
}

async fn people(site: &Site) -> People {
    let (ana, _) = site.person("ana@example.test").await;
    let ana_row = add_claim(&site.db, ana, ROOT, "approved").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, 'view', 'forms', true) RETURNING id",
    )
    .bind(ana_row)
    .bind(ben_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (ana, ben) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    let details =
        json!({ "taxpayer_type": "individual", "rdo_code": "044", "first_name": "Ana", "no_middle_name": true });
    let path = format!("/api/tax-profiles/{ana_row}/details");
    let (status, answer) = call(site, &ana, "PUT", &path, Some(json!({ "version": 0, "details": details }))).await;
    assert_eq!(status, 200, "{answer}");
    let years = json!([{ "year": 2026, "forms": ["1701Q"] }]);
    let path = format!("/api/tax-profiles/{ana_row}/forms");
    assert_eq!(call(site, &ana, "PUT", &path, Some(json!({ "version": 0, "years": years }))).await.0, 200);
    People { ana, ana_row, ben, ben_row, grant }
}

impl People {
    async fn suggest(&self, site: &Site, items: Value) -> (u16, Value) {
        let body = json!({ "details_version": 1, "forms_version": 1, "note": "As printed on the COR", "items": items });
        call(site, &self.ben, "POST", &format!("/api/tax-profiles/{}/suggestions", self.ben_row), Some(body)).await
    }

    /// One suggestion that is taken; its id.
    async fn one(&self, site: &Site, item: Value) -> String {
        let (status, answer) = self.suggest(site, json!([item])).await;
        assert_eq!(status, 201, "{answer}");
        answer["suggestions"][0]["id"].as_str().unwrap().to_owned()
    }

    async fn answer(&self, site: &Site, id: &str, answer: &str) -> (u16, Value) {
        let path = format!("/api/tax-profiles/{}/suggestions/{id}/answer", self.ana_row);
        call(site, &self.ana, "POST", &path, Some(json!({ "answer": answer }))).await
    }

    async fn details(&self, site: &Site) -> Value {
        call(site, &self.ana, "GET", &format!("/api/tax-profiles/{}/details", self.ana_row), None).await.1
    }

    async fn listed(&self, site: &Site, token: &str, row: Uuid) -> Value {
        let (status, answer) = call(site, token, "GET", &format!("/api/tax-profiles/{row}/suggestions"), None).await;
        assert_eq!(status, 200, "{answer}");
        answer["suggestions"].clone()
    }
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_answers_each_suggestion(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let items = json!([
        { "field": "rdo_code", "value": " 045 " },
        { "field": "phone", "value": "09171234567" },
        { "form": "2550Q", "year": 2026, "on": true },
        { "form": "1701Q", "year": 2026, "on": false },
    ]);
    let (status, posted) = people.suggest(&site, items).await;
    assert_eq!((status, posted["suggestions"].as_array().unwrap().len()), (201, 4), "{posted}");
    assert_eq!(people.details(&site).await["version"], 1, "nothing is in effect yet");
    let sealed: Vec<String> =
        sqlx::query_scalar("SELECT to_jsonb(s)::text FROM profile_suggestions s").fetch_all(&db).await.unwrap();
    assert!(!sealed.iter().any(|row| row.contains("0917") || row.contains("printed")));

    let listed = people.listed(&site, &people.ana, people.ana_row).await;
    let rdo = &listed[0];
    assert_eq!(
        (&rdo["field"], &rdo["now"], &rdo["value"], &rdo["note"], &rdo["state"], &rdo["by"]),
        (
            &json!("rdo_code"),
            &json!("044"),
            &json!("045"),
            &json!("As printed on the COR"),
            &json!("open"),
            &json!({ "grant_id": people.grant, "email": "ben@example.test" })
        ),
        "{listed}"
    );
    assert_eq!(
        (&listed[2]["form"], &listed[2]["now"], &listed[2]["on"]),
        (&json!("2550Q"), &json!(false), &json!(true))
    );

    let id = |at: usize| posted["suggestions"][at]["id"].as_str().unwrap().to_owned();
    let (status, approved) = people.answer(&site, &id(0), "approve").await;
    assert_eq!((status, &approved["details"]["version"]), (200, &json!(2)), "{approved}");
    assert_eq!(approved["details"]["details"]["rdo_code"], "045");
    assert_eq!(approved["details"]["details"]["first_name"], "Ana", "the rest stays");
    assert_eq!(people.answer(&site, &id(1), "decline").await.1["suggestion"]["state"], "declined");
    assert_eq!(people.answer(&site, &id(2), "approve").await.1["forms"]["version"], 2);
    let (_, forms) = people.answer(&site, &id(3), "approve").await;
    assert_eq!(forms["forms"]["years"], json!([{ "year": 2026, "forms": ["2550Q"] }]), "{forms}");
    assert_eq!(code(&people.answer(&site, &id(3), "approve").await), (409, "already_answered"));
    let details = people.details(&site).await;
    assert!(details["version"] == 2 && details["details"].get("phone").is_none(), "{details}");
    assert_eq!(people.listed(&site, &people.ana, people.ana_row).await, json!([]));
    let own = people.listed(&site, &people.ben, people.ben_row).await;
    let states: Vec<&Value> = own.as_array().unwrap().iter().map(|one| &one["state"]).collect();
    assert_eq!(states.iter().filter(|state| **state == "approved").count(), 3, "{own}");
    assert!(own[0].get("by").is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_suggestion_ends_when_the_value_changed(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = people.one(&site, json!({ "field": "rdo_code", "value": "045" })).await;
    let details = json!({ "taxpayer_type": "individual", "rdo_code": "046" });
    let path = format!("/api/tax-profiles/{}/details", people.ana_row);
    assert_eq!(call(&site, &people.ana, "PUT", &path, Some(json!({ "version": 1, "details": details }))).await.0, 200);
    assert_eq!(people.listed(&site, &people.ben, people.ben_row).await[0]["state"], "stale");
    let refused = people.answer(&site, &id, "approve").await;
    assert_eq!((code(&refused), &refused.1["suggestion"]["now"]), ((409, "suggestion_stale"), &json!("046")));
    assert_eq!(people.details(&site).await["details"]["rdo_code"], "046");
    let behind = people.suggest(&site, json!([{ "field": "rdo_code", "value": "045" }])).await;
    assert_eq!(code(&behind), (409, "version_conflict"));
    assert_eq!(people.answer(&site, &id, "decline").await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_name_in_parts_follows_its_rules(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = people.one(&site, json!({ "field": "middle_name", "value": "Reyes" })).await;
    let details = people.answer(&site, &id, "approve").await.1["details"]["details"].clone();
    assert!(details["middle_name"] == "Reyes" && details.get("no_middle_name").is_none(), "{details}");
    let post = json!({ "details_version": 2, "items": [{ "field": "taxpayer_type", "value": "corporation" }] });
    let path = format!("/api/tax-profiles/{}/suggestions", people.ben_row);
    let (_, posted) = call(&site, &people.ben, "POST", &path, Some(post)).await;
    let id = posted["suggestions"][0]["id"].as_str().unwrap();
    let listed = people.listed(&site, &people.ana, people.ana_row).await;
    assert_eq!(listed[0]["also_clears"], json!(["first_name", "middle_name"]), "{listed}");
    let details = people.answer(&site, id, "approve").await.1["details"]["details"].clone();
    assert!(details["taxpayer_type"] == "corporation" && details.get("first_name").is_none(), "{details}");
}

/// One approval can bring what another suggests: that one is approved too, and
/// the profile gets no new version for it.
#[sqlx::test(migrations = "./migrations")]
async fn what_the_profile_says_already_can_be_approved(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let items = json!([{ "field": "middle_name", "value": "Reyes" }, { "field": "no_middle_name", "value": null }]);
    let (_, posted) = people.suggest(&site, items).await;
    let id = |at: usize| posted["suggestions"][at]["id"].as_str().unwrap().to_owned();
    assert_eq!(people.answer(&site, &id(0), "approve").await.1["details"]["version"], 2);
    assert_eq!(people.listed(&site, &people.ana, people.ana_row).await[0]["state"], "open");
    let (status, second) = people.answer(&site, &id(1), "approve").await;
    assert_eq!(
        (status, &second["suggestion"]["state"], &second["details"]["version"]),
        (200, &json!("approved"), &json!(2))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn one_bad_item_refuses_the_whole_post(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let good = json!({ "field": "zip_code", "value": "1000" });
    for (bad, refused) in [
        (json!({ "field": "registered_name", "value": "Other" }), "name_locked"),
        (json!({ "field": "trade_name", "value": "Other" }), "name_locked"),
        (json!({ "field": "gender", "value": "male" }), "unknown_field"),
        (json!({ "field": "pin", "value": "1" }), "unknown_field"),
        (json!({ "field": "rdo_code", "value": "999" }), "bad_field"),
        (json!({ "field": "rdo_code", "value": "044" }), "no_change"),
        (json!({ "form": "1701Q", "year": 2026, "on": true }), "no_change"),
        (json!({ "form": "1701Qv2018", "year": 2026, "on": false }), "bad_form"),
        (json!({ "form": "1701Q", "year": 26, "on": false }), "bad_field"),
        (json!({ "field": "rdo_code", "form": "1701Q", "year": 2026, "on": false }), "bad_request"),
        (good.clone(), "bad_request"),
    ] {
        let answer = people.suggest(&site, json!([good, bad])).await;
        assert_eq!(code(&answer), (400, refused), "{bad}");
    }
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM profile_suggestions").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0);
    // A profile whose app never sent its forms gets no list from a suggestion.
    run(&db, "DELETE FROM claim_forms WHERE $1::uuid IS NOT NULL", people.grant).await;
    let answer = people.suggest(&site, json!([{ "form": "1701Q", "year": 2026, "on": true }])).await;
    assert_eq!(code(&answer), (409, "no_forms_list"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_newer_one_takes_the_place_of_the_open_one(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let first = people.one(&site, json!({ "field": "rdo_code", "value": "045" })).await;
    let second = people.one(&site, json!({ "field": "rdo_code", "value": "046" })).await;
    let listed = people.listed(&site, &people.ana, people.ana_row).await;
    assert_eq!((listed.as_array().unwrap().len(), &listed[0]["value"]), (1, &json!("046")));
    assert_eq!(people.answer(&site, &first, "approve").await.0, 404);
    let path = format!("/api/tax-profiles/{}/suggestions/{second}", people.ben_row);
    assert_eq!(call(&site, &people.ana, "DELETE", &path, None).await.0, 404, "only who made it");
    assert_eq!(call(&site, &people.ben, "DELETE", &path, None).await.0, 204);
    assert_eq!(people.listed(&site, &people.ana, people.ana_row).await, json!([]));
    let years: Vec<Value> = (1990..2041).map(|year| json!({ "form": "2550Q", "year": year, "on": true })).collect();
    assert_eq!(code(&people.suggest(&site, json!(years)).await), (409, "too_many_suggestions"));
    assert_eq!(people.suggest(&site, json!(years[..50])).await.0, 201);
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_share_with_the_profile_suggests(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let item = json!({ "field": "rdo_code", "value": "045" });
    let id = people.one(&site, item.clone()).await;
    for withdrawn in ["access = 'forms', profile = false", "access = 'legacy', profile = true"] {
        run(&db, &format!("UPDATE claim_grants SET {withdrawn} WHERE id = $1"), people.grant).await;
        assert_eq!(code(&people.suggest(&site, json!([item])).await), (403, "profile_not_shared"));
        assert_eq!(people.answer(&site, &id, "approve").await.0, 404, "{withdrawn}");
    }
    run(&db, "UPDATE claim_grants SET access = 'managed', role = 'file' WHERE id = $1", people.grant).await;
    assert_eq!(people.suggest(&site, json!([item])).await.0, 201);
    let (carl, _) = site.person("carl@example.test").await;
    let carl = app_token(&db, carl).await;
    let path = format!("/api/tax-profiles/{}/suggestions", people.ana_row);
    assert_eq!(call(&site, &carl, "GET", &path, None).await.0, 404);
    let off = Site::with_config(db.clone(), |_| {});
    assert_eq!(code(&people.suggest(&off, json!([item])).await), (403, "sharing_forms_off"));

    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    assert_eq!(people.suggest(&site, json!([item])).await.0, 404);
    suggestions::upkeep(&db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM profile_suggestions").fetch_one(&db).await.unwrap();
    assert_eq!(left, 0, "they end with the share");
}
