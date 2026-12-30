//! The filing record (docs/relay-protocol.md, section 5.2): what a ticket
//! answers for a return that is on record already, in each `FILING_RECORD`
//! level, and how the record follows a send, a letter and a share.
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::http::StatusCode;
use buwiz_cloud::base::config::FilingRecord;
use buwiz_cloud::filing::record;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const ROOT: &str = "000333001";

fn site(db: &PgPool, level: FilingRecord) -> Site {
    Site::with_config(db.clone(), |config| config.filing_record = level)
}

struct Ask<'a> {
    root: &'a str,
    form: &'a str,
    period: &'a str,
    amended: Option<bool>,
}

fn quarter(amended: Option<bool>) -> Ask<'static> {
    Ask { root: ROOT, form: "1701Qv2018", period: "2026Q1", amended }
}

/// Asks for a ticket with a new key: the status and the answer.
async fn ask(site: &Site, device: &TestDevice, ask: Ask<'_>) -> (StatusCode, Value) {
    let mut body = json!({
        "tin": format!("{}00000", ask.root), "form": ask.form, "period": ask.period,
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test",
        "idempotency_key": Uuid::new_v4().to_string(),
    });
    if let Some(amended) = ask.amended {
        body["amended"] = json!(amended);
    }
    let response = device.post(site, "/api/tickets", &body).await;
    let status = response.status();
    (status, serde_json::from_str(&text(response).await).unwrap())
}

/// A ticket that must be given: its id and the warning beside it.
async fn given(site: &Site, device: &TestDevice, what: Ask<'_>) -> (Uuid, Value) {
    let (status, body) = ask(site, device, what).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (body["jti"].as_str().unwrap().parse().unwrap(), body["warning"].clone())
}

/// A ticket that must be refused: the code and the `filing` beside it.
async fn refused(site: &Site, device: &TestDevice, what: Ask<'_>) -> (String, Value) {
    let (status, body) = ask(site, device, what).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    (body["error"]["code"].as_str().unwrap().to_owned(), body["filing"].clone())
}

/// The sealed return of a ticket, waiting for its relay.
async fn sealed(db: &PgPool, jti: Uuid) -> Uuid {
    sqlx::query("UPDATE tickets SET used_at = now() WHERE jti = $1").bind(jti).execute(db).await.unwrap();
    sqlx::query_scalar(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status,
             ticket_jti, device_id, envelope)
         SELECT gen_random_uuid(), account_id, claim_id, form_type, period, 'made-up.xml', '\\x00', 'ready',
                jti, device_id, '{}' FROM tickets WHERE jti = $1 RETURNING id",
    )
    .bind(jti)
    .fetch_one(db)
    .await
    .unwrap()
}

/// How the send of a sealed return stands now, as the relay writes it.
async fn stands(db: &PgPool, submission: Uuid, status: &str, mode: Option<&str>) {
    sqlx::query(
        "UPDATE submissions SET status = $2, mode = $3, sending_since = coalesce(sending_since, now()),
             sent_at = CASE WHEN $2 = 'sent' THEN now() END WHERE id = $1",
    )
    .bind(submission)
    .bind(status)
    .bind(mode)
    .execute(db)
    .await
    .unwrap();
}

async fn sent(db: &PgPool, jti: Uuid) -> Uuid {
    let submission = sealed(db, jti).await;
    stands(db, submission, "sending", None).await;
    stands(db, submission, "sent", Some("live")).await;
    submission
}

async fn state(db: &PgPool, jti: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT state FROM filed_returns WHERE ticket_jti = $1")
        .bind(jti)
        .fetch_optional(db)
        .await
        .unwrap()
}

async fn rows(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM filed_returns").fetch_one(db).await.unwrap()
}

/// Ana with the TIN active and two devices.
async fn ana(site: &Site) -> (Uuid, Uuid, TestDevice, TestDevice) {
    let (ana, _) = site.person("ana@example.test").await;
    let claim = add_claim(&site.db, ana, ROOT, "approved").await;
    (ana, claim, TestDevice::new(&site.db, ana).await, TestDevice::new(&site.db, ana).await)
}

/// Ben's own row of ana's TIN, joined by a live share to file.
async fn firm(site: &Site, owner_claim: Uuid) -> (Uuid, TestDevice) {
    let (ben, _) = site.person("ben@example.test").await;
    let row = add_claim(&site.db, ben, ROOT, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner_claim)
        .bind(row)
        .execute(&site.db)
        .await
        .unwrap();
    (ben, TestDevice::new(&site.db, ben).await)
}

