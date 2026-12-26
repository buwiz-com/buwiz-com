//! The stylesheets and scripts the pages link, each embedded once. The
//! server answers each at its path, and a page links it by [`href`]: the
//! path with `?v=` and a fingerprint of the file's content. A release that
//! changes a file changes its link, so a cache keyed by the link never
//! serves an older copy of it. The file answers the same with or without
//! the query.

use std::sync::OnceLock;

use crate::base::crypto;

const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

/// One embedded file: its path on the site, its content and type, and its
/// fingerprint once a page has asked for it.
pub struct Asset {
    pub path: &'static str,
    pub body: &'static str,
    pub content_type: &'static str,
    version: OnceLock<String>,
}

impl Asset {
    const fn new(path: &'static str, body: &'static str, content_type: &'static str) -> Self {
        Self { path, body, content_type, version: OnceLock::new() }
    }
}

pub static SITE_CSS: Asset = Asset::new("/assets/site.css", include_str!("../sites/site.css"), CSS);
/// The @font-face rules of the pages' fonts, from this server's own files.
pub static FONTS_CSS: Asset = Asset::new("/assets/fonts.css", include_str!("../assets/fonts/fonts.css"), CSS);
/// The Bot site's: Manrope, Space Grotesk and the full icon font.
pub static BOT_FONTS_CSS: Asset =
    Asset::new("/assets/bot-fonts.css", include_str!("../assets/fonts/bot-fonts.css"), CSS);
pub static HOME_CSS: Asset = Asset::new("/assets/home.css", include_str!("../sites/home.css"), CSS);
pub static ACCOUNT_CSS: Asset = Asset::new("/assets/account.css", include_str!("account.css"), CSS);
/// Mail's, and the header's number of new letters.
pub static MAIL_CSS: Asset = Asset::new("/assets/mail.css", include_str!("mail_page.css"), CSS);
pub static BIR_STATUS_CSS: Asset = Asset::new("/assets/bir-status.css", include_str!("bir-status.css"), CSS);
pub static ACCOUNT_JS: Asset = Asset::new("/assets/account.js", include_str!("account.js"), JS);
pub static APP_CHECK_JS: Asset = Asset::new("/assets/app-check.js", include_str!("app-check.js"), JS);
pub static STAFF_CSS: Asset = Asset::new("/assets/staff.css", include_str!("staff.css"), CSS);
pub static STAFF_JS: Asset = Asset::new("/assets/staff.js", include_str!("staff.js"), JS);
pub static DEMO_CSS: Asset = Asset::new("/assets/demo.css", include_str!("../sites/demo.css"), CSS);
pub static DEMO_JS: Asset = Asset::new("/assets/demo.js", include_str!("../sites/demo.js"), JS);

/// The first 12 hex digits of the SHA-256 of `body`.
pub fn fingerprint(body: &str) -> String {
    crypto::hex(&crypto::sha256(body.as_bytes()))[..12].to_owned()
}

/// The link a page writes for `asset`: its path, `?v=` and its fingerprint,
/// worked out once per file.
pub fn href(asset: &Asset) -> String {
    format!("{}?v={}", asset.path, asset.version.get_or_init(|| fingerprint(asset.body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_different_content_gives_a_different_version() {
        assert_ne!(fingerprint("a { color: red }"), fingerprint("a { color: blue }"));
        assert_eq!(fingerprint("a { color: red }"), fingerprint("a { color: red }"));
    }

    #[test]
    fn the_link_is_the_path_and_the_fingerprint_of_its_content() {
        assert_eq!(href(&SITE_CSS), format!("/assets/site.css?v={}", fingerprint(SITE_CSS.body)));
        assert_eq!(fingerprint(SITE_CSS.body).len(), 12);
    }
}
