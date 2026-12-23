//! The download page: official store badges first where a store is live,
//! then a secondary installer link where a direct file exists. Android offers
//! its APK until Google Play is live; iOS is store-only. Any other files for
//! a platform (the MSI, the rpm, ARM64 builds) are plain text links under
//! it. The visitor's platform,
//! guessed from `User-Agent`, is marked. Until a version is released (see
//! [`crate::sites::downloads`]) installer facts say "Coming soon", but a
//! live store still links. Every link goes through this site's counted
//! routes. Styles are in `src/sites/home.css`.

use std::sync::Arc;

use http::header;

use super::home::{Logo, PLATFORMS, footer, has_install_script, install_line, platform_logo};
use super::*;
use crate::base::config::StoreLinks;
use crate::sites::canonical::is_app_host;
use crate::sites::downloads::{self, Arch, File, Kind, Platform, Release, Store, guess_platform};

pub(super) const TITLE: &str = "Download Buwiz";
pub(super) const DESCRIPTION: &str = "Download the Buwiz app.";

/// Google Play has the app under a new id: it installs beside the 1.0.0 this
/// page handed out, and has none of its data. One file of 1.0.0 holds the one
/// branch that is open there, and saving it needs Android 10.
const FROM_THE_OLD_ANDROID_APP: &str = "Have version 1.0.0 from this page? The new app installs beside it and starts \
    without your returns. To move them, open each taxpayer and each branch in the old app and tap Export under \
    Settings, Import / Export. The files are saved in Downloads on your phone (Android 10 or later). Then sign in to \
    the new app with the same Buwiz account and import each file there.";

#[page("/download")]
pub async fn download_page(cx: &Cx) -> Result<impl View> {
    let header = |name| headers(cx).get(name).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if is_app_host(header(header::HOST)) {
        return Err(topcoat::router::error::not_found().into());
    }
    let yours = guess_platform(header(header::USER_AGENT));
    let release = state(cx).downloads.latest().await;
    let stores = state(cx).config.stores.clone();
    let lead = match release.as_deref() {
        Some(release) => match release.published_at {
            Some(at) => format!("Version {}, released {}. Free with your Buwiz account.", release.version, date(at)),
            None => format!("Version {}. Free with your Buwiz account.", release.version),
        },
        None => match live_store_list(&stores) {
            Some(stores) => {
                format!("Get Buwiz from {stores}. Desktop installers will be here when a version is released.")
            }
            None => "Desktop installers will be here when a version is released.".to_owned(),
        },
    };
    let released = release.is_some();
    let forms_origin = state(cx).config.forms_origin.clone();
    Ok(view! {
        <main class="home landing">
            <section class="section downloads">
                <div class="section-head">
                    <span class="eyebrow">icon(name: "download") "Download"</span>
                    <h1>"Buwiz for your devices"</h1>
                    <p class="section-lead">(lead)</p>
                </div>
                <ul class="dl-grid">
                    for (name, platform, paths) in PLATFORMS {
                        platform_card(
                            name: name,
                            platform: platform,
                            paths: paths,
                            release: release.clone(),
                            stores: stores.clone(),
                            yours: platform.is_some() && platform == yours,
                            forms_origin: forms_origin.clone(),
                        )
                    }
                </ul>
                if released {
                    <p class="dl-check">
                        "To check an installer download, compare its SHA-256: "
                        <code>"shasum -a 256 <file>"</code>
                        " on macOS and Linux, "
                        <code>"certutil -hashfile <file> SHA256"</code>
                        " on Windows."
                    </p>
                }
            </section>
            footer()
        </main>
    })
}