#[sqlx::test(migrations = "./migrations")]
async fn off_writes_no_record_and_changes_no_answer(db: PgPool) {
    let site = site(&db, FilingRecord::Off);
    let (_, _, laptop, phone) = ana(&site).await;
    let (jti, warning) = given(&site, &laptop, quarter(Some(false))).await;
    assert_eq!(warning, Value::Null);
    sent(&db, jti).await;
    assert_eq!(given(&site, &phone, quarter(Some(false))).await.1, Value::Null);
    record::upkeep(&db, &site.state.config).await.unwrap();
    assert_eq!(rows(&db).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_original_is_warned_about_or_refused(db: PgPool) {
    let warn = site(&db, FilingRecord::Warn);
    let refuse = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&warn).await;
    let (jti, warning) = given(&warn, &laptop, quarter(Some(false))).await;
    assert_eq!(warning, Value::Null, "the first one");

    // While the first is being filed.
    let (_, warning) = given(&warn, &phone, quarter(Some(false))).await;
    assert_eq!((&warning["code"], &warning["filing"]["by"]), (&json!("being_filed"), &json!("you")), "{warning}");
    sqlx::query("DELETE FROM filed_returns WHERE ticket_jti <> $1").bind(jti).execute(&db).await.unwrap();
    let (code, filing) = refused(&refuse, &phone, quarter(Some(false))).await;
    assert_eq!((code.as_str(), &filing["state"]), ("being_filed", &json!("being_filed")));

    // Once it is filed.
    sent(&db, jti).await;
    let (code, filing) = refused(&refuse, &phone, quarter(Some(false))).await;
    assert_eq!((code.as_str(), &filing["state"], &filing["form"]), ("already_filed", &json!("filed"), &json!("1701Q")));
    assert!(filing["filed_at"].is_i64(), "{filing}");
    assert_eq!(rows(&db).await, 1, "a refusal writes nothing");
    let tickets: i64 = sqlx::query_scalar("SELECT count(*) FROM tickets").fetch_one(&db).await.unwrap();
    assert_eq!(tickets, 2, "nor a ticket");
    let (_, warning) = given(&warn, &phone, quarter(Some(false))).await;
    assert_eq!(warning["code"], "already_filed");

    // Another period, an amended return, and an app that does not say.
    let next = Ask { period: "2026Q2", ..quarter(Some(false)) };
    assert_eq!(given(&refuse, &phone, next).await.1, Value::Null);
    assert_eq!(given(&refuse, &phone, quarter(Some(true))).await.1, Value::Null);
    assert_eq!(given(&refuse, &phone, quarter(None)).await.1["code"], "already_filed");
}

#[sqlx::test(migrations = "./migrations")]
async fn what_the_record_does_not_know_is_never_refused(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&site).await;
    // The first send did not say whether it was amended.
    let (jti, _) = given(&site, &laptop, quarter(None)).await;
    sent(&db, jti).await;
    assert_eq!(given(&site, &phone, quarter(Some(false))).await.1["code"], "already_filed");

    // A form filed once per payment.
    let payment = |period| Ask { form: "0605", period, ..quarter(Some(false)) };
    let (jti, _) = given(&site, &laptop, payment("03312026090203")).await;
    sent(&db, jti).await;
    let (_, warning) = given(&site, &phone, payment("03312026141500")).await;
    assert_eq!(warning["code"], "already_filed");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_record_follows_the_send_and_the_letter(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, laptop, _) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    assert_eq!(state(&db, jti).await.as_deref(), Some("held"));
    let submission = sealed(&db, jti).await;
    for (status, mode, expected) in
        [("sending", None, "sending"), ("unknown", None, "maybe"), ("sent", Some("live"), "filed")]
    {
        stands(&db, submission, status, mode).await;
        assert_eq!(state(&db, jti).await.as_deref(), Some(expected), "{status}");
    }

    // The BIR's letter, and nothing after it takes that back.
    sqlx::query(
        "INSERT INTO tin_confirmations (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name,
             form_type, period, bir_received_at, received_at, signing_domain, size_bytes, ticket_jti)
         VALUES (gen_random_uuid(), $1, 'd1', '\\x01', '\\x00', '\\x01', 'made-up.xml', '1701Qv2018', '2026Q1',
             now(), now(), 'bir.example.test', 10, $2)",
    )
    .bind(claim)
    .bind(jti)
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(state(&db, jti).await.as_deref(), Some("confirmed"));
    stands(&db, submission, "unknown", None).await;
    assert_eq!(state(&db, jti).await.as_deref(), Some("confirmed"));

    // A send that failed does not count, one to no real server is dropped.
    let august = || Ask { form: "1601Cv2018", period: "082026", ..quarter(Some(false)) };
    let (failed, _) = given(&site, &laptop, august()).await;
    let submission = sealed(&db, failed).await;
    stands(&db, submission, "failed", None).await;
    assert_eq!(state(&db, failed).await.as_deref(), Some("not_filed"));
    let (dry, warning) = given(&site, &laptop, august()).await;
    assert_eq!(warning, Value::Null);
    let submission = sealed(&db, dry).await;
    stands(&db, submission, "dry_run", Some("dry_run")).await;
    assert_eq!(state(&db, dry).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_same_device_asks_again_and_only_the_new_ticket_counts(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, _) = ana(&site).await;
    let (first, _) = given(&site, &laptop, quarter(Some(false))).await;
    let waiting = sealed(&db, first).await;
    let (second, warning) = given(&site, &laptop, quarter(Some(false))).await;
    assert_eq!(warning, Value::Null);
    assert_eq!(state(&db, first).await.as_deref(), Some("not_filed"));
    assert_eq!(state(&db, second).await.as_deref(), Some("held"));
    let status: String =
        sqlx::query_scalar("SELECT status FROM submissions WHERE id = $1").bind(waiting).fetch_one(&db).await.unwrap();
    assert_eq!(status, "failed", "the first try can no longer be sent");

    // With `warn` the first ticket goes on working, and the second says so.
    let warn = self::site(&db, FilingRecord::Warn);
    let april = || Ask { form: "1601Cv2018", period: "042026", ..quarter(Some(false)) };
    let (held, _) = given(&warn, &laptop, april()).await;
    assert_eq!(given(&warn, &laptop, april()).await.1["code"], "being_filed");
    assert_eq!(state(&db, held).await.as_deref(), Some("held"));

    // Once it is being sent it is not taken over.
    let sending = sealed(&db, second).await;
    stands(&db, sending, "sending", None).await;
    assert_eq!(refused(&site, &laptop, quarter(Some(false))).await.0, "being_filed");
}

