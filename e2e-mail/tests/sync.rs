//! Two devices with the app's own databases and its own sync (`bir-core`),
//! against this server: what each has after its next check
//! (relay-protocol.md §5.6). Each test gets its own database from
//! `#[sqlx::test]`.

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

use std::sync::{Arc, Mutex};

use bir_core::db::{AccountScope, Database, DbError, ReturnDeleted, Waiting};
use bir_core::forms::agent::AgentFormKind;
use bir_core::forms::{FilingStatus, Form2551QDraft};
use bir_core::profile::TaxpayerProfile;
use bir_core::returns::{paid_mark_of, saved_from_kept};
use bir_core::returns_proof::file_of;
use bir_core::returns_sync::check_for_tests;
use bir_submit::{KeptState, OnlineCopy, ReturnsError, SaveReturn, Submitter};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::base::config::{FilingRecord, HandOver, ReturnsOnline};
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::returns;
use common::*;

const ROOT: &str = "000444001";
const SCOPE: AccountScope<'static> = AccountScope { server_url: "https://account.example", account_key: "ana" };

fn taxpayer() -> TaxpayerProfile {
    serde_json::from_value(json!({
        "id": null, "full_name": "Ana Santos", "rdo_code": "040",
        "tin": { "segment1": "000", "segment2": "444", "segment3": "001", "branch": "00000" },
        "line_of_business": "Retail", "registered_address": "1 Example Street, Pasig",
        "zip_code": "1600", "phone": "0280000000", "email": "ana@example.test",
        "default_form_type": "2551Qv2018", "taxpayer_type": "Individual", "business_start_date": "2010-01-01",
    }))
    .unwrap()
}

struct Device {
    db: Arc<Mutex<Database>>,
    account: Submitter,
}

impl Device {
    fn new(account: Submitter) -> Self {
        let db = Database::open_ephemeral().unwrap();
        db.save_profile(taxpayer()).unwrap();
        Self { db: Arc::new(Mutex::new(db)), account }
    }

    /// One check, as the app makes it.
    async fn check(&self) {
        check_for_tests(&self.account, SCOPE, &self.db).await.unwrap();
    }

    fn with<T>(&self, work: impl FnOnce(&Database) -> Result<T, DbError>) -> T {
        work(&self.db.lock().unwrap()).unwrap()
    }

    fn read(&self, quarter: u8) -> Option<Form2551QDraft> {
        self.with(|db| db.get_2551q_draft(&taxpayer().tin.full(), 2026, quarter))
    }

    /// The person writes `words` in the return of the quarter.
    fn write(&self, quarter: u8, words: &str) {
        let mut draft =
            self.read(quarter).unwrap_or_else(|| Form2551QDraft::new_from_profile(&taxpayer(), 2026, quarter));
        draft.contact_number = words.into();
        self.with(|db| db.save_2551q_draft(&draft));
    }

    fn says(&self, quarter: u8) -> Option<String> {
        self.read(quarter).map(|draft| draft.contact_number)
    }

    fn row(&self, quarter: u8) -> i64 {
        self.read(quarter).unwrap().id.unwrap()
    }

    fn id(&self, quarter: u8) -> String {
        let row = self.row(quarter);
        self.with(|db| db.return_id(row)).unwrap()
    }

    fn waits(&self) -> Vec<Waiting> {
        self.with(|db| db.waiting_returns(SCOPE)).into_iter().map(|(_, reason)| reason).collect()
    }
}

fn site(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.filing_record = FilingRecord::Warn;
        config.hand_over = HandOver::On;
    })
}

struct Ana {
    id: Uuid,
    row: Uuid,
    laptop: Device,
    phone: Device,
}

/// Ana keeps returns online and has a laptop and a phone.
async fn ana(db: &PgPool) -> Ana {
    let site = site(db);
    let (id, _) = site.person("ana@example.test").await;
    let row = add_claim(db, id, ROOT, "approved").await;
    let url = app::listen(site.router.clone()).await;
    let laptop = Device::new(app::app(&url, id, app_token(db, id).await));
    let phone = Device::new(app::app(&url, id, app_token(db, id).await));
    laptop.account.keep_returns_online(true).await.unwrap();
    Ana { id, row, laptop, phone }
}

