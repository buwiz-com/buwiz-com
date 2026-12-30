//! A return filed for the owner of a shared TIN, handed over whole
//! (docs/relay-protocol.md, section 5.6): what lands in the owner's account,
//! when it does not, and that nothing of the owner's is written over.
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::Request;
use buwiz_cloud::base::config::{FilingRecord, HandOver, ReturnsOnline};
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::returns;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000555001";
const SENT: &str = "<?xml version='1.0'?><made-up>7</made-up>";

fn site(db: &PgPool, online: ReturnsOnline) -> Site {
    Site::with_config(db.clone(), |config| {
        config.returns_online = online;
        config.filing_record = FilingRecord::Warn;
        config.hand_over = HandOver::On;
    })
}

/// The person agreed that the TIN's owner gets the returns filed on this row.
const AGREED: &str =
    "UPDATE tin_claims SET gives_owner_to = (SELECT id FROM accounts WHERE email = 'ana@example.test') WHERE id = $1";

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

const ONLINE: &str = "UPDATE accounts SET returns_online = true WHERE id = $1";
const NOT_ONLINE: &str = "UPDATE accounts SET returns_online = false WHERE id = $1";

/// Ana owns the TIN and keeps returns online; Ben files for it through a
/// live share and keeps none of his own online.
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
    run(&site.db, ONLINE, ana).await;
    let ana_claim = add_claim(&site.db, ana, ROOT, "approved").await;
    let (ben, _) = site.person("ben@example.test").await;
    let ben_row = add_claim(&site.db, ben, ROOT, "unverified").await;
    run(&site.db, AGREED, ben_row).await;
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file') RETURNING id",
    )
    .bind(ana_claim)
    .bind(ben_row)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let (ana_token, ben_token) = (app_token(&site.db, ana).await, app_token(&site.db, ben).await);
    People { ana, ana_claim, ana_token, ben, ben_row, ben_token, grant }
}

/// A return for ana's TIN on record, sent by `filer` as [`SENT`].
async fn filing(db: &PgPool, people: &People, filer: Uuid, state: &str) -> Uuid {
    let submission: Uuid = sqlx::query_scalar(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status)
         VALUES (gen_random_uuid(), $1, $2, '1701Qv2018', '2026Q1', 'made-up.xml', $3, 'failed') RETURNING id",
    )
    .bind(filer)
    .bind(people.ana_claim)
    .bind(crypto::sha256(SENT.as_bytes()))
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, state, submission_id, filed_at,
             ticket_jti)
         VALUES ($1, $2, '1701Q', '2026Q1', $3, $4, now(), gen_random_uuid()) RETURNING id",
    )
    .bind(people.ana_claim)
    .bind(filer)
    .bind(state)
    .bind(submission)
    .fetch_one(db)
    .await
    .unwrap()
}

fn the_return() -> Value {
    json!({
        "content": { "record": { "created_at": 1 }, "filed": { "submitted_at": 2, "submitted_payload": SENT },
            "form": { "name": "ANA SAMPLE", "tax_due": "1234.56" } },
    })
}

async fn give(site: &Site, token: &str, filing: Uuid, body: &Value) -> (u16, Value) {
    call(site, token, "PUT", &format!("/api/filings/{filing}/return"), Some(body)).await
}

/// The filings this account is asked to hand over.
async fn asked_for(site: &Site, token: &str) -> Vec<Value> {
    let (status, page) = call(site, token, "GET", "/api/filings/to-hand-over", None).await;
    assert_eq!(status, 200, "{page}");
    page["filings"].as_array().unwrap().iter().map(|filing| filing["id"].clone()).collect()
}

