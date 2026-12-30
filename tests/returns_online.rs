//! Whole returns kept online (docs/relay-protocol.md, section 5.6): saving
//! at a version, two devices, deleting, whose returns an account reads, the
//! setting, and what the upkeep drops. Each test gets its own database from
//! `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::base::config::ReturnsOnline;
use buwiz_cloud::filing::returns;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000444001";

fn site(db: &PgPool, online: ReturnsOnline) -> Site {
    Site::with_config(db.clone(), |config| {
        config.returns_online = online;
        config.firm_view = true;
    })
}

async fn call(site: &Site, token: &str, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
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

fn a_return(profile: Uuid, version: i64) -> Value {
    json!({
        "tax_profile_id": profile, "form": "1701Qv2018", "period": "2026Q1", "state": "draft", "version": version,
        "content": { "record": { "created_at": 1 },
            "form": { "name": "ANA SAMPLE", "tax_due": "1234.56", "rows": [{ "amount": 7 }] } },
    })
}

async fn save(site: &Site, token: &str, id: Uuid, body: &Value) -> (u16, Value) {
    call(site, token, "PUT", &format!("/api/returns/{id}"), Some(body)).await
}

/// The person keeps returns online from now on.
async fn turn_on(db: &PgPool, account: Uuid) {
    sqlx::query("UPDATE accounts SET returns_online = true WHERE id = $1").bind(account).execute(db).await.unwrap();
}

async fn ana(site: &Site) -> (Uuid, Uuid, String) {
    let (ana, _) = site.person("ana@example.test").await;
    turn_on(&site.db, ana).await;
    let claim = add_claim(&site.db, ana, ROOT, "approved").await;
    (ana, claim, app_token(&site.db, ana).await)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_device_reads_what_the_first_saved(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, laptop) = ana(&site).await;
    let phone = app_token(&db, ana).await;
    let id = Uuid::new_v4();
    let body = a_return(claim, 0);
    let (status, saved) = save(&site, &laptop, id, &body).await;
    assert_eq!((status, &saved["return"]["version"], &saved["same_return"]), (200, &json!(1), &json!([])), "{saved}");

    let (_, page) = call(&site, &phone, "GET", "/api/returns", None).await;
    let listed = &page["returns"][0];
    assert_eq!(
        (&listed["id"], &listed["tax_profile_id"], &listed["form"], &listed["period"], &listed["state"]),
        (&json!(id), &json!(claim), &json!("1701Qv2018"), &json!("2026Q1"), &json!("draft"))
    );
    assert!(listed.get("content").is_none() && page["more"] == false, "{page}");
    let (_, whole) = call(&site, &phone, "GET", &format!("/api/returns/{id}"), None).await;
    assert_eq!(whole["return"]["content"], body["content"]);

    // At rest nothing of it reads.
    let row: (Vec<u8>, String) =
        sqlx::query_as("SELECT s.ciphertext, to_jsonb(s)::text FROM saved_returns s").fetch_one(&db).await.unwrap();
    assert!(!String::from_utf8_lossy(&row.0).contains("ANA") && !row.1.contains("ANA") && !row.1.contains("1234.56"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_save_on_an_older_version_is_refused_with_the_newer_one(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    assert_eq!(save(&site, &token, id, &a_return(claim, 0)).await.0, 200);
    let mut second = a_return(claim, 1);
    second["content"]["form"]["tax_due"] = json!("99.00");
    assert_eq!(save(&site, &token, id, &second).await.1["return"]["version"], 2);
    for stale in [0, 1, 3] {
        let (status, body) = save(&site, &token, id, &a_return(claim, stale)).await;
        assert_eq!((status, &body["error"]["code"]), (409, &json!("version_conflict")), "{body}");
        assert_eq!(
            (&body["current"]["version"], &body["current"]["content"]["form"]["tax_due"]),
            (&json!(2), &json!("99.00"))
        );
    }
    // One that is not here at all: the device may hold the only copy.
    let gone = Uuid::new_v4();
    let (status, body) = save(&site, &token, gone, &a_return(claim, 4)).await;
    assert_eq!((status, &body["error"]["code"]), (409, &json!("not_stored")), "{body}");
    assert_eq!(save(&site, &token, gone, &a_return(claim, 0)).await.0, 200, "kept as new");
    // Another form under the same id, whatever its version.
    for version in [0, 2] {
        let mut other = a_return(claim, version);
        other["form"] = json!("2550Qv2024");
        let (status, body) = save(&site, &token, id, &other).await;
        assert_eq!((status, &body["error"]["code"]), (409, &json!("another_return")), "{body}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_return_made_on_two_devices_is_kept_twice_and_said(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    save(&site, &token, one, &a_return(claim, 0)).await;
    let mut amended = a_return(claim, 0);
    amended["period"] = json!("2026Q1V1");
    let (status, body) = save(&site, &token, two, &amended).await;
    assert_eq!((status, &body["same_return"]), (200, &json!([one])));
    assert_eq!(call(&site, &token, "GET", "/api/returns", None).await.1["returns"].as_array().unwrap().len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_deleted_return_leaves_a_mark_and_no_content(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
    save(&site, &token, id, &a_return(claim, 0)).await;
    save(&site, &token, other, &a_return(claim, 0)).await;
    let path = |version: i32| format!("/api/returns/{id}?version={version}");
    assert_eq!(call(&site, &token, "DELETE", &path(7), None).await.0, 409);
    for _ in 0..2 {
        let (status, body) = call(&site, &token, "DELETE", &path(1), None).await;
        assert_eq!((status, &body["return"]["version"]), (200, &json!(2)), "{body}");
    }
    let sealed: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT ciphertext FROM saved_returns WHERE id = $1").bind(id).fetch_one(&db).await.unwrap();
    assert_eq!(sealed, None);
    let (_, page) = call(&site, &token, "GET", "/api/returns", None).await;
    let marks: Vec<bool> =
        page["returns"].as_array().unwrap().iter().map(|saved| saved["deleted"].as_bool().unwrap()).collect();
    assert_eq!(marks, [false, true], "the deleted one changed last");

    // A device that was away saves its old copy: told, not brought back.
    let (status, body) = save(&site, &token, id, &a_return(claim, 1)).await;
    assert_eq!((status, &body["current"]["deleted"]), (409, &json!(true)));

    // All at once.
    let (_, body) = call(&site, &token, "DELETE", "/api/returns", None).await;
    assert_eq!(body, json!({ "deleted": 1 }));
    sqlx::query("UPDATE saved_returns SET deleted_at = now() - interval '91 days' WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    returns::upkeep(&db).await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM saved_returns").fetch_all(&db).await.unwrap();
    assert_eq!(left, [other], "marks go after 90 days");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_account_reads_its_own_returns_alone(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    save(&site, &token, id, &a_return(claim, 0)).await;

    // Ben files for the TIN through a share: his returns are his, hers hers.
    let (ben, _) = site.person("ben@example.test").await;
    let row = add_claim(&db, ben, ROOT, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(claim)
        .bind(row)
        .execute(&db)
        .await
        .unwrap();
    let ben_token = app_token(&db, ben).await;
    turn_on(&db, ben).await;
    assert_eq!(call(&site, &ben_token, "GET", "/api/returns", None).await.1["returns"], json!([]));
    assert_eq!(call(&site, &ben_token, "GET", &format!("/api/returns/{id}"), None).await.0, 404);
    assert_eq!(call(&site, &ben_token, "DELETE", &format!("/api/returns/{id}?version=1"), None).await.0, 404);
    assert_eq!(save(&site, &ben_token, Uuid::new_v4(), &a_return(claim, 0)).await.0, 404, "not his row");
    // The same id in two accounts is two returns.
    assert_eq!(save(&site, &ben_token, id, &a_return(row, 0)).await.0, 200);
    assert_eq!(call(&site, &token, "GET", &format!("/api/returns/{id}"), None).await.1["return"]["version"], 1);

    // An owner whose TIN is not verified opens no place for his either.
    sqlx::query("UPDATE tin_claims SET status = 'pending' WHERE id = $1").bind(claim).execute(&db).await.unwrap();
    let (status, body) = save(&site, &ben_token, id, &a_return(row, 1)).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!("tin_not_verified")));

    let agent = common::token(&db, ben, "an-agent", "mcp").await;
    assert_eq!(call(&site, &agent, "GET", "/api/returns", None).await.0, 403);
}

/// Nothing is kept before the person says so, and nothing after they stop,
/// from any device.
#[sqlx::test(migrations = "./migrations")]
async fn returns_are_kept_only_while_the_person_wants_it(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, laptop) = ana(&site).await;
    let phone = app_token(&db, ana).await;
    let stop = json!({ "on": false });
    let refused = async |token: &str, id: Uuid, version: i64| {
        let (status, body) = save(&site, token, id, &a_return(claim, version)).await;
        assert_eq!((status, &body["error"]["code"]), (403, &json!("returns_not_on")), "{body}");
    };
    assert_eq!(call(&site, &laptop, "PUT", "/api/returns", Some(&stop)).await, (200, json!({ "on": false })));
    refused(&laptop, Uuid::new_v4(), 0).await;
    for _ in 0..2 {
        assert_eq!(call(&site, &laptop, "PUT", "/api/returns", Some(&json!({ "on": true }))).await.0, 200);
    }
    let id = Uuid::new_v4();
    assert_eq!(save(&site, &laptop, id, &a_return(claim, 0)).await.0, 200);

    // Stopped with what is stored left there: read and deleted, not saved.
    call(&site, &laptop, "PUT", "/api/returns", Some(&stop)).await;
    refused(&phone, id, 1).await;
    let (_, page) = call(&site, &phone, "GET", "/api/returns", None).await;
    assert_eq!((&page["on"], page["returns"].as_array().unwrap().len()), (&json!(false), 1));

    // Stopped with a delete: a device that has not heard stores nothing.
    turn_on(&db, ana).await;
    assert_eq!(call(&site, &laptop, "DELETE", "/api/returns", None).await.1, json!({ "deleted": 1 }));
    refused(&phone, Uuid::new_v4(), 0).await;
    refused(&phone, id, 2).await;

    let off = self::site(&db, ReturnsOnline::Off);
    assert_eq!(call(&off, &laptop, "PUT", "/api/returns", Some(&json!({ "on": true }))).await.0, 403);
    assert_eq!(call(&off, &laptop, "PUT", "/api/returns", Some(&stop)).await.0, 200, "stopping always works");
    assert_eq!(call(&site, &laptop, "PUT", "/api/returns", Some(&json!({}))).await.0, 400);
    let agent = common::token(&db, ana, "an-agent", "mcp").await;
    for body in [json!({ "on": true }), stop] {
        assert_eq!(call(&site, &agent, "PUT", "/api/returns", Some(&body)).await.0, 403);
    }
}

/// Stopping takes the online copies away and no device's own; a return
/// deleted for good goes from every device.
#[sqlx::test(migrations = "./migrations")]
async fn a_mark_says_whether_the_return_or_only_its_online_copy_went(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let [deleted, kept, later] = [0; 3].map(|_| Uuid::new_v4());
    for id in [deleted, kept, later] {
        assert_eq!(save(&site, &token, id, &a_return(claim, 0)).await.0, 200);
    }
    call(&site, &token, "DELETE", &format!("/api/returns/{deleted}?version=1"), None).await;
    assert_eq!(call(&site, &token, "DELETE", "/api/returns", None).await.1, json!({ "deleted": 2 }));
    let marks = async || -> Vec<(Uuid, bool)> {
        let (_, page) = call(&site, &token, "GET", "/api/returns", None).await;
        let marks = page["returns"].as_array().unwrap().iter();
        marks
            .map(|mark| {
                assert_eq!(mark["deleted"], true, "{mark}");
                (mark["id"].as_str().unwrap().parse().unwrap(), mark["stopped"].as_bool().unwrap())
            })
            .collect()
    };
    let read = marks().await;
    assert!(read.contains(&(deleted, false)) && read.contains(&(kept, true)) && read.contains(&(later, true)));

    // Deleted on a device after that: for every device.
    let (status, _) = call(&site, &token, "DELETE", &format!("/api/returns/{later}?version=1"), None).await;
    assert_eq!(status, 200);
    assert!(marks().await.contains(&(later, false)));

    // On again: the device's own copy goes online as before.
    turn_on(&db, ana).await;
    let (status, saved) = save(&site, &token, kept, &a_return(claim, 2)).await;
    assert_eq!((status, &saved["return"]["deleted"], &saved["return"]["version"]), (200, &json!(false), &json!(3)));
    call(&site, &token, "DELETE", &format!("/api/returns/{kept}?version=3"), None).await;
    assert!(marks().await.contains(&(kept, false)));
}

/// Returns that come back with their TIN did not change.
#[sqlx::test(migrations = "./migrations")]
async fn the_list_starts_over_when_a_tin_comes_back(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await;
    sqlx::query("UPDATE saved_returns SET changed_at = now() - interval '1 day'").execute(&db).await.unwrap();
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    let read = async |page: &Value| {
        let since = page["next"].as_str().unwrap().replace('=', "%3D");
        call(&site, &token, "GET", &format!("/api/returns?since={since}"), None).await.1
    };
    let (_, page) = call(&site, &token, "GET", "/api/returns", None).await;
    let page = read(&page).await;
    assert_eq!(page["returns"], json!([]));
    add_claim(&db, ana, ROOT, "unverified").await;
    let page = read(&page).await;
    assert_eq!(page["returns"].as_array().unwrap().len(), 1);
    assert_eq!(read(&page).await["returns"], json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_save_the_server_cannot_keep_is_refused(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut body = a_return(claim, 0);
        change(&mut body);
        body
    };
    let cases = [
        (400, "bad_state", changed(&|body| body["state"] = json!("sending"))),
        (400, "bad_return", changed(&|body| body["period"] = json!("first quarter"))),
        (400, "bad_version", changed(&|body| body["version"] = json!(-1))),
        (400, "bad_request", changed(&|body| body["content"] = json!("text"))),
        (400, "bad_request", changed(&|body| body["content"] = json!({ "form": {} }))),
        (400, "device_field", changed(&|body| body["content"]["filed"] = json!({ "submitted_at": 1 }))),
        (
            400,
            "bad_paid",
            changed(&|body| {
                body["state"] = json!("filed");
                body["content"]["filed"] = json!({ "paid": true });
            }),
        ),
        (400, "bad_request", changed(&|body| body["more"] = json!(1))),
        (400, "device_field", changed(&|body| body["content"]["form"]["queue_authorization"] = json!({ "at": 1 }))),
        (
            413,
            "return_too_large",
            changed(&|body| body["content"]["form"]["note"] = json!("x".repeat(returns::MAX_BYTES))),
        ),
        (
            413,
            "return_too_large",
            changed(&|body| body["content"]["form"]["note"] = json!("x".repeat(3 * returns::MAX_BYTES))),
        ),
    ];
    for (status, code, body) in cases {
        let (got, answer) = save(&site, &token, Uuid::new_v4(), &body).await;
        assert_eq!((got, answer["error"]["code"].as_str()), (status, Some(code)), "{answer}");
    }
    // A TIN that nobody verified yet keeps its returns on the device.
    sqlx::query("UPDATE tin_claims SET status = 'pending' WHERE id = $1").bind(claim).execute(&db).await.unwrap();
    let (status, answer) = save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await;
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("tin_not_verified")), "{answer}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM saved_returns").fetch_one(&db).await.unwrap();
    assert_eq!(rows, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_setting_says_whose_returns_are_kept_and_deleting_always_works(db: PgPool) {
    let (off, test, on) = (site(&db, ReturnsOnline::Off), site(&db, ReturnsOnline::Test), site(&db, ReturnsOnline::On));
    let (ana, claim, token) = ana(&on).await;
    let id = Uuid::new_v4();
    assert_eq!(save(&on, &token, id, &a_return(claim, 0)).await.0, 200);
    for site in [&off, &test] {
        let (status, body) = call(site, &token, "GET", "/api/returns", None).await;
        assert_eq!((status, &body["error"]["code"]), (403, &json!("returns_off")));
        assert_eq!(save(site, &token, id, &a_return(claim, 1)).await.0, 403);
    }
    assert_eq!(call(&off, &token, "DELETE", &format!("/api/returns/{id}?version=1"), None).await.0, 200);
    sqlx::query("UPDATE accounts SET test_account = true WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    assert_eq!(call(&test, &token, "GET", "/api/returns", None).await.0, 200);
    assert_eq!(call(&off, &token, "GET", "/api/returns", None).await.0, 403);
}

#[sqlx::test(migrations = "./migrations")]
async fn returns_wait_30_days_for_a_removed_tin_and_go_with_the_account(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    save(&site, &token, id, &a_return(claim, 0)).await;
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    returns::upkeep(&db).await.unwrap();
    assert_eq!(call(&site, &token, "GET", "/api/returns", None).await.1["returns"], json!([]), "not shown");
    // Added again: there as before.
    let again = add_claim(&db, ana, ROOT, "unverified").await;
    returns::upkeep(&db).await.unwrap();
    let (_, page) = call(&site, &token, "GET", "/api/returns", None).await;
    assert_eq!(page["returns"][0]["tax_profile_id"], json!(again));

    sqlx::query("DELETE FROM tin_claims WHERE id = $1").bind(again).execute(&db).await.unwrap();
    returns::upkeep(&db).await.unwrap();
    sqlx::query("UPDATE saved_returns SET tin_gone_at = tin_gone_at - interval '31 days'").execute(&db).await.unwrap();
    returns::upkeep(&db).await.unwrap();
    let rows =
        async || -> i64 { sqlx::query_scalar("SELECT count(*) FROM saved_returns").fetch_one(&db).await.unwrap() };
    assert_eq!(rows().await, 0);

    let row = add_claim(&db, ana, ROOT, "approved").await;
    assert_eq!(save(&site, &token, id, &a_return(row, 0)).await.0, 200);
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    assert_eq!(rows().await, 0);
}

/// Ben's own row of ana's TIN and the live share to file that joins them.
async fn shared(site: &Site, owner_claim: Uuid) -> (Uuid, Uuid, Uuid, String) {
    let (ben, _) = site.person("ben@example.test").await;
    let row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let grant: Uuid = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(owner_claim)
    .bind(row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    (ben, row, grant, app_token(&site.db, ben).await)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_views_what_the_owner_chose_and_changes_nothing(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let (income, vat) = (Uuid::new_v4(), Uuid::new_v4());
    save(&site, &token, income, &a_return(claim, 0)).await;
    let mut other = a_return(claim, 0);
    other["form"] = json!("2550Qv2024");
    other["period"] = json!("122026Q1");
    save(&site, &token, vat, &other).await;
    let (_, row, grant, firm) = shared(&site, claim).await;
    let list = format!("/api/tax-profiles/{row}/owner-returns");
    let choose = async |body: Value| {
        call(&site, &token, "PUT", &format!("/api/tax-profiles/{claim}/grants/{grant}/returns"), Some(&body)).await
    };
    let seen = async || -> Vec<Uuid> {
        let (status, page) = call(&site, &firm, "GET", &list, None).await;
        assert_eq!(status, 200, "{page}");
        page["returns"].as_array().unwrap().iter().map(|saved| saved["id"].as_str().unwrap().parse().unwrap()).collect()
    };
    assert_eq!(call(&site, &firm, "GET", &list, None).await.0, 404, "a share alone shows nothing");

    let (status, body) = choose(json!({ "view": "forms", "forms": ["1701Q"] })).await;
    assert_eq!((status, &body["grant"]["returns"]), (200, &json!({ "view": "forms", "forms": ["1701Q"] })), "{body}");
    assert_eq!(seen().await, [income]);
    let (_, whole) = call(&site, &firm, "GET", &format!("{list}/{income}"), None).await;
    assert_eq!(
        (&whole["return"]["tax_profile_id"], &whole["return"]["content"]["form"]["name"]),
        (&json!(row), &json!("ANA SAMPLE"))
    );
    assert_eq!(call(&site, &firm, "GET", &format!("{list}/{vat}"), None).await.0, 404, "as if it did not exist");
    let (_, profiles) = call(&site, &firm, "GET", "/api/tax-profiles?include=all", None).await;
    assert_eq!(profiles["profiles"][0]["shared"]["returns"]["forms"], json!(["1701Q"]));

    // View only: the firm's own calls never reach the owner's return.
    assert_eq!(call(&site, &firm, "DELETE", &format!("/api/returns/{income}?version=1"), None).await.0, 404);
    assert_eq!(call(&site, &firm, "GET", &format!("/api/returns/{income}"), None).await.0, 404);

    assert_eq!(choose(json!({ "view": "all" })).await.0, 200);
    assert_eq!(choose(json!({ "view": "all" })).await.0, 200, "again, which writes no second line");
    assert_eq!(seen().await, [income, vat]);
    assert_eq!(choose(json!({ "view": "none" })).await.1["grant"]["returns"], json!({ "view": "none", "forms": [] }));
    assert_eq!(call(&site, &firm, "GET", &format!("{list}/{income}"), None).await.0, 404);
    let lines: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM grant_audit WHERE action = 'returns_view' ORDER BY created_at")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(lines, ["1701Q", "all", "none"]);

    // The end of the share ends the view.
    choose(json!({ "view": "all" })).await;
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(call(&site, &firm, "GET", &list, None).await.0, 404);
}

/// With `FIRM_VIEW` off nothing is offered, given or read, on the app's side
/// or on My TINs, and what was given before can be taken back.
#[sqlx::test(migrations = "./migrations")]
async fn without_the_setting_no_firm_views_returns(db: PgPool) {
    let on = site(&db, ReturnsOnline::On);
    let off = Site::with_config(db.clone(), |config| config.returns_online = ReturnsOnline::On);
    let (ana, claim, token) = ana(&off).await;
    save(&off, &token, Uuid::new_v4(), &a_return(claim, 0)).await;
    let (_, row, grant, firm) = shared(&off, claim).await;
    let (path, cookie) = (format!("/api/tax-profiles/{claim}/grants/{grant}/returns"), off.person_session(ana).await);
    let choose = async |site: &Site, view: &str| call(site, &token, "PUT", &path, Some(&json!({ "view": view }))).await;
    let offered = async |site: &Site| {
        let grants = call(site, &token, "GET", &format!("/api/tax-profiles/{claim}/grants"), None).await.1;
        let page = text(site.get("/tins", &cookie).await).await;
        (grants["grants"][0]["returns"].clone(), page.contains("Choose the returns they can view"))
    };
    let web = format!("/tins/claims/{claim}/grants/{grant}/returns");
    let list = format!("/api/tax-profiles/{row}/owner-returns");

    assert_eq!(offered(&on).await, (json!({ "view": "none", "forms": [] }), true));
    assert_eq!(offered(&off).await, (Value::Null, false));
    let (status, answer) = choose(&off, "all").await;
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("returns_off")), "{answer}");
    assert!(location(&off.post(&web, &cookie, "view=all").await).contains("share_returns_not_kept"));
    assert_eq!(call(&off, &firm, "GET", &list, None).await.0, 404);

    assert_eq!(choose(&on, "all").await.0, 200);
    assert_eq!(call(&on, &firm, "GET", &list, None).await.0, 200);
    assert_eq!(call(&off, &firm, "GET", &list, None).await.0, 404, "given before, not read now");
    let shown = async |site: &Site| {
        call(site, &firm, "GET", "/api/tax-profiles?include=all", None).await.1["profiles"][0]["shared"]["returns"]
            .clone()
    };
    assert_eq!((shown(&on).await["view"].clone(), shown(&off).await), (json!("all"), Value::Null));
    assert_eq!(choose(&off, "none").await.0, 200);
    assert_eq!(call(&on, &firm, "GET", &list, None).await.0, 404);
}

/// Who stops shows returns to nobody, also after a new start.
#[sqlx::test(migrations = "./migrations")]
async fn a_new_start_shows_nothing_until_the_owner_chooses_again(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let (_, row, grant, firm) = shared(&site, claim).await;
    let choice = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
    let list = format!("/api/tax-profiles/{row}/owner-returns");
    for (method, body) in [("PUT", Some(json!({ "on": false }))), ("DELETE", None)] {
        assert_eq!(call(&site, &token, "PUT", &choice, Some(&json!({ "view": "all" }))).await.0, 200);
        assert_eq!(call(&site, &firm, "GET", &list, None).await.0, 200);
        assert_eq!(call(&site, &token, method, "/api/returns", body.as_ref()).await.0, 200);
        turn_on(&db, ana).await;
        assert_eq!(call(&site, &firm, "GET", &list, None).await.0, 404, "{method}");
    }
    let lines: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM grant_audit WHERE action = 'returns_view' ORDER BY created_at")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(lines, ["all", "none", "all", "none"]);
}

/// Returns of a form that the owner adds did not change.
#[sqlx::test(migrations = "./migrations")]
async fn the_shown_list_starts_over_when_the_owner_shows_more(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await;
    sqlx::query("UPDATE saved_returns SET changed_at = now() - interval '1 day'").execute(&db).await.unwrap();
    let (_, row, grant, firm) = shared(&site, claim).await;
    let choice = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
    call(&site, &token, "PUT", &choice, Some(&json!({ "view": "forms", "forms": ["2550Q"] }))).await;
    let list = format!("/api/tax-profiles/{row}/owner-returns");
    let (_, page) = call(&site, &firm, "GET", &list, None).await;
    let since = |page: &Value| format!("{list}?since={}", page["next"].as_str().unwrap().replace('=', "%3D"));
    let (_, page) = call(&site, &firm, "GET", &since(&page), None).await;
    assert_eq!(page["returns"], json!([]));
    call(&site, &token, "PUT", &choice, Some(&json!({ "view": "forms", "forms": ["2550Q", "1701Q"] }))).await;
    let (_, page) = call(&site, &firm, "GET", &since(&page), None).await;
    assert_eq!(page["returns"].as_array().unwrap().len(), 1);
    assert_eq!(call(&site, &firm, "GET", &since(&page), None).await.1["returns"], json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn only_the_owner_chooses_and_only_what_there_is(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let (ben, row, grant, firm) = shared(&site, claim).await;
    turn_on(&db, ben).await;
    let path = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
    let all = json!({ "view": "all" });
    assert_eq!(call(&site, &firm, "PUT", &path, Some(&all)).await.0, 404);
    let own_row = format!("/api/tax-profiles/{row}/grants/{grant}/returns");
    assert_eq!(call(&site, &firm, "PUT", &own_row, Some(&all)).await.0, 404);
    for (code, body) in [
        ("bad_view", json!({ "view": "some" })),
        ("bad_view", json!({ "view": "forms" })),
        ("bad_view", json!({ "view": "all", "forms": ["1701Q"] })),
        ("bad_form", json!({ "view": "forms", "forms": ["1701Qv2018"] })),
        ("bad_request", json!({ "forms": ["1701Q"] })),
    ] {
        let (status, answer) = call(&site, &token, "PUT", &path, Some(&body)).await;
        assert_eq!((status, answer["error"]["code"].as_str()), (400, Some(code)), "{body}");
    }

    // While returns are off nothing is given, and what was given can go.
    let off = self::site(&db, ReturnsOnline::Off);
    assert_eq!(call(&off, &token, "PUT", &path, Some(&all)).await.0, 403);
    assert_eq!(call(&off, &token, "PUT", &path, Some(&json!({ "view": "none" }))).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_shows_who_views_returns_and_stops_it(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let (_, _, grant, _) = shared(&site, claim).await;
    let cookie = site.person_session(ana).await;
    let page = async || text(site.get("/tins", &cookie).await).await;
    assert!(!page().await.contains("Stop showing returns"));
    let path = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
    call(&site, &token, "PUT", &path, Some(&json!({ "view": "forms", "forms": ["2550Q", "1701Q"] }))).await;
    let shown = page().await;
    assert!(shown.contains("Can view your returns: 1701Q, 2550Q") && shown.contains("Stop showing returns"));
    let answer = site.post(&format!("/tins/claims/{claim}/grants/{grant}/returns/stop"), &cookie, "").await;
    assert!(location(&answer).contains("share_returns_off"));
    assert!(!page().await.contains("Stop showing returns"));
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_lets_the_owner_choose_what_is_viewed(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, _) = ana(&site).await;
    let (ben, _, grant, _) = shared(&site, claim).await;
    turn_on(&db, ben).await;
    let cookie = site.person_session(ana).await;
    let path = format!("/tins/claims/{claim}/grants/{grant}/returns");
    let choose = async |cookie: &str, body: &str| location(&site.post(&path, cookie, body).await).to_owned();
    let chosen = async || -> (String, Vec<String>) {
        sqlx::query_as("SELECT returns_view, returns_forms FROM claim_grants WHERE id = $1")
            .bind(grant)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let page = async || text(site.get("/tins", &cookie).await).await;
    assert!(page().await.contains("Choose the returns they can view"));

    assert!(choose(&cookie, "view=forms&form=2550Q&form=1701Q").await.contains("share_returns_on"));
    assert_eq!(chosen().await, ("forms".to_owned(), vec!["1701Q".to_owned(), "2550Q".to_owned()]));
    assert!(page().await.contains("Can view your returns: 1701Q, 2550Q"));
    for body in ["view=forms", "view=forms&form=1701Qv2018"] {
        assert!(choose(&cookie, body).await.contains("share_returns_no_form"), "{body}");
    }
    assert!(choose(&cookie, "view=some").await.contains("share_gone"));
    assert!(choose(&site.person_session(ben).await, "view=all").await.contains("share_gone"));
    assert_eq!(chosen().await.0, "forms", "nothing of these changed it");

    // The boxes still ticked do not count beside another view.
    assert!(choose(&cookie, "view=all&form=1701Q").await.contains("share_returns_on"));
    assert_eq!(chosen().await, ("all".to_owned(), Vec::new()));

    // With returns no longer kept online nothing is offered or given, and
    // what was given can go.
    sqlx::query("UPDATE accounts SET returns_online = false WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    assert!(!page().await.contains("Choose the returns they can view"));
    assert!(choose(&cookie, "view=forms&form=1701Q").await.contains("share_returns_not_kept"));
    assert_eq!(chosen().await.0, "all");
    assert!(choose(&cookie, "view=none").await.contains("share_returns_off"));
    assert_eq!(chosen().await.0, "none");
}

/// Saves and deletes take turns, so nothing deleted is stored again,
/// whichever comes first.
#[sqlx::test(migrations = "./migrations")]
async fn a_save_never_brings_a_deleted_return_back(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let live = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM saved_returns WHERE deleted_at IS NULL").fetch_one(&db).await.unwrap()
    };
    let after = async |millis| tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
    for all in [true, false] {
        for save_first in [true, false] {
            let id = Uuid::new_v4();
            turn_on(&db, ana).await;
            assert_eq!(save(&site, &token, id, &a_return(claim, 0)).await.0, 200);
            // Another change of the account's returns is under way: both wait.
            let mut turn = db.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 37))")
                .bind(ana.to_string())
                .execute(&mut *turn)
                .await
                .unwrap();
            let saving = async {
                after(if save_first { 0 } else { 300 }).await;
                save(&site, &token, id, &a_return(claim, 1)).await.0
            };
            let deleting = async {
                after(if save_first { 300 } else { 0 }).await;
                let path = if all { "/api/returns".to_owned() } else { format!("/api/returns/{id}?version=1") };
                call(&site, &token, "DELETE", &path, None).await.0
            };
            let ending = async {
                after(900).await;
                let waiting = live().await;
                turn.commit().await.unwrap();
                waiting
            };
            let (saved, deleted, waiting) = tokio::join!(saving, deleting, ending);
            assert_eq!(waiting, 1, "the delete waits for its turn");
            // Whichever had its turn first. One return's delete names the
            // version it read, so a save before it keeps the return.
            let wanted = match (all, saved) {
                (false, 200) => (409, 1),
                (true, 200 | 403) | (false, 409) => (200, 0),
                other => panic!("{other:?}"),
            };
            assert_eq!((deleted, live().await), wanted, "{all} {save_first} {saved}");
            call(&site, &token, "DELETE", "/api/returns", None).await;
        }
    }
}

/// With `RETURNS_ONLINE_START` on, who has not chosen keeps returns online,
/// and who stopped does not.
#[sqlx::test(migrations = "./migrations")]
async fn a_setting_says_how_an_account_starts(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.returns_online_start = true;
    });
    let (ana, claim, token) = ana(&site).await;
    sqlx::query("UPDATE accounts SET returns_online = NULL WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    assert_eq!(call(&site, &token, "GET", "/api/returns", None).await.1["on"], true);
    assert_eq!(save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await.0, 200);
    for (method, body) in [("DELETE", None), ("PUT", Some(json!({ "on": false })))] {
        assert_eq!(call(&site, &token, method, "/api/returns", body.as_ref()).await.0, 200);
        assert_eq!(call(&site, &token, "GET", "/api/returns", None).await.1["on"], false);
        assert_eq!(save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await.0, 403, "stopped stays stopped");
        turn_on(&db, ana).await;
    }
}

/// Changes that wait for their turn hold no connection, so everybody else is
/// served meanwhile, and they end with `busy`.
#[sqlx::test(migrations = "./migrations")]
async fn many_saves_of_one_account_keep_nobody_waiting(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let mut turn = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 37))")
        .bind(ana.to_string())
        .execute(&mut *turn)
        .await
        .unwrap();
    let body = a_return(claim, 0);
    let saves = futures_util::future::join_all((0..20).map(|_| save(&site, &token, Uuid::new_v4(), &body)));
    let reading = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let asked = std::time::Instant::now();
        let (status, _) = call(&site, &token, "GET", "/api/returns", None).await;
        (status, asked.elapsed() < std::time::Duration::from_secs(3))
    };
    let (saved, read) = tokio::join!(saves, reading);
    assert_eq!(read, (200, true), "read while the saves wait");
    assert!(saved.iter().all(|(status, body)| (*status, &body["error"]["code"]) == (503, &json!("busy"))), "{saved:?}");
    turn.rollback().await.unwrap();
    assert_eq!(save(&site, &token, Uuid::new_v4(), &body).await.0, 200);
}

/// Who stops keeping returns online shows none from then on, also when a
/// choice was on its way.
#[sqlx::test(migrations = "./migrations")]
async fn a_choice_never_outlives_a_stop_at_the_same_time(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let (_, _, grant, _) = shared(&site, claim).await;
    let cookie = site.person_session(ana).await;
    for web in [true, false] {
        turn_on(&db, ana).await;
        // The stop has its turn, and the choice comes before it ends.
        let mut stop = db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 37))")
            .bind(ana.to_string())
            .execute(&mut *stop)
            .await
            .unwrap();
        let choosing = async {
            if web {
                let path = format!("/tins/claims/{claim}/grants/{grant}/returns");
                location(&site.post(&path, &cookie, "view=all").await).to_owned()
            } else {
                let path = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
                call(&site, &token, "PUT", &path, Some(&json!({ "view": "all" }))).await.1.to_string()
            }
        };
        let stopping = async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            sqlx::query("UPDATE accounts SET returns_online = false WHERE id = $1")
                .bind(ana)
                .execute(&mut *stop)
                .await
                .unwrap();
            stop.commit().await.unwrap();
        };
        let (answer, ()) = tokio::join!(choosing, stopping);
        assert!(answer.contains(if web { "share_returns_not_kept" } else { "returns_not_on" }), "{answer}");
        let view: String = sqlx::query_scalar("SELECT returns_view FROM claim_grants WHERE id = $1")
            .bind(grant)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(view, "none");
    }
}

/// The person's own mark goes to the other devices, as a version like any
/// other. A box of a form may have the same name.
#[sqlx::test(migrations = "./migrations")]
async fn a_return_is_marked_paid(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (_, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    let filed = |version, filed: Value| {
        let mut body = a_return(claim, version);
        body["state"] = json!("filed");
        body["content"]["filed"] = filed;
        body["content"]["form"]["paid"] = json!("12.00");
        body
    };
    let at = "2026-12-29T05:00:00+00:00";
    assert_eq!(save(&site, &token, id, &filed(0, json!({ "submitted_payload": "sent" }))).await.0, 200);
    for (version, paid) in [(1, true), (2, false)] {
        let mark = json!({ "paid": paid, "changed_at": at });
        let body = filed(version, json!({ "submitted_payload": "sent", "paid": mark }));
        assert_eq!(save(&site, &token, id, &body).await.0, 200);
        let (_, whole) = call(&site, &token, "GET", &format!("/api/returns/{id}"), None).await;
        assert_eq!(whole["return"]["content"]["filed"]["paid"], mark);
    }
    for mark in [
        json!(true),
        json!({ "paid": "yes", "changed_at": at }),
        json!({ "paid": true, "changed_at": at, "receipt": "x" }),
    ] {
        let answer = save(&site, &token, id, &filed(3, json!({ "paid": mark }))).await;
        assert_eq!((answer.0, &answer.1["error"]["code"]), (400, &json!("bad_paid")), "{mark}");
    }
    let hidden = json!({ "paid": { "paid": true, "payment_receipt_path": "/a" } });
    assert_eq!(save(&site, &token, id, &filed(3, hidden)).await.1["error"]["code"], "device_field");
}

/// `none` says that the choice is offered here; without it an app shows none.
#[sqlx::test(migrations = "./migrations")]
async fn the_owners_list_says_whether_returns_can_be_shown(db: PgPool) {
    let on = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&on).await;
    let (_, _, _, firm) = shared(&on, claim).await;
    let list = format!("/api/tax-profiles/{claim}/grants");
    let returns = async |site: &Site| call(site, &token, "GET", &list, None).await.1["grants"][0]["returns"].clone();
    assert_eq!(returns(&on).await, json!({ "view": "none", "forms": [] }));
    let (_, profiles) = call(&on, &firm, "GET", "/api/tax-profiles?include=all", None).await;
    assert_eq!(profiles["profiles"][0]["shared"]["returns"], Value::Null, "nothing is shown");
    assert_eq!(returns(&site(&db, ReturnsOnline::Off)).await, Value::Null);

    // Chosen on the website, read in the app.
    let grant = call(&on, &token, "GET", &list, None).await.1["grants"][0]["id"].as_str().unwrap().to_owned();
    let cookie = on.person_session(ana).await;
    on.post(&format!("/tins/claims/{claim}/grants/{grant}/returns"), &cookie, "view=forms&form=1701Q").await;
    assert_eq!(returns(&on).await, json!({ "view": "forms", "forms": ["1701Q"] }));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_return_keeps_its_tin_and_form(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    save(&site, &token, id, &a_return(claim, 0)).await;
    let mut form = a_return(claim, 1);
    form["form"] = json!("2550Qv2024");
    let other_tin = add_claim(&db, ana, "000444002", "approved").await;
    for body in [form, a_return(other_tin, 1)] {
        let (status, answer) = save(&site, &token, id, &body).await;
        assert_eq!((status, &answer["error"]["code"]), (409, &json!("another_return")), "{answer}");
    }
    let mut period = a_return(claim, 1);
    period["period"] = json!("2026Q2");
    assert_eq!(save(&site, &token, id, &period).await.0, 200, "the period of a draft may change");

    // Its mark keeps them too.
    call(&site, &token, "DELETE", &format!("/api/returns/{id}?version=2"), None).await;
    let mut other = a_return(claim, 3);
    other["form"] = json!("2550Qv2024");
    assert_eq!(save(&site, &token, id, &other).await.1["error"]["code"], "another_return");
    assert_eq!(save(&site, &token, id, &a_return(claim, 3)).await.0, 200, "back as what it was");
}

#[sqlx::test(migrations = "./migrations")]
async fn there_is_an_end_to_what_an_account_keeps(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let fill = async |rows: i32, size: i64, deleted: bool| {
        sqlx::query("DELETE FROM saved_returns").execute(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family,
                 period_key, state, version, size_bytes, nonce, ciphertext, deleted_at, written_by)
             SELECT $1, gen_random_uuid(), $2, '00000', '1601C', '012026', '1601C', '012026', 'draft', 1, $4,
                    CASE WHEN NOT $5 THEN decode(repeat('01', 12), 'hex') END,
                    CASE WHEN NOT $5 THEN decode('02', 'hex') END, CASE WHEN $5 THEN now() END, $1
             FROM generate_series(1, $3)",
        )
        .bind(ana)
        .bind(ROOT)
        .bind(rows)
        .bind(size as i32)
        .bind(deleted)
        .execute(&db)
        .await
        .unwrap();
    };
    for (rows, size, deleted, code) in [
        (2_000, 1, false, "too_many_returns"),
        (6_000, 0, true, "too_many_returns"),
        (1, returns::MAX_ACCOUNT_BYTES, false, "storage_full"),
    ] {
        fill(rows, size, deleted).await;
        let (status, body) = save(&site, &token, Uuid::new_v4(), &a_return(claim, 0)).await;
        assert_eq!((status, &body["error"]["code"]), (409, &json!(code)));
    }
}

/// Saves count for the account, reads for each sign-in.
#[sqlx::test(migrations = "./migrations")]
async fn an_account_has_one_limit_of_saves(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, laptop) = ana(&site).await;
    let phone = app_token(&db, ana).await;
    let now = time::OffsetDateTime::now_utc();
    for _ in 0..2_000 {
        site.state.profile_limits.return_saves.check(ana, now).unwrap();
    }
    let id = Uuid::new_v4();
    for token in [&laptop, &phone] {
        assert_eq!(save(&site, token, id, &a_return(claim, 0)).await.0, 429);
    }
    // Taking back never waits for that hour.
    assert_eq!(call(&site, &phone, "DELETE", &format!("/api/returns/{id}?version=1"), None).await.0, 404);
    for _ in 0..2_000 {
        let _ = site.state.profile_limits.return_deletes.check(ana, now);
    }
    assert_eq!(call(&site, &phone, "DELETE", &format!("/api/returns/{id}?version=1"), None).await.0, 429);
    assert_eq!(call(&site, &phone, "DELETE", "/api/returns", None).await.0, 200);
    let grant: Uuid = sqlx::query_scalar("SELECT grant_id FROM oauth_access_tokens WHERE token_hash = $1")
        .bind(buwiz_cloud::base::crypto::hash(&laptop))
        .fetch_one(&db)
        .await
        .unwrap();
    for _ in 0..3_000 {
        site.state.profile_limits.returns.check(grant, now).unwrap();
    }
    assert_eq!(call(&site, &laptop, "GET", "/api/returns", None).await.0, 429);
    assert_eq!(call(&site, &phone, "GET", "/api/returns", None).await.0, 200);
}

/// Every call is the app's alone, and a practice account is no test account.
#[sqlx::test(migrations = "./migrations")]
async fn no_agent_and_no_practice_account_keeps_returns(db: PgPool) {
    let on = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&on).await;
    let id = Uuid::new_v4();
    assert_eq!(save(&on, &token, id, &a_return(claim, 0)).await.0, 200);
    let agent = common::token(&db, ana, "an-agent", "mcp").await;
    let one = format!("/api/returns/{id}");
    assert_eq!(save(&on, &agent, id, &a_return(claim, 1)).await.0, 403);
    let deleting = format!("{one}?version=1");
    for (method, path) in [("GET", one.as_str()), ("DELETE", &deleting), ("DELETE", "/api/returns")] {
        assert_eq!(call(&on, &agent, method, path, None).await.0, 403, "{method} {path}");
    }
    assert_eq!(call(&on, &token, "GET", &one, None).await.1["return"]["version"], 1, "still there");

    make_practice(&db, ana).await;
    let test = self::site(&db, ReturnsOnline::Test);
    assert_eq!(call(&test, &token, "GET", "/api/returns", None).await.1["error"]["code"], "returns_off");
}

/// What ends or narrows a view: the switch for either account, the owner's
/// or the reader's row or account, and leaving. An agent never reads one.
#[sqlx::test(migrations = "./migrations")]
async fn a_view_ends_with_whatever_it_stands_on(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let (ana, claim, token) = ana(&site).await;
    let id = Uuid::new_v4();
    save(&site, &token, id, &a_return(claim, 0)).await;
    let (ben, row, grant, firm) = shared(&site, claim).await;
    let choice = format!("/api/tax-profiles/{claim}/grants/{grant}/returns");
    let all = json!({ "view": "all" });
    let agents = common::token(&db, ana, "an-agent", "mcp").await;
    assert_eq!(call(&site, &agents, "PUT", &choice, Some(&all)).await.0, 403);
    assert_eq!(call(&site, &token, "PUT", &choice, Some(&all)).await.0, 200);

    let list = format!("/api/tax-profiles/{row}/owner-returns");
    let paths = [list.clone(), format!("{list}/{id}")];
    let answers = async |site: &Site, token: &str, wanted: u16, why: &str| {
        for path in &paths {
            assert_eq!(call(site, token, "GET", path, None).await.0, wanted, "{why}: {path}");
        }
    };
    let run = async |sql: &str, id: Uuid| {
        sqlx::query(sql).bind(id).execute(&db).await.unwrap();
    };
    answers(&site, &firm, 200, "shown").await;
    answers(&site, &common::token(&db, ben, "an-agent", "mcp").await, 403, "an agent").await;
    answers(&self::site(&db, ReturnsOnline::Off), &firm, 403, "off").await;

    let test = self::site(&db, ReturnsOnline::Test);
    answers(&test, &firm, 403, "no test account").await;
    run("UPDATE accounts SET test_account = true WHERE id = $1", ben).await;
    answers(&test, &firm, 404, "the owner is no test account").await;
    run("UPDATE accounts SET test_account = true WHERE id = $1", ana).await;
    answers(&test, &firm, 200, "both are").await;

    for (ending, undoing, id) in [
        (
            "UPDATE accounts SET returns_online = false WHERE id = $1",
            "UPDATE accounts SET returns_online = true WHERE id = $1",
            ana,
        ),
        (
            "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'spam' WHERE id = $1",
            "UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1",
            ana,
        ),
        (
            "UPDATE tin_claims SET status = 'pending' WHERE id = $1",
            "UPDATE tin_claims SET status = 'approved' WHERE id = $1",
            claim,
        ),
        (
            "UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1",
            "UPDATE tin_claims SET status = 'unverified', removed_at = NULL, verified_by = NULL WHERE id = $1",
            row,
        ),
        (
            "UPDATE claim_grants SET left_at = now() WHERE id = $1",
            "UPDATE claim_grants SET left_at = NULL WHERE id = $1",
            grant,
        ),
    ] {
        run(ending, id).await;
        answers(&site, &firm, 404, ending).await;
        run(undoing, id).await;
        answers(&site, &firm, 200, undoing).await;
    }

    run("UPDATE accounts SET returns_online = false WHERE id = $1", ana).await;
    assert_eq!(call(&site, &token, "PUT", &choice, Some(&all)).await.1["error"]["code"], "returns_not_on");
    turn_on(&db, ana).await;
    make_practice(&db, ana).await;
    assert_eq!(call(&site, &token, "PUT", &choice, Some(&all)).await.0, 403, "a practice account shows nothing");
    assert_eq!(call(&site, &token, "PUT", &choice, Some(&json!({ "view": "none" }))).await.0, 200, "but takes it back");
}