#[sqlx::test(migrations = "../migrations")]
async fn each_device_gets_what_the_other_wrote(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    for quarter in 1..=4 {
        laptop.write(quarter, "first");
    }
    laptop.check().await;
    phone.check().await;
    for quarter in 1..=4 {
        assert_eq!(phone.says(quarter).as_deref(), Some("first"));
        assert_eq!(phone.id(quarter), laptop.id(quarter));
    }
    phone.write(4, "second");
    phone.check().await;
    laptop.check().await;
    assert_eq!(laptop.says(4).as_deref(), Some("second"));

    // The list says the last changes again: nothing is saved or asked for them.
    let versions = "SELECT array_agg(version ORDER BY version) FROM saved_returns";
    for device in [&laptop, &phone, &laptop, &phone] {
        device.check().await;
        assert_eq!(device.waits(), []);
    }
    let versions: Vec<i32> = sqlx::query_scalar(versions).fetch_one(&db).await.unwrap();
    assert_eq!(versions, [1, 1, 1, 2]);
}

#[sqlx::test(migrations = "../migrations")]
async fn a_return_changed_on_both_waits_for_the_person(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    laptop.write(1, "first");
    laptop.check().await;
    phone.check().await;
    laptop.write(1, "the laptop's");
    phone.write(1, "the phone's");
    laptop.check().await;
    phone.check().await;
    assert_eq!((phone.waits(), phone.says(1).as_deref()), (vec![Waiting::Choose], Some("the phone's")));
    let id = phone.id(1);
    phone.with(|db| db.keep_return_here(SCOPE, &id));
    phone.check().await;
    laptop.check().await;
    assert_eq!((phone.waits(), laptop.waits()), (vec![], vec![]));
    assert_eq!(laptop.says(1).as_deref(), Some("the phone's"));
}

#[sqlx::test(migrations = "../migrations")]
async fn a_filed_and_paid_return_is_that_on_the_other_device(db: PgPool) {
    let Ana { row, laptop, phone, .. } = ana(&db).await;
    laptop.write(1, "first");
    laptop.check().await;
    let place = laptop.row(1);
    let mine = laptop.with(|db| db.return_to_save(SCOPE, place)).unwrap();
    let mut content = mine.kept.unwrap().content;
    content["filed"] = json!({ "submitted_at": "2026-04-20T01:02:03+00:00", "confirmed_at": "2026-04-20T02:02:03+00:00",
        "submission_filename": "a-file.xml", "submitted_payload": "the file",
        "paid": { "paid": true, "changed_at": "1970-01-01T00:00:00+00:00" } });
    let profile_id = row.to_string();
    let filed = |version: i64, content| SaveReturn {
        id: &mine.return_id,
        profile_id: &profile_id,
        form: &mine.form,
        period: &mine.period,
        state: KeptState::Filed,
        version,
        content,
    };
    laptop.account.save_return_online(&filed(1, &content)).await.unwrap();
    phone.check().await;
    let there = phone.read(1).unwrap();
    assert_eq!((there.status, there.submitted_payload.as_deref()), (FilingStatus::Confirmed, Some("the file")));
    let mark = phone.with(|db| db.paid_mark(there.id.unwrap())).unwrap();
    assert_eq!((mark.paid, mark.changed_at.as_str()), (true, "1970-01-01T00:00:00+00:00"));

    // A word that has a time takes the place of the old row's.
    let mut later = content.clone();
    later["filed"]["paid"] = json!({ "paid": false, "changed_at": "2026-04-21T01:02:03+00:00" });
    laptop.account.save_return_online(&filed(2, &later)).await.unwrap();
    phone.check().await;
    let mark = phone.with(|db| db.paid_mark(there.id.unwrap())).unwrap();
    assert_eq!((mark.paid, mark.changed_at.as_str()), (false, "2026-04-21T01:02:03+00:00"));
    assert_eq!(phone.waits(), []);
}

