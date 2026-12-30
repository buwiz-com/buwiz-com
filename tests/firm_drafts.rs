//! Drafts that an account of a share keeps in the owner's account
//! (docs/relay-protocol.md, section 5.6): who may keep and read one, what the
//! owner sees and deletes, and what happens when the share ends or the return
//! is filed. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::base::config::{FilingRecord, HandOver, ReturnsOnline, SharingForms};
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::firm_drafts;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555044";
const SENT: &str = "<?xml version='1.0'?><made-up>7</made-up>";

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.sharing_forms = SharingForms::On;
        config.filing_record = FilingRecord::Warn;
        config.hand_over = HandOver::On;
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

async fn run(db: &PgPool, sql: &str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(db).await.unwrap();
}

/// Ana owns the TIN and keeps returns online; Ben's firm may prepare 1701Q
/// and view 2550Q.
struct People {
    ana: Uuid,
    ana_claim: Uuid,
    ana_token: String,
    ben: Uuid,
    ben_row: Uuid,
    ben_token: String,
    grant: Uuid,
}

async fn people(site: &Site) -> People {
    let (ana, _) = site.person("ana@example.test").await;
    run(&site.db, "UPDATE accounts SET returns_online = true WHERE id = $1", ana).await;
    let ana_claim = add_claim(&site.db, ana, ROOT, "approved").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, access, profile)
         VALUES ($1, $2, 'view', 'forms', false) RETURNING id",
    )
    .bind(ana_claim)
    .bind(ben_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    run(
        &site.db,
        "INSERT INTO grant_forms (grant_id, form_family, level) VALUES ($1, '1701Q', 'prepare'), ($1, '2550Q', 'view')",
        grant,
    )
    .await;
    let (ana_token, ben_token) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    People { ana, ana_claim, ana_token, ben, ben_row, ben_token, grant }
}

fn a_draft(version: i64, form: &str) -> Value {
    json!({ "version": version, "form": form, "period": "2026Q1",
        "content": { "record": { "created_at": 1 }, "form": { "name": "ANA SAMPLE", "tax_due": "1234.56" } } })
}

impl People {
    /// A call of the firm about its draft `id`.
    async fn firm(&self, site: &Site, method: &str, id: Uuid, body: Option<&Value>) -> (u16, Value) {
        let path = format!("/api/tax-profiles/{}/owner-drafts/{id}", self.ben_row);
        call(site, &self.ben_token, method, &path, body).await
    }

    async fn save(&self, site: &Site, id: Uuid, body: &Value) -> (u16, Value) {
        self.firm(site, "PUT", id, Some(body)).await
    }

    async fn take_back(&self, site: &Site, id: Uuid, version: i32) -> (u16, Value) {
        let path = format!("/api/tax-profiles/{}/owner-drafts/{id}?version={version}", self.ben_row);
        call(site, &self.ben_token, "DELETE", &path, None).await
    }

