//! The filing site against Postgres: the installers, the download and
//! home pages, and the routes on its own host.
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in
//! (`docker compose up -d`, then the URL from `.env.example`).

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use buwiz_cloud::sites::downloads::{self, Arch, Kind, Platform, Total};
use serde_json::Value;
use sqlx::PgPool;

use common::*;

/// A stand-in for the `buwiz-releases` bucket: the root `/latest.json` and
/// the app's own `/ebirforms/latest.json` are whatever the test sets, or a
/// 404 while unset.
#[derive(Clone, Default)]
struct FakeReleases {
    root: Arc<Mutex<Option<Vec<u8>>>>,
    own: Arc<Mutex<Option<Vec<u8>>>>,
}

impl FakeReleases {
    /// Serves the bucket on a free port; returns it and its URL.
    async fn start() -> (Self, String) {
        let releases = Self::default();
        let serve = |shared: Arc<Mutex<Option<Vec<u8>>>>| {
            axum::routing::get(move || {
                let latest = shared.lock().unwrap().clone();
                async move {
                    match latest {
                        Some(bytes) => bytes.into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            })
        };
        let app = axum::Router::new()
            .route("/latest.json", serve(releases.root.clone()))
            .route("/ebirforms/latest.json", serve(releases.own.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (releases, url)
    }

    /// The root `latest.json`, as before the bucket had a folder per app.
    fn set_latest(&self, latest: &[u8]) {
        *self.root.lock().unwrap() = Some(latest.to_vec());
    }

    /// The app's own `ebirforms/latest.json`.
    fn set_own_latest(&self, latest: &[u8]) {
        *self.own.lock().unwrap() = Some(latest.to_vec());
    }
}

/// A manifest server that never answers, counting every attempt. Store
/// redirects must not even try it.
async fn hanging_releases() -> (Arc<Mutex<usize>>, String) {
    let hits = Arc::new(Mutex::new(0usize));
    let serve = |shared: Arc<Mutex<usize>>| {
        axum::routing::get(move || {
            let shared = shared.clone();
            async move {
                *shared.lock().unwrap() += 1;
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                StatusCode::NOT_FOUND
            }
        })
    };
    let app = axum::Router::new()
        .route("/latest.json", serve(hits.clone()))
        .route("/ebirforms/latest.json", serve(hits.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (hits, url)
}

const SHA_MAC: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA_DEB: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const SHA_RPM: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

/// One file of a manifest.
fn release_file(platform: &str, arch: &str, kind: &str, file: &str, size: u64, sha: &str) -> Value {
    serde_json::json!({"platform": platform, "arch": arch, "kind": kind, "file": file, "size": size, "sha256": sha})
}

const SHA_APK: &str = "2a5cccb20313ae17f45d821e55b8be4a7f148c4821ddadba19b1895d120238a9";

/// The Android APK as the publish script writes it into the current
/// version's manifest: universal, with its own version label.
fn apk_file() -> Value {
    let mut entry = release_file("android", "universal", "apk", "eBIRForms-Android-1.0.0-33.apk", 171_363_052, SHA_APK);
    entry["version"] = serde_json::json!("1.0.0 (33)");
    entry
}

/// Version 1.2.0 as the release CI (eBIRForms) writes it, named as it names
/// them, with what the first release had: no Android file, one Linux
/// file, and an iOS entry this server does not know, plus `extra` files.
fn latest_json(extra: &[Value]) -> Vec<u8> {
    let other = "0".repeat(64);
    let mut files = vec![
        release_file("macos", "universal", "dmg", "Buwiz-1.2.0-macos-universal.dmg", 84_213_000, SHA_MAC),
        release_file("windows", "x64", "exe", "Buwiz-1.2.0-windows-x64-setup.exe", 60_000_000, &other),
        release_file("linux", "x64", "deb", "buwiz_1.2.0_amd64.deb", 55_000_000, SHA_DEB),
        release_file("ios", "arm64", "ipa", "Buwiz.ipa", 1, &other),
    ];
    files.extend_from_slice(extra);
    serde_json::json!({"version": "1.2.0", "published_at": "2026-11-02T01:00:00Z", "files": files})
        .to_string()
        .into_bytes()
}

/// The rest of what the CI uploads: the MSI, ARM64 debs, rpms and tarballs
/// for both processors, and the Linux install script.
fn later_files() -> Vec<Value> {
    let other = "0".repeat(64);
    vec![
        release_file("windows", "x64", "msi", "Buwiz-1.2.0-windows-x64.msi", 62_000_000, &other),
        release_file("linux", "arm64", "deb", "buwiz_1.2.0_arm64.deb", 54_000_000, &other),
        release_file("linux", "x64", "rpm", "Buwiz-1.2.0-linux-x64.rpm", 56_000_000, SHA_RPM),
        release_file("linux", "arm64", "rpm", "Buwiz-1.2.0-linux-arm64.rpm", 55_500_000, &other),
        release_file("linux", "x64", "targz", "Buwiz-1.2.0-linux-x64.tar.gz", 57_000_000, &other),
        release_file("linux", "arm64", "targz", "Buwiz-1.2.0-linux-arm64.tar.gz", 56_500_000, &other),
        release_file("linux", "universal", "sh", "Buwiz-1.2.0-linux-install.sh", 4_000, &other),
    ]
}

async fn download_from(site: &Site, path: &str) -> Response {
    site.on_host(FORMS_HOST, path).await
}

/// Asks for `path` on the filing site as a browser does, with `User-Agent`.
async fn browse(site: &Site, path: &str, user_agent: &str) -> Response {
    browse_on(site, FORMS_HOST, path, user_agent).await
}

/// Asks for `path` on `host` as a browser does, with `User-Agent`.
async fn browse_on(site: &Site, host: &str, path: &str, user_agent: &str) -> Response {
    let request = Request::get(path)
        .header(header::HOST, host)
        .header(header::USER_AGENT, user_agent)
        .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8");
    site.send(request.body(Body::empty()).unwrap()).await
}

fn cache_control(response: &Response) -> &str {
    response.headers().get(header::CACHE_CONTROL).map_or("", |value| value.to_str().unwrap())
}

/// Asks for each path and checks it redirects, uncached, to `target`.
async fn assert_redirects(site: &Site, cases: &[(&str, String)]) {
    for (path, target) in cases {
        let response = download_from(site, path).await;
        assert_eq!(response.status(), StatusCode::FOUND, "{path}");
        assert_eq!(&location(&response), target, "{path}");
        assert_eq!(cache_control(&response), "no-store", "{path}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn downloads_go_to_the_released_installer_without_caching(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);
    let file = |name: &str| format!("{url}/releases/v1.2.0/{name}");
    assert_redirects(
        &site,
        &[
            ("/download/mac", file("Buwiz-1.2.0-macos-universal.dmg")),
            ("/download/mac?arch=arm64", file("Buwiz-1.2.0-macos-universal.dmg")),
            ("/download/windows", "https://apps.microsoft.com/detail/9N1V7GD74NBG".into()),
            ("/download/windows?kind=", "https://apps.microsoft.com/detail/9N1V7GD74NBG".into()),
            ("/download/windows?arch=", "https://apps.microsoft.com/detail/9N1V7GD74NBG".into()),
            ("/download/windows?kind=exe&arch=x64", file("Buwiz-1.2.0-windows-x64-setup.exe")),
            // Linux is the x64 deb unless asked otherwise, and anything it
            // does not know is too.
            ("/download/linux", file("buwiz_1.2.0_amd64.deb")),
            ("/download/linux?kind=deb&arch=x64", file("buwiz_1.2.0_amd64.deb")),
            ("/download/linux?kind=", file("buwiz_1.2.0_amd64.deb")),
            ("/download/linux?kind=nonsense&arch=nonsense", file("buwiz_1.2.0_amd64.deb")),
            ("/download/linux?kind=msi", file("buwiz_1.2.0_amd64.deb")),
            // No such file: the platform on the download page, with the
            // choice made there.
            ("/download/linux?kind=rpm&arch=arm64", "/download?kind=rpm&arch=arm64#linux".into()),
            ("/download/linux?arch=arm64", "/download?kind=deb&arch=arm64#linux".into()),
            ("/download/linux?kind=appimage", "/download?kind=appimage&arch=x64#linux".into()),
            ("/download/windows?kind=msi", "/download#windows".into()),
            ("/download/android", "/download#android".into()),
            ("/download/mac?kind=nonsense", "/download#mac".into()),
        ],
    )
    .await;
    assert_redirects(
        &site,
        [
            ("/download/ios", "https://apps.apple.com/ph/app/ebirforms/id6767850225".into()),
            ("/download/ios?kind=ipa", "https://apps.apple.com/ph/app/ebirforms/id6767850225".into()),
        ]
        .as_slice(),
    )
    .await;
    for path in ["/download/macos", "/download/mac/extra"] {
        assert_eq!(download_from(&site, path).await.status(), StatusCode::NOT_FOUND, "{path}");
    }
    for host in ["account.buwiz.com", "api.buwiz.com"] {
        for path in ["/download/mac", "/download", "/install-linux.sh"] {
            assert_eq!(site.on_host(host, path).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
    // No install script yet: a browser goes to the Linux downloads, and
    // curl gets a 404 rather than a web page to run.
    let script = browse(&site, "/install-linux.sh", "Mozilla/5.0 (X11; Linux x86_64)").await;
    assert_eq!((script.status(), location(&script)), (StatusCode::FOUND, "/download#linux".to_owned()));
    let curl = site
        .send(
            Request::get("/install-linux.sh")
                .header(header::HOST, FORMS_HOST)
                .header(header::ACCEPT, "*/*")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(curl.status(), StatusCode::NOT_FOUND);
    assert_eq!(cache_control(&curl), "no-store");

    // With every file the CI makes, each kind and processor is a query
    // away; Windows still defaults to the installer, not the MSI.
    releases.set_latest(&latest_json(&later_files()));
    let site = Site::with_downloads(db, &url);
    assert_redirects(
        &site,
        &[
            ("/download/windows", "https://apps.microsoft.com/detail/9N1V7GD74NBG".into()),
            ("/download/windows?kind=msi", file("Buwiz-1.2.0-windows-x64.msi")),
            ("/download/linux", file("buwiz_1.2.0_amd64.deb")),
            ("/download/linux?kind=deb&arch=arm64", file("buwiz_1.2.0_arm64.deb")),
            ("/download/linux?kind=rpm", file("Buwiz-1.2.0-linux-x64.rpm")),
            ("/download/linux?kind=rpm&arch=x64", file("Buwiz-1.2.0-linux-x64.rpm")),
            ("/download/linux?kind=rpm&arch=arm64", file("Buwiz-1.2.0-linux-arm64.rpm")),
            ("/download/linux?kind=targz&arch=x64", file("Buwiz-1.2.0-linux-x64.tar.gz")),
            ("/download/linux?kind=targz&arch=arm64", file("Buwiz-1.2.0-linux-arm64.tar.gz")),
            ("/download/android", "/download#android".into()),
            ("/install-linux.sh", file("Buwiz-1.2.0-linux-install.sh")),
        ],
    )
    .await;
}

#[sqlx::test(migrations = "./migrations")]
async fn platform_redirects_follow_each_live_store_and_count_store_clicks(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&later_files()));
    let file = |name: &str| format!("{url}/releases/v1.2.0/{name}");
    let apple = "https://apps.apple.com/ph/app/ebirforms/id6767850225";
    let microsoft = "https://apps.microsoft.com/detail/9N1V7GD74NBG";
    let play = "https://play.google.com/store/apps/details?id=com.buwiz.forms";
    let site = Site::with_downloads(db.clone(), &url);
    assert_redirects(
        &site,
        &[
            ("/download/ios", apple.into()),
            ("/download/windows", microsoft.into()),
            ("/download/android", "/download#android".into()),
            ("/download/mac", file("Buwiz-1.2.0-macos-universal.dmg")),
            ("/download/linux", file("buwiz_1.2.0_amd64.deb")),
        ],
    )
    .await;

    let apple_off = Site::with_downloads_config(db.clone(), &url, |config| config.stores.app_store.live = false);
    assert_redirects(&apple_off, &[("/download/ios", "/download#ios".into())]).await;
    let play_on = Site::with_downloads_config(db.clone(), &url, |config| config.stores.google_play.live = true);
    assert_redirects(
        &play_on,
        &[("/download/android", play.into()), ("/download/android?kind=apk", "/download#android".into())],
    )
    .await;
    let microsoft_off =
        Site::with_downloads_config(db.clone(), &url, |config| config.stores.microsoft_store.live = false);
    assert_redirects(&microsoft_off, &[("/download/windows", file("Buwiz-1.2.0-windows-x64-setup.exe"))]).await;
    let mac_store_on = Site::with_downloads_config(db.clone(), &url, |config| config.stores.mac_app_store.live = true);
    assert_redirects(
        &mac_store_on,
        &[
            ("/download/mac", apple.into()),
            // An explicit desktop installer choice stays a file download.
            ("/download/mac?kind=dmg", file("Buwiz-1.2.0-macos-universal.dmg")),
            ("/download/windows?kind=exe&arch=x64", file("Buwiz-1.2.0-windows-x64-setup.exe")),
        ],
    )
    .await;
    assert_redirects(&mac_store_on, &[("/download/android?kind=apk", "/download#android".into())]).await;

    // Real browser user agents count the two live-store clicks as store
    // clicks, distinct from file downloads without a migration.
    browse(&site, "/download/ios", IPHONE).await;
    browse(&site, "/download/windows", WINDOWS).await;
    browse(&play_on, "/download/android", ANDROID).await;
    browse(&mac_store_on, "/download/mac", MAC).await;
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT platform, arch, kind, count FROM download_counts WHERE arch = 'store' ORDER BY platform",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("android".to_owned(), "store".to_owned(), "google-play".to_owned(), 1),
            ("ios".to_owned(), "store".to_owned(), "app-store".to_owned(), 1),
            ("macos".to_owned(), "store".to_owned(), "mac-app-store".to_owned(), 1),
            ("windows".to_owned(), "store".to_owned(), "microsoft-store".to_owned(), 1),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn downloads_are_counted_per_file_and_day_without_crawlers(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&later_files()));
    let site = Site::with_downloads(db.clone(), &url);
    let fetch = |method: Method, path: &str, agent: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, FORMS_HOST)
            .header(header::USER_AGENT, agent)
            .body(Body::empty())
            .unwrap()
    };
    let person = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15";
    for (method, path, agent) in [
        (Method::GET, "/download/mac", person),
        (Method::GET, "/download/mac?kind=dmg", person),
        (Method::GET, "/download/linux?kind=rpm&arch=arm64", person),
        (Method::GET, "/install-linux.sh", "curl/8.7.1"),
        // Not counted: crawlers and link previews, no User-Agent, a HEAD.
        (Method::GET, "/download/mac", "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"),
        (Method::GET, "/download/mac", "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)"),
        (Method::GET, "/download/mac", ""),
        (Method::HEAD, "/download/windows", person),
    ] {
        assert_eq!(site.send(fetch(method, path, agent)).await.status(), StatusCode::FOUND, "{path} {agent}");
    }
    let total = |platform, arch, kind, count| Total { platform, arch, kind, count };
    assert_eq!(
        downloads::totals(&db, downloads::APP).await.unwrap(),
        vec![
            total(Platform::Mac, Arch::Universal, Kind::Dmg, 2),
            total(Platform::Linux, Arch::Arm64, Kind::Rpm, 1),
            total(Platform::Linux, Arch::Universal, Kind::Sh, 1),
        ]
    );
    // Kept per version and Manila day, and nothing about who asked.
    let rows: Vec<(String, String, String, String, i64, bool)> = sqlx::query_as(
        "SELECT version, platform, arch, kind, count, day = (now() AT TIME ZONE 'Asia/Manila')::date
         FROM download_counts ORDER BY platform, kind",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    let row = |platform: &str, arch: &str, kind: &str, count| {
        ("1.2.0".to_owned(), platform.to_owned(), arch.to_owned(), kind.to_owned(), count, true)
    };
    assert_eq!(
        rows,
        vec![row("linux", "arm64", "rpm", 1), row("linux", "universal", "sh", 1), row("macos", "universal", "dmg", 2)]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn ebirforms_reads_its_own_latest_json_or_else_the_root_one_and_counts_both_as_its_own(db: PgPool) {
    let host = FORMS_HOST;
    let (releases, url) = FakeReleases::start().await;
    // Only the root one, as before the bucket had a folder per app.
    releases.set_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);
    let response = browse_on(&site, host, "/download/mac", MAC).await;
    assert_eq!(location(&response), format!("{url}/releases/v1.2.0/Buwiz-1.2.0-macos-universal.dmg"));
    assert!(text(browse_on(&site, host, "/download", MAC).await).await.contains("Version 1.2.0,"));

    // Its own one: read first, with the files in its folder.
    let own = String::from_utf8(latest_json(&[])).unwrap().replace("1.2.0", "1.3.0");
    releases.set_own_latest(own.as_bytes());
    let site = Site::with_downloads(db.clone(), &url);
    let response = browse_on(&site, host, "/download/mac", MAC).await;
    assert_eq!(location(&response), format!("{url}/ebirforms/releases/v1.3.0/Buwiz-1.3.0-macos-universal.dmg"));
    let page = text(browse_on(&site, host, "/download", MAC).await).await;
    assert!(page.contains("Version 1.3.0,") && !page.contains("1.2.0"), "{page}");
    assert!(!page.contains(&url), "never straight to the bucket");

    // One main action per device card, the visitor's marked once. Windows
    // is a store badge first, with its installer secondary.
    let cards = platform_cards(&page);
    assert_eq!(cards.len(), 5);
    assert_eq!(cards.iter().filter(|card| card.starts_with(" yours\"")).count(), 1);
    for name in ["macOS", "Linux"] {
        let card = card(&cards, name);
        assert_eq!(card.matches("btn-solid").count(), 1, "{card}");
        assert_eq!(card.matches("Download for").count(), 1, "{card}");
    }
    let windows = card(&cards, "Windows");
    assert!(windows.contains("store-badge") && windows.contains("Or download the Windows installer"), "{windows}");
    for name in ["Android", "iOS"] {
        assert!(!card(&cards, name).contains("btn-solid"), "{name}");
    }
    // The home page: one Download button for the device, nowhere else.
    for (agent, href) in [(MAC, "/download/mac"), (WINDOWS, "/download/windows"), (LINUX, "/download/linux")] {
        let home = text(browse_on(&site, host, "/", agent).await).await;
        assert_eq!(home.matches("btn-get").count(), 1, "{agent}");
        assert_eq!(home.matches("Download for").count(), 1, "{agent}");
        assert_eq!(home.matches(r#"href="/download/"#).count(), 1, "{agent}");
        assert!(home.contains(&format!(r#"href="{href}""#)), "{agent}");
        assert_eq!(home.matches(r#"href="/download""#).count(), 1, "Other platforms, once: {agent}");
    }

    // Counted as eBIRForms' downloads, per version.
    let fallback = Site::with_downloads(db.clone(), &url);
    *releases.own.lock().unwrap() = None;
    assert_eq!(browse_on(&fallback, host, "/download/mac", MAC).await.status(), StatusCode::FOUND);
    let total = |platform, arch, kind, count| Total { platform, arch, kind, count };
    assert_eq!(
        downloads::totals(&db, downloads::APP).await.unwrap(),
        vec![total(Platform::Mac, Arch::Universal, Kind::Dmg, 3)]
    );
    let rows: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT app, version, count FROM download_counts ORDER BY version")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows, vec![("ebirforms".into(), "1.2.0".into(), 2), ("ebirforms".into(), "1.3.0".into(), 1)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_android_apk_is_a_direct_file_with_its_own_version_label_until_google_play_is_live(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&[apk_file()]));
    let site = Site::with_downloads(db.clone(), &url);
    let file = |name: &str| format!("{url}/releases/v1.2.0/{name}");
    let apk = file("eBIRForms-Android-1.0.0-33.apk");

    // While Google Play is not live, the bare route and an explicit ask both
    // hand the file out. Once it is live the store has the app: the explicit
    // ask goes to the card with its badge.
    assert_redirects(&site, &[("/download/android", apk.clone()), ("/download/android?kind=apk", apk.clone())]).await;
    let play = "https://play.google.com/store/apps/details?id=com.buwiz.forms";
    let play_on = Site::with_downloads_config(db.clone(), &url, |config| config.stores.google_play.live = true);
    assert_redirects(
        &play_on,
        &[
            ("/download/android", play.into()),
            ("/download/android?kind=apk", "/download#android".into()),
            ("/download/android?arch=universal", play.into()),
            // iOS is unchanged: store-first, and no file exists for it.
            ("/download/ios", "https://apps.apple.com/ph/app/ebirforms/id6767850225".into()),
        ],
    )
    .await;

    // The download page: the card keeps Coming to Google Play, and adds the
    // direct file with its size, SHA-256 and own version label — never the
    // release's 1.2.0.
    let page = text(browse(&site, "/download", ANDROID).await).await;
    let cards = platform_cards(&page);
    let android = card(&cards, "Android");
    assert!(android.contains("Coming to Google Play"), "{android}");
    assert!(android.contains(r#"<a class="btn btn-solid" href="/download/android">"#), "{android}");
    assert!(android.contains("</span>Download for Android</a>"), "{android}");
    assert!(android.contains("Version 1.0.0 (33) · .apk · 171.4 MB"), "{android}");
    assert!(android.contains(&format!("<code>{SHA_APK}</code>")), "{android}");
    assert!(!android.contains("1.2.0"), "never the release's version: {android}");
    // On a live store the card is its badge, and how to move there from the
    // file of 1.0.0: no file, no version of one.
    let live_page = text(browse(&play_on, "/download", ANDROID).await).await;
    let live_android = card(&platform_cards(&live_page), "Android");
    assert!(
        live_android.contains(
            r#"<a class="store-badge" href="/download/android"><img src="/assets/stores/google-play.svg" alt="Get it on Google Play"></a>"#
        ),
        "{live_android}"
    );
    assert!(!live_android.contains("Coming to Google Play"), "{live_android}");
    assert_eq!(live_android.matches("<a ").count(), 1, "store only: {live_android}");
    assert!(!live_android.contains("Version ") && !live_android.contains("SHA-256"), "{live_android}");
    assert!(!live_page.contains("kind=apk") && !live_page.contains(SHA_APK), "{live_page}");
    let moving = "<p class=\"dl-facts\">Have version 1.0.0 from this page? The new app installs beside it and starts \
        without your returns. To move them, open each taxpayer and each branch in the old app and tap Export under \
        Settings, Import / Export. The files are saved in Downloads on your phone (Android 10 or later). Then sign in \
        to the new app with the same Buwiz account and import each file there.</p>";
    assert_eq!(live_page.matches(moving).count(), 1, "{live_page}");
    assert!(live_android.contains(moving), "{live_android}");
    assert!(!page.contains("Have version 1.0.0"), "not before Google Play is live: {page}");

    // The home button for an Android visitor is the direct download.
    let home = text(browse(&site, "/", ANDROID).await).await;
    let hero = hero_downloads(&home);
    assert!(hero.contains(r#"<a class="btn btn-solid btn-get" href="/download/android">"#), "{hero}");
    assert!(hero.contains("Download for Android"), "{hero}");

    // File downloads are counted as the APK they are.
    assert_eq!(browse(&site, "/download/android", ANDROID).await.status(), StatusCode::FOUND);
    assert_eq!(
        downloads::totals(&db, downloads::APP).await.unwrap(),
        vec![Total { platform: Platform::Android, arch: Arch::Universal, kind: Kind::Apk, count: 1 }]
    );
    let version: String = sqlx::query_scalar(
        "SELECT version FROM download_counts WHERE platform = 'android' AND arch = 'universal' AND kind = 'apk'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(version, "1.0.0 (33)");
}

/// The download page's platform cards, each up to its end.
fn platform_cards(page: &str) -> Vec<&str> {
    page.split("<li class=\"panel dl-card").skip(1).map(|card| card.split("</li></ul>").next().unwrap()).collect()
}

fn card<'a>(cards: &[&'a str], name: &str) -> &'a str {
    cards.iter().find(|card| card.contains(&format!("<h2>{name}</h2>"))).unwrap()
}

/// The home page hero's download, up to the platform logos.
fn hero_downloads(home: &str) -> &str {
    let hero = &home[home.find(r#"<section id="hero""#).unwrap()..];
    &hero[..hero.find(r#"<div class="platforms"#).unwrap()]
}

/// The home page hero's row of platform logos.
fn platform_row(home: &str) -> &str {
    let row = &home[home.find(r#"<div class="platforms"#).unwrap()..];
    &row[..row.find("</div>").unwrap()]
}

/// The Linux install command's row: selectable text, and a Copy button the
/// script shows where it can copy.
const INSTALL_LINE: &str = r#"<div class="install-line" data-copy-group=""><code>curl -fsSL https://forms.buwiz.com/install-linux.sh | sh</code><button type="button" data-copy="curl -fsSL https://forms.buwiz.com/install-linux.sh | sh" hidden="">Copy</button><span class="copy-status" role="status"></span></div>"#;

const MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15";
const WINDOWS: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0 Safari/537.36";
const LINUX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:131.0) Gecko/20100101 Firefox/131.0";
const ANDROID: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Mobile Safari/537.36";
const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148";
const CHROMEBOOK: &str = "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 Chrome/130.0 Safari/537.36";

#[sqlx::test(migrations = "./migrations")]
async fn the_download_page_lists_the_release_and_highlights_the_visitors_platform(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);
    let page = text(browse(&site, "/download", MAC).await).await;
    assert!(page.contains("<title>Download Buwiz</title>"), "{page}");
    assert!(page.contains(r#"<link rel="canonical" href="https://forms.buwiz.com/download">"#));
    assert!(!page.contains("noindex"));
    assert!(page.contains("Version 1.2.0, released November 2, 2026."));
    // One card per platform, the Mac one marked as the visitor's. Desktop
    // cards have installer facts and SHA-256; a live store badge comes first.
    let cards = platform_cards(&page);
    assert_eq!(cards.len(), 5);
    assert_eq!(cards.iter().filter(|card| card.starts_with(" yours\"")).count(), 1);
    let mac = card(&cards, "macOS");
    assert!(mac.starts_with(r#" yours" id="mac">"#), "{mac}");
    assert!(mac.contains(r#"<span class="dl-yours">Your device</span>"#), "{mac}");
    for (name, href, label, facts, sha) in [
        ("macOS", "/download/mac", "Download for Mac", "Version 1.2.0 · .dmg · 84.2 MB", SHA_MAC),
        ("Linux", "/download/linux", "Download for Linux", "Version 1.2.0 · .deb · x64 · 55.0 MB", SHA_DEB),
    ] {
        let card = card(&cards, name);
        assert_eq!(card.matches("<a ").count(), 1, "one installer link: {card}");
        assert!(card.contains(&format!(r#"<a class="btn btn-solid" href="{href}">"#)), "{card}");
        assert!(card.contains(&format!("</span>{label}</a>")), "{card}");
        assert!(card.contains(&format!(r#"<p class="dl-facts">{facts}</p>"#)), "{card}");
        assert!(card.contains(&format!("<code>{sha}</code>")), "{card}");
    }

    // Windows is store-first, with the desktop installer secondary.
    let windows = card(&cards, "Windows");
    assert!(
        windows.contains(
            r#"<a class="store-badge" href="/download/windows"><img src="/assets/stores/microsoft-store.svg" alt="Get it from the Microsoft Store"></a>"#
        ),
        "{windows}"
    );
    assert!(
        windows.contains(r#"<a href="/download/windows?kind=exe&amp;arch=x64">Or download the Windows installer</a>"#),
        "{windows}"
    );
    assert!(windows.contains("Version 1.2.0 · .exe · x64 · 60.0 MB"), "{windows}");

    // Without an APK in the manifest, the live App Store is a badge, Google
    // Play is hidden until live, and neither phone card offers an installer.
    let ios = card(&cards, "iOS");
    assert_eq!(ios.matches("<a ").count(), 1, "store only: {ios}");
    assert!(
        ios.contains(
            r#"<a class="store-badge" href="/download/ios"><img src="/assets/stores/app-store.svg" alt="Download on the App Store"></a>"#
        ),
        "{ios}"
    );
    assert!(!ios.contains("Or download the installer") && !ios.contains("SHA-256"), "{ios}");
    let android = card(&cards, "Android");
    assert!(android.contains("Coming to Google Play") && !android.contains("href="), "{android}");
    assert!(!android.contains("Or download the installer") && !android.contains("SHA-256"), "{android}");
    assert!(!page.contains("Buwiz.ipa") && !page.contains("google-play.svg") && !page.contains("/download/android"));
    assert!(!page.contains(&url), "never straight to the bucket");
    for gone in
        ["<form", "<fieldset", r#"type="radio""#, "dl-terminal", "data-copy", "<script src=\"/assets/download.js"]
    {
        assert!(!page.contains(gone), "{gone}");
    }

    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    assert!(
        sitemap.contains("<loc>https://forms.buwiz.com/download</loc>\n    <lastmod>2026-11-02</lastmod>"),
        "{sitemap}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_home_page_has_one_download_button_for_the_visitors_device(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);
    let button = |href: &str, label: &str| {
        format!(
            r#"<a class="btn btn-solid btn-get" href="{href}"><span class="icon" aria-hidden="true">download</span>{label}</a>"#
        )
    };
    let other = r#"<a class="get-other" href="/download">Other platforms</a>"#;
    let check = async |site: &Site, agent: &str, href: &str, label: &str| {
        let home = text(browse(site, "/", agent).await).await;
        let hero = hero_downloads(&home);
        assert!(hero.contains(&button(href, label)), "{agent}: {hero}");
        assert_eq!(hero.matches("<a ").count(), if href == "/download" { 1 } else { 2 }, "{agent}: {hero}");
        assert_eq!(hero.contains(other), href != "/download", "{agent}: {hero}");
        // The header has the account; the hero has none of it.
        // No install script in this release, so no command to copy either.
        for gone in
            ["/signup", "/login", "/tins", "Other downloads", "Not Ubuntu", "Chromebook", "data-copy", "<button"]
        {
            assert!(!hero.contains(gone), "{agent}: {gone}: {hero}");
        }
        // The logos only show where Buwiz runs: no links, nothing to click.
        let row = platform_row(&home);
        assert!(!row.contains("<a ") && !row.contains("href="), "{agent}: {row}");
        assert!(row.contains(r#"<li class="platform" title="Windows">"#), "{row}");
        assert!(row.contains(r#"<li class="platform soon" title="Android, coming soon">"#), "{row}");
        assert!(
            row.contains(
                r#"<p class="visually-hidden">Available for Windows, macOS, Linux and iOS; Android coming soon</p>"#
            ),
            "{row}"
        );
        assert!(!home.contains("download.js") && !home.contains("alert(") && !home.contains("confirm("), "{agent}");
    };
    check(&site, MAC, "/download/mac", "Download for Mac").await;
    check(&site, WINDOWS, "/download/windows", "Download for Windows").await;
    check(&site, LINUX, "/download/linux", "Download for Linux").await;
    check(&site, IPHONE, "/download/ios", "Download for iOS").await;
    // Android's store is not live; Chromebooks and unknown devices get the
    // download page.
    for agent in [CHROMEBOOK, ANDROID, "curl/8.7.1"] {
        check(&site, agent, "/download", "Download").await;
    }

    // When Google Play goes live, Android gets its store-first button.
    releases.set_latest(&latest_json(&later_files()));
    let site = Site::with_downloads_config(db.clone(), &url, |config| config.stores.google_play.live = true);
    let home = text(browse(&site, "/", ANDROID).await).await;
    assert!(hero_downloads(&home).contains(&button("/download/android", "Download for Android")), "{home}");
    assert!(platform_row(&home).contains("Available for Windows, macOS, Linux, Android and iOS"));
    assert!(!home.contains("install-line"), "Linux only");
    // With the install script out, a Linux visitor gets its command to copy
    // under the button; nobody else does.
    let home = text(browse(&site, "/", LINUX).await).await;
    let hero = hero_downloads(&home);
    assert!(hero.contains(&button("/download/linux", "Download for Linux")), "{hero}");
    assert!(hero.contains(INSTALL_LINE), "{hero}");
    for agent in [MAC, WINDOWS, CHROMEBOOK] {
        assert!(!text(browse(&site, "/", agent).await).await.contains("install-line"), "{agent}");
    }

    // Signed in, the hero still has just the download; the header has My TINs.
    let (_, cookie) = site.person("owner@example.com").await;
    let request = Request::get("/")
        .header(header::HOST, FORMS_HOST)
        .header(header::USER_AGENT, MAC)
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let home = text(site.send(request).await).await;
    let hero = hero_downloads(&home);
    assert!(!hero.contains("/tins") && hero.matches("<a ").count() == 2, "{hero}");
    let header = &home[..home.find("<main").unwrap()];
    assert!(header.contains(r#"<a href="/tins" class="">My TINs</a>"#), "{header}");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_download_page_lists_other_files_as_plain_links(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&later_files()));
    let site = Site::with_downloads(db.clone(), &url);
    let page = text(browse(&site, "/download", LINUX).await).await;
    let cards = platform_cards(&page);

    // Linux: the x64 deb is the button; every other file a small link
    // through this site, which counts it. No choices, no terminal.
    let linux = card(&cards, "Linux");
    assert!(linux.starts_with(r#" yours" id="linux">"#), "{linux}");
    assert!(linux.contains(r#"<a class="btn btn-solid" href="/download/linux">"#), "{linux}");
    assert_eq!(linux.matches("btn-solid").count(), 1, "{linux}");
    for (label, route) in [
        (".deb · ARM64", "/download/linux?kind=deb&amp;arch=arm64"),
        (".rpm · x64", "/download/linux?kind=rpm&amp;arch=x64"),
        (".rpm · ARM64", "/download/linux?kind=rpm&amp;arch=arm64"),
        (".tar.gz · x64", "/download/linux?kind=targz&amp;arch=x64"),
        (".tar.gz · ARM64", "/download/linux?kind=targz&amp;arch=arm64"),
        ("Install script", "/install-linux.sh"),
    ] {
        assert!(linux.contains(&format!(r#"<a href="{route}">{label}</a>"#)), "{label}: {linux}");
    }
    assert!(!linux.contains("/download/linux?kind=deb&amp;arch=x64"), "the button's file is not listed again");
    assert!(linux.contains(r#"<ul class="dl-others" aria-label="Other files for Linux">"#), "{linux}");
    for gone in ["<form", "<fieldset", r#"type="radio""#, "dl-terminal"] {
        assert!(!linux.contains(gone), "{gone}: {linux}");
    }
    // The install script's command, on one line, to copy.
    assert!(linux.contains(INSTALL_LINE), "{linux}");
    assert_eq!(page.matches("install-line").count(), 1, "Linux only: {page}");

    // Windows: its store badge is first, the installer is secondary, and
    // the MSI stays a small link.
    let windows = card(&cards, "Windows");
    assert!(windows.contains(r#"<a class="store-badge" href="/download/windows">"#), "{windows}");
    assert!(
        windows.contains(r#"<a href="/download/windows?kind=exe&amp;arch=x64">Or download the Windows installer</a>"#),
        "{windows}"
    );
    assert!(
        windows.contains(r#"<a href="/download/windows?kind=msi&amp;arch=x64">.msi (for IT) · x64</a>"#),
        "{windows}"
    );
    assert!(windows.contains(r#"<ul class="dl-others" aria-label="Other files for Windows">"#), "{windows}");
    assert!(!windows.contains("btn-solid"), "store first, no installer button: {windows}");
    let android = card(&cards, "Android");
    assert!(android.contains("Coming to Google Play") && !android.contains("href="), "{android}");
    assert!(!page.contains(&url), "never straight to the bucket");

    // Once Google Play is live its official badge appears, still without an
    // installer.
    let play_on = Site::with_downloads_config(db.clone(), &url, |config| config.stores.google_play.live = true);
    let page = text(browse(&play_on, "/download", ANDROID).await).await;
    let android = card(&platform_cards(&page), "Android");
    assert!(
        android.contains(
            r#"<a class="store-badge" href="/download/android"><img src="/assets/stores/google-play.svg" alt="Get it on Google Play"></a>"#
        ),
        "{android}"
    );
    assert!(!android.contains("Or download the installer") && !android.contains("SHA-256"), "{android}");

    // Once the Mac App Store is live its badge is first and the .dmg is
    // the desktop-only secondary installer.
    let mac_store_on = Site::with_downloads_config(db.clone(), &url, |config| config.stores.mac_app_store.live = true);
    let page = text(browse(&mac_store_on, "/download", MAC).await).await;
    let mac = card(&platform_cards(&page), "macOS");
    assert!(
        mac.contains(
            r#"<a class="store-badge" href="/download/mac"><img src="/assets/stores/mac-app-store.svg" alt="Download on the Mac App Store"></a>"#
        ),
        "{mac}"
    );
    assert!(mac.contains(r#"<a href="/download/mac?kind=dmg">Or download the macOS installer</a>"#), "{mac}");
    assert!(mac.contains("SHA-256"), "{mac}");

    // A Linux release without an x64 deb: the button is its best file.
    let other = "0".repeat(64);
    let only_rpm = serde_json::json!({
        "version": "1.2.0",
        "files": [release_file("linux", "x64", "rpm", "Buwiz-1.2.0-linux-x64.rpm", 1, &other)],
    });
    releases.set_latest(only_rpm.to_string().as_bytes());
    let site = Site::with_downloads(db.clone(), &url);
    let page = text(browse(&site, "/download", LINUX).await).await;
    let linux = card(&platform_cards(&page), "Linux");
    assert!(linux.contains(r#"<a class="btn btn-solid" href="/download/linux?kind=rpm&amp;arch=x64">"#), "{linux}");
    assert!(!linux.contains("install-line"), "no script released: {linux}");
    // And the home page sends a Linux visitor to the download page.
    let home = text(browse(&site, "/", LINUX).await).await;
    assert!(hero_downloads(&home).contains(r#"<a class="btn btn-solid btn-get" href="/download">"#), "{home}");
}

/// What every page says when the installer manifest is missing or unusable:
/// live stores still work, but no installer is offered or indexed.
async fn assert_stores_without_installers(site: &Site, why: &str) {
    assert_redirects(
        site,
        &[
            ("/download/windows", "https://apps.microsoft.com/detail/9N1V7GD74NBG".into()),
            ("/download/ios", "https://apps.apple.com/ph/app/ebirforms/id6767850225".into()),
            ("/download/mac", "/download".into()),
            ("/download/linux", "/download".into()),
            ("/download/android", "/download#android".into()),
        ],
    )
    .await;
    let script = browse(site, "/install-linux.sh", LINUX).await;
    assert_eq!(location(&script), "/download#linux", "{why}");

    let page = download_from(site, "/download").await;
    assert_eq!(page.status(), StatusCode::OK, "{why}");
    let page = text(page).await;
    assert!(
        page.contains(
            "Get Buwiz from the App Store and the Microsoft Store. Desktop installers will be here when a version is released."
        ),
        "{why}"
    );
    assert!(page.contains(r#"href="/download/windows"><img src="/assets/stores/microsoft-store.svg""#), "{why}");
    assert!(page.contains(r#"href="/download/ios"><img src="/assets/stores/app-store.svg""#), "{why}");
    assert!(page.contains("Coming to Google Play"), "{why}");
    assert!(!page.contains("Or download the") && !page.contains("dl-sha") && !page.contains("releases/v"), "{why}");
    assert!(!page.contains(r#"<meta name="robots" content="noindex">"#), "{why}");

    let home = text(site.on_host(FORMS_HOST, "/").await).await;
    assert!(home.contains(r#"<a class="btn btn-solid btn-get" href="/download">"#), "{why}");
    assert!(home.contains("Available for Windows and iOS; macOS, Linux and Android coming soon"), "{why}");
    assert!(!home.contains("releases/v"), "{why}");

    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    assert!(sitemap.contains("/download"), "{why}");
}

#[sqlx::test(migrations = "./migrations")]
async fn download_is_noindex_and_out_of_the_sitemap_without_a_live_store_or_desktop_release(db: PgPool) {
    let (_releases, url) = FakeReleases::start().await;
    let site = Site::with_downloads_config(db, &url, |config| {
        config.stores.app_store.live = false;
        config.stores.mac_app_store.live = false;
        config.stores.microsoft_store.live = false;
        config.stores.google_play.live = false;
    });

    let page = text(download_from(&site, "/download").await).await;
    assert!(page.contains(r#"<meta name="robots" content="noindex">"#), "{page}");
    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    assert!(!sitemap.contains("/download"), "{sitemap}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_desktop_release_makes_download_indexable_without_a_live_store(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_own_latest(&latest_json(&[]));
    let site = Site::with_downloads_config(db, &url, |config| {
        config.stores.app_store.live = false;
        config.stores.mac_app_store.live = false;
        config.stores.microsoft_store.live = false;
        config.stores.google_play.live = false;
    });

    let page = text(download_from(&site, "/download").await).await;
    assert!(!page.contains(r#"<meta name="robots" content="noindex">"#), "{page}");
    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    assert!(sitemap.contains("/download"), "{sitemap}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_apk_only_release_makes_download_indexable_without_a_live_store(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    let manifest = serde_json::json!({
        "version": "1.2.0",
        "published_at": "2026-11-02T01:00:00Z",
        "files": [apk_file()],
    });
    releases.set_own_latest(manifest.to_string().as_bytes());
    let site = Site::with_downloads_config(db, &url, |config| {
        config.stores.app_store.live = false;
        config.stores.mac_app_store.live = false;
        config.stores.microsoft_store.live = false;
        config.stores.google_play.live = false;
    });

    let page = text(download_from(&site, "/download").await).await;
    assert!(!page.contains(r#"<meta name="robots" content="noindex">"#), "{page}");
    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    assert!(sitemap.contains("/download"), "{sitemap}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_store_redirect_never_reads_the_manifest_and_counts_an_empty_version_before_one_is_known(db: PgPool) {
    let (hits, url) = hanging_releases().await;
    let site = Site::with_downloads(db.clone(), &url);
    let started = std::time::Instant::now();
    let response = browse(&site, "/download/ios", IPHONE).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(location(&response), "https://apps.apple.com/ph/app/ebirforms/id6767850225");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "store redirect waited for latest.json");
    assert_eq!(*hits.lock().unwrap(), 0, "the store redirect touched latest.json");

    let version: String = sqlx::query_scalar(
        "SELECT version FROM download_counts WHERE platform = 'ios' AND arch = 'store' AND kind = 'app-store'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(version, "", "no release version was known");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_store_click_is_counted_under_the_last_known_version(db: PgPool) {
    let (releases, url) = FakeReleases::start().await;
    releases.set_own_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);

    // A desktop installer request reads the manifest first; the phone's
    // later store redirect uses the version already in memory.
    let installer = browse(&site, "/download/linux", MAC).await;
    assert_eq!(installer.status(), StatusCode::FOUND);
    let store = browse(&site, "/download/ios", IPHONE).await;
    assert_eq!(store.status(), StatusCode::FOUND);

    let version: String = sqlx::query_scalar(
        "SELECT version FROM download_counts WHERE platform = 'ios' AND arch = 'store' AND kind = 'app-store'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(version, "1.2.0");
}

#[sqlx::test(migrations = "./migrations")]
async fn live_stores_do_not_wait_for_latest_json(db: PgPool) {
    let (_releases, url) = FakeReleases::start().await;
    assert_stores_without_installers(&Site::with_downloads(db, &url), "no latest.json").await;
}

#[sqlx::test(migrations = "./migrations")]
async fn a_broken_or_unreachable_manifest_only_disables_installers(db: PgPool) {
    assert_stores_without_installers(&Site::new(db.clone()), "unreachable").await;
    let sha = "0".repeat(64);
    let path_trick = serde_json::json!({
        "version": "1.2.0",
        "files": [{"platform": "windows", "arch": "x64", "kind": "msi", "file": "../../evil.msi", "size": 1, "sha256": sha}],
    })
    .to_string();
    let bad_version = String::from_utf8(latest_json(&[])).unwrap().replace("\"1.2.0\"", "\"1.2.0/../..\"");
    for (latest, why) in
        [("{\"version\":", "broken JSON"), (path_trick.as_str(), "path trick"), (bad_version.as_str(), "bad version")]
    {
        let (releases, url) = FakeReleases::start().await;
        releases.set_latest(latest.as_bytes());
        assert_stores_without_installers(&Site::with_downloads(db.clone(), &url), why).await;
    }
}

/// What each of the filing site's routes answers on `host`: (path, status,
/// `Location`).
async fn answers(site: &Site, host: &str) -> Vec<(&'static str, StatusCode, String)> {
    let mut answers = Vec::new();
    for path in [
        "/",
        "/download",
        "/download/mac?arch=arm64",
        "/install-linux.sh",
        "/privacy",
        "/assets/demo.js",
        "/assets/screens/palette_dark.webp",
        "/assets/site.css",
        "/login",
        "/signup",
        "/tins",
        "/account",
        "/robots.txt",
        "/sitemap.xml",
        "/site.webmanifest",
    ] {
        let response = site.on_host(host, path).await;
        answers.push((path, response.status(), location(&response)));
    }
    answers
}

#[sqlx::test(migrations = "./migrations")]
async fn the_filing_site_answers_on_its_own_host(db: PgPool) {
    let site = Site::new(db);
    let ok = |path| (path, StatusCode::OK, String::new());
    let moved = |path| (path, StatusCode::MOVED_PERMANENTLY, format!("{ORIGIN}{path}"));
    let expected = vec![
        ok("/"),
        ok("/download"),
        ("/download/mac?arch=arm64", StatusCode::FOUND, "/download".to_owned()),
        ("/install-linux.sh", StatusCode::NOT_FOUND, String::new()),
        ok("/privacy"),
        ok("/assets/demo.js"),
        ok("/assets/screens/palette_dark.webp"),
        ok("/assets/site.css"),
        moved("/login"),
        moved("/signup"),
        moved("/tins"),
        moved("/account"),
        ok("/robots.txt"),
        ok("/sitemap.xml"),
        ok("/site.webmanifest"),
    ];
    for host in ["forms.buwiz.com", "ebirforms.buwiz.com"] {
        assert_eq!(answers(&site, host).await, expected, "{host}");
        let home = text(site.on_host(host, "/").await).await;
        assert!(home.contains("<title>Buwiz Forms: fill in, check and file your BIR forms</title>"), "{host}");
        assert!(!home.contains("Buwiz Bot"), "{host}");
        assert!(home.contains(r#"<link rel="canonical" href="https://forms.buwiz.com/">"#), "{host}");
        assert!(
            home.contains(r#"<meta property="og:image" content="https://forms.buwiz.com/assets/brand/og-image.png">"#),
            "{host}"
        );
    }
    let robots = text(site.on_host("forms.buwiz.com", "/robots.txt").await).await;
    assert!(robots.ends_with("Sitemap: https://forms.buwiz.com/sitemap.xml\n"), "{robots}");
    let sitemap = text(site.on_host("forms.buwiz.com", "/sitemap.xml").await).await;
    assert!(sitemap.contains("<loc>https://forms.buwiz.com/</loc>"), "{sitemap}");
    // The account and API hosts are as they were.
    assert_eq!(location(&site.on_host("account.buwiz.com", "/").await), "/account");
    assert_eq!(site.on_host("account.buwiz.com", "/login").await.status(), StatusCode::OK);
    assert_eq!(site.on_host("api.buwiz.com", "/").await.status(), StatusCode::OK);
}

/// The account's pages are the account host's: their forms are taken there
/// only, and a sign-in's cookie is that host's. Both filing hosts send a person
/// on to the same address there, and answer everything else as before.
#[sqlx::test(migrations = "./migrations")]
async fn the_filing_site_sends_the_accounts_pages_to_the_account_host(db: PgPool) {
    let site = Site::new(db);
    for host in ["forms.buwiz.com", "ebirforms.buwiz.com"] {
        for path in [
            "/login?next=%2Fdevice%3Fuser_code%3DABCD-EFGH",
            "/login/verify?email=ana%40example.test",
            "/signup",
            "/account",
            "/tins/new?tin=000-000-000-00000",
            "/tins/claims/7f3a/files",
            "/delete",
            "/device?user_code=ABCD-EFGH",
            "/oauth/authorize?client_id=one&state=two",
            "/handoff/bwh_0000",
            "/handoff-done",
            "/mail/7f3a",
            "/staff",
            "/staff/users?filter=staff",
            "/admin/claims",
        ] {
            for method in [Method::GET, Method::HEAD] {
                let request =
                    Request::builder().method(method.clone()).uri(path).header(header::HOST, host).body(Body::empty());
                let response = site.send(request.unwrap()).await;
                assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY, "{method} {host}{path}");
                assert_eq!(location(&response), format!("{ORIGIN}{path}"), "{method} {host}{path}");
                let unstored = response.headers().get(header::CACHE_CONTROL).is_some_and(|value| value == "no-store");
                assert_eq!(unstored, path.starts_with("/handoff"), "{method} {host}{path}: a phone link's token");
            }
        }
        for path in ["/", "/download", "/privacy", "/support", "/delete-account", "/healthz"] {
            assert_eq!(site.on_host(host, path).await.status(), StatusCode::OK, "{host}{path}");
        }
        for path in ["/me", "/api/devices", "/.well-known/jwks.json", "/oauth/token", "/app-check", "/app-sign-in"] {
            assert_ne!(site.on_host(host, path).await.status(), StatusCode::MOVED_PERMANENTLY, "{host}{path}");
        }
        // No page of the filing site has a form of its own.
        for path in ["/", "/download", "/privacy", "/support", "/delete-account"] {
            assert!(!text(site.on_host(host, path).await).await.contains("<form"), "{host}{path}");
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn sign_in_links_go_to_the_account_host(db: PgPool) {
    let site = Site::new(db);
    let home = text(site.on_host(FORMS_HOST, "/").await).await;
    let header = home.split("<header").nth(1).unwrap().split("</header>").next().unwrap();
    assert!(header.contains(r#"<a class="btn btn-ghost" href="http://localhost:3008/login">Sign in</a>"#), "{header}");
    assert!(header.contains(r#"<a class="btn btn-solid" href="http://localhost:3008/signup">"#), "{header}");
    let account = home.split(r#"<section id="account""#).nth(1).unwrap().split("</section>").next().unwrap();
    assert!(account.contains(r#"href="http://localhost:3008/signup""#), "{account}");
    assert!(account.contains(r#"href="http://localhost:3008/login""#), "{account}");
    assert!(!account.contains(r#"href="/login""#) && !account.contains(r#"href="/signup""#), "{account}");
    // The sign-in pages' own switch links stay on their host.
    let login = text(site.get("/login", "").await).await;
    let card = login.split("</header>").nth(1).unwrap();
    assert!(card.contains(r#"href="/signup"#), "{card}");
}

#[sqlx::test(migrations = "./migrations")]
async fn download_counts_are_kept_per_app(db: PgPool) {
    let app: String =
        sqlx::query_scalar("SELECT column_default FROM information_schema.columns WHERE table_name = 'download_counts' AND column_name = 'app'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(app, "'ebirforms'::text");
    let key: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text FROM pg_index i
         JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey)
         WHERE i.indrelid = 'download_counts'::regclass AND i.indisprimary
         ORDER BY array_position(i.indkey, a.attnum)",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(key, ["app", "day", "version", "platform", "arch", "kind"]);

    let (releases, url) = FakeReleases::start().await;
    releases.set_latest(&latest_json(&[]));
    let site = Site::with_downloads(db.clone(), &url);
    let person = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15";
    let request = Request::get("/download/mac").header(header::HOST, FORMS_HOST).header(header::USER_AGENT, person);
    assert_eq!(site.send(request.body(Body::empty()).unwrap()).await.status(), StatusCode::FOUND);
    // Another app's count of the same file and day is its own row, and not
    // in this app's totals.
    sqlx::query(
        "INSERT INTO download_counts (app, day, version, platform, arch, kind, count)
         SELECT 'bot', day, version, platform, arch, kind, 5 FROM download_counts",
    )
    .execute(&db)
    .await
    .unwrap();
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT app, count FROM download_counts ORDER BY app").fetch_all(&db).await.unwrap();
    assert_eq!(rows, [("bot".to_owned(), 5), ("ebirforms".to_owned(), 1)]);
    assert_eq!(
        downloads::totals(&db, downloads::APP).await.unwrap(),
        [Total { platform: Platform::Mac, arch: Arch::Universal, kind: Kind::Dmg, count: 1 }]
    );
}

/// The words of the app's policy (`privacy_policy.md`, a copy of
/// hexuria/buwiz-forms's `PRIVACY_POLICY.md`), as a reader sees them: no
/// heading marks, list marks, table rules, `**` or backticks.
fn policy_words(markdown: &str) -> Vec<String> {
    let mut words = Vec::new();
    for line in markdown.lines().map(str::trim) {
        if line.starts_with("| ---") {
            continue;
        }
        let line = match line.strip_prefix('#') {
            // A heading keeps its number ("## 1. Your Buwiz account").
            Some(heading) => heading.trim_start_matches('#').trim_start(),
            None => {
                let line = line.strip_prefix("- ").unwrap_or(line);
                match line.split_once(". ") {
                    Some((number, step)) if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) => step,
                    _ => line,
                }
            }
        };
        // The stars of a masked address (`r***@example.com`) are its own.
        let line = line.replace("***@", "(stars)@").replace("**", "").replace('`', "").replace('|', " ");
        let line = line.replace("(stars)@", "***@");
        words.extend(line.split_whitespace().map(str::to_owned));
    }
    words
}

/// The words of the page's `<article>`, its tags taken out and its
/// entities read. A block tag parts words; an inline one (`<code>`,
/// `<strong>`, `<a>`) does not.
fn page_words(page: &str) -> Vec<String> {
    let article = page.split("<article class=\"policy\">").nth(1).unwrap().split("</article>").next().unwrap();
    let mut text = String::new();
    let mut rest = article;
    while let Some(open) = rest.find('<') {
        text.push_str(&rest[..open]);
        let close = open + rest[open..].find('>').unwrap();
        let name = rest[open + 1..close].trim_start_matches('/').split([' ', '>']).next().unwrap();
        if !["code", "strong", "a"].contains(&name) {
            text.push(' ');
        }
        rest = &rest[close + 1..];
    }
    text.push_str(rest);
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&");
    text.split_whitespace().map(str::to_owned).collect()
}

/// `/support` and `/delete-account` are the addresses the app stores list
/// for support and for deleting an account: public, for search engines,
/// on the filing site only, and saying how to reach support and how to
/// delete the account (on the account site's signed-in page).
#[sqlx::test(migrations = "./migrations")]
async fn the_support_and_delete_account_pages_are_public(db: PgPool) {
    let site = Site::new(db);
    for (path, title, said) in [
        (
            "/support",
            "Support for Buwiz Forms · Buwiz",
            &[
                r#"<a href="mailto:support@buwiz.com">"#,
                r#"<a href="/delete-account">"#,
                "(macOS, Windows, Linux, Android, iPhone or iPad)",
            ][..],
        ),
        (
            "/delete-account",
            "Delete your Buwiz account · Buwiz",
            &[
                r#"<a href="https://account.buwiz.com/delete">account.buwiz.com/delete</a>"#,
                "Settings &gt; Account &gt; Delete account",
                "We email a six-digit code to your address.",
                "the app is signed out on every device",
                "On a phone or tablet, deleting the app removes the profiles and returns stored there.",
                "What is kept, and why",
                r#"<a href="mailto:support@buwiz.com">"#,
            ][..],
        ),
    ] {
        let response = site.on_host(FORMS_HOST, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let page = text(response).await;
        assert!(page.contains(&format!("<title>{title}</title>")), "{path}");
        assert!(page.contains(&format!(r#"<link rel="canonical" href="https://forms.buwiz.com{path}">"#)), "{path}");
        assert!(!page.contains("noindex"), "{path} is a public page");
        for said in said {
            assert!(page.contains(said), "{path}: {said}");
        }
        for host in ["buwiz.com", "account.buwiz.com", "api.buwiz.com"] {
            assert_eq!(site.on_host(host, path).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
    // Support is linked from the footer of the filing site's pages.
    for path in ["/", "/download", "/privacy", "/support", "/delete-account"] {
        let page = text(site.on_host(FORMS_HOST, path).await).await;
        let footer = page.split("<footer").nth(1).unwrap();
        assert!(footer.contains(r#"<a href="/support">Support</a>"#), "{path}");
    }
}

/// The pages about the BIR's forms are public, on the filing site only, for
/// search engines and in the sitemap, and lead to each other.
#[sqlx::test(migrations = "./migrations")]
async fn the_pages_about_the_birs_forms_are_public(db: PgPool) {
    let site = Site::new(db);
    let sitemap = text(site.on_host(FORMS_HOST, "/sitemap.xml").await).await;
    for path in buwiz_cloud::sites::bir_forms::paths() {
        let response = site.on_host(FORMS_HOST, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let page = text(response).await;
        assert!(page.contains(&format!(r#"<link rel="canonical" href="https://forms.buwiz.com{path}">"#)), "{path}");
        assert!(!page.contains("noindex") && !page.contains("<form"), "{path}");
        assert_eq!(page.matches("<h1>").count(), 1, "{path}");
        assert!(sitemap.contains(&format!("<loc>https://forms.buwiz.com{path}</loc>")), "{path}");
    }
    let list = text(site.on_host(FORMS_HOST, "/bir-forms").await).await;
    let deadlines = text(site.on_host(FORMS_HOST, "/bir-deadlines").await).await;
    for page in buwiz_cloud::sites::bir_forms::PAGES.iter() {
        let link = format!(r#"<a href="{}">"#, page.path);
        assert!(list.contains(&link), "{}", page.path);
        assert_eq!(deadlines.contains(&link), !page.form.due.is_empty(), "{}", page.path);
    }
    let quarterly = text(site.on_host(FORMS_HOST, "/bir-forms/1701q").await).await;
    for said in [
        "<title>BIR Form 1701Q: Quarterly Income Tax Return for Individuals, Estates and Trusts · Buwiz Forms</title>",
        "<h1>BIR Form 1701Q</h1>",
        "May 15 for the first quarter, August 15 for the second and November 15 for the third.",
        r#"<a href="/bir-forms/1701a">"#,
    ] {
        assert!(quarterly.contains(said), "{said}");
    }
    let alcohol = text(site.on_host(FORMS_HOST, "/bir-forms/2200a").await).await;
    assert!(alcohol.contains("This form cannot be filed from the app."));
    let home = text(site.on_host(FORMS_HOST, "/").await).await;
    let footer = home.split("<footer").nth(1).unwrap();
    assert!(footer.contains(r#"<a href="/bir-forms">BIR forms</a>"#), "{footer}");
    assert!(footer.contains(r#"<a href="/bir-deadlines">BIR deadlines</a>"#), "{footer}");
    for (host, path) in [
        (FORMS_HOST, "/bir-forms/9999"),
        ("buwiz.com", "/bir-forms"),
        ("account.buwiz.com", "/bir-forms/1701q"),
        ("api.buwiz.com", "/bir-deadlines"),
    ] {
        assert_eq!(site.on_host(host, path).await.status(), StatusCode::NOT_FOUND, "{host}{path}");
    }
}

/// The privacy, support and account deletion pages call the app Buwiz Forms,
/// in their titles and descriptions too, and by no other name.
#[sqlx::test(migrations = "./migrations")]
async fn the_store_pages_name_the_app_buwiz_forms(db: PgPool) {
    let site = Site::new(db);
    for (path, said) in [
        ("/privacy", "<h1>Privacy Policy for Buwiz Forms</h1>"),
        ("/support", "<h1>Support for Buwiz Forms</h1>"),
        ("/delete-account", "the Buwiz account you use with Buwiz Forms at any time"),
    ] {
        let page = text(site.on_host(FORMS_HOST, path).await).await;
        assert!(page.contains(said), "{path}: {said}");
        assert!(!page.contains("eBIRForms"), "{path}");
        assert!(!page.contains("ebirforms.buwiz.com"), "{path}");
    }
}

/// `/privacy` on the filing site says word for word what the app's policy
/// says, is for search engines, and is linked from the footer; no other host
/// has it (buwiz.com is the Bot site's).
#[sqlx::test(migrations = "./migrations")]
async fn the_privacy_page_is_the_apps_policy(db: PgPool) {
    let site = Site::new(db);
    let response = site.on_host(FORMS_HOST, "/privacy").await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = text(response).await;
    assert_eq!(page_words(&page), policy_words(include_str!("../src/account/pages/privacy_policy.md")));
    // What the stores and a reader must not miss is as the policy puts it.
    for said in [
        "<strong>The database is a standard SQLite file and the app does not encrypt it.</strong>",
        "version 1.0.0 and later, published by Goldcoders Corp.",
        "are in the app from version 1.0.2, and not in versions 1.0.0 and 1.0.1:",
        "You need a Buwiz account to use the app.",
        "that request contains the first nine digits of the TIN and the form number",
        "and uses HTTPS, falling back to plain HTTP if the BIR",
        "contains the TIN and the confirmation email address, as the BIR requires",
        "It writes the return to no disk, no database and no log, and its memory is never swapped to disk.",
        "are kept for 30 days",
        "every five minutes, every minute while a return is queued, and when its window comes back",
        "The app sends it from the first sign-in request on.",
        "The ids it is made from never leave the device.",
        "The app never receives your face or fingerprint from this check.",
        "The confirmation mail service, which we run on Cloudflare,",
        "our server says no when the app asks for permission to send (section 3), the return never leaves the device",
    ] {
        assert!(page.contains(said), "{said}");
    }
    assert!(page.contains("<title>Privacy Policy for Buwiz Forms · Buwiz</title>"));
    assert!(page.contains(r#"<link rel="canonical" href="https://forms.buwiz.com/privacy">"#));
    assert!(!page.contains("noindex"), "a public page");
    // Linked from the footer of the filing site's pages.
    for path in ["/", "/download", "/privacy"] {
        let page = text(site.on_host(FORMS_HOST, path).await).await;
        let footer = page.split("<footer").nth(1).unwrap();
        assert!(footer.contains(r#"<a href="/privacy">Privacy</a>"#), "{path}");
    }
    for host in ["buwiz.com", "account.buwiz.com", "api.buwiz.com"] {
        assert_eq!(site.on_host(host, "/privacy").await.status(), StatusCode::NOT_FOUND, "{host}");
    }
}
