//! The forms and tax facts of each year on two devices, by the app's own databases and
//! sync (`bir-core`) against this server (relay-protocol.md §9). Each test gets its own
//! database from `#[sqlx::test]`.

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

use std::sync::{Arc, Mutex};

use bir_core::db::{AccountScope, Database};
use bir_core::profile::{EoptTier, TaxpayerProfile};
use bir_core::returns_sync::check_for_tests;
use bir_core::tax_profile::{YearFacts, YearFactsPatch};
use bir_submit::{ReturnsError, Submitter, YearList};
use serde_json::{Value, json};
use sqlx::PgPool;

use buwiz_cloud::base::config::{ReturnsOnline, YearFacts as Switch};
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

    /// One check that reads the lists, however lately they were read.
    async fn check(&self) {
        self.account.invalidate_account_tins();
        self.db.lock().unwrap().connection().execute("UPDATE year_lists SET read_at_unix = 0", []).unwrap();
        check_for_tests(&self.account, SCOPE, &self.db).await.unwrap();
    }

    fn set_forms(&self, forms: &[&str]) {
        self.db.lock().unwrap().set_yearly_forms(&taxpayer().tin.full(), 2026, forms).unwrap();
    }

    fn forms(&self) -> Vec<String> {
        self.db.lock().unwrap().active_form_codes_for_year(&taxpayer().tin.full(), 2026).unwrap()
    }

    fn set_facts(&self, facts: &Value) {
        let patch = YearFactsPatch::from_json(facts).unwrap();
        self.db.lock().unwrap().set_year_facts(&taxpayer().tin.full(), 2026, &patch).unwrap();
    }

    fn facts(&self) -> YearFacts {
        self.db.lock().unwrap().effective_year_facts(&taxpayer().tin.full(), 2026).unwrap().facts
    }
}

/// Ana's row, her laptop and her phone. She said yes to the years on the laptop.
async fn ana(db: &PgPool) -> (String, Device, Device) {
    let site = Site::with_config(db.clone(), |config| {
        config.returns_online = ReturnsOnline::On;
        config.year_facts = Switch::On;
    });
    let (id, _) = site.person("ana@example.test").await;
    let row = add_claim(db, id, ROOT, "approved").await;
    let url = app::listen(site.router.clone()).await;
    let laptop = Device::new(app::app(&url, id, app_token(db, id).await));
    let phone = Device::new(app::app(&url, id, app_token(db, id).await));
    laptop.account.keep_years_online(true).await.unwrap();
    (row.to_string(), laptop, phone)
}

/// The lists the server has with content: of facts, and of forms.
async fn kept(db: &PgPool) -> (i64, i64) {
    sqlx::query_as("SELECT (SELECT count(ciphertext) FROM claim_year_facts), (SELECT count(years) FROM claim_forms)")
        .fetch_one(db)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../migrations")]
async fn the_years_are_the_same_on_both_devices(db: PgPool) {
    let (_, laptop, phone) = ana(&db).await;
    laptop.set_forms(&["1701Q", "2551Q"]);
    laptop.set_facts(&json!({ "eopt_tier": "Small", "tax_classification": "SelfEmployed",
        "income_tax_election": "EightPercent", "is_government_withholding_entity": false, "atc_codes": ["WI010"] }));
    laptop.check().await;
    phone.check().await;
    assert_eq!(phone.forms(), ["1701Q", "2551Q"]);
    assert!(phone.facts() == laptop.facts() && phone.facts().eopt_tier == Some(EoptTier::Small));

    // What one device takes out is out on the other.
    phone.set_forms(&["2551Q"]);
    phone.set_facts(&json!({ "eopt_tier": null }));
    phone.check().await;
    laptop.check().await;
    assert_eq!((laptop.forms(), laptop.facts().eopt_tier), (vec!["2551Q".to_owned()], None));
    assert_eq!(laptop.facts().atc_codes, ["WI010"]);
}

/// The yes is taken back by turning returns online off, by a no to the years alone, and by
/// deleting what is stored: nothing stays on the server and all of it on the devices. After
/// a new yes, a device that missed the stop keeps its own, also where another wrote first.
#[sqlx::test(migrations = "../migrations")]
async fn a_stop_empties_the_account_and_no_device(db: PgPool) {
    let (row, laptop, phone) = ana(&db).await;
    for stop in ["off", "no to the years", "delete"] {
        laptop.set_forms(&["1701Q", "2551Q"]);
        laptop.set_facts(&json!({ "eopt_tier": "Small", "atc_codes": ["WI010"] }));
        laptop.check().await;
        phone.check().await;
        assert_eq!(kept(&db).await, (1, 1), "{stop}");
        match stop {
            "off" => laptop.account.keep_returns_online(false).await.unwrap(),
            "no to the years" => laptop.account.keep_years_online(false).await.unwrap(),
            _ => laptop.account.delete_all_returns_online().await.unwrap(),
        }
        assert_eq!(kept(&db).await, (0, 0), "{stop}");
        for list in YearList::ALL {
            assert!(matches!(laptop.account.years_online(&row, list).await, Err(ReturnsError::Off)), "{stop}");
        }

        laptop.account.keep_years_online(true).await.unwrap();
        for list in YearList::ALL {
            let there = laptop.account.years_online(&row, list).await.unwrap();
            assert!(there.stopped && there.years.is_empty() && there.began == there.version, "{stop}: {there:?}");
        }
        laptop.set_forms(&["1701Q"]);
        laptop.set_facts(&json!({ "atc_codes": null }));
        laptop.check().await;
        phone.check().await;
        laptop.check().await;
        for device in [&laptop, &phone] {
            assert_eq!(device.forms(), ["1701Q", "2551Q"], "{stop}");
            assert_eq!(device.facts().eopt_tier, Some(EoptTier::Small), "{stop}");
            assert_eq!(device.facts().atc_codes, ["WI010"], "{stop}");
        }
    }
}