    /// The owner's list of them.
    async fn listed(&self, site: &Site) -> Value {
        let (status, page) = call(site, &self.ana_token, "GET", "/api/returns/from-firms", None).await;
        assert_eq!(status, 200, "{page}");
        page
    }
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default())
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_reads_what_the_firm_prepares(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = Uuid::new_v4();
    let (status, saved) = people.save(&site, id, &a_draft(0, "1701Qv2018")).await;
    assert_eq!((status, &saved["draft"]["version"]), (200, &json!(1)), "{saved}");
    assert_eq!(saved["draft"]["tax_profile_id"], json!(people.ben_row), "the firm's own row");

    run(&db, "UPDATE accounts SET firm_name = 'Cruz & Reyes' WHERE id = $1", people.ben).await;
    let page = people.listed(&site).await;
    let listed = &page["returns"][0];
    assert_eq!(
        (&listed["id"], &listed["tax_profile_id"], &listed["by"], &listed["ended"]),
        (
            &json!(id),
            &json!(people.ana_claim),
            &json!({ "grant_id": people.grant, "email": "ben@example.test", "name": "Cruz & Reyes" }),
            &json!(false)
        ),
        "{page}"
    );
    assert!(listed.get("content").is_none(), "{page}");
    let path = format!("/api/returns/from-firms/{id}");
    let (_, whole) = call(&site, &people.ana_token, "GET", &path, None).await;
    assert_eq!(whole["return"]["content"], a_draft(0, "")["content"]);
    let (_, own) = people.firm(&site, "GET", id, None).await;
    assert_eq!(own["draft"]["content"], a_draft(0, "")["content"], "another device of the firm");

    // Beside the owner's own, never among them; and it stays the firm's.
    let (_, mine) = call(&site, &people.ana_token, "GET", "/api/returns", None).await;
    assert_eq!(mine["returns"], json!([]));
    assert_eq!(call(&site, &people.ana_token, "PUT", &path, Some(&a_draft(1, "1701Qv2018"))).await.0, 405);
    // At rest nothing of it reads.
    let row: String = sqlx::query_scalar("SELECT to_jsonb(d)::text FROM firm_drafts d").fetch_one(&db).await.unwrap();
    assert!(!row.contains("ANA") && !row.contains("1234.56"));
    // A third account has nothing to read.
    let (carl, _) = site.person("carl@example.test").await;
    let carl = app_token(&db, carl).await;
    assert_eq!(call(&site, &carl, "GET", &path, None).await.0, 404);
    let theirs = format!("/api/tax-profiles/{}/owner-drafts/{id}", people.ben_row);
    assert_eq!(call(&site, &carl, "GET", &theirs, None).await.0, 404);
}

#[sqlx::test(migrations = "./migrations")]
async fn only_a_form_that_may_be_prepared_is_taken(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let refused = people.save(&site, Uuid::new_v4(), &a_draft(0, "2550Qv2024")).await;
    assert_eq!((code(&refused), &refused.1["form"]), ((403, "form_not_shared"), &json!("2550Q")));
    // The whole TIN says nothing of drafts; a managed share takes every form.
    run(&db, "UPDATE claim_grants SET access = 'legacy', profile = true, role = 'file' WHERE id = $1", people.grant)
        .await;
    run(&db, "DELETE FROM grant_forms WHERE grant_id = $1", people.grant).await;
    let refused = people.save(&site, Uuid::new_v4(), &a_draft(0, "1701Qv2018")).await;
    assert_eq!(code(&refused), (403, "form_not_shared"));
    run(&db, "UPDATE claim_grants SET access = 'managed' WHERE id = $1", people.grant).await;
    assert_eq!(people.save(&site, Uuid::new_v4(), &a_draft(0, "2550Qv2024")).await.0, 200);
    // A part that stays on its device stays there.
    let mut with_queue = a_draft(0, "1701Qv2018");
    with_queue["content"]["queue"] = json!({});
    assert_eq!(code(&people.save(&site, Uuid::new_v4(), &with_queue).await), (400, "device_field"));
}

#[sqlx::test(migrations = "./migrations")]
async fn an_older_version_is_refused_with_the_newer_one(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = Uuid::new_v4();
    assert_eq!(code(&people.save(&site, id, &a_draft(3, "1701Qv2018")).await), (409, "not_stored"));
    assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    let refused = people.save(&site, id, &a_draft(0, "1701Qv2018")).await;
    assert_eq!((code(&refused), &refused.1["current"]["version"]), ((409, "version_conflict"), &json!(1)));
    assert_eq!(refused.1["current"]["content"]["form"]["tax_due"], "1234.56");
    assert_eq!(people.save(&site, id, &a_draft(1, "1701Qv2018")).await.1["draft"]["version"], 2);
    run(&db, "UPDATE grant_forms SET level = 'prepare' WHERE grant_id = $1", people.grant).await;
    assert_eq!(code(&people.save(&site, id, &a_draft(2, "2550Qv2024")).await), (409, "another_return"));
    // Taken back at the version that is there, and kept again on its mark's.
    let refused = people.take_back(&site, id, 1).await;
    assert_eq!((code(&refused), &refused.1["current"]["version"]), ((409, "version_conflict"), &json!(2)));
    for version in [2, 2] {
        assert_eq!(people.take_back(&site, id, version).await.1["draft"]["version"], 3);
    }
    assert_eq!(people.listed(&site).await["returns"][0]["deleted"], true);
    assert_eq!(people.firm(&site, "GET", id, None).await.1["draft"]["deleted"], true);
    assert_eq!(people.save(&site, id, &a_draft(3, "1701Qv2018")).await.1["draft"]["version"], 4);
}