async fn stored(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM saved_returns").fetch_one(db).await.unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn the_owner_has_the_whole_return_a_firm_filed(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    let (_, page) = call(&site, &people.ben_token, "GET", "/api/filings/to-hand-over", None).await;
    assert_eq!(
        (&page["filings"][0]["id"], &page["filings"][0]["tax_profile_id"], &page["filings"][0]["by"]),
        (&json!(filing), &json!(people.ben_row), &json!("you")),
        "{page}"
    );
    // The app finds its return by the ticket it was sent with; the owner
    // sees the filing without it.
    let ticket: Uuid = sqlx::query_scalar("SELECT ticket_jti FROM filed_returns").fetch_one(&db).await.unwrap();
    assert_eq!(page["filings"][0]["ticket"], json!(ticket));
    let (_, seen) = call(&site, &people.ana_token, "GET", "/api/filings", None).await;
    assert_eq!((&seen["filings"][0]["id"], &seen["filings"][0]["ticket"]), (&json!(filing), &Value::Null), "{seen}");
    let done = (200, json!({ "handed_over": true }));
    let mut marked = the_return();
    marked["content"]["filed"]["paid"] = json!({ "paid": true, "changed_at": "2026-12-29T05:00:00+00:00" });
    assert_eq!(give(&site, &people.ben_token, filing, &marked).await, done);
    assert_eq!(asked_for(&site, &people.ben_token).await, [] as [Value; 0]);

    let (_, page) = call(&site, &people.ana_token, "GET", "/api/returns", None).await;
    let listed = &page["returns"][0];
    assert_eq!(
        (&listed["id"], &listed["tax_profile_id"], &listed["state"], &listed["handed_over"], &listed["version"]),
        (&json!(filing), &json!(people.ana_claim), &json!("filed"), &json!(true), &json!(1)),
        "{page}"
    );
    let path = format!("/api/returns/{filing}");
    let (_, whole) = call(&site, &people.ana_token, "GET", &path, None).await;
    let mut wanted = the_return()["content"].clone();
    // The file and its name are the send's; the sender's own times and
    // its mark that the tax was paid are not kept.
    wanted["filed"] = json!({ "submitted_payload": SENT, "submission_filename": "made-up.xml" });
    assert_eq!(whole["return"]["content"], wanted);
    assert_eq!((&whole["return"]["form"], &whole["return"]["period"]), (&json!("1701Qv2018"), &json!("2026Q1")));
    let given: Vec<(Option<Uuid>, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT owner_account_id, grantee_account_id, grant_id FROM grant_audit WHERE action = 'return_given'",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(given, [(Some(people.ana), Some(people.ben), Some(people.grant))]);

    // It is the owner's alone from then on, and stays when the share ends
    // and when the account that filed goes.
    assert_eq!(call(&site, &people.ben_token, "GET", &path, None).await.0, 404);
    assert_eq!(call(&site, &people.ben_token, "GET", "/api/returns", None).await.1["returns"], json!([]));
    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    run(&db, "DELETE FROM accounts WHERE id = $1", people.ben).await;
    assert_eq!(call(&site, &people.ana_token, "GET", &path, None).await.0, 200);
}

/// The owner removed the TIN and added it again since the filing: the share
/// is of the row of today.
#[sqlx::test(migrations = "./migrations")]
async fn a_return_filed_before_the_owner_added_the_tin_again_is_handed_over(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    run(&db, "UPDATE claim_grants SET revoked_at = now() WHERE id = $1", people.grant).await;
    run(&db, "UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1", people.ana_claim).await;
    let again = add_claim(&db, people.ana, ROOT, "approved").await;
    assert_eq!(asked_for(&site, &people.ben_token).await.len(), 0, "not shared again yet");
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(again)
        .bind(people.ben_row)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(asked_for(&site, &people.ben_token).await, [json!(filing)]);
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await.0, 200);
    let (_, page) = call(&site, &people.ana_token, "GET", "/api/returns", None).await;
    assert_eq!(page["returns"][0]["tax_profile_id"], json!(again), "{page}");
}

/// A send that reached no real BIR server leaves nothing to hand over.
#[sqlx::test(migrations = "./migrations")]
async fn a_dry_run_is_never_handed_over(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    for (status, mode) in [("dry_run", "dry_run"), ("sent", "lab")] {
        let id = filing(&db, &people, people.ben, "sending").await;
        sqlx::query("UPDATE submissions SET status = $1, mode = $2 WHERE status = 'failed'")
            .bind(status)
            .bind(mode)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(asked_for(&site, &people.ben_token).await.len(), 0, "{mode}");
        assert_eq!(give(&site, &people.ben_token, id, &the_return()).await.0, 404, "{mode}");
    }
}