#[sqlx::test(migrations = "../migrations")]
async fn a_deleted_return_goes_everywhere_and_a_stop_takes_none(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    laptop.write(1, "first");
    laptop.write(2, "first");
    laptop.check().await;
    phone.check().await;
    laptop.account.delete_return_online(&laptop.id(1), 1).await.unwrap();
    phone.check().await;
    assert_eq!((phone.says(1), phone.says(2).as_deref()), (None, Some("first")));

    laptop.account.delete_all_returns_online().await.unwrap();
    phone.write(2, "second");
    phone.check().await;
    assert_eq!(phone.says(2).as_deref(), Some("second"));
    let online = laptop.account.return_online(&phone.id(2)).await.unwrap();
    assert!(online.kept == OnlineCopy::Stopped, "nothing goes online after a stop");
    phone.account.keep_returns_online(true).await.unwrap();
    phone.check().await;
    laptop.check().await;
    assert_eq!(laptop.says(2).as_deref(), Some("second"));
}

#[sqlx::test(migrations = "../migrations")]
async fn returns_go_on_with_a_tin_that_was_removed_and_added_again(db: PgPool) {
    let Ana { id, row, laptop, phone } = ana(&db).await;
    laptop.write(1, "first");
    laptop.check().await;
    phone.check().await;
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now() WHERE id = $1")
        .bind(row)
        .execute(&db)
        .await
        .unwrap();
    phone.check().await;
    assert_eq!(phone.says(1).as_deref(), Some("first"), "a TIN that left takes no return from a device");
    add_claim(&db, id, ROOT, "approved").await;
    phone.write(1, "second");
    phone.check().await;
    laptop.check().await;
    assert_eq!((laptop.says(1).as_deref(), laptop.waits()), (Some("second"), vec![]));
}

/// Its mark is gone after 90 days; a device that was away has the only copy.
#[sqlx::test(migrations = "../migrations")]
async fn a_return_that_starts_again_online_reaches_the_other_device(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    for words in ["first", "second", "third"] {
        laptop.write(1, words);
        laptop.check().await;
    }
    phone.check().await;
    sqlx::query("UPDATE saved_returns SET deleted_at = now() - interval '91 days', nonce = NULL, ciphertext = NULL")
        .execute(&db)
        .await
        .unwrap();
    returns::upkeep(&db).await.unwrap();
    laptop.write(1, "fourth");
    laptop.check().await;
    assert_eq!(laptop.waits(), [Waiting::NotStored]);
    let id = laptop.id(1);
    laptop.with(|db| db.keep_return_here(SCOPE, &id));
    laptop.check().await;
    assert_eq!(phone.account.return_online(&id).await.unwrap().version, 1);
    phone.check().await;
    assert_eq!((phone.says(1).as_deref(), phone.waits()), (Some("fourth"), vec![]));
}

#[sqlx::test(migrations = "../migrations")]
async fn a_return_deleted_in_the_app_goes_from_the_other_device_unless_it_changed_there(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    laptop.write(1, "first");
    laptop.write(2, "first");
    laptop.check().await;
    phone.check().await;
    phone.write(2, "second");
    phone.check().await;
    for quarter in [1, 2] {
        let place = laptop.row(quarter);
        assert_eq!(laptop.with(|db| db.delete_return(Some(SCOPE), place)), ReturnDeleted::Yes);
    }
    laptop.check().await;
    phone.check().await;
    laptop.check().await;
    assert_eq!((laptop.says(1), phone.says(1)), (None, None));
    assert_eq!(laptop.says(2).as_deref(), Some("second"), "the person never saw that change");
    assert_eq!(phone.says(2).as_deref(), Some("second"));
    assert!(laptop.with(|db| db.returns_to_delete(SCOPE)).is_empty());
}