#[sqlx::test(migrations = "./migrations")]
async fn what_the_owner_deletes_does_not_come_back(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    for id in [one, two] {
        assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    }
    let path = format!("/api/returns/from-firms/{one}");
    let (status, gone) = call(&site, &people.ana_token, "DELETE", &path, None).await;
    assert_eq!((status, &gone["return"]["version"]), (200, &json!(2)));
    assert_eq!(call(&site, &people.ana_token, "DELETE", &path, None).await.1, gone, "said again");
    for version in [0, 1, 2] {
        assert_eq!(code(&people.save(&site, one, &a_draft(version, "1701Qv2018")).await), (410, "owner_removed"));
    }
    assert_eq!(code(&people.firm(&site, "GET", one, None).await), (410, "owner_removed"));
    // All that is kept online, theirs too.
    assert_eq!(call(&site, &people.ana_token, "DELETE", "/api/returns", None).await.0, 200);
    run(&db, "UPDATE accounts SET returns_online = true WHERE id = $1", people.ana).await;
    assert_eq!(code(&people.save(&site, two, &a_draft(1, "1701Qv2018")).await), (410, "owner_removed"));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM firm_drafts WHERE ciphertext IS NOT NULL")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_draft_stays_with_the_owner_when_the_share_ends(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = Uuid::new_v4();
    assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    // Older than the seconds a list says twice.
    run(&db, "UPDATE firm_drafts SET changed_at = now() - interval '1 hour' WHERE id = $1", id).await;
    let after = |page: &Value| {
        let since = page["next"].as_str().unwrap().replace('+', "%2B").replace('=', "%3D");
        format!("/api/returns/from-firms?since={since}")
    };
    let next = after(&people.listed(&site).await);
    assert_eq!(call(&site, &people.ana_token, "GET", &next, None).await.1["returns"], json!([]));

    // Another name of the firm is news too.
    run(&db, "UPDATE accounts SET firm_name = 'Cruz & Reyes' WHERE id = $1", people.ben).await;
    let page = call(&site, &people.ana_token, "GET", &next, None).await.1;
    assert_eq!(page["returns"][0]["by"]["name"], "Cruz & Reyes", "{page}");
    let next = after(&page);

    // To view alone: the firm reads it no more, and the owner is told.
    run(&db, "UPDATE grant_forms SET level = 'view' WHERE grant_id = $1", people.grant).await;
    assert_eq!(people.firm(&site, "GET", id, None).await.0, 404);
    assert_eq!(people.take_back(&site, id, 1).await.0, 404);
    let page = call(&site, &people.ana_token, "GET", &next, None).await.1;
    assert_eq!((&page["returns"][0]["ended"], &page["returns"][0]["by"]["grant_id"]), (&json!(true), &Value::Null));

    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    assert_eq!(people.save(&site, id, &a_draft(1, "1701Qv2018")).await.0, 404);
    let path = format!("/api/returns/from-firms/{id}");
    let (_, whole) = call(&site, &people.ana_token, "GET", &path, None).await;
    assert_eq!(
        (&whole["return"]["ended"], &whole["return"]["content"]["form"]["tax_due"]),
        (&json!(true), &json!("1234.56"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_takes_none_for_one_reason_as_for_the_other(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let takes = async || {
        let (_, list) = call(&site, &people.ben_token, "GET", "/api/tax-profiles?include=all", None).await;
        list["profiles"][0]["shared"]["takes_drafts"].clone()
    };
    assert_eq!(takes().await, true);
    run(&db, "UPDATE accounts SET returns_online = false WHERE id = $1", people.ana).await;
    let off = people.save(&site, Uuid::new_v4(), &a_draft(0, "1701Qv2018")).await;
    assert_eq!((code(&off), takes().await), ((403, "owner_takes_none"), json!(false)));
    run(&db, "UPDATE accounts SET returns_online = true WHERE id = $1", people.ana).await;
    let id = Uuid::new_v4();
    assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    run(
        &db,
        "INSERT INTO firm_drafts (account_id, id, firm_id, tin_root, branch_code, form_type, period, form_family,
             version, size_bytes, nonce, ciphertext)
         SELECT account_id, gen_random_uuid(), firm_id, tin_root, branch_code, form_type, period, form_family, 1, 1, nonce, ciphertext FROM firm_drafts, generate_series(1, 499) WHERE id = $1",
        id,
    )
    .await;
    let full = people.save(&site, Uuid::new_v4(), &a_draft(0, "1701Qv2018")).await;
    assert_eq!((&full, takes().await), (&off, json!(false)));
    assert_eq!(people.save(&site, id, &a_draft(1, "1701Qv2018")).await.0, 200, "one that is there takes no new place");
    // Near the end of the room for all of them, a small one can still change.
    run(&db, "DELETE FROM firm_drafts WHERE id <> $1", id).await;
    run(
        &db,
        "INSERT INTO firm_drafts (account_id, id, firm_id, tin_root, branch_code, form_type, period, form_family,
             version, size_bytes, nonce, ciphertext)
         SELECT account_id, gen_random_uuid(), firm_id, tin_root, branch_code, form_type, period, form_family, 1,
                64 * 1024 * 1024 - 4096, nonce, ciphertext FROM firm_drafts WHERE id = $1",
        id,
    )
    .await;
    assert_eq!(people.save(&site, Uuid::new_v4(), &a_draft(0, "1701Qv2018")).await, off);
    assert_eq!(people.save(&site, id, &a_draft(2, "1701Qv2018")).await.0, 200);
    // The owner's own room is not theirs to fill.
    let own = json!({ "tax_profile_id": people.ana_claim, "form": "1701Qv2018", "period": "2026Q1", "state": "draft",
        "version": 0, "content": a_draft(0, "")["content"] });
    let path = format!("/api/returns/{}", Uuid::new_v4());
    assert_eq!(call(&site, &people.ana_token, "PUT", &path, Some(&own)).await.0, 200);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_filed_return_takes_its_drafts_place(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let (filed, other, amended) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(people.save(&site, filed, &a_draft(0, "1701Qv2018")).await.0, 200);
    let mut next = a_draft(0, "1701Qv2018");
    next["period"] = json!("2026Q2");
    assert_eq!(people.save(&site, other, &next).await.0, 200);
    next["period"] = json!("2026Q1V1");
    assert_eq!(people.save(&site, amended, &next).await.0, 200);
    run(&db, "UPDATE claim_grants SET role = 'file' WHERE id = $1", people.grant).await;
    run(&db, "UPDATE grant_forms SET level = 'file' WHERE grant_id = $1 AND form_family = '1701Q'", people.grant).await;
    let submission: Uuid = sqlx::query_scalar(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status)
         VALUES (gen_random_uuid(), $1, $2, '1701Qv2018', '2026Q1', 'made-up.xml', $3, 'failed') RETURNING id",
    )
    .bind(people.ben)
    .bind(people.ana_claim)
    .bind(crypto::sha256(SENT.as_bytes()))
    .fetch_one(&db)
    .await
    .unwrap();
    let filing: Uuid = sqlx::query_scalar(
        "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, state, submission_id, filed_at,
             ticket_jti)
         VALUES ($1, $2, '1701Q', '2026Q1', 'filed', $3, now(), gen_random_uuid()) RETURNING id",
    )
    .bind(people.ana_claim)
    .bind(people.ben)
    .bind(submission)
    .fetch_one(&db)
    .await
    .unwrap();
    let agreed = "UPDATE tin_claims SET gives_owner_to = (SELECT id FROM accounts WHERE email = 'ana@example.test')
                  WHERE id = (SELECT grantee_claim_id FROM claim_grants WHERE id = $1)";
    run(&db, agreed, people.grant).await;
    let whole =
        json!({ "content": { "record": {}, "filed": { "submitted_payload": SENT }, "form": { "tax_due": "7" } } });
    let path = format!("/api/filings/{filing}/return");
    let (status, answer) = call(&site, &people.ben_token, "PUT", &path, Some(&whole)).await;
    assert_eq!(status, 200, "{answer}");
    let page = people.listed(&site).await;
    let of =
        |id: Uuid| page["returns"].as_array().unwrap().iter().find(|draft| draft["id"] == json!(id)).unwrap().clone();
    let gone = [filed, other, amended].map(|id| of(id)["deleted"] == true);
    assert_eq!(gone, [true, false, false], "{page}");
}

#[sqlx::test(migrations = "./migrations")]
async fn it_is_offered_only_where_sharing_by_form_is(db: PgPool) {
    let on = site(&db);
    let people = people(&on).await;
    let off = Site::with_config(db.clone(), |config| config.returns_online = ReturnsOnline::On);
    let refused = people.save(&off, Uuid::new_v4(), &a_draft(0, "1701Qv2018")).await;
    assert_eq!(code(&refused), (403, "sharing_forms_off"));
    let (_, list) = call(&off, &people.ben_token, "GET", "/api/tax-profiles?include=all", None).await;
    assert!(list["profiles"][0]["shared"].get("takes_drafts").is_none(), "{list}");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_upkeep_drops_marks_and_the_drafts_of_a_tin_that_left(db: PgPool) {
    let site = site(&db);
    let people = people(&site).await;
    let id = Uuid::new_v4();
    assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    let left = async || -> i64 { sqlx::query_scalar("SELECT count(*) FROM firm_drafts").fetch_one(&db).await.unwrap() };
    // The mark of one the owner deleted lasts as long as the share.
    let path = format!("/api/returns/from-firms/{id}");
    assert_eq!(call(&site, &people.ana_token, "DELETE", &path, None).await.0, 200);
    let taken = Uuid::new_v4();
    assert_eq!(people.save(&site, taken, &a_draft(0, "1701Qv2018")).await.0, 200);
    assert_eq!(people.take_back(&site, taken, 1).await.0, 200);
    run(&db, "UPDATE firm_drafts SET removed_at = now() - interval '91 days' WHERE account_id = $1", people.ana).await;
    firm_drafts::upkeep(&db).await.unwrap();
    assert_eq!(left().await, 1);
    assert_eq!(code(&people.save(&site, id, &a_draft(0, "1701Qv2018")).await), (410, "owner_removed"));
    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    firm_drafts::upkeep(&db).await.unwrap();
    assert_eq!(left().await, 0);
    run(&db, "UPDATE claim_grants SET revoked_at = NULL WHERE id = $1", people.grant).await;
    assert_eq!(people.save(&site, id, &a_draft(0, "1701Qv2018")).await.0, 200);
    run(&db, "UPDATE tin_claims SET status = 'withdrawn', decided_at = now() WHERE id = $1", people.ana_claim).await;
    firm_drafts::upkeep(&db).await.unwrap();
    assert_eq!(left().await, 1);
    run(&db, "UPDATE firm_drafts SET tin_gone_at = now() - interval '31 days' WHERE id = $1", id).await;
    firm_drafts::upkeep(&db).await.unwrap();
    assert_eq!(left().await, 0);
}
