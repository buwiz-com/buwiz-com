//! Returns kept online as the app keeps them (relay-protocol.md §5.6): the
//! real client of Buwiz Forms against this server, over HTTP, with two devices
//! and two accounts. Each test gets its own database from `#[sqlx::test]`.

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

use bir_submit::{
    HereOnline, KeptState, OnlineCopy, OnlineReturn, ReturnsError, ReturnsView, SaveReturn, SavedReturn, Submitter,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::base::config::ReturnsOnline;
use common::*;

const ROOT: &str = "000444001";

struct Server {
    db: PgPool,
    site: Site,
    url: String,
}

impl Server {
    async fn start(db: &PgPool, setting: ReturnsOnline) -> Self {
        let site = Site::with_config(db.clone(), |config| {
            config.returns_online = setting;
            config.firm_view = true;
        });
        let url = app::listen(site.router.clone()).await;
        Self { db: db.clone(), site, url }
    }

    async fn device(&self, account: Uuid) -> Submitter {
        app::app(&self.url, account, app_token(&self.db, account).await)
    }

    /// An account with two devices and its row of [`ROOT`].
    async fn person(&self, email: &str, status: &str) -> (Uuid, String, [Submitter; 2]) {
        let (account, _) = self.site.person(email).await;
        let row = add_claim(&self.db, account, ROOT, status).await.to_string();
        (account, row, [self.device(account).await, self.device(account).await])
    }
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn draft(tax_due: f64) -> Value {
    json!({ "record": { "created_at": "2026-04-01T08:00:00+08:00" },
        "form": { "name": "Ana Peña", "tax_due": tax_due, "rows": [{ "amount": 7, "note": null }] } })
}

fn of<'a>(id: &'a str, row: &'a str, version: i64, content: &'a Value) -> SaveReturn<'a> {
    let state = if content.get("filed").is_some() { KeptState::Filed } else { KeptState::Draft };
    SaveReturn { id, profile_id: row, form: "1701Qv2018", period: "2026Q1", state, version, content }
}

async fn save(
    device: &Submitter,
    id: &str,
    row: &str,
    version: i64,
    content: &Value,
) -> Result<SavedReturn, ReturnsError> {
    device.save_return_online(&of(id, row, version, content)).await
}

fn here(online: OnlineReturn) -> HereOnline {
    match online.kept {
        OnlineCopy::Here(here) => here,
        _ => panic!("the return is online"),
    }
}

async fn content(device: &Submitter, id: &str) -> Option<Value> {
    here(device.return_online(id).await.unwrap()).content
}

/// Every return in the list, page after page, and how many each page held.
async fn all(device: &Submitter) -> (Vec<OnlineReturn>, Vec<usize>) {
    let (mut returns, mut pages, mut since) = (Vec::new(), Vec::new(), None::<String>);
    loop {
        let page = device.returns_online(since.as_deref()).await.unwrap();
        pages.push(page.returns.len());
        returns.extend(page.returns);
        since = page.next;
        if !page.more {
            return (returns, pages);
        }
    }
}