/// Handing over a second time changes nothing: not what the owner changed,
/// and not that the owner deleted it.
#[sqlx::test(migrations = "./migrations")]
async fn a_return_is_handed_over_once(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "confirmed").await;
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await.0, 200);
    let path = format!("/api/returns/{filing}");
    let mut noted = the_return();
    noted["form"] = json!("1701Qv2018");
    noted["period"] = json!("2026Q1");
    noted["tax_profile_id"] = json!(people.ana_claim);
    noted["state"] = json!("filed");
    noted["version"] = json!(1);
    noted["content"]["form"]["note"] = json!("checked");
    let (status, saved) = call(&site, &people.ana_token, "PUT", &path, Some(&noted)).await;
    assert_eq!((status, &saved["return"]["handed_over"]), (200, &json!(true)), "{saved}");
    let done = (200, json!({ "handed_over": true }));
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await, done);
    let (_, whole) = call(&site, &people.ana_token, "GET", &path, None).await;
    assert_eq!(
        (&whole["return"]["version"], &whole["return"]["content"]["form"]["note"]),
        (&json!(2), &json!("checked"))
    );

    call(&site, &people.ana_token, "DELETE", &format!("{path}?version=2"), None).await;
    run(&db, "UPDATE saved_returns SET deleted_at = now() - interval '91 days' WHERE id = $1", filing).await;
    returns::upkeep(&db).await.unwrap();
    assert_eq!(stored(&db).await, 0);
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await, done);
    assert_eq!((stored(&db).await, asked_for(&site, &people.ben_token).await.len()), (0, 0));
}

#[sqlx::test(migrations = "./migrations")]
async fn it_waits_until_the_owner_keeps_returns_online(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    run(&db, NOT_ONLINE, people.ana).await;
    // What the firm chose for itself makes no difference.
    run(&db, ONLINE, people.ben).await;
    assert_eq!(asked_for(&site, &people.ben_token).await.len(), 0);
    let (status, body) = give(&site, &people.ben_token, filing, &the_return()).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!("owner_takes_none")), "{body}");

    let off = self::site(&db, ReturnsOnline::Off);
    let test = self::site(&db, ReturnsOnline::Test);
    run(&db, ONLINE, people.ana).await;
    run(&db, NOT_ONLINE, people.ben).await;
    for site in [&off, &test] {
        assert_eq!(asked_for(site, &people.ben_token).await.len(), 0);
        let (_, body) = give(site, &people.ben_token, filing, &the_return()).await;
        assert_eq!(body["error"]["code"], "owner_takes_none");
    }
    assert_eq!(stored(&db).await, 0);
    run(&db, "UPDATE accounts SET test_account = true WHERE id = $1", people.ana).await;
    assert_eq!(asked_for(&test, &people.ben_token).await, [json!(filing)]);
    make_practice(&db, people.ana).await;
    assert_eq!(asked_for(&test, &people.ben_token).await.len(), 0);

    assert_eq!(asked_for(&site, &people.ben_token).await, [json!(filing)]);
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await.0, 200);
}