#[sqlx::test(migrations = "../migrations")]
async fn of_two_returns_of_one_period_the_picked_one_stays_everywhere(db: PgPool) {
    let Ana { laptop, phone, .. } = ana(&db).await;
    for (quarter, keep_here, kept) in [(1, true, "the phone's"), (2, false, "the laptop's")] {
        laptop.write(quarter, "the laptop's");
        phone.write(quarter, "the phone's");
        laptop.check().await;
        phone.check().await;
        let differ = phone.with(|db| db.returns_that_differ(SCOPE));
        assert_eq!((differ.len(), differ[0].why), (1, Waiting::SamePeriod));
        let settled = phone.with(|db| db.settle_difference(SCOPE, &differ[0].return_id, keep_here, &|_| false));
        assert_eq!(settled, None);
        for device in [&phone, &laptop, &phone] {
            device.check().await;
        }
        assert_eq!((laptop.says(quarter).as_deref(), phone.says(quarter).as_deref()), (Some(kept), Some(kept)));
        assert_eq!((laptop.waits(), phone.waits()), (vec![], vec![]));
    }
}

/// The file as it went to the BIR, with what a careless copy would change.
const FILE: &str = "<?xml version='1.0'?>\r\n<div>name=ANA PEÑA &amp; CO.name=</div>\r\n ";

/// What the firm sent: [`FILE`], or the file of its return as the app writes it.
enum Sent {
    Odd,
    OfTheReturn,
}

/// A firm that files for ana's TIN, with the return of the first quarter that
/// it sent, and the filing the server has on record for it.
struct Firm {
    device: Device,
    row: Uuid,
    filing: Uuid,
}

async fn firm(db: &PgPool, owner_row: Uuid, sent: Sent) -> Firm {
    let site = site(db);
    let (id, _) = site.person("firm@example.test").await;
    let row = add_claim(db, id, ROOT, "unverified").await;
    sqlx::query("UPDATE tin_claims SET gives_owner_to = (SELECT id FROM accounts WHERE email = 'ana@example.test') WHERE id = $1").bind(row).execute(db).await.unwrap();
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner_row)
        .bind(row)
        .execute(db)
        .await
        .unwrap();
    let url = app::listen(site.router.clone()).await;
    let device = Device::new(app::app(&url, id, app_token(db, id).await));
    device.write(1, "the firm's");
    let draft = device.read(1).unwrap();
    let (file, name) = match sent {
        Sent::Odd => (FILE.to_owned(), "made-up.xml".to_owned()),
        Sent::OfTheReturn => {
            let saved = serde_json::to_value(&draft).unwrap();
            (file_of(AgentFormKind::Form2551Q, &saved).unwrap(), draft.default_submission_filename())
        }
    };
    let submission: Uuid = sqlx::query_scalar(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status)
         VALUES (gen_random_uuid(), $1, $2, '2551Qv2018', '122026Q1', $4, $3, 'failed') RETURNING id",
    )
    .bind(id)
    .bind(owner_row)
    .bind(crypto::sha256(file.as_bytes()))
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap();
    let ticket = Uuid::new_v4();
    let filing: Uuid = sqlx::query_scalar(
        "INSERT INTO filed_returns (owner_claim_id, filer_account_id, form_family, period, state, submission_id,
             filed_at, ticket_jti)
         VALUES ($1, $2, '2551Q', '2026Q1', 'filed', $3, now(), $4) RETURNING id",
    )
    .bind(owner_row)
    .bind(id)
    .bind(submission)
    .bind(ticket)
    .fetch_one(db)
    .await
    .unwrap();
    let place = device.row(1);
    device.with(|db| {
        Ok(db.connection().execute(
            "UPDATE form_drafts SET status = 'Submitted', data_json = json_set(data_json, '$.status', 'Submitted',
                 '$.submitted_at', '2026-04-20T01:02:03+00:00', '$.submitted_payload', ?2, '$.relay_ticket_jti', ?3)
             WHERE id = ?1",
            (place, file, ticket.to_string()),
        )?)
    });
    Firm { device, row, filing }
}

impl Firm {
    /// The first check after the app was opened again.
    async fn check_after_a_start(&self) {
        self.device.with(|db| Ok(db.connection().execute_batch("DROP TABLE IF EXISTS temp.asked_to_hand_over")?));
        self.device.check().await;
    }

    async fn asked_for(&self) -> usize {
        self.device.account.filings_to_hand_over(None).await.unwrap().filings.len()
    }
}