#[sqlx::test(migrations = "../migrations")]
async fn two_devices_have_one_return_from_the_draft_to_the_paid_mark(db: PgPool) {
    let server = Server::start(&db, ReturnsOnline::On).await;
    let (_, row, [laptop, phone]) = server.person("ana@example.test", "approved").await;
    let id = new_id();
    // An amount that was worked out: every digit of it arrives.
    let first = draft(100.0 / 3.0);
    assert!(!laptop.returns_online(None).await.unwrap().on);
    assert!(matches!(save(&laptop, &id, &row, 0, &first).await, Err(ReturnsError::NotOn)));
    laptop.keep_returns_online(true).await.unwrap();
    assert!(phone.returns_online(None).await.unwrap().on, "it holds for the account");
    let saved = save(&laptop, &id, &row, 0, &first).await.unwrap();
    assert_eq!(saved, SavedReturn { version: 1, same_return: Vec::new() });

    let page = phone.returns_online(None).await.unwrap();
    let [listed] = page.returns.as_slice() else { panic!("{} returns", page.returns.len()) };
    assert_eq!((listed.id.as_str(), listed.version), (id.as_str(), 1));
    let listed = here(listed.clone());
    assert_eq!((&listed.profile_id, listed.form.as_str(), listed.period.as_str()), (&row, "1701Qv2018", "2026Q1"));
    assert!(listed.state == KeptState::Draft && !listed.handed_over && listed.size > 0 && listed.content.is_none());
    assert_eq!(content(&phone, &id).await.as_ref(), Some(&first));

    // The phone changes it; the laptop, still at version 1, gets the phone's.
    let second = draft(0.1 + 0.2);
    assert_eq!(save(&phone, &id, &row, 1, &second).await.unwrap().version, 2);
    let Err(ReturnsError::Changed(Some(current))) = save(&laptop, &id, &row, 1, &first).await else {
        panic!("it changed on the phone")
    };
    assert_eq!((current.version, here(*current).content), (2, Some(second.clone())));

    // Filed on the laptop, where an old row says Paid and not when; the phone's
    // later word takes its place.
    let mut filed = second;
    filed["filed"] = json!({ "submitted_at": "2026-04-20T01:02:03+00:00", "confirmed_at": null,
        "submission_filename": "a-file.xml", "submitted_payload": "<file>\r\n</file>" });
    filed["filed"]["paid"] = json!({ "paid": true, "changed_at": "1970-01-01T00:00:00+00:00" });
    assert_eq!(save(&laptop, &id, &row, 2, &filed).await.unwrap().version, 3);
    assert_eq!(content(&phone, &id).await.as_ref(), Some(&filed));
    filed["filed"]["paid"] = json!({ "paid": false, "changed_at": "2026-04-21T01:02:03.123456789+00:00" });
    assert_eq!(save(&phone, &id, &row, 3, &filed).await.unwrap().version, 4);
    let read = here(laptop.return_online(&id).await.unwrap());
    assert!(read.state == KeptState::Filed && read.content == Some(filed));

    // Deleted on one, it goes from the other, and an old copy does not bring it back.
    assert!(matches!(laptop.delete_return_online(&id, 3).await, Err(ReturnsError::Changed(Some(_)))));
    assert_eq!(laptop.delete_return_online(&id, 4).await.unwrap(), 5);
    assert!(all(&phone).await.0[0].kept == OnlineCopy::Deleted);
    let Err(ReturnsError::Changed(Some(current))) = save(&phone, &id, &row, 4, &first).await else {
        panic!("it was deleted")
    };
    assert!(current.version == 5 && current.kept == OnlineCopy::Deleted);
}

#[sqlx::test(migrations = "../migrations")]
async fn who_stops_keeps_the_returns_on_the_devices_and_may_start_again(db: PgPool) {
    let server = Server::start(&db, ReturnsOnline::On).await;
    let (_, row, [laptop, phone]) = server.person("ana@example.test", "approved").await;
    let (id, first) = (new_id(), draft(1.0));
    laptop.keep_returns_online(true).await.unwrap();
    save(&laptop, &id, &row, 0, &first).await.unwrap();

    // Stopped alone: what is online stays there to be read.
    phone.keep_returns_online(false).await.unwrap();
    assert!(!laptop.returns_online(None).await.unwrap().on);
    assert!(matches!(save(&laptop, &id, &row, 1, &first).await, Err(ReturnsError::NotOn)));
    assert_eq!(content(&laptop, &id).await.as_ref(), Some(&first));

    // Stopped with all of it deleted there.
    phone.delete_all_returns_online().await.unwrap();
    let mark = all(&laptop).await.0.remove(0);
    assert!(mark.version == 2 && mark.kept == OnlineCopy::Stopped);
    laptop.keep_returns_online(true).await.unwrap();
    assert_eq!(save(&laptop, &id, &row, mark.version, &first).await.unwrap().version, 3);
    assert_eq!(content(&phone, &id).await, Some(first));
}

#[sqlx::test(migrations = "../migrations")]
async fn two_accounts_with_one_tin_keep_their_own_returns(db: PgPool) {
    let server = Server::start(&db, ReturnsOnline::On).await;
    let (_, anas_row, [ana, _]) = server.person("ana@example.test", "approved").await;
    let (_, bens_row, [ben, bens_phone]) = server.person("ben@example.test", "unverified").await;
    ana.keep_returns_online(true).await.unwrap();
    ben.keep_returns_online(true).await.unwrap();
    let (id, hers, his) = (new_id(), draft(1.0), draft(2.0));
    save(&ana, &id, &anas_row, 0, &hers).await.unwrap();

    assert!(matches!(save(&ben, &id, &bens_row, 0, &his).await, Err(ReturnsError::TinNotVerified)));
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1::uuid, $2::uuid, 'file')",
    )
    .bind(&anas_row)
    .bind(&bens_row)
    .execute(&db)
    .await
    .unwrap();
    assert!(all(&ben).await.0.is_empty());
    assert!(matches!(ben.return_online(&id).await, Err(ReturnsError::NotFound)));
    assert!(matches!(ben.delete_return_online(&id, 1).await, Err(ReturnsError::NotFound)));
    assert!(matches!(save(&ben, &new_id(), &anas_row, 0, &his).await, Err(ReturnsError::NotFound)));

    // The same id in two accounts is two returns.
    assert_eq!(save(&ben, &id, &bens_row, 0, &his).await.unwrap().version, 1);
    assert_eq!(content(&bens_phone, &id).await, Some(his));
    ben.delete_all_returns_online().await.unwrap();
    assert_eq!(content(&ana, &id).await, Some(hers));
}