/// Only the return that went out with this filing, only by who sent it, and
/// only while the share lets it file.
#[sqlx::test(migrations = "./migrations")]
async fn nothing_else_lands_in_the_owners_account(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing_id = filing(&db, &people, people.ben, "filed").await;
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut body = the_return();
        change(&mut body);
        body
    };
    for (status, code, body) in [
        (409, "not_what_was_sent", changed(&|body| body["content"]["filed"]["submitted_payload"] = json!("<other/>"))),
        (409, "not_what_was_sent", changed(&|body| body["content"]["filed"] = json!({ "submitted_at": 2 }))),
        (400, "bad_request", changed(&|body| body["period"] = json!("2026Q2"))),
        (400, "bad_request", changed(&|body| body["form"] = json!("2551Qv2018"))),
        (400, "device_field", changed(&|body| body["content"]["form"]["relay_pending"] = json!(1))),
        (400, "bad_request", changed(&|body| body["version"] = json!(1))),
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
    ] {
        let (got, answer) = give(&site, &people.ben_token, filing_id, &body).await;
        assert_eq!((got, answer["error"]["code"].as_str()), (status, Some(code)), "{answer}");
    }
    let own = filing(&db, &people, people.ana, "filed").await;
    for (token, id) in [
        (&people.ana_token, filing_id),
        (&people.ana_token, own),
        (&people.ben_token, own),
        (&people.ben_token, Uuid::new_v4()),
    ] {
        assert_eq!(give(&site, token, id, &the_return()).await.0, 404);
    }
    assert_eq!(asked_for(&site, &people.ana_token).await.len(), 0);
    let agent = common::token(&db, people.ben, "an-agent", "mcp").await;
    assert_eq!(give(&site, &agent, filing_id, &the_return()).await.0, 403);
    assert_eq!(call(&site, &agent, "GET", "/api/filings/to-hand-over", None).await.0, 403);
    for state in ["maybe", "not_filed", "sending"] {
        let id = filing(&db, &people, people.ben, state).await;
        let (status, body) = give(&site, &people.ben_token, id, &the_return()).await;
        assert_eq!((status, &body["error"]["code"]), (409, &json!("not_filed")), "{state}");
    }
    for (ending, undoing, id) in [
        (
            "UPDATE claim_grants SET role = 'view' WHERE id = $1",
            "UPDATE claim_grants SET role = 'file' WHERE id = $1",
            people.grant,
        ),
        (
            "UPDATE claim_grants SET left_at = now() WHERE id = $1",
            "UPDATE claim_grants SET left_at = NULL WHERE id = $1",
            people.grant,
        ),
        (
            "UPDATE tin_claims SET status = 'pending' WHERE id = $1",
            "UPDATE tin_claims SET status = 'approved' WHERE id = $1",
            people.ana_claim,
        ),
        (
            "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'spam' WHERE id = $1",
            "UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1",
            people.ana,
        ),
    ] {
        run(&db, ending, id).await;
        assert_eq!(give(&site, &people.ben_token, filing_id, &the_return()).await.0, 404, "{ending}");
        assert_eq!(asked_for(&site, &people.ben_token).await.len(), 0, "{ending}");
        run(&db, undoing, id).await;
        assert_eq!(asked_for(&site, &people.ben_token).await, [json!(filing_id)], "{undoing}");
    }
    assert_eq!(stored(&db).await, 0);
}

/// It counts as the owner's own returns do, and one the owner has under the
/// same id stays as it is.
#[sqlx::test(migrations = "./migrations")]
async fn a_handed_over_return_takes_the_owners_room(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    let own = async |id: Uuid, size: i64| {
        sqlx::query("DELETE FROM saved_returns").execute(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family,
                 period_key, state, version, size_bytes, nonce, ciphertext, written_by)
             VALUES ($1, $2, $3, '00000', '1601C', '012026', '1601C', '012026', 'draft', 1, $4,
                     decode(repeat('01', 12), 'hex'), '\\x02', $1)",
        )
        .bind(people.ana)
        .bind(id)
        .bind(ROOT)
        .bind(size as i32)
        .execute(&db)
        .await
        .unwrap();
    };
    own(Uuid::new_v4(), returns::MAX_ACCOUNT_BYTES).await;
    let (status, body) = give(&site, &people.ben_token, filing, &the_return()).await;
    assert_eq!((status, &body["error"]["code"]), (403, &json!("owner_takes_none")), "{body}");

    own(filing, 1).await;
    assert_eq!(asked_for(&site, &people.ben_token).await, [json!(filing)]);
    assert_eq!(give(&site, &people.ben_token, filing, &the_return()).await.0, 200);
    let kept: (String, bool) =
        sqlx::query_as("SELECT form_type, handed_over FROM saved_returns").fetch_one(&db).await.unwrap();
    assert_eq!(kept, ("1601C".to_owned(), false));
    assert_eq!(asked_for(&site, &people.ben_token).await.len(), 0);
}

/// The owner stops while a hand-over waits for its turn: nothing lands.
#[sqlx::test(migrations = "./migrations")]
async fn an_owner_who_stops_meanwhile_gets_nothing(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    let mut stopping = db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 37))")
        .bind(people.ana.to_string())
        .execute(&mut *stopping)
        .await
        .unwrap();
    let body = the_return();
    let stop = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        sqlx::query(NOT_ONLINE).bind(people.ana).execute(&mut *stopping).await.unwrap();
        stopping.commit().await.unwrap();
    };
    let ((status, answer), ()) = tokio::join!(give(&site, &people.ben_token, filing, &body), stop);
    assert_eq!((status, &answer["error"]["code"]), (403, &json!("owner_takes_none")), "{answer}");
    assert_eq!(stored(&db).await, 0);
}