/// The live stores in words, for the no-release lead. This follows the
/// same live flags as the cards, so a store in review is never promised.
fn live_store_list(stores: &StoreLinks) -> Option<String> {
    let mut names = Vec::new();
    if stores.app_store.live {
        names.push("the App Store");
    }
    if stores.mac_app_store.live {
        names.push("the Mac App Store");
    }
    if stores.microsoft_store.live {
        names.push("the Microsoft Store");
    }
    if stores.google_play.live {
        names.push("Google Play");
    }
    match names.len() {
        0 => None,
        1 => Some(names[0].to_owned()),
        2 => Some(format!("{} and {}", names[0], names[1])),
        count => Some(format!("{} and {}", names[..count - 1].join(", "), names[count - 1])),
    }
}

/// The installer a desktop platform offers, and the explicit counted link
/// for it. Linux's main link stays `/download/linux`; on macOS and Windows
/// the explicit query matters because the bare platform route is store-first.
fn main_file(release: &Release, platform: Platform) -> Option<(&File, String)> {
    if platform == Platform::Linux
        && let Some(deb) = release.pick(Platform::Linux, Some(Kind::Deb), Some(Arch::X64))
    {
        return Some((deb, "/download/linux".to_owned()));
    }
    let file = release.pick(platform, None, None)?;
    let href = file.route();
    Some((file, href))
}

fn desktop(platform: Option<Platform>) -> bool {
    matches!(platform, Some(Platform::Mac | Platform::Windows | Platform::Linux))
}

/// Desktops offer their files beside a live `store`. Android offers its APK
/// only until Google Play is live; iOS stays store-only.
fn has_files(platform: Option<Platform>, store: Option<Store>) -> bool {
    desktop(platform) || platform == Some(Platform::Android) && store.is_none()
}

/// One platform: its official store badge first when live, then installer
/// facts where it has direct files.
#[component]
async fn platform_card(
    name: &'static str,
    platform: Option<Platform>,
    paths: Logo,
    release: Option<Arc<Release>>,
    stores: StoreLinks,
    yours: bool,
    forms_origin: String,
) -> Result<impl View> {
    let store = platform.and_then(downloads::store_for).filter(|store| store.link(&stores).live);
    let store_href = platform.map(|platform| format!("/download/{}", platform.slug()));
    let installer = has_files(platform, store)
        .then(|| {
            release.as_deref().zip(platform).and_then(|(release, platform)| {
                let (file, mut href) = main_file(release, platform)?;
                // While there is no live store, the bare counted platform
                // route is the installer. Once the store is live the same
                // secondary link has to ask for the file explicitly.
                if store.is_none() && platform != Platform::Linux {
                    href = format!("/download/{}", platform.slug());
                }
                let others: Vec<File> =
                    release.files_for(platform).filter(|other| other.name != file.name).cloned().collect();
                Some((file.clone(), href, others, release.version.clone()))
            })
        })
        .flatten();
    let script = platform == Some(Platform::Linux) && release.as_deref().is_some_and(has_install_script);
    let id = platform.map_or("ios", Platform::slug);
    let button = format!("Download for {}", if platform == Some(Platform::Mac) { "Mac" } else { name });
    let coming = match platform {
        Some(Platform::Ios) => "Coming to the App Store",
        Some(Platform::Android) => "Coming to Google Play",
        _ => "Coming soon",
    };
    Ok(view! {
        <li class=(if yours { "panel dl-card yours" } else { "panel dl-card" }) id=(id)>
            <div class="dl-card-head">
                platform_logo(label: name.to_owned(), paths: paths)
                <h2>(name)</h2>
                if yours {
                    <span class="dl-yours">"Your device"</span>
                }
            </div>
            if let Some(store) = store {
                store_badge(href: store_href.clone().unwrap(), store: store)
                if platform == Some(Platform::Android) {
                    <p class="dl-facts">(FROM_THE_OLD_ANDROID_APP)</p>
                }
                if let Some((file, href, others, version)) = installer {
                    installer_details(
                        file: file,
                        href: href,
                        others: others,
                        version: version,
                        secondary: true,
                        script: script,
                        forms_origin: forms_origin.clone(),
                        button: button.clone(),
                        platform_name: name,
                    )
                }
            } else if let Some((file, href, others, version)) = installer {
                if platform == Some(Platform::Android) {
                    <p class="dl-soon">(coming)</p>
                }
                installer_details(
                    file: file,
                    href: href,
                    others: others,
                    version: version,
                    secondary: false,
                    script: script,
                    forms_origin: forms_origin.clone(),
                    button: button.clone(),
                    platform_name: name,
                )
            } else {
                <p class="dl-soon">(coming)</p>
            }
        </li>
    })
}