#[sqlx::test(migrations = "../migrations")]
async fn a_long_list_comes_in_pages_and_a_later_read_misses_nothing(db: PgPool) {
    let server = Server::start(&db, ReturnsOnline::On).await;
    let (_, row, [laptop, phone]) = server.person("ana@example.test", "approved").await;
    laptop.keep_returns_online(true).await.unwrap();
    let small = draft(1.0);
    let mut saved: Vec<String> = Vec::new();
    for _ in 0..201 {
        let id = new_id();
        let mut same = save(&laptop, &id, &row, 0, &small).await.unwrap().same_return;
        same.sort_unstable();
        saved.sort_unstable();
        assert_eq!(same, saved, "all of one form and period");
        saved.push(id);
    }
    let (returns, pages) = all(&phone).await;
    assert_eq!(pages, [200, 1]);
    let mut listed: Vec<String> = returns.into_iter().map(|online| online.id).collect();
    listed.sort_unstable();
    saved.sort_unstable();
    assert_eq!(listed, saved);

    // A change of the last seconds comes twice rather than not at all.
    let id = new_id();
    save(&laptop, &id, &row, 0, &small).await.unwrap();
    let mut page = phone.returns_online(None).await.unwrap();
    while page.more {
        page = phone.returns_online(page.next.as_deref()).await.unwrap();
    }
    assert_eq!(page.returns.last().map(|online| &online.id), Some(&id));
    let mut again = phone.returns_online(page.next.as_deref()).await.unwrap();
    while again.more {
        again = phone.returns_online(again.next.as_deref()).await.unwrap();
    }
    assert_eq!(again.returns.last().map(|online| &online.id), Some(&id));
    let refused = phone.returns_online(Some("not a marker")).await;
    assert!(matches!(refused, Err(ReturnsError::Refused { code, .. }) if code == "bad_request"));
}

#[sqlx::test(migrations = "../migrations")]
async fn the_app_hears_why_a_return_is_not_kept(db: PgPool) {
    let off = Server::start(&db, ReturnsOnline::Off).await;
    let (account, row, [app, _]) = off.person("ana@example.test", "approved").await;
    assert!(matches!(app.returns_online(None).await, Err(ReturnsError::Off)));
    assert!(matches!(app.keep_returns_online(true).await, Err(ReturnsError::Off)));
    app.keep_returns_online(false).await.expect("stopping always works");
    app.delete_all_returns_online().await.expect("and deleting");

    let server = Server::start(&db, ReturnsOnline::On).await;
    let app = server.device(account).await;
    app.keep_returns_online(true).await.unwrap();
    let (id, small) = (new_id(), draft(1.0));
    save(&app, &id, &row, 0, &small).await.unwrap();
    assert!(matches!(save(&app, &new_id(), &row, 4, &small).await, Err(ReturnsError::NotStored)));
    let other = SaveReturn { form: "2550Qv2024", ..of(&id, &row, 1, &small) };
    assert!(matches!(app.save_return_online(&other).await, Err(ReturnsError::AnotherReturn)));
    let large = json!({ "record": {}, "form": { "text": "x".repeat(600 * 1024) } });
    assert!(matches!(save(&app, &id, &row, 1, &large).await, Err(ReturnsError::TooLarge)));

    let mut of_a_device = small.clone();
    of_a_device["form"]["rows"][0]["relay_pending"] = Value::Null;
    let marked = |changed_at: &str| json!({ "record": {}, "form": {}, "filed": { "paid": { "paid": true, "changed_at": changed_at } } });
    for (content, code, field) in [
        (of_a_device, "device_field", "form.relay_pending"),
        (marked(""), "bad_paid", ""),
        (marked(&"1".repeat(41)), "bad_paid", ""),
        (json!({ "form": {} }), "bad_request", ""),
    ] {
        match save(&app, &id, &row, 1, &content).await {
            Err(ReturnsError::Refused { code: said, field: named }) => {
                assert_eq!((said.as_str(), named.as_str()), (code, field));
            }
            _ => panic!("{code}"),
        }
    }
    assert_eq!(content(&app, &id).await, Some(small), "nothing of it was kept");
}