/// The app names an unchanged return by the same key each time.
#[sqlx::test(migrations = "./migrations")]
async fn a_return_whose_ticket_was_taken_over_is_asked_for_again_with_its_key(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, _) = ana(&site).await;
    let mut tickets = Vec::new();
    for key in ["one", "two", "one"] {
        let body = json!({
            "tin": format!("{ROOT}00000"), "form": "1701Qv2018", "period": "2026Q1", "amended": false,
            "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": key,
        });
        let response = laptop.post(&site, "/api/tickets", &body).await;
        let status = response.status();
        let answer: Value = serde_json::from_str(&text(response).await).unwrap();
        assert_eq!(status, StatusCode::CREATED, "{key}: {answer}");
        tickets.push(answer["jti"].clone());
    }
    assert_ne!(tickets[0], tickets[2], "a new ticket");
}

/// A TIN removed and added again has a new row; the unchanged return keeps
/// its key.
#[sqlx::test(migrations = "./migrations")]
async fn a_tin_added_again_sends_the_unchanged_return(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (account, _, laptop, _) = ana(&site).await;
    let again = async || {
        sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE account_id = $1 AND status = 'approved'")
            .bind(account)
            .execute(&db)
            .await
            .unwrap();
        add_claim(&db, account, ROOT, "approved").await
    };
    let ask = async |tin: &str| -> (StatusCode, Value) {
        let body = json!({
            "tin": format!("{tin}00000"), "form": "1701Qv2018", "period": "2026Q1", "amended": false,
            "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "one",
        });
        let response = laptop.post(&site, "/api/tickets", &body).await;
        (response.status(), serde_json::from_str(&text(response).await).unwrap())
    };
    let jti = |answer: &Value| -> Uuid { answer["jti"].as_str().unwrap().parse().unwrap() };

    let (_, first) = ask(ROOT).await;
    let claim = again().await;
    let (status, second) = ask(ROOT).await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    assert_ne!(first["jti"], second["jti"], "a ticket of the new row");
    assert_eq!(second["warning"], Value::Null, "the old ticket holds nothing");
    assert_eq!(state(&db, jti(&first)).await.as_deref(), Some("not_filed"));
    let (used, row): (bool, Uuid) = sqlx::query_as(
        "SELECT (SELECT used_at IS NOT NULL FROM tickets WHERE jti = $1), (SELECT claim_id FROM tickets WHERE jti = $2)",
    )
    .bind(jti(&first))
    .bind(jti(&second))
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(used, "the old ticket works no more");
    assert_eq!(row, claim);

    // A failed send may be tried again, one that may have arrived never.
    let submission = sealed(&db, jti(&second)).await;
    sqlx::query("UPDATE tickets SET submission_id = $2 WHERE jti = $1")
        .bind(jti(&second))
        .bind(submission)
        .execute(&db)
        .await
        .unwrap();
    again().await;
    for status in ["sending", "unknown", "sent"] {
        stands(&db, submission, status, Some("live")).await;
        let (code, answer) = ask(ROOT).await;
        assert_eq!((code, &answer["error"]["code"]), (StatusCode::CONFLICT, &json!("already_submitted")), "{status}");
    }
    stands(&db, submission, "failed", None).await;
    assert_eq!(ask(ROOT).await.0, StatusCode::CREATED);

    // The same key for another TIN is another return.
    add_claim(&db, account, "000333002", "approved").await;
    let (code, answer) = ask("000333002").await;
    assert_eq!((code, &answer["error"]["code"]), (StatusCode::CONFLICT, &json!("idempotency_mismatch")));
}

