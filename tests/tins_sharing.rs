//! What My TINs shows an owner of a share by form (docs/relay-protocol.md,
//! section 10): what others suggest and changed, and what each share allows.
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::base::config::SharingForms;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555051";

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = site.send(request).await;
    assert!(response.status().is_success(), "{method} {path}: {}", response.status());
    serde_json::from_str(&text(response).await).unwrap_or_default()
}

struct People {
    cookie: String,
    ana: String,
    ana_row: Uuid,
    ben: String,
    ben_row: Uuid,
    grant: Uuid,
}

/// Ana's TIN, with details and a list of forms, shared with Ben.
async fn people(site: &Site, access: &str) -> People {
    let (ana, cookie) = site.person("ana@example.test").await;
    let ana_row = add_claim(&site.db, ana, ROOT, "approved").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, CASE $3 WHEN 'managed' THEN 'file' ELSE 'view' END, $3, true) RETURNING id",
    )
    .bind(ana_row)
    .bind(ben_row)
    .bind(access)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (ana, ben) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    let details = json!({ "taxpayer_type": "individual", "rdo_code": "044", "first_name": "Ana" });
    let path = format!("/api/tax-profiles/{ana_row}");
    call(site, &ana, "PUT", &format!("{path}/details"), json!({ "version": 0, "details": details })).await;
    let years = json!([{ "year": 2026, "forms": ["1701Q"] }]);
    call(site, &ana, "PUT", &format!("{path}/forms"), json!({ "version": 0, "years": years })).await;
    People { cookie, ana, ana_row, ben, ben_row, grant }
}

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On)
}

/// Posts a form of the page; the notice it ends on.
async fn press(site: &Site, cookie: &str, path: &str, form: &str) -> String {
    let response = site.post(path, cookie, form).await;
    assert_eq!(response.status().as_u16(), 303, "{path}");
    response.headers()["location"].to_str().unwrap().to_owned()
}

#[sqlx::test(migrations = "./migrations")]
async fn an_owner_answers_suggestions_on_my_tins(db: PgPool) {
    let site = site(&db);
    let people = people(&site, "forms").await;
    sqlx::query("INSERT INTO grant_forms (grant_id, form_family, level) VALUES ($1, '1701Q', 'prepare')")
        .bind(people.grant)
        .execute(&db)
        .await
        .unwrap();
    let items = json!([
        { "field": "rdo_code", "value": "045" },
        { "field": "taxpayer_type", "value": "corporation" },
        { "form": "2550Q", "year": 2026, "on": true },
    ]);
    let body = json!({ "details_version": 1, "forms_version": 1, "note": "From <the> COR", "items": items });
    let path = format!("/api/tax-profiles/{}/suggestions", people.ben_row);
    let sent = call(&site, &people.ben, "POST", &path, body).await;
    let ids: Vec<&str> = sent["suggestions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();

    let page = text(site.get("/tins", &people.cookie).await).await;
    for shown in [
        "RDO: from 044 to 045",
        "Add 2550Q to the forms of 2026",
        "Approving it also clears: First name.",
        "From &lt;the&gt; COR",
        "ben@example.test",
        "1701Q (prepare), the tax profile",
    ] {
        assert!(page.contains(shown), "{shown}");
    }
    let answer = |id: &str| format!("/tins/claims/{}/suggestions/{id}/answer", people.ana_row);
    assert!(press(&site, &people.cookie, &answer(ids[0]), "answer=approve").await.contains("suggestion_approved"));
    assert!(press(&site, &people.cookie, &answer(ids[0]), "answer=approve").await.contains("share_gone"));
    assert!(press(&site, &people.cookie, &answer(ids[1]), "answer=decline").await.contains("suggestion_declined"));
    let details = format!("/api/tax-profiles/{}/details", people.ana_row);
    let details = call(&site, &people.ana, "GET", &details, Value::Null).await;
    assert!(
        details["details"]["rdo_code"] == "045" && details["details"]["taxpayer_type"] == "individual",
        "{details}"
    );

    // One that needs another says so.
    sqlx::query("DELETE FROM claim_details").execute(&db).await.unwrap();
    let items = json!([
        { "field": "taxpayer_type", "value": "individual" },
        { "field": "first_name", "value": "Ana" },
    ]);
    let sent = call(&site, &people.ben, "POST", &path, json!({ "details_version": 0, "items": items })).await;
    let name = sent["suggestions"][1]["id"].as_str().unwrap();
    assert!(press(&site, &people.cookie, &answer(name), "answer=approve").await.contains("suggestion_needs_other"));

    // Not another person's to answer.
    let (_, stranger) = site.person("cara@example.test").await;
    assert!(press(&site, &stranger, &answer(ids[2]), "answer=approve").await.contains("share_gone"));
    let page = text(site.get("/tins", &people.cookie).await).await;
    assert!(page.contains("Add 2550Q") && !page.contains("RDO: from"));
    // Nothing of it shows where sharing by form is off.
    let off = Site::with_config(db.clone(), |_| {});
    assert!(!text(off.get("/tins", &people.cookie).await).await.contains("Add 2550Q"));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_owner_reads_the_changes_of_a_managed_share(db: PgPool) {
    let site = site(&db);
    let people = people(&site, "managed").await;
    let details = json!({ "taxpayer_type": "individual", "first_name": "Ana", "phone": "09171234567" });
    let path = format!("/api/tax-profiles/{}/owner-details", people.ben_row);
    call(&site, &people.ben, "PUT", &path, json!({ "version": 1, "details": details })).await;
    let page = text(site.get("/tins", &people.cookie).await).await;
    for shown in ["RDO: cleared, it was 044", "Phone: 09171234567", "every form and the tax profile"] {
        assert!(page.contains(shown), "{shown}");
    }
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM profile_changes").fetch_all(&db).await.unwrap();
    let form = ids.iter().map(|id| format!("change={id}")).collect::<Vec<_>>().join("&");
    let (_, stranger) = site.person("cara@example.test").await;
    press(&site, &stranger, "/tins/changes/read", &form).await;
    assert!(text(site.get("/tins", &people.cookie).await).await.contains("Changed in your tax profile"));
    assert!(press(&site, &people.cookie, "/tins/changes/read", &form).await.contains("changes_read"));
    assert!(!text(site.get("/tins", &people.cookie).await).await.contains("Changed in your tax profile"));
}
