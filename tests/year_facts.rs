//! The tax facts of a profile's years (docs/relay-protocol.md, sections 9 and
//! 10): the owner's app keeps them, a share reads, suggests and on a managed
//! one writes them. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::account::year_facts;
use buwiz_cloud::base::config::{ReturnsOnline, SharingForms, YearFacts};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555052";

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

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

/// Ana's head office and a branch of it; Ben has one of them on his list.
struct People {
    ana: String,
    cookie: String,
    head: Uuid,
    branch: Uuid,
    ben: String,
}

async fn people(site: &Site) -> People {
    let (ana, cookie) = site.person("ana@example.test").await;
    let head = add_claim(&site.db, ana, ROOT, "approved").await;
    let branch = add_claim(&site.db, ana, "000555053", "approved").await;
    sqlx::query("UPDATE tin_claims SET tin_root = $2, branch_code = '00001' WHERE id = $1")
        .bind(branch)
        .bind(ROOT)
        .execute(&site.db)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET returns_online = true, year_facts_online = true").execute(&site.db).await.unwrap();
    let (ben, _) = site.person("ben@example.test").await;
    let (ana, ben) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    People { ana, cookie, head, branch, ben }
}

/// Shares `owner_row` with Ben: his own row for it.
async fn share(site: &Site, owner_row: Uuid, access: &str) -> Uuid {
    let ben: Uuid = sqlx::query_scalar("SELECT id FROM accounts WHERE email = 'ben@example.test'")
        .fetch_one(&site.db)
        .await
        .unwrap();
    let row = add_claim(&site.db, ben, "000555054", "unverified").await;
    sqlx::query(
        "UPDATE tin_claims c SET tin_root = o.tin_root, branch_code = o.branch_code
         FROM tin_claims o WHERE c.id = $1 AND o.id = $2",
    )
    .bind(row)
    .bind(owner_row)
    .execute(&site.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile, year_facts)
         VALUES ($1, $2, CASE $3 WHEN 'managed' THEN 'file' ELSE 'view' END, $3, true, $3 <> 'legacy')",
    )
    .bind(owner_row)
    .bind(row)
    .bind(access)
    .execute(&site.db)
    .await
    .unwrap();
    row
}

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| {
        config.sharing_forms = SharingForms::On;
        config.year_facts = YearFacts::On;
    })
}