/// What counts beside a return that was sent and one whose ticket works.
#[sqlx::test(migrations = "./migrations")]
async fn a_send_that_cannot_go_on_does_not_keep_the_next_one_waiting(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&site).await;
    // A device that was removed sends nothing with its ticket.
    let (held, _) = given(&site, &phone, quarter(Some(false))).await;
    let until = async || -> time::OffsetDateTime {
        sqlx::query_scalar("SELECT held_until FROM filed_returns WHERE ticket_jti = $1")
            .bind(held)
            .fetch_one(&db)
            .await
            .unwrap()
    };
    let before = until().await;
    sealed(&db, held).await;
    assert_eq!(until().await, before, "a sealed return waits no longer than its ticket");
    assert_eq!(refused(&site, &laptop, quarter(Some(false))).await.0, "being_filed");
    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = (SELECT device_id FROM tickets WHERE jti = $1)")
        .bind(held)
        .execute(&db)
        .await
        .unwrap();
    let (jti, warning) = given(&site, &laptop, quarter(Some(false))).await;
    assert_eq!(warning, Value::Null);

    // A send the server lost is known as broken off after 10 minutes.
    let submission = sealed(&db, jti).await;
    stands(&db, submission, "sending", None).await;
    assert_eq!(refused(&site, &laptop, quarter(Some(false))).await.0, "being_filed");
    sqlx::query("UPDATE submissions SET sending_since = now() - interval '11 minutes' WHERE id = $1")
        .bind(submission)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(refused(&site, &laptop, quarter(Some(false))).await.0, "maybe_filed");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_original_after_an_amended_return_is_warned_about(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(true))).await;
    assert_eq!(given(&site, &phone, quarter(Some(false))).await.1, Value::Null, "not sent yet");
    sqlx::query("DELETE FROM filed_returns WHERE ticket_jti <> $1").bind(jti).execute(&db).await.unwrap();
    sent(&db, jti).await;
    let (_, warning) = given(&site, &phone, quarter(Some(false))).await;
    assert_eq!((&warning["code"], &warning["filing"]["amended"]), (&json!("already_filed"), &json!(true)));
    assert_eq!(given(&site, &phone, quarter(Some(true))).await.1, Value::Null, "an amended one is never held back");
}