/// The official badge artwork for a live store. It links through the
/// counted platform route, never straight out.
#[component]
async fn store_badge(href: String, store: Store) -> Result<impl View> {
    let (src, alt) = store.badge();
    Ok(view! {
        <a class="store-badge" href=(href)>
            <img src=(src) alt=(alt)>
        </a>
    })
}

/// The installer button or secondary link, then the file's facts and the
/// platform's other installer files.
#[component]
async fn installer_details(
    file: File,
    href: String,
    others: Vec<File>,
    version: String,
    secondary: bool,
    script: bool,
    forms_origin: String,
    button: String,
    platform_name: &'static str,
) -> Result<impl View> {
    Ok(view! {
        if secondary {
            <p class="dl-or"><a href=(href)>(format!("Or download the {platform_name} installer"))</a></p>
        } else {
            <a class="btn btn-solid" href=(href)>
                icon(name: "download")
                (button)
            </a>
        }
        <p class="dl-facts">(format!("Version {} · {} · {}", file.version_label.as_deref().unwrap_or(&version), short_label(&file), size(file.size)))</p>
        <p class="dl-sha"><span>"SHA-256"</span> <code>(file.sha256.clone())</code></p>
        if script {
            install_line(origin: forms_origin)
        }
        if !others.is_empty() {
            <ul class="dl-others" aria-label=(format!("Other files for {platform_name}"))>
                for other in others {
                    <li><a href=(other.route())>(short_label(&other))</a> <span>(size(other.size))</span></li>
                }
            </ul>
        }
    })
}

/// What a file is, in a few words: `.deb · x64`, `.dmg`.
fn short_label(file: &File) -> String {
    let kind = match file.kind {
        Kind::Dmg => ".dmg",
        Kind::Msi => ".msi (for IT)",
        Kind::Exe => ".exe",
        Kind::AppImage => "AppImage",
        Kind::Deb => ".deb",
        Kind::Rpm => ".rpm",
        Kind::TarGz => ".tar.gz",
        Kind::Sh => "Install script",
        Kind::Apk => ".apk",
    };
    match file.arch {
        Arch::Universal => kind.to_owned(),
        arch => format!("{kind} · {}", arch.label(file.platform)),
    }
}

/// `84.2 MB`, in decimal units as the Finder shows them.
fn size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{} KB", bytes.div_ceil(1000))
    }
}

#[cfg(test)]
mod tests {
    use super::{live_store_list, size};
    use crate::base::config::StoreLinks;

    #[test]
    fn the_no_release_store_list_follows_the_live_flags() {
        let mut stores = StoreLinks::default();
        assert_eq!(live_store_list(&stores).as_deref(), Some("the App Store and the Microsoft Store"));

        stores.app_store.live = false;
        stores.microsoft_store.live = false;
        assert_eq!(live_store_list(&stores), None);

        stores.google_play.live = true;
        assert_eq!(live_store_list(&stores).as_deref(), Some("Google Play"));

        stores.microsoft_store.live = true;
        stores.mac_app_store.live = true;
        assert_eq!(live_store_list(&stores).as_deref(), Some("the Mac App Store, the Microsoft Store and Google Play"));
    }

    #[test]
    fn sizes_read_in_megabytes() {
        assert_eq!(size(84_213_000), "84.2 MB");
        assert_eq!(size(1_000_000), "1.0 MB");
        assert_eq!(size(999_999), "1000 KB");
        assert_eq!(size(1), "1 KB");
    }
}