#[sqlx::test(migrations = "../migrations")]
async fn a_return_that_a_firm_filed_is_whole_in_the_owners_account_and_once(db: PgPool) {
    let Ana { row, laptop, .. } = ana(&db).await;
    let firm = firm(&db, row, Sent::Odd).await;
    firm.device.check().await;
    let page = laptop.account.returns_online(None).await.unwrap();
    assert_eq!((page.returns.len(), &*page.returns[0].id), (1, &*firm.filing.to_string()));
    let whole = laptop.account.return_online(&page.returns[0].id).await.unwrap();
    let OnlineCopy::Here(here) = whole.kept else { panic!("it is there") };
    assert!(here.handed_over && here.state == KeptState::Filed);
    assert_eq!((&*here.form, &*here.period), ("2551Qv2018", "122026Q1"));
    let content = here.content.unwrap();
    assert_eq!(content["form"]["contact_number"], "the firm's");
    assert_eq!(content["filed"], json!({ "submitted_payload": FILE, "submission_filename": "made-up.xml" }));

    // The firm keeps none of its own online, and nothing more is asked of it.
    let own = firm.device.account.returns_online(None).await.unwrap();
    assert!(!own.on && own.returns.is_empty());
    assert_eq!(firm.asked_for().await, 0);

    // What the owner deleted does not come back.
    laptop.account.delete_return_online(&firm.filing.to_string(), 1).await.unwrap();
    firm.check_after_a_start().await;
    let page = laptop.account.returns_online(None).await.unwrap();
    assert!(page.returns.iter().all(|online| online.kept == OnlineCopy::Deleted));
}

#[sqlx::test(migrations = "../migrations")]
async fn an_owner_who_keeps_no_returns_online_has_the_filing_alone(db: PgPool) {
    let Ana { row, laptop, .. } = ana(&db).await;
    laptop.account.keep_returns_online(false).await.unwrap();
    let firm = firm(&db, row, Sent::Odd).await;
    firm.device.check().await;
    assert!(laptop.account.returns_online(None).await.unwrap().returns.is_empty());
    let on_record: i64 = sqlx::query_scalar("SELECT count(*) FROM filed_returns WHERE owner_claim_id = $1")
        .bind(row)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(on_record, 1);

    // Once the owner keeps them, the firm's next start brings it.
    laptop.account.keep_returns_online(true).await.unwrap();
    firm.device.check().await;
    assert!(laptop.account.returns_online(None).await.unwrap().returns.is_empty(), "not asked at every check");
    firm.check_after_a_start().await;
    assert_eq!(laptop.account.returns_online(None).await.unwrap().returns.len(), 1);
}

#[sqlx::test(migrations = "../migrations")]
async fn only_the_file_that_was_sent_and_only_with_leave_to_file_is_handed_over(db: PgPool) {
    let Ana { row, laptop, .. } = ana(&db).await;
    let firm = firm(&db, row, Sent::Odd).await;
    let filing = firm.filing.to_string();
    let content = |file: &str| json!({ "record": {}, "form": {}, "filed": { "submitted_payload": file } });
    let refused = firm.device.account.hand_filing_over(&filing, &content("another file")).await;
    assert!(matches!(refused, Err(ReturnsError::NotTaken(code)) if code == "not_what_was_sent"));

    // An owner who keeps none online takes none.
    laptop.account.keep_returns_online(false).await.unwrap();
    let refused = firm.device.account.hand_filing_over(&filing, &content(FILE)).await;
    assert!(matches!(refused, Err(ReturnsError::NotTaken(code)) if code == "owner_takes_none"));
    laptop.account.keep_returns_online(true).await.unwrap();

    sqlx::query("UPDATE claim_grants SET role = 'view' WHERE grantee_claim_id = $1")
        .bind(firm.row)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(firm.asked_for().await, 0);
    let refused = firm.device.account.hand_filing_over(&filing, &content(FILE)).await;
    assert!(matches!(refused, Err(ReturnsError::NotFound)));
    firm.device.check().await;
    assert!(laptop.account.returns_online(None).await.unwrap().returns.is_empty());
}

