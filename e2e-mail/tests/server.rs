//! The client of Buwiz Forms 1.0.5, its databases and its sync against this server, over HTTP.

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

use std::sync::{Arc, Mutex};

use bir_core::db::{AccountScope, Database, DbError};
use bir_core::forms::Form2551QDraft;
use bir_core::profile::{EoptTier, TaxpayerProfile};
use bir_core::returns_sync::check_for_tests;
use bir_core::tax_profile::YearFactsPatch;
use bir_submit::{ReturnsError, Submitter, YearList};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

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

    fn with<T>(&self, work: impl FnOnce(&Database) -> Result<T, DbError>) -> T {
        work(&self.db.lock().unwrap()).unwrap()
    }

    async fn check(&self) -> bool {
        self.account.invalidate_account_tins();
        check_for_tests(&self.account, SCOPE, &self.db).await.unwrap()
    }
}

/// Ana's account with two devices, and her approved row.
async fn ana(db: &PgPool) -> (Uuid, String, Device, Device) {
    let site = Site::with_config(db.clone(), |_| {});
    let (id, _) = site.person("ana@example.test").await;
    let row = add_claim(db, id, ROOT, "approved").await;
    let url = app::listen(site.router.clone()).await;
    let laptop = Device::new(app::app(&url, id, app_token(db, id).await));
    let phone = Device::new(app::app(&url, id, app_token(db, id).await));
    (id, row.to_string(), laptop, phone)
}

#[sqlx::test(migrations = "../migrations")]
async fn the_tins_and_their_details_are_read_and_written(db: PgPool) {
    let (_, row, laptop, phone) = ana(&db).await;
    for device in [&laptop, &phone] {
        let read = device.account.refresh_account_tins().await.unwrap();
        assert!(read.complete && !read.stale && read.rows.len() == 1);
        let tin = &read.rows[0];
        assert!(tin.id == row && tin.can_send && !tin.year_facts);
    }

    // Nothing was written yet: version 0, and no error.
    assert_eq!(laptop.account.details_get(&row).await.unwrap().version, 0);
    let details = json!({ "registered_address": "1 Example Street, Pasig", "zip_code": "1600", "rdo_code": "040" });
    let saved = laptop.account.details_put(&row, 0, &details).await.unwrap();
    assert_eq!(saved.version, 1);
    let read = phone.account.details_get(&row).await.unwrap();
    assert_eq!((read.version, &read.details["zip_code"]), (1, &json!("1600")));
    let late = phone.account.details_put(&row, 0, &details).await;
    assert!(matches!(late, Err(bir_submit::tins::DetailsError::VersionConflict(1, _))), "{late:?}");
}

/// What this server does not have reads as not offered, never as an error that stops the app.
#[sqlx::test(migrations = "../migrations")]
async fn what_the_server_does_not_offer_is_off(db: PgPool) {
    let (_, row, laptop, _) = ana(&db).await;
    let account = &laptop.account;
    assert!(account.filings(None).await.unwrap().is_none());
    assert!(account.filings(Some("2026-01-01 a+b")).await.unwrap().is_none());
    let none = account.filings_to_hand_over(None).await;
    assert!(matches!(none, Err(ReturnsError::NotFound)), "{:?}", none.err());
    let none = account.returns_online(None).await;
    assert!(matches!(none, Err(ReturnsError::Off)), "{:?}", none.err());
    for list in YearList::ALL {
        let none = account.years_online(&row, list).await;
        assert!(matches!(none, Err(ReturnsError::NotFound | ReturnsError::Off)), "{:?}", none.err());
    }
    assert!(account.keep_returns_online(true).await.is_err());
    assert!(account.keep_years_online(true).await.is_err());
    account.keep_returns_online(false).await.unwrap();
    account.delete_all_returns_online().await.unwrap();
    assert!(account.mail_boxes().await.unwrap().is_none());
    assert!(account.account_invites().await.unwrap().invites.is_empty());
    assert!(account.access_requests().await.unwrap().is_empty());
}

