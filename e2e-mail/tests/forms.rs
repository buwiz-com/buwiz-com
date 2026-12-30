//! A return of every form from one device to the other, as a draft and then
//! filed, by the app's own sync against this server. The samples and the
//! comparing are the app's (`crates/bir-core/tests/sample_payloads`).

#[path = "../../tests/common/mod.rs"]
mod common;

mod app;

// Not here where only the format is checked.
#[rustfmt::skip]
#[path = "../client/crates/bir-core/tests/sample_payloads/returns_between_devices.rs"]
mod returns_between_devices;

use sqlx::PgPool;

use buwiz_cloud::base::config::ReturnsOnline;
use common::*;
use returns_between_devices::{every_form_goes_over, one_of_every_form};

/// The TIN of the samples.
const ROOT: &str = "123456788";

#[sqlx::test(migrations = "../migrations")]
async fn a_return_of_every_form_is_the_same_on_the_other_device(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| config.returns_online = ReturnsOnline::On);
    let (id, _) = site.person("ana@example.test").await;
    add_claim(&db, id, ROOT, "approved").await;
    let url = app::listen(site.router.clone()).await;
    let devices = [app::app(&url, id, app_token(&db, id).await), app::app(&url, id, app_token(&db, id).await)];

    // The largest forms need more stack than a test has; the server stays on
    // this thread.
    let (done, ended) = tokio::sync::oneshot::channel();
    let run = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(every_form_goes_over(devices, &one_of_every_form()));
        let _ = done.send(());
    });
    let _ = ended.await;
    run.unwrap().join().expect("every form went over");
}