#[sqlx::test(migrations = "../migrations")]
async fn the_owners_devices_have_what_the_firm_filed_as_any_other_return(db: PgPool) {
    let Ana { id, row, laptop, phone } = ana(&db).await;
    let firm = firm(&db, row, Sent::OfTheReturn).await;
    firm.device.check().await;
    for device in [&laptop, &phone] {
        device.check().await;
        assert_eq!(device.waits(), []);
        let has = device.read(1).unwrap();
        assert_eq!((has.status, &*has.contact_number), (FilingStatus::Submitted, "the firm's"));
        let place = device.row(1);
        assert!(device.with(|db| db.is_filed_by_another_account(place)));
    }

    // The record told the laptop that the BIR confirmed it: every device of
    // the owner has that, also one that is new.
    laptop.with(|db| {
        Ok(db.connection().execute(
            "INSERT INTO account_filings (server_url, account_key, tin, id, profile_id, form, period, state,
                 filed_by, changed_at)
             VALUES (?1, ?2, '00044400100000', ?3, 'row', '2551Q', '2026Q1', 'confirmed', 'another_account', 1777777777)",
            [SCOPE.server_url, SCOPE.account_key, &firm.filing.to_string()],
        )?)
    });
    laptop.check().await;
    laptop.check().await;
    let online = laptop.account.return_online(&firm.filing.to_string()).await.unwrap();
    let OnlineCopy::Here(here) = online.kept else { panic!("it is there") };
    assert!(online.version == 2 && here.handed_over);
    let url = app::listen(site(&db).router.clone()).await;
    let tablet = Device::new(app::app(&url, id, app_token(&db, id).await));
    for device in [&laptop, &phone, &tablet] {
        device.check().await;
        assert_eq!(device.waits(), []);
        assert_eq!(device.read(1).unwrap().status, FilingStatus::Confirmed);
    }
    // The firm has nothing more to give, and the owner's stays as it is.
    firm.check_after_a_start().await;
    assert_eq!(laptop.account.return_online(&firm.filing.to_string()).await.unwrap().version, 2);
}

/// The server cannot hold the boxes against the file; the owner's app does.
#[sqlx::test(migrations = "../migrations")]
async fn a_box_that_is_not_as_it_was_filed_is_not_shown_as_the_owners_return(db: PgPool) {
    let Ana { row, laptop, .. } = ana(&db).await;
    let firm = firm(&db, row, Sent::OfTheReturn).await;
    firm.device.with(|db| {
        Ok(db.connection().execute(
            "UPDATE form_drafts SET data_json = json_set(data_json, '$.taxpayer_name', 'SOMEBODY ELSE')",
            [],
        )?)
    });
    firm.device.check().await;
    for _ in 0..2 {
        laptop.check().await;
        assert_eq!((laptop.waits(), laptop.says(1)), (vec![Waiting::HandedOver], None));
    }
    let copies = laptop.with(|db| db.return_copies(SCOPE));
    let boxes = copies[0].boxes_of_file();
    assert!(boxes.iter().all(|(_, value)| value != "SOMEBODY ELSE") && !boxes.is_empty());
}

