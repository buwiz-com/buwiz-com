//! Two devices with the app's own databases and its own sync (`bir-core`),
//! against this server: what each has after its next check
//! (relay-protocol.md §5.6). Each test gets its own database from
//! `#[sqlx::test]`.

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

use std::sync::{Arc, Mutex};

use bir_core::db::{AccountScope, Database, DbError, ReturnDeleted, Waiting};
use bir_core::forms::{FilingStatus, Form2551QDraft};
use bir_core::profile::TaxpayerProfile;
use bir_core::returns_sync::check_for_tests;
use bir_submit::{KeptState, OnlineCopy, SaveReturn, Submitter};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::base::config::ReturnsOnline;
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

struct Ana {
    id: Uuid,
    row: Uuid,
    laptop: Device,
    phone: Device,
}

/// Ana keeps returns online and has a laptop and a phone.
async fn ana(db: &PgPool) -> Ana {
    let site = Site::with_config(db.clone(), |config| config.returns_online = ReturnsOnline::On);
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