fn at(row: Uuid, what: &str) -> String {
    format!("/api/tax-profiles/{row}/{what}")
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_keeps_facts_by_year(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let path = at(people.head, "year-facts");
    let put = async |version: i32, years: Value| {
        call(&site, &people.ana, "PUT", &path, Some(json!({ "version": version, "years": years }))).await
    };
    let empty = call(&site, &people.ana, "GET", &path, None).await.1;
    assert_eq!(empty, json!({ "version": 0, "updated_at": null, "years": [], "began": 0 }));
    let facts = json!({
        "tax_classification": "mixed_income", "income_tax_election": "eight_percent", "eopt_tier": "micro",
        "business_start_date": "2026-02-28", "line_of_business": " Sari-sari store ", "government_withholding": false,
        "atc_codes": ["WI010", "PT010"],
    });
    let years = json!([{ "year": 2026, "facts": facts }, { "year": 2025, "facts": { "eopt_tier": null } }]);
    let (status, kept) = put(0, years).await;
    assert_eq!((status, &kept["version"]), (200, &json!(1)), "{kept}");
    let mut stored = facts;
    stored["line_of_business"] = json!("Sari-sari store");
    stored["atc_codes"] = json!(["PT010", "WI010"]);
    assert_eq!(kept["years"], json!([{ "year": 2026, "facts": stored }]));
    assert_eq!(call(&site, &people.ana, "GET", &path, None).await.1, kept);
    let sealed: String =
        sqlx::query_scalar("SELECT to_jsonb(f)::text FROM claim_year_facts f").fetch_one(&db).await.unwrap();
    assert!(!sealed.contains("Sari") && !sealed.contains("micro"));

    let stale = put(0, json!([])).await;
    assert_eq!((code(&stale), &stale.1["current"]), ((409, "version_conflict"), &kept));
    for (fact, value, wanted) in [
        ("shoe_size", json!("9"), "unknown_field"),
        ("eopt_tier", json!("huge"), "bad_field"),
        ("business_start_date", json!("2026-02-30"), "bad_field"),
        ("government_withholding", json!("yes"), "bad_field"),
        ("atc_codes", json!(["WI010", "WI010"]), "bad_field"),
        ("atc_codes", json!(["wi 010"]), "bad_field"),
    ] {
        let refused = put(1, json!([{ "year": 2026, "facts": { fact: value } }])).await;
        assert_eq!((code(&refused), &refused.1["field"]), ((400, wanted), &json!(fact)));
    }
    let of_branch = at(people.branch, "year-facts");
    let body = |fact: &str, value: &str| json!({ "version": 0, "years": [{ "year": 2026, "facts": { fact: value } }] });
    let refused = call(&site, &people.ana, "PUT", &of_branch, Some(body("eopt_tier", "small"))).await;
    assert_eq!(code(&refused), (400, "head_office_fact"));
    assert_eq!(call(&site, &people.ana, "PUT", &of_branch, Some(body("line_of_business", "Bakery"))).await.0, 200);

    // Gone with the TIN, and refused where this is not offered.
    assert_eq!(year_facts::upkeep(&db).await.unwrap(), 0);
    sqlx::query("UPDATE tin_claims SET status = 'removed' WHERE id = $1").bind(people.head).execute(&db).await.unwrap();
    assert_eq!(year_facts::upkeep(&db).await.unwrap(), 1);
    let off = Site::with_config(db.clone(), |_| {});
    assert_eq!(code(&call(&off, &people.ana, "GET", &of_branch, None).await), (403, "year_facts_off"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_share_reads_and_suggests_a_fact(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let facts = json!({ "eopt_tier": "micro", "line_of_business": "Bakery" });
    let body = json!({ "version": 0, "years": [{ "year": 2026, "facts": facts }] });
    assert_eq!(call(&site, &people.ana, "PUT", &at(people.head, "year-facts"), Some(body)).await.0, 200);
    let row = share(&site, people.head, "forms").await;
    let branch = share(&site, people.branch, "forms").await;
    let read = call(&site, &people.ben, "GET", &at(row, "owner-details"), None).await.1;
    assert_eq!(read["owner_year_facts"]["years"], json!([{ "year": 2026, "facts": facts }]), "{read}");
    let read = call(&site, &people.ben, "GET", &at(branch, "owner-details"), None).await.1;
    assert_eq!(read["head_office_facts"], json!({ "years": [{ "year": 2026, "facts": { "eopt_tier": "micro" } }] }));

    let suggest = async |row: Uuid, version: i32, fact: &str, value: Value| {
        let body = json!({ "facts_version": version, "items": [{ "fact": fact, "year": 2026, "value": value }] });
        call(&site, &people.ben, "POST", &at(row, "suggestions"), Some(body)).await
    };
    assert_eq!(code(&suggest(row, 0, "eopt_tier", json!("small")).await), (409, "version_conflict"));
    assert_eq!(code(&suggest(row, 1, "eopt_tier", json!("micro")).await), (400, "no_change"));
    assert_eq!(code(&suggest(branch, 0, "eopt_tier", json!("small")).await), (400, "head_office_fact"));
    let mut ids = Vec::new();
    for (fact, value) in [("eopt_tier", json!("small")), ("government_withholding", json!(false))] {
        let (status, sent) = suggest(row, 1, fact, value).await;
        assert_eq!(status, 201, "{sent}");
        ids.push(sent["suggestions"][0]["id"].as_str().unwrap().to_owned());
    }
    let page = text(site.get("/tins", &people.cookie).await).await;
    assert!(page.contains("Size of the business for 2026: from micro to small"));
    assert!(page.contains("Withholds for the government for 2026: no"));
    let answer = async |id: &str, body: Value| {
        call(&site, &people.ana, "POST", &at(people.head, &format!("suggestions/{id}/answer")), Some(body)).await
    };
    let approved = answer(&ids[0], json!({ "answer": "approve" })).await.1;
    assert_eq!(approved["facts"]["years"][0]["facts"]["eopt_tier"], "small", "{approved}");
    assert_eq!(approved["suggestion"]["fact"], "eopt_tier");
    assert_eq!(code(&answer(&ids[1], json!({ "answer": "approve", "reason": "locked" })).await).0, 400);
    assert_eq!(answer(&ids[1], json!({ "answer": "decline", "reason": "locked" })).await.0, 200);
    let mine = call(&site, &people.ben, "GET", &at(row, "suggestions"), None).await.1;
    let locked = mine["suggestions"].as_array().unwrap().iter().find(|one| one["id"] == json!(ids[1])).unwrap();
    assert_eq!((&locked["state"], &locked["reason"]), (&json!("declined"), &json!("locked")));

    // A share from before shows none.
    sqlx::query("UPDATE claim_grants SET access = 'legacy', year_facts = false").execute(&db).await.unwrap();
    let read = call(&site, &people.ben, "GET", &at(row, "owner-details"), None).await.1;
    assert!(read.get("owner_year_facts").is_none(), "{read}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_managed_share_writes_facts_and_the_owner_is_told(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let row = share(&site, people.head, "managed").await;
    let put = async |version: i32, facts: Value| {
        let body = json!({ "version": version, "years": [{ "year": 2026, "facts": facts }] });
        call(&site, &people.ben, "PUT", &at(row, "owner-year-facts"), Some(body)).await
    };
    assert_eq!(put(0, json!({ "eopt_tier": "small", "atc_codes": ["WI010"] })).await.1["version"], 1);
    assert_eq!(put(1, json!({ "eopt_tier": "small", "atc_codes": ["WI010"] })).await.1["version"], 1);
    assert_eq!(put(1, json!({ "atc_codes": ["WI010"] })).await.1["version"], 2);
    assert_eq!(code(&put(1, json!({})).await), (409, "version_conflict"));
    let told = call(&site, &people.ana, "GET", &at(people.head, "changes"), None).await.1;
    let told: Vec<_> = told["changes"].as_array().unwrap().iter().map(|one| (&one["fact"], &one["now"])).collect();
    // The size was set and taken out again before she read it.
    assert_eq!(told, [(&json!("atc_codes"), &json!(["WI010"]))]);
    let page = text(site.get("/tins", &people.cookie).await).await;
    assert!(page.contains("Tax codes (ATC) for 2026: WI010"));
    // What the owner wrote in between is told, also when the first value is back.
    let own = json!([{ "year": 2026, "facts": { "atc_codes": ["WC158"] } }]);
    let body = json!({ "version": 2, "years": own });
    let kept = call(&site, &people.ana, "PUT", &at(people.head, "year-facts"), Some(body)).await;
    assert_eq!(kept.0, 200);
    assert_eq!(put(3, json!({})).await.0, 200);
    let told = call(&site, &people.ana, "GET", &at(people.head, "changes"), None).await.1;
    assert_eq!((&told["changes"][0]["was"], &told["changes"][0]["now"]), (&json!(["WC158"]), &json!(null)), "{told}");
    let other = share(&site, people.branch, "forms").await;
    let body = json!({ "version": 0, "years": [] });
    let refused = call(&site, &people.ben, "PUT", &at(other, "owner-year-facts"), Some(body)).await;
    assert_eq!(code(&refused), (403, "not_managed"));
}

/// By their own switch the owner's devices keep them, and a share from before shows
/// none.
#[sqlx::test(migrations = "./migrations")]
async fn the_owners_devices_keep_them_without_sharing(db: PgPool) {
    let switched = |switch: YearFacts| {
        Site::with_config(db.clone(), move |config| {
            config.year_facts = switch;
            config.sharing_forms = SharingForms::Off;
        })
    };
    let site = switched(YearFacts::On);
    let people = people(&site).await;
    let path = at(people.head, "year-facts");
    let body = json!({ "version": 0, "years": [{ "year": 2026, "facts": { "eopt_tier": "micro" } }] });
    // Only after both: returns kept online, and the yes to the facts with them.
    for (returns, facts, status) in [(false, false, 403), (true, false, 403), (true, true, 200)] {
        sqlx::query("UPDATE accounts SET returns_online = $1, year_facts_online = $2 WHERE email = 'ana@example.test'")
            .bind(returns)
            .bind(facts)
            .execute(&db)
            .await
            .unwrap();
        let read = call(&site, &people.ana, "GET", &path, None).await;
        assert_eq!(read.0, status, "{returns} {facts}: {}", read.1);
    }
    let kept = call(&site, &people.ana, "PUT", &path, Some(body)).await;
    assert_eq!((kept.0, &kept.1["version"]), (200, &json!(1)), "{}", kept.1);
    let row = async |site: &Site| {
        let list = call(site, &people.ana, "GET", "/api/tax-profiles?include=all", None).await.1;
        list["profiles"].as_array().unwrap().iter().find(|row| row["id"] == json!(people.head)).unwrap().clone()
    };
    let listed = row(&site).await;
    assert_eq!((&listed["year_facts"], &listed["sharing"]), (&json!(true), &Value::Null), "{listed}");

    let shared = share(&site, people.head, "legacy").await;
    let list = json!({ "version": 0, "years": [{ "year": 2026, "forms": ["2551Q"] }] });
    assert_eq!(call(&site, &people.ana, "PUT", &at(people.head, "forms"), Some(list)).await.0, 200);
    let read = call(&site, &people.ben, "GET", &at(shared, "owner-details"), None).await.1;
    assert!(!read.to_string().contains("micro"), "{read}");
    let put = json!({ "version": 1, "years": [] });
    assert_ne!(call(&site, &people.ben, "PUT", &at(shared, "owner-year-facts"), Some(put)).await.0, 200);

    assert!(!read.to_string().contains("2551Q"), "{read}");

    // On test only with the label, and off for everybody.
    let test = switched(YearFacts::Test);
    assert_eq!(code(&call(&test, &people.ana, "GET", &path, None).await), (403, "year_facts_off"));
    assert_eq!(row(&test).await["year_facts"], Value::Null);
    sqlx::query("UPDATE accounts SET test_account = true WHERE email = 'ana@example.test'").execute(&db).await.unwrap();
    assert_eq!(call(&test, &people.ana, "GET", &path, None).await.1, kept.1);
    assert_eq!(code(&call(&switched(YearFacts::Off), &people.ana, "GET", &path, None).await), (403, "year_facts_off"));

    // They go with the returns when the person deletes what is kept online; the list of
    // forms stays where sharing by form keeps it.
    let kept = async || -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(ciphertext) FROM claim_year_facts), (SELECT count(years) FROM claim_forms)",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(kept().await, (1, 1));
    let by_form = Site::with_config(db.clone(), |config| config.sharing_forms = SharingForms::On);
    assert_eq!(call(&by_form, &people.ana, "DELETE", "/api/returns", None).await.0, 200);
    assert_eq!(kept().await, (0, 1));
    assert_eq!(call(&site, &people.ana, "DELETE", "/api/returns", None).await.0, 200);
    assert_eq!(kept().await, (0, 0));
}

/// The owner's yes with a share keeps the facts of that TIN for as long as it lives, and
/// the other account reads and writes none without it.
#[sqlx::test(migrations = "./migrations")]
async fn a_share_keeps_facts_only_by_the_owners_yes(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let row = share(&site, people.head, "managed").await;
    sqlx::query("UPDATE accounts SET returns_online = NULL, year_facts_online = false").execute(&db).await.unwrap();
    sqlx::query("UPDATE claim_grants SET year_facts = false").execute(&db).await.unwrap();
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM claim_grants").fetch_one(&db).await.unwrap();
    let own = at(people.head, "year-facts");
    let body = || Some(json!({ "version": 0, "years": [{ "year": 2026, "facts": { "eopt_tier": "micro" } }] }));
    let change = async |yes: Value| {
        let mut body = json!({ "kind": "managed" });
        if !yes.is_null() {
            body["year_facts"] = yes;
        }
        call(&site, &people.ana, "PUT", &at(people.head, &format!("grants/{grant}/access")), Some(body)).await.1
    };

    assert_eq!(change(Value::Null).await["grant"]["year_facts"], false, "an app that does not ask");
    assert_eq!(code(&call(&site, &people.ana, "PUT", &own, body()).await), (403, "year_facts_off"));
    let refused = call(&site, &people.ben, "PUT", &at(row, "owner-year-facts"), body()).await;
    assert_eq!(code(&refused), (403, "facts_not_shared"));
    let item = json!({ "fact": "eopt_tier", "year": 2026, "value": "micro" });
    let suggestion = Some(json!({ "facts_version": 0, "items": [item] }));
    let refused = call(&site, &people.ben, "POST", &at(row, "suggestions"), suggestion).await;
    assert_eq!(code(&refused), (403, "facts_not_shared"));
    let read = call(&site, &people.ben, "GET", &at(row, "owner-details"), None).await.1;
    assert!(read.get("owner_year_facts").is_none() && read.get("version").is_some(), "{read}");

    assert_eq!(change(json!(true)).await["grant"]["year_facts"], true);
    assert_eq!(call(&site, &people.ana, "PUT", &own, body()).await.0, 200);
    let read = call(&site, &people.ben, "GET", &at(row, "owner-details"), None).await.1;
    assert_eq!(read["owner_year_facts"]["version"], 1, "{read}");
    // The other TIN is not shared.
    assert_eq!(
        code(&call(&site, &people.ana, "GET", &at(people.branch, "year-facts"), None).await),
        (403, "year_facts_off")
    );
    assert_eq!(change(Value::Null).await["grant"]["year_facts"], true, "nothing said changes nothing");

    // Taken back, what the share suggested about them goes, and so do they.
    let suggestion =
        Some(json!({ "facts_version": 1, "items": [{ "fact": "eopt_tier", "year": 2026, "value": "small" }] }));
    assert_eq!(call(&site, &people.ben, "POST", &at(row, "suggestions"), suggestion).await.0, 201);
    let changed = Some(json!({ "version": 1, "years": [{ "year": 2026, "facts": { "eopt_tier": "medium" } }] }));
    assert_eq!(call(&site, &people.ben, "PUT", &at(row, "owner-year-facts"), changed).await.0, 200);
    let changes =
        async || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM profile_changes").fetch_one(&db).await.unwrap();
    assert_eq!(changes().await, 1);
    assert_eq!(change(json!(false)).await["grant"]["year_facts"], false);
    let list = call(&site, &people.ben, "GET", &at(row, "suggestions"), None).await.1;
    assert_eq!(list["suggestions"], json!([]));
    assert_eq!(year_facts::upkeep(&db).await.unwrap(), 1);
    assert_eq!(changes().await, 0);
    // A device that was away does not write its old ones over what comes after.
    assert_eq!(change(json!(true)).await["grant"]["year_facts"], true);
    let old = Some(json!({ "version": 2, "years": [] }));
    let late = call(&site, &people.ana, "PUT", &own, old).await;
    assert_eq!((code(&late), &late.1["current"]["years"]), ((409, "version_conflict"), &json!([])));
    // It is told that they went with the yes, and were not taken out one by one.
    assert_eq!(late.1["current"]["stopped"], true);
    // The firm waits until the owner's app wrote its own again.
    let early = Some(json!({ "version": 3, "years": [{ "year": 2026, "facts": { "eopt_tier": "large" } }] }));
    assert_eq!(
        code(&call(&site, &people.ben, "PUT", &at(row, "owner-year-facts"), early).await),
        (409, "facts_waiting")
    );
    let said: Vec<String> = sqlx::query_scalar(
        "SELECT detail FROM grant_audit WHERE action = 'role_changed' AND detail LIKE 'tax facts%' ORDER BY created_at",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(said, ["tax facts on", "tax facts off", "tax facts on"]);
    let again = Some(json!({ "version": 3, "years": [{ "year": 2026, "facts": { "eopt_tier": "micro" } }] }));
    let written = call(&site, &people.ana, "PUT", &own, again).await.1;
    assert_eq!((&written["version"], written.get("stopped")), (&json!(4), None));

    assert_eq!(year_facts::upkeep(&db).await.unwrap(), 0);
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(year_facts::upkeep(&db).await.unwrap(), 1);
}

/// The word on the facts is given beside the one on returns, and goes with it.
#[sqlx::test(migrations = "./migrations")]
async fn the_facts_have_a_word_of_their_own(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.year_facts = YearFacts::On;
        config.returns_online = ReturnsOnline::On;
    });
    let people = people(&site).await;
    let said = async || call(&site, &people.ana, "GET", "/api/returns", None).await.1["facts"].clone();
    for (body, facts) in [
        (json!({ "on": false }), false),
        (json!({ "on": true }), false),
        (json!({ "on": true, "facts": true }), true),
        (json!({ "on": true }), true),
        (json!({ "on": true, "facts": false }), false),
    ] {
        assert_eq!(call(&site, &people.ana, "PUT", "/api/returns", Some(body.clone())).await.0, 200);
        assert_eq!(said().await, facts, "{body}");
    }
    let off = Site::with_config(db.clone(), |config| {
        config.year_facts = YearFacts::Off;
        config.returns_online = ReturnsOnline::On;
    });
    let list = call(&off, &people.ana, "GET", "/api/returns", None).await.1;
    assert!(list.get("facts").is_none(), "not asked where it is not offered: {list}");
}

/// Stopping, and taking back the word on the facts alone, both delete the facts and the
/// lists of forms of every tax profile at once; the lists stay where sharing by form keeps
/// them, and whatever is said while the word holds.
#[sqlx::test(migrations = "./migrations")]
async fn the_forms_go_with_the_word_on_the_facts(db: PgPool) {
    let with = |sharing: SharingForms| {
        Site::with_config(db.clone(), move |config| {
            config.year_facts = YearFacts::On;
            config.returns_online = ReturnsOnline::On;
            config.sharing_forms = sharing;
        })
    };
    let (site, by_form) = (with(SharingForms::Off), with(SharingForms::On));
    let people = people(&site).await;
    let kept = async || -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(ciphertext) FROM claim_year_facts), (SELECT count(years) FROM claim_forms)",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    let choose = async |site: &Site, body: &Value| {
        assert_eq!(call(site, &people.ana, "PUT", "/api/returns", Some(body.clone())).await.0, 200, "{body}");
    };
    for body in [json!({ "on": false }), json!({ "on": true, "facts": false })] {
        choose(&site, &json!({ "on": true, "facts": true })).await;
        for row in [people.head, people.branch] {
            for (path, years) in [
                ("forms", json!([{ "year": 2026, "forms": ["2551Q"] }])),
                ("year-facts", json!([{ "year": 2026, "facts": { "government_withholding": true } }])),
            ] {
                let path = at(row, path);
                let version = call(&site, &people.ana, "GET", &path, None).await.1["version"].clone();
                let put = json!({ "version": version, "years": years });
                assert_eq!(call(&site, &people.ana, "PUT", &path, Some(put)).await.0, 200, "{path}");
            }
        }
        choose(&site, &json!({ "on": true })).await;
        assert_eq!(kept().await, (2, 2), "the word holds");
        choose(&by_form, &body).await;
        assert_eq!(kept().await, (0, 2), "sharing by form keeps the lists: {body}");
        choose(&site, &body).await;
        assert_eq!(kept().await, (0, 0), "{body}");
    }

    // The version moved on and says why, so that a device that was away keeps its own
    // forms and writes them again.
    choose(&site, &json!({ "on": true, "facts": true })).await;
    let path = at(people.head, "forms");
    let read = call(&site, &people.ana, "GET", &path, None).await.1;
    assert_eq!((&read["version"], &read["years"], &read["stopped"]), (&json!(4), &json!([]), &json!(true)), "{read}");
    let list = |version: i32| Some(json!({ "version": version, "years": [{ "year": 2026, "forms": ["1701Q"] }] }));
    let late = call(&site, &people.ana, "PUT", &path, list(3)).await;
    assert_eq!((code(&late), &late.1["current"]["stopped"]), ((409, "version_conflict"), &json!(true)));
    // Another account waits for it, and is shown no list.
    let row = share(&by_form, people.head, "managed").await;
    let firm = call(&by_form, &people.ben, "PUT", &at(row, "owner-forms"), list(4)).await;
    assert_eq!(code(&firm), (409, "facts_waiting"), "{}", firm.1);
    let shown = call(&by_form, &people.ben, "GET", &at(row, "owner-details"), None).await.1;
    assert!(shown.get("version").is_some() && shown.get("owner_forms").is_none(), "{shown}");
    let written = call(&site, &people.ana, "PUT", &path, list(4)).await.1;
    assert_eq!((&written["version"], written.get("stopped")), (&json!(5), None), "{written}");
    // What was read at or below `began` is from before the new yes, also after later writes.
    let put = json!({ "version": 4, "years": [{ "year": 2026, "facts": { "eopt_tier": "small" } }] });
    assert_eq!(call(&site, &people.ana, "PUT", &at(people.head, "year-facts"), Some(put)).await.0, 200);
    for path in ["forms", "year-facts"] {
        let read = call(&site, &people.ana, "GET", &at(people.head, path), None).await.1;
        assert_eq!((&read["version"], &read["began"]), (&json!(5), &json!(4)), "{path}: {read}");
    }
}

/// An invite's yes comes with the share it makes, and belongs to the offer it came with.
#[sqlx::test(migrations = "./migrations")]
async fn an_invite_carries_the_yes(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let invite = async |body: Value| {
        let mut asked = json!({ "email": "ben@example.test" });
        asked.as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
        let made = call(&site, &people.ana, "POST", &at(people.head, "invites"), Some(asked)).await;
        assert_eq!(made.0, 201, "{}", made.1);
        let yes: bool = sqlx::query_scalar("SELECT year_facts FROM claim_invites").fetch_one(&db).await.unwrap();
        (made.1["invite"]["id"].as_str().unwrap().to_owned(), yes)
    };
    assert!(invite(json!({ "profile": true, "year_facts": true })).await.1);
    assert!(invite(json!({ "profile": true })).await.1, "the same offer again");
    assert!(!invite(json!({ "managed": true })).await.1, "another offer without a word on them");
    let (id, yes) = invite(json!({ "managed": true, "year_facts": true })).await;
    assert!(yes);
    let accepted = call(&site, &people.ben, "POST", &format!("/api/invites/{id}/accept"), None).await;
    assert_eq!(accepted.0, 201, "{}", accepted.1);
    let given: bool = sqlx::query_scalar("SELECT year_facts FROM claim_grants").fetch_one(&db).await.unwrap();
    assert!(given);
}