#[sqlx::test(migrations = "./migrations")]
async fn two_devices_at_once_get_one_ticket(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&site).await;
    let (one, two) = tokio::join!(ask(&site, &laptop, quarter(Some(false))), ask(&site, &phone, quarter(Some(false))));
    let mut statuses = [one.0.as_u16(), two.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{one:?} {two:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_never_keeps_the_owner_back(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, claim, laptop, _) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    let (held, _) = given(&site, &firm_device, quarter(Some(false))).await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_claim_id FROM filed_returns WHERE ticket_jti = $1")
        .bind(held)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(owner, claim, "the record is the owner's");
    assert_eq!(given(&site, &laptop, quarter(Some(false))).await.1, Value::Null);
    assert_eq!(state(&db, held).await.as_deref(), Some("not_filed"));

    // What the firm has sent counts for the owner, who reads no name.
    let april = || Ask { form: "1601Cv2018", period: "042026", ..quarter(Some(false)) };
    let (jti, _) = given(&site, &firm_device, april()).await;
    sent(&db, jti).await;
    let (code, filing) = refused(&site, &laptop, april()).await;
    assert_eq!((code.as_str(), &filing["by"]), ("already_filed", &json!("another_account")));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_sees_the_owners_filings_only_when_that_is_on(db: PgPool) {
    let off = site(&db, FilingRecord::Refuse);
    let on = Site::with_config(db.clone(), |config| {
        config.filing_record = FilingRecord::Refuse;
        config.filing_record_firms = true;
    });
    let (_, claim, laptop, _) = ana(&off).await;
    let (_, firm_device) = firm(&off, claim).await;
    let (jti, _) = given(&off, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let (code, filing) = refused(&on, &firm_device, quarter(Some(false))).await;
    assert_eq!((code.as_str(), &filing["by"]), ("already_filed", &json!("owner")));
    assert_eq!(given(&off, &firm_device, quarter(Some(false))).await.1, Value::Null);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_hold_of_an_ended_share_or_ticket_does_not_count(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, laptop, phone) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    given(&site, &firm_device, quarter(Some(false))).await;
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(given(&site, &laptop, quarter(Some(false))).await.1, Value::Null);
    sqlx::query("UPDATE filed_returns SET held_until = now() - interval '1 second'").execute(&db).await.unwrap();
    assert_eq!(given(&site, &phone, quarter(Some(false))).await.1, Value::Null);
}

#[sqlx::test(migrations = "./migrations")]
async fn one_yearly_income_tax_form_warns_about_the_other(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&site).await;
    let yearly = |form| Ask { form, period: "122026", ..quarter(Some(false)) };
    let (jti, _) = given(&site, &laptop, yearly("1701A")).await;
    sent(&db, jti).await;
    let (_, warning) = given(&site, &phone, yearly("1701v2018")).await;
    assert_eq!(
        (&warning["code"], &warning["filing"]["form"]),
        (&json!("other_form_filed"), &json!("1701A")),
        "{warning}"
    );
}

/// Asking for one yearly form leaves the other one's waiting send alone.
#[sqlx::test(migrations = "./migrations")]
async fn another_yearly_form_is_never_taken_over(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, claim, laptop, _) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    let yearly = |form| Ask { form, period: "122026", ..quarter(Some(false)) };
    let (own, _) = given(&site, &laptop, yearly("1701v2018")).await;
    let waiting = sealed(&db, own).await;
    let (_, warning) = given(&site, &laptop, yearly("1701A")).await;
    assert_eq!(warning["code"], "other_form_filed");
    assert_eq!(state(&db, own).await.as_deref(), Some("held"));
    let status: String =
        sqlx::query_scalar("SELECT status FROM submissions WHERE id = $1").bind(waiting).fetch_one(&db).await.unwrap();
    assert_eq!(status, "ready", "it can still be sent");

    let company = |form| Ask { form, period: "122026", ..quarter(Some(false)) };
    let (firms, _) = given(&site, &firm_device, company("1702RTv2018C")).await;
    assert_eq!(given(&site, &laptop, company("1702EXv2018C")).await.1["code"], "other_form_filed");
    assert_eq!(state(&db, firms).await.as_deref(), Some("held"));
}

/// A send that starts while its ticket is being taken over wins.
#[sqlx::test(migrations = "./migrations")]
async fn a_send_that_starts_meanwhile_is_not_taken_over(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, _) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    let waiting = sealed(&db, jti).await;
    let mut start = db.begin().await.unwrap();
    sqlx::query("UPDATE submissions SET status = 'sending', sending_since = now() WHERE id = $1")
        .bind(waiting)
        .execute(&mut *start)
        .await
        .unwrap();
    let starting = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        start.commit().await.unwrap();
    };
    let ((status, body), ()) = tokio::join!(ask(&site, &laptop, quarter(Some(false))), starting);
    assert_eq!((status, &body["error"]["code"]), (StatusCode::CONFLICT, &json!("being_filed")), "{body}");
    assert_eq!(state(&db, jti).await.as_deref(), Some("sending"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_test_tin_is_never_on_record(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (ana, _) = site.person("ana@example.test").await;
    sqlx::query("UPDATE accounts SET test_account = true WHERE id = $1").bind(ana).execute(&db).await.unwrap();
    add_test_tin(&db, ana, "000000000", "00000").await;
    let device = TestDevice::new(&db, ana).await;
    given(&site, &device, Ask { root: "000000000", ..quarter(Some(false)) }).await;
    assert_eq!(rows(&db).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn earlier_sends_are_written_down_once(db: PgPool) {
    let before = site(&db, FilingRecord::Off);
    let after = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, phone) = ana(&before).await;
    let (jti, _) = given(&before, &laptop, quarter(None)).await;
    sent(&db, jti).await;
    let (dry, _) = given(&before, &laptop, Ask { period: "2026Q2", ..quarter(None) }).await;
    let submission = sealed(&db, dry).await;
    stands(&db, submission, "dry_run", Some("dry_run")).await;
    for _ in 0..2 {
        record::upkeep(&db, &after.state.config).await.unwrap();
    }
    assert_eq!(rows(&db).await, 1);
    assert_eq!(state(&db, jti).await.as_deref(), Some("filed"));
    // It never said whether it was amended, so it only warns.
    assert_eq!(given(&after, &phone, quarter(Some(false))).await.1["code"], "already_filed");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_record_outlives_the_firms_account_and_goes_with_the_owners_row(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, _, _) = ana(&site).await;
    let (ben, firm_device) = firm(&site, claim).await;
    let (jti, _) = given(&site, &firm_device, quarter(Some(false))).await;
    sent(&db, jti).await;
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(ben).execute(&db).await.unwrap();
    assert_eq!(state(&db, jti).await.as_deref(), Some("filed"));
    sqlx::query("DELETE FROM tin_claims WHERE id = $1").bind(claim).execute(&db).await.unwrap();
    assert_eq!(rows(&db).await, 0);
}

/// `GET path` as the device's account: the status and the answer.
async fn read(site: &Site, device: &TestDevice, path: &str) -> (StatusCode, Value) {
    let response = app_get(site, &device.token, path).await;
    let status = response.status();
    (status, serde_json::from_str(&text(response).await).unwrap_or_default())
}

async fn not_arrived(site: &Site, device: &TestDevice, id: &Value) -> (StatusCode, Value) {
    let path = format!("/api/filings/{}/not-arrived", id.as_str().unwrap());
    let request = axum::http::Request::post(path)
        .header("authorization", format!("Bearer {}", device.token))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = site.send(request).await;
    let status = response.status();
    (status, serde_json::from_str(&text(response).await).unwrap_or_default())
}

#[sqlx::test(migrations = "./migrations")]
async fn the_list_gives_what_changed_since_the_last_read(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, laptop, phone) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    let (_, page) = read(&site, &phone, "/api/filings").await;
    let filing = &page["filings"][0];
    assert_eq!(
        (&filing["tax_profile_id"], &filing["form"], &filing["period"], &filing["amended"], &filing["state"]),
        (&json!(claim), &json!("1701Q"), &json!("2026Q1"), &json!(false), &json!("being_filed"))
    );
    assert!(filing["until"].is_i64() && filing["filed_at"].is_null(), "{filing}");
    assert_eq!((&filing["by"], &page["more"]), (&json!("you"), &json!(false)));

    sent(&db, jti).await;
    sqlx::query("ALTER TABLE filed_returns DISABLE TRIGGER filed_returns_changed").execute(&db).await.unwrap();
    sqlx::query("UPDATE filed_returns SET changed_at = now() - interval '1 hour'").execute(&db).await.unwrap();
    let (_, page) = read(&site, &phone, "/api/filings").await;
    assert_eq!((&page["filings"][0]["state"], &page["filings"][0]["until"]), (&json!("filed"), &Value::Null));
    let since = |page: &Value| format!("/api/filings?since={}", page["next"].as_str().unwrap().replace('=', "%3D"));
    let (_, page) = read(&site, &phone, &since(&page)).await;
    assert_eq!(page["filings"], json!([]), "nothing new");
    assert_eq!(read(&site, &phone, "/api/filings?since=nonsense").await.0, StatusCode::BAD_REQUEST);

    // Many, over two pages, each once.
    sqlx::query(
        "INSERT INTO filed_returns (owner_claim_id, form_family, period, state, changed_at)
         SELECT $1, '1601C', lpad(g::text, 6, '0'), 'filed', now() - interval '30 minutes' FROM generate_series(1, 120) g",
    )
    .bind(claim)
    .execute(&db)
    .await
    .unwrap();
    let (_, first) = read(&site, &phone, &since(&page)).await;
    assert_eq!((first["filings"].as_array().unwrap().len(), &first["more"]), (100, &json!(true)));
    let (_, second) = read(&site, &phone, &since(&first)).await;
    assert_eq!((second["filings"].as_array().unwrap().len(), &second["more"]), (20, &json!(false)));
}

#[sqlx::test(migrations = "./migrations")]
async fn one_return_is_looked_up_by_the_names_a_ticket_takes(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, laptop, phone) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let of = |form: &str, period: &str| format!("/api/tax-profiles/{claim}/filings?form={form}&period={period}");
    let (_, found) = read(&site, &phone, &of("1701Qv2018", "2026Q1")).await;
    assert_eq!(found["filings"][0]["state"], "filed", "{found}");
    assert_eq!(read(&site, &phone, &of("1701Qv2018", "2026Q2")).await.1["filings"], json!([]));
    assert_eq!(read(&site, &phone, &of("1701Qv2018", "2026")).await.0, StatusCode::BAD_REQUEST);

    // Someone else's row is no row.
    let (other, _) = site.person("carla@example.test").await;
    let other = TestDevice::new(&db, other).await;
    assert_eq!(read(&site, &other, &of("1701Qv2018", "2026Q1")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(read(&site, &other, "/api/filings").await.1["filings"], json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_firm_reads_its_own_filings_until_firms_are_on_and_nothing_after_the_share(db: PgPool) {
    let off = site(&db, FilingRecord::Warn);
    let on = Site::with_config(db.clone(), |config| {
        config.filing_record = FilingRecord::Warn;
        config.filing_record_firms = true;
    });
    let (_, claim, laptop, _) = ana(&off).await;
    let (_, firm_device) = firm(&off, claim).await;
    let (jti, _) = given(&off, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let april = Ask { form: "1601Cv2018", period: "042026", ..quarter(Some(false)) };
    let (jti, _) = given(&off, &firm_device, april).await;
    sent(&db, jti).await;

    let by = |page: Value| -> Vec<String> {
        page["filings"].as_array().unwrap().iter().map(|filing| filing["by"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(by(read(&off, &firm_device, "/api/filings").await.1), ["you"]);
    assert_eq!(by(read(&on, &firm_device, "/api/filings").await.1), ["owner", "you"]);
    assert_eq!(by(read(&off, &laptop, "/api/filings").await.1), ["you", "another_account"]);
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert_eq!(read(&on, &firm_device, "/api/filings").await.1["filings"], json!([]));
}

/// A share by form tells of the forms it allows, in every setting: in the
/// list, for one return and at a ticket.
#[sqlx::test(migrations = "./migrations")]
async fn a_share_by_form_tells_of_its_forms(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (_, claim, laptop, _) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let allow = async |forms: &[(&str, &str)]| {
        sqlx::query("UPDATE claim_grants SET access = 'forms', profile = false").execute(&db).await.unwrap();
        sqlx::query("DELETE FROM grant_forms").execute(&db).await.unwrap();
        for (form, level) in forms {
            sqlx::query("INSERT INTO grant_forms (grant_id, form_family, level) SELECT id, $1, $2 FROM claim_grants")
                .bind(form)
                .bind(level)
                .execute(&db)
                .await
                .unwrap();
        }
    };
    let listed = async |path: &str| read(&site, &firm_device, path).await.1["filings"].as_array().unwrap().len();
    assert_eq!(listed("/api/filings").await, 0, "the whole TIN");
    allow(&[("2550Q", "file")]).await;
    let (_, page) = read(&site, &firm_device, "/api/filings").await;
    assert_eq!(page["filings"], json!([]));
    allow(&[("2550Q", "file"), ("1701Q", "view")]).await;
    let next = format!("/api/filings?since={}", page["next"].as_str().unwrap().replace('=', "%3D"));
    let (_, page) = read(&site, &firm_device, &next).await;
    assert_eq!((&page["filings"][0]["by"], &page["from_start"]), (&json!("owner"), &json!(true)), "{page}");
    allow(&[("1701Q", "file")]).await;
    assert_eq!(given(&site, &firm_device, quarter(Some(false))).await.1["code"], "already_filed");

    // One yearly return on either form: the one filed in its place is told.
    allow(&[("1701A", "file")]).await;
    let yearly = |form| Ask { form, period: "122026", ..quarter(Some(false)) };
    let (jti, _) = given(&site, &laptop, yearly("1701v2018")).await;
    sent(&db, jti).await;
    assert_eq!(given(&site, &firm_device, yearly("1701A")).await.1["code"], "other_form_filed");

    sqlx::query("DELETE FROM grant_forms").execute(&db).await.unwrap();
    sqlx::query("UPDATE claim_grants SET access = 'managed', profile = true").execute(&db).await.unwrap();
    assert_eq!(listed("/api/filings").await, 4, "the owner's two and its own tickets");
}

/// A filing that comes into sight did not change: the list starts over, and
/// says so.
#[sqlx::test(migrations = "./migrations")]
async fn the_list_starts_over_when_the_account_may_read_other_filings(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.filing_record = FilingRecord::Warn;
        config.filing_record_firms = true;
    });
    let (ana, claim, laptop, _) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    // Long settled: behind any cursor given from here on.
    sqlx::query("ALTER TABLE filed_returns DISABLE TRIGGER USER").execute(&db).await.unwrap();
    sqlx::query("UPDATE filed_returns SET changed_at = now() - interval '1 day'").execute(&db).await.unwrap();
    sqlx::query("ALTER TABLE filed_returns ENABLE TRIGGER USER").execute(&db).await.unwrap();

    let (ben, _) = site.person("ben@example.test").await;
    let device = TestDevice::new(&db, ben).await;
    let answer = |page: &Value| (page["filings"].as_array().unwrap().len(), page["from_start"].as_bool().unwrap());
    let next = |page: &Value| format!("/api/filings?since={}", page["next"].as_str().unwrap().replace('=', "%3D"));
    let (_, page) = read(&site, &device, "/api/filings").await;
    assert_eq!(answer(&page), (0, true));
    let (_, page) = read(&site, &device, &next(&page)).await;
    assert_eq!(answer(&page), (0, false));

    let row = add_claim(&db, ben, ROOT, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'view')")
        .bind(claim)
        .bind(row)
        .execute(&db)
        .await
        .unwrap();
    let (_, page) = read(&site, &device, &next(&page)).await;
    assert_eq!(answer(&page), (1, true), "the share began");
    let (_, page) = read(&site, &device, &next(&page)).await;
    assert_eq!(answer(&page), (0, false));

    // Nothing is read through a row that ended or an owner who is banned.
    for (end, again, id) in [
        (
            "UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1",
            "UPDATE tin_claims SET status = 'unverified', removed_at = NULL, verified_by = NULL WHERE id = $1",
            row,
        ),
        (
            "UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'spam' WHERE id = $1",
            "UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1",
            ana,
        ),
    ] {
        sqlx::query(end).bind(id).execute(&db).await.unwrap();
        assert_eq!(answer(&read(&site, &device, &next(&page)).await.1), (0, true), "{end}");
        sqlx::query(again).bind(id).execute(&db).await.unwrap();
        assert_eq!(answer(&read(&site, &device, "/api/filings").await.1), (1, true), "{again}");
    }
}

/// The app sends an unchanged return again with the same key.
#[sqlx::test(migrations = "./migrations")]
async fn a_send_the_server_lost_is_marked_as_not_arrived_and_sent_again(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, _, laptop, _) = ana(&site).await;
    let body = json!({
        "tin": format!("{ROOT}00000"), "form": "1701Qv2018", "period": "2026Q1", "amended": false,
        "payload_sha256": "ab".repeat(32), "email": "ana@example.test", "idempotency_key": "the return",
    });
    let ask = async || {
        let response = laptop.post(&site, "/api/tickets", &body).await;
        let status = response.status();
        (status, serde_json::from_str::<Value>(&text(response).await).unwrap())
    };
    let first: Uuid = ask().await.1["jti"].as_str().unwrap().parse().unwrap();
    let submission = sealed(&db, first).await;
    sqlx::query("UPDATE tickets SET used_at = now(), submission_id = $2 WHERE jti = $1")
        .bind(first)
        .bind(submission)
        .execute(&db)
        .await
        .unwrap();
    stands(&db, submission, "sending", None).await;
    sqlx::query("UPDATE submissions SET sending_since = now() - interval '11 minutes' WHERE id = $1")
        .bind(submission)
        .execute(&db)
        .await
        .unwrap();
    let filing = read(&site, &laptop, "/api/filings").await.1["filings"][0].clone();
    assert_eq!(filing["state"], "maybe_filed");
    assert_eq!(ask().await.0, StatusCode::CONFLICT, "the BIR may have it");
    let (status, answer) = not_arrived(&site, &laptop, &filing["id"]).await;
    assert_eq!((status, &answer["filing"]["state"]), (StatusCode::OK, &json!("not_filed")), "{answer}");
    let (status, answer) = ask().await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_ne!(answer["jti"], json!(first));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_send_that_broke_off_is_freed_by_the_person(db: PgPool) {
    let site = site(&db, FilingRecord::Refuse);
    let (_, claim, laptop, phone) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    let submission = sealed(&db, jti).await;
    stands(&db, submission, "sending", None).await;
    let id = read(&site, &laptop, "/api/filings").await.1["filings"][0]["id"].clone();
    let (status, body) = not_arrived(&site, &laptop, &id).await;
    assert_eq!((status, &body["error"]["code"]), (StatusCode::CONFLICT, &json!("not_maybe_filed")));

    stands(&db, submission, "unknown", None).await;
    assert_eq!(refused(&site, &phone, quarter(Some(false))).await.0, "maybe_filed");
    assert_eq!(not_arrived(&site, &firm_device, &id).await.0, StatusCode::NOT_FOUND, "not the firm's send");
    for _ in 0..2 {
        let (status, body) = not_arrived(&site, &phone, &id).await;
        assert_eq!((status, &body["filing"]["state"]), (StatusCode::OK, &json!("not_filed")));
    }
    // The upkeep does not bring it back.
    record::upkeep(&db, &site.state.config).await.unwrap();
    assert_eq!(given(&site, &phone, quarter(Some(false))).await.1, Value::Null);
}

/// A TIN taken off the account hides its record; added again, it counts.
#[sqlx::test(migrations = "./migrations")]
async fn the_record_of_a_removed_tin_waits_unseen(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (account, claim, laptop, _) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let count = async || read(&site, &laptop, "/api/filings").await.1["filings"].as_array().unwrap().len();
    assert_eq!(count().await, 1);
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), verified_by = 'staff' WHERE id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!((count().await, rows(&db).await), (0, 1), "kept, not shown");
    add_claim(&db, account, ROOT, "approved").await;
    assert_eq!(count().await, 1);
    assert_eq!(given(&site, &laptop, quarter(Some(false))).await.1["code"], "already_filed");
}

/// A firm that sees the owner's filings still answers for its own alone.
#[sqlx::test(migrations = "./migrations")]
async fn a_firm_never_frees_the_owners_send(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| {
        config.filing_record = FilingRecord::Warn;
        config.filing_record_firms = true;
    });
    let (account, claim, laptop, _) = ana(&site).await;
    let (_, firm_device) = firm(&site, claim).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    let submission = sealed(&db, jti).await;
    stands(&db, submission, "unknown", None).await;
    let id = read(&site, &firm_device, "/api/filings").await.1["filings"][0]["id"].clone();
    assert!(id.is_string(), "the firm sees it");
    assert_eq!(not_arrived(&site, &firm_device, &id).await.0, StatusCode::NOT_FOUND);
    let mut agent = laptop;
    agent.token = token(&db, account, "an-agent", "mcp").await;
    assert_eq!(not_arrived(&site, &agent, &id).await.0, StatusCode::FORBIDDEN);
    let off = self::site(&db, FilingRecord::Off);
    let laptop = TestDevice::new(&db, account).await;
    assert_eq!(not_arrived(&off, &laptop, &id).await.0, StatusCode::NOT_FOUND);
    assert_eq!(state(&db, jti).await.as_deref(), Some("maybe"), "nobody changed it");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_reads_are_the_apps_alone_and_empty_when_off(db: PgPool) {
    let site = site(&db, FilingRecord::Off);
    let (account, _, laptop, _) = ana(&site).await;
    assert_eq!(
        read(&site, &laptop, "/api/filings").await,
        (StatusCode::OK, json!({ "filings": [], "next": null, "more": false }))
    );
    let agent = token(&db, account, "an-agent", "mcp").await;
    assert_eq!(app_get(&site, &agent, "/api/filings").await.status(), StatusCode::FORBIDDEN);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_agent_asks_whether_a_return_was_filed(db: PgPool) {
    let site = site(&db, FilingRecord::Warn);
    let (account, claim, laptop, _) = ana(&site).await;
    let (jti, _) = given(&site, &laptop, quarter(Some(false))).await;
    sent(&db, jti).await;
    let agent = token(&db, account, "an-agent", "mcp").await;
    let check = async |arguments: Value| -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "check_filing", "arguments": arguments } });
        let request = axum::http::Request::post("/mcp")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {agent}"))
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        serde_json::from_str::<Value>(&text(site.send(request).await).await).unwrap()["result"].clone()
    };
    let asked = |period: &str| json!({ "tax_profile_id": claim, "form": "1701Qv2018", "period": period });
    let found = check(asked("2026Q1")).await["structuredContent"].clone();
    assert_eq!((&found["recorded"], &found["filings"][0]["state"]), (&json!(true), &json!("filed")), "{found}");
    assert!(!found.to_string().contains(ROOT), "no TIN: {found}");
    assert!(!found.to_string().contains(&jti.to_string()), "no ticket: {found}");
    assert_eq!(check(asked("2026Q2")).await["structuredContent"]["filings"], json!([]));
    assert_eq!(check(asked("first quarter")).await["isError"], true);
    let mut other = asked("2026Q1");
    other["tax_profile_id"] = json!(Uuid::new_v4());
    assert_eq!(check(other).await["isError"], true);
}