/// Every answer that says something of the owner's TIN to the firm, but for
/// the marker of the time it was read.
async fn seen_by_the_firm(site: &Site, people: &People, filing: Uuid, body: &Value) -> Vec<(u16, Value)> {
    let row = people.ben_row;
    let mut seen = Vec::new();
    for path in [
        "/api/filings/to-hand-over".to_owned(),
        "/api/filings".to_owned(),
        "/api/tax-profiles?include=all".to_owned(),
        "/api/returns".to_owned(),
        format!("/api/returns/{filing}"),
        format!("/api/tax-profiles/{row}/grants"),
        format!("/api/tax-profiles/{row}/owner-returns"),
        format!("/api/tax-profiles/{row}/owner-returns/{filing}"),
        format!("/api/tax-profiles/{}/grants", people.ana_claim),
    ] {
        let (status, mut answer) = call(site, &people.ben_token, "GET", &path, None).await;
        if let Some(answer) = answer.as_object_mut() {
            answer.remove("next");
        }
        seen.push((status, answer));
    }
    seen.push(give(site, &people.ben_token, filing, body).await);
    seen
}

/// Whether the owner keeps returns online, with room for one more, is all that
/// a firm can tell: not why there is none, nor how many there are, of which
/// form or period, or when they changed.
#[sqlx::test(migrations = "./migrations")]
async fn a_firm_learns_nothing_else_of_the_owners_returns(db: PgPool) {
    let site = site(&db, ReturnsOnline::On);
    let people = people(&site).await;
    let filing = filing(&db, &people, people.ben, "filed").await;
    let keep = async |rows: i32, size: i64, deleted: bool| {
        sqlx::query("DELETE FROM saved_returns").execute(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO saved_returns (account_id, id, tin_root, branch_code, form_type, period, form_family,
                 period_key, state, version, size_bytes, nonce, ciphertext, deleted_at, written_by)
             SELECT $1, gen_random_uuid(), $2, '00000', '1701Qv2018', '2026Q1', '1701Q', '2026Q1', 'filed', 1, $4,
                    CASE WHEN NOT $5 THEN decode(repeat('01', 12), 'hex') END,
                    CASE WHEN NOT $5 THEN decode('02', 'hex') END, CASE WHEN $5 THEN now() END, $1
             FROM generate_series(1, $3)",
        )
        .bind(people.ana)
        .bind(ROOT)
        .bind(rows)
        .bind(size as i32)
        .bind(deleted)
        .execute(&db)
        .await
        .unwrap();
    };

    // Kept online: the same with none, some, and as many as leave room. The
    // file is another one, so that nothing lands.
    let mut other = the_return();
    other["content"]["filed"]["submitted_payload"] = json!("<other/>");
    let on = seen_by_the_firm(&site, &people, filing, &other).await;
    assert_eq!(on[0].1["filings"][0]["id"], json!(filing));
    let room = returns::MAX_BYTES as i64;
    for (rows, size, deleted) in
        [(1, 10, false), (3, 10, true), (1_999, 1, false), (1, returns::MAX_ACCOUNT_BYTES - room, false)]
    {
        keep(rows, size, deleted).await;
        assert_eq!(seen_by_the_firm(&site, &people, filing, &other).await, on, "{rows} of {size}");
    }

    // Not kept, or no room: the same whatever the reason.
    run(&db, NOT_ONLINE, people.ana).await;
    let off = seen_by_the_firm(&site, &people, filing, &the_return()).await;
    assert_eq!(off[0].1["filings"], json!([]));
    assert_eq!(off.last().unwrap().1["error"]["code"], "owner_takes_none");
    run(&db, ONLINE, people.ana).await;
    for (rows, size, deleted) in
        [(2_000, 1, false), (6_000, 0, true), (1, returns::MAX_ACCOUNT_BYTES - room + 1, false)]
    {
        keep(rows, size, deleted).await;
        assert_eq!(seen_by_the_firm(&site, &people, filing, &the_return()).await, off, "{rows} of {size}");
    }
    keep(0, 0, false).await;
    assert_eq!(asked_for(&site, &people.ben_token).await, [json!(filing)], "room again");
}