#[sqlx::test(migrations = "../migrations")]
async fn a_firm_opens_the_returns_of_the_forms_it_was_allowed_and_no_other(db: PgPool) {
    let Ana { row, laptop, .. } = ana(&db).await;
    let firm = firm(&db, row, Sent::OfTheReturn).await;
    let (owner, reader) = (&laptop.account, &firm.device.account);
    let (own_row, their_row) = (row.to_string(), firm.row.to_string());
    laptop.write(2, "the owner's");
    laptop.write(3, "the owner's");
    laptop.check().await;
    firm.device.check().await;
    // What the share allows from now on, and nothing else.
    let allow = async |access: &str, form: Option<&str>| {
        sqlx::query("UPDATE claim_grants SET access = $1, role = 'file'").bind(access).execute(&db).await.unwrap();
        sqlx::query("DELETE FROM grant_forms").execute(&db).await.unwrap();
        sqlx::query("INSERT INTO grant_forms (grant_id, form_family, level) SELECT g.id, f, 'view' FROM claim_grants g, unnest($1::text[]) f")
            .bind(form.into_iter().collect::<Vec<_>>())
            .execute(&db)
            .await
            .unwrap();
    };

    // A share of the whole TIN shows nothing, also not what the firm filed.
    assert!(matches!(reader.owner_returns(&their_row, None).await, Err(ReturnsError::NotFound)));

    allow("forms", Some("2551Q")).await;
    let page = reader.owner_returns(&their_row, None).await.unwrap();
    let mut ids: Vec<&str> = page.returns.iter().map(|online| &*online.id).collect();
    let (second, third, filed) = (laptop.id(2), laptop.id(3), firm.filing.to_string());
    let mut wanted = [&*second, &*third, &*filed];
    ids.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(ids, wanted);
    for (id, words) in [(&second, "the owner's"), (&filed, "the firm's")] {
        let OnlineCopy::Here(here) = reader.owner_return(&their_row, id).await.unwrap().kept else {
            panic!("it is there")
        };
        assert_eq!((&here.profile_id, here.handed_over), (&their_row, *id == filed));
        let content = here.content.unwrap();
        let read = saved_from_kept(AgentFormKind::Form2551Q, &content, FilingStatus::Draft, 1).unwrap();
        let read: Form2551QDraft = serde_json::from_value(read).unwrap();
        assert_eq!(read.contact_number, words);
    }

    // The next page has what changed; the firm's own calls do not reach it.
    owner.delete_return_online(&third, 1).await.unwrap();
    let page = reader.owner_returns(&their_row, page.next.as_deref()).await.unwrap();
    assert!(page.returns.iter().any(|online| online.id == third && online.kept == OnlineCopy::Deleted));
    assert!(matches!(reader.return_online(&second).await, Err(ReturnsError::NotFound)));
    assert!(matches!(reader.owner_returns(&own_row, None).await, Err(ReturnsError::NotFound)));

    // Another form alone: a return reads as one that does not exist.
    allow("forms", Some("1701Q")).await;
    assert!(reader.owner_returns(&their_row, None).await.unwrap().returns.is_empty());
    assert!(matches!(reader.owner_return(&their_row, &second).await, Err(ReturnsError::NotFound)));
    allow("managed", None).await;
    assert!(reader.owner_return(&their_row, &second).await.is_ok());

    // The owner's word that the tax was paid is there to be seen.
    laptop.write(4, "the owner's");
    let place = laptop.row(4);
    let mine = laptop.with(|db| db.return_to_save(SCOPE, place)).unwrap();
    let mut content = mine.kept.unwrap().content;
    content["filed"] = json!({ "submitted_payload": "the file",
        "paid": { "paid": true, "changed_at": "2026-04-21T01:02:03+00:00" } });
    let filed_by_owner = SaveReturn {
        id: &mine.return_id,
        profile_id: &own_row,
        form: &mine.form,
        period: &mine.period,
        state: KeptState::Filed,
        version: 0,
        content: &content,
    };
    owner.save_return_online(&filed_by_owner).await.unwrap();
    let OnlineCopy::Here(here) = reader.owner_return(&their_row, &mine.return_id).await.unwrap().kept else {
        panic!("it is there")
    };
    let mark = paid_mark_of(&here.content.unwrap()).unwrap();
    assert_eq!((mark.paid, &*mark.changed_at), (true, "2026-04-21T01:02:03+00:00"));

    // Who keeps none online, or ended the share, shows nothing.
    owner.keep_returns_online(false).await.unwrap();
    assert!(matches!(reader.owner_returns(&their_row, None).await, Err(ReturnsError::NotFound)));
    owner.keep_returns_online(true).await.unwrap();
    assert!(reader.owner_returns(&their_row, None).await.is_ok());
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert!(matches!(reader.owner_returns(&their_row, None).await, Err(ReturnsError::NotFound)));
    assert!(firm.device.read(2).is_none(), "nothing of it is among the firm's own returns");
}