/// The ticket of a return, with the mark that the app adds now and without it.
#[sqlx::test(migrations = "../migrations")]
async fn a_ticket_is_given_with_and_without_the_amended_mark(db: PgPool) {
    let (id, _, laptop, _) = ana(&db).await;
    add_claim(&db, id, "000444002", "pending").await;
    let ask = |tin: &str, amended: Option<bool>, key: &str| {
        let mut asked = json!({ "tin": tin, "form": "2551Qv2018", "period": "122026Q1", "payload_sha256": "ab".repeat(32),
            "email": "ana@example.test", "idempotency_key": key });
        if let Some(amended) = amended {
            asked["amended"] = json!(amended);
        }
        asked
    };
    for (amended, key) in [(None, "one"), (Some(false), "two"), (Some(true), "three")] {
        let asked = ask("00044400100000", amended, key);
        let ticket: Value = laptop.account.signed("POST", "/api/tickets", &asked).await.unwrap();
        assert!(ticket["ticket"].is_string() && ticket["jti"].is_string(), "{key}");
        assert!(ticket.get("warning").is_none(), "{key}: nothing that would hold the send");
    }
    let held = laptop.account.signed("POST", "/api/tickets", &ask("00044400200000", Some(false), "four")).await;
    assert!(held.unwrap_err().to_string().contains("tin_pending"));
}

/// The app's checks change nothing on a device and ask nothing of the person.
#[sqlx::test(migrations = "../migrations")]
async fn the_checks_leave_returns_forms_and_facts_as_they_are(db: PgPool) {
    let (_, _, laptop, phone) = ana(&db).await;
    let tin = taxpayer().tin.full();
    for quarter in 1..=3 {
        let mut draft = Form2551QDraft::new_from_profile(&taxpayer(), 2026, quarter);
        draft.contact_number = format!("quarter {quarter}");
        laptop.with(|db| db.save_2551q_draft(&draft));
    }
    {
        let db = laptop.db.lock().unwrap();
        db.set_yearly_forms(&tin, 2026, &["1701Q", "2551Q"]).unwrap();
        let facts = YearFactsPatch::from_json(&json!({ "eopt_tier": "Small", "atc_codes": ["WI010"] })).unwrap();
        db.set_year_facts(&tin, 2026, &facts).unwrap();
    }
    for _ in 0..3 {
        assert!(!laptop.check().await, "no news for the pages");
        assert!(!phone.check().await, "no news for the pages");
        for device in [&laptop, &phone] {
            let feed = device.with(|db| db.return_feed(SCOPE));
            assert!(feed.on.is_none() && feed.facts.is_none() && feed.wait_until.is_none());
            assert!(device.with(|db| db.waiting_returns(SCOPE)).is_empty());
            assert!(device.with(|db| db.years_that_differ(SCOPE)).is_empty());
        }
    }
    for quarter in 1..=3 {
        let kept = laptop.with(|db| db.get_2551q_draft(&tin, 2026, quarter)).unwrap();
        assert_eq!(kept.contact_number, format!("quarter {quarter}"));
        assert!(phone.with(|db| db.get_2551q_draft(&tin, 2026, quarter)).is_none());
    }
    let db = laptop.db.lock().unwrap();
    assert_eq!(db.active_form_codes_for_year(&tin, 2026).unwrap(), ["1701Q", "2551Q"]);
    let facts = db.effective_year_facts(&tin, 2026).unwrap().facts;
    assert!(facts.eopt_tier == Some(EoptTier::Small) && facts.atc_codes == ["WI010"]);
}

/// A practice account, as the one a store's reviewer signs in with.
#[sqlx::test(migrations = "../migrations")]
async fn a_practice_account_reads_its_tins_and_gets_no_ticket(db: PgPool) {
    let (id, _, laptop, _) = ana(&db).await;
    make_practice(&db, id).await;
    assert_eq!(laptop.account.refresh_account_tins().await.unwrap().rows.len(), 1);
    assert!(laptop.account.account_invites().await.unwrap().invites.is_empty());
    assert!(!laptop.check().await);
    let held = laptop.account.ticket_probe("00044400100000-2551Qv2018-122026Q1#ana@example.test#.xml", b"<x/>").await;
    assert!(held.unwrap_err().to_string().contains("account_practice"));
}