/// Nothing goes to the owner before the person who files said yes on that TIN, and
/// nothing more after they took it back; what was given stays. Without `HAND_OVER`
/// nobody is asked, and a yes from before gives nothing.
#[sqlx::test(migrations = "./migrations")]
async fn an_owner_gets_nothing_before_the_filers_yes(db: PgPool) {
    let on = site(&db, ReturnsOnline::On);
    let people = people(&on).await;
    run(&db, "UPDATE tin_claims SET gives_owner_to = NULL WHERE id = $1", people.ben_row).await;
    let first = filing(&db, &people, people.ben, "filed").await;
    let said = async |site: &Site, token: &str, row: Uuid, yes: bool| {
        call(site, token, "PUT", &format!("/api/tax-profiles/{row}/gives-owner"), Some(&json!({ "on": yes }))).await
    };
    let shown = async |site: &Site, token: &str| {
        call(site, token, "GET", "/api/tax-profiles?include=all", None).await.1["profiles"][0]
            .get("gives_owner")
            .cloned()
    };
    assert_eq!(shown(&on, &people.ben_token).await, Some(json!(false)));
    assert_eq!(shown(&on, &people.ana_token).await, None, "the owner is not asked");
    assert!(asked_for(&on, &people.ben_token).await.is_empty());
    assert_eq!(give(&on, &people.ben_token, first, &the_return()).await.0, 404);

    // Their own row alone, and never an owner's.
    assert_eq!(said(&on, &people.ana_token, people.ben_row, true).await.0, 404);
    assert_eq!(said(&on, &people.ana_token, people.ana_claim, true).await.0, 404);
    assert_eq!(said(&on, &people.ben_token, people.ben_row, true).await, (200, json!({ "gives_owner": true })));
    assert_eq!(shown(&on, &people.ben_token).await, Some(json!(true)));
    assert_eq!(asked_for(&on, &people.ben_token).await.len(), 1, "one filed before the yes comes too");

    // The yes was for this owner: another one is another question.
    run(&db, "UPDATE tin_claims SET gives_owner_to = gen_random_uuid() WHERE id = $1", people.ben_row).await;
    assert_eq!(shown(&on, &people.ben_token).await, Some(json!(false)));
    assert!(asked_for(&on, &people.ben_token).await.is_empty());
    run(&db, AGREED, people.ben_row).await;

    // Off: not offered, not asked, not taken.
    let off = Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.filing_record = FilingRecord::Warn;
        config.hand_over = HandOver::Off;
    });
    assert_eq!(shown(&off, &people.ben_token).await, None);
    assert!(asked_for(&off, &people.ben_token).await.is_empty());
    assert_eq!(give(&off, &people.ben_token, first, &the_return()).await.0, 404);
    assert_eq!(said(&off, &people.ben_token, people.ben_row, true).await.0, 403);

    // On test: between accounts with the test label.
    let test = Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.filing_record = FilingRecord::Warn;
        config.hand_over = HandOver::Test;
    });
    let labelled = "UPDATE accounts SET test_account = true WHERE id = $1";
    run(&db, labelled, people.ben).await;
    assert!(asked_for(&test, &people.ben_token).await.is_empty(), "the owner has no label");
    assert_eq!(give(&test, &people.ben_token, first, &the_return()).await.0, 403);
    run(&db, labelled, people.ana).await;
    assert_eq!(asked_for(&test, &people.ben_token).await.len(), 1);

    assert_eq!(give(&on, &people.ben_token, first, &the_return()).await.0, 200);
    let second = filing(&db, &people, people.ben, "filed").await;
    assert_eq!(said(&off, &people.ben_token, people.ben_row, false).await.0, 200, "no is always taken");
    assert!(asked_for(&on, &people.ben_token).await.is_empty());
    assert_eq!(give(&on, &people.ben_token, second, &the_return()).await.0, 404);
    assert_eq!(stored(&db).await, 1);
}