/// Ana's TIN is shared with ben, and ana says in the app what ben may view.
#[sqlx::test(migrations = "../migrations")]
async fn the_owner_chooses_in_the_app_what_an_account_may_view(db: PgPool) {
    let server = Server::start(&db, ReturnsOnline::On).await;
    let (_, row, [ana, anas_phone]) = server.person("ana@example.test", "approved").await;
    let (_, bens_row, [ben, _]) = server.person("ben@example.test", "unverified").await;
    assert!(ana.tin_shares(&row).await.unwrap().is_empty());
    let share: Uuid = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1::uuid, $2::uuid, 'file')
         RETURNING id",
    )
    .bind(&row)
    .bind(&bens_row)
    .fetch_one(&db)
    .await
    .unwrap();
    let share = share.to_string();
    let shown = async || anas_phone.tin_shares(&row).await.unwrap().remove(0);
    let listed = shown().await;
    assert_eq!((&*listed.id, &*listed.email, &*listed.role), (&*share, "ben@example.test", "file"));
    assert_eq!(listed.returns, Some(ReturnsView::Nothing));

    // Nothing to show before returns are kept online.
    let all = ReturnsView::Everything;
    assert!(matches!(ana.show_returns(&row, &share, &all).await, Err(ReturnsError::NotOn)));
    ana.keep_returns_online(true).await.unwrap();

    // Every form that the app offers is one that the server knows.
    let mut offered: Vec<String> = bir_core::returns::filed_forms().into_iter().map(String::from).collect();
    offered.sort_unstable();
    offered.dedup();
    for view in
        [ReturnsView::Forms(offered), all.clone(), ReturnsView::Nothing, ReturnsView::Forms(vec!["1701Q".into()])]
    {
        assert_eq!(ana.show_returns(&row, &share, &view).await.unwrap().returns.as_ref(), Some(&view));
        assert_eq!(shown().await.returns, Some(view));
    }

    // Only the owner chooses, and only for a share there is.
    ben.keep_returns_online(true).await.unwrap();
    assert!(matches!(ben.tin_shares(&row).await, Err(ReturnsError::NotFound)));
    assert!(matches!(ben.show_returns(&row, &share, &all).await, Err(ReturnsError::NotFound)));
    assert!(matches!(ben.show_returns(&bens_row, &share, &all).await, Err(ReturnsError::NotFound)));
    assert!(matches!(ana.show_returns(&row, &new_id(), &all).await, Err(ReturnsError::NotFound)));
    let unknown = ReturnsView::Forms(vec!["1701Qv2018".into()]);
    let refused = ana.show_returns(&row, &share, &unknown).await;
    assert!(matches!(refused, Err(ReturnsError::Refused { code, .. }) if code == "bad_form"));
    assert_eq!(shown().await.returns, Some(ReturnsView::Forms(vec!["1701Q".into()])));

    // Who stops shows nothing, also after a new start.
    ana.keep_returns_online(false).await.unwrap();
    ana.keep_returns_online(true).await.unwrap();
    assert_eq!(shown().await.returns, Some(ReturnsView::Nothing));

    // While the server offers none of it, the app is not told of a choice, and
    // what was shown can still be taken back.
    ana.show_returns(&row, &share, &all).await.unwrap();
    let off = Server::start(&db, ReturnsOnline::Off).await;
    let account: Uuid = sqlx::query_scalar("SELECT account_id FROM tin_claims WHERE id = $1::uuid")
        .bind(&row)
        .fetch_one(&db)
        .await
        .unwrap();
    let ana = off.device(account).await;
    assert_eq!(ana.tin_shares(&row).await.unwrap()[0].returns, Some(ReturnsView::Everything));
    assert!(matches!(ana.show_returns(&row, &share, &all).await, Err(ReturnsError::Off)));
    assert_eq!(ana.show_returns(&row, &share, &ReturnsView::Nothing).await.unwrap().returns, None);

    // The end of the share takes it off the list.
    sqlx::query("UPDATE claim_grants SET revoked_at = now()").execute(&db).await.unwrap();
    assert!(anas_phone.tin_shares(&row).await.unwrap().is_empty());
}
