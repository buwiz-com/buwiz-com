//! Settings, read once from the environment at start.

use anyhow::{Context, bail};
use base64::Engine;
use ed25519_dalek::SigningKey;
use zeroize::Zeroizing;

pub use crate::account::guard::SignInLimits;
use crate::base::storage::{DocumentStore, ObjectStore};
#[cfg(feature = "bir")]
use crate::bir;
use crate::sender::{Mode, RelaySettings};

/// One store listing. `live` is configuration, not code: a store in
/// review stays out of the site until its flag is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreLink {
    pub url: String,
    pub live: bool,
}

/// The official stores the apps are or will be in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreLinks {
    pub app_store: StoreLink,
    pub mac_app_store: StoreLink,
    pub microsoft_store: StoreLink,
    pub google_play: StoreLink,
}

impl StoreLinks {
    /// Whether at least one official store link is shown.
    pub fn any_live(&self) -> bool {
        self.app_store.live || self.mac_app_store.live || self.microsoft_store.live || self.google_play.live
    }
}

impl Default for StoreLinks {
    fn default() -> Self {
        let apple = "https://apps.apple.com/ph/app/ebirforms/id6767850225";
        Self {
            app_store: StoreLink { url: apple.into(), live: true },
            mac_app_store: StoreLink { url: apple.into(), live: false },
            microsoft_store: StoreLink { url: "https://apps.microsoft.com/detail/9N1V7GD74NBG".into(), live: true },
            google_play: StoreLink {
                url: "https://play.google.com/store/apps/details?id=com.buwiz.forms".into(),
                live: false,
            },
        }
    }
}

/// `Debug` is written out below: it prints every setting except the
/// secrets, which read `[redacted]`.
#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    /// Origin of the account site, e.g. `https://account.buwiz.com`. Device
    /// sign-in links and form origin checks use it.
    pub account_origin: String,
    /// Other origins that serve this app (e.g. `https://api.buwiz.com`).
    pub extra_origins: Vec<String>,
    /// Sets `Secure` and the `__Host-` prefix on the session cookie.
    pub secure_cookies: bool,
    /// AES-256-GCM key for claim documents at rest.
    pub document_key: [u8; 32],
    /// Accounts allowed to review TIN claims.
    pub admin_emails: Vec<String>,
    pub mail: MailConfig,
    /// Cloudflare Turnstile on the sign-in forms
    /// ([`crate::account::guard`]); `None` leaves them without it.
    pub turnstile: Option<TurnstileConfig>,
    /// The offline-signed relay trust list apps fetch (`TRUST_LIST_JWS`).
    pub trust_list: Option<String>,
    /// Where the app's installers are, e.g. `https://downloads.buwiz.com`
    /// (see [`crate::sites::downloads`]).
    pub downloads_url: String,
    /// Origin of the filing site, e.g. `https://forms.buwiz.com`. Its pages'
    /// canonical addresses, the sitemap and the install command use it.
    pub forms_origin: String,
    /// The GitHub API, `https://api.github.com`, read for Buwiz Bot's star
    /// count (see [`crate::sites::github`]).
    pub github_api_url: String,
    /// `APP_SIGN_IN_MINUTES` (1 to 30, 10 when unset): how long an in-app
    /// sign-in code works ([`crate::account::app_sign_in`]).
    pub app_sign_in_minutes: i64,
    /// `APP_SIGN_IN_RESEND_SECONDS` (30 up to the life of a code, 60 when
    /// unset): how long after one in-app code the app may ask for the next.
    pub app_sign_in_resend_seconds: i64,
    /// The per-network limits of sign-in tries and the shared budgets past
    /// a full map, when staff are told of refusals, and how many codes the
    /// apps may have mailed, every address together ([`sign_in_limits`]).
    pub sign_in_limits: SignInLimits,
    /// Official store listings for the download links ([`store_links`]).
    pub stores: StoreLinks,
    /// The BIR-confirmation push's shared secret (`TIN_PUSH_SECRET`).
    /// Unset keeps the push dark (relay-protocol.md §11).
    pub tin_push_secret: Option<Zeroizing<String>>,
    /// Who the TIN's Buwiz address, its letters and Mail show for
    /// (`TIN_MAIL`, D47): `off` the default, `test`, `staff` or `on`.
    pub tin_mail: TinMail,
    /// `TIN_TEST_SENDER`: the one address whose mail to a test TIN is kept
    /// as a test letter (D53). Unset, a test TIN takes no mail at all.
    pub tin_test_sender: Option<String>,
    /// What a return that seems filed already does to a ticket
    /// (`FILING_RECORD`): `off` the default, `warn` or `refuse`.
    pub filing_record: FilingRecord,
    /// Whether an account that a whole TIN is shared with sees what others
    /// filed for it (`FILING_RECORD_FIRMS`: `on`, or unset for no).
    pub filing_record_firms: bool,
    /// Whose returns are kept online (`RETURNS_ONLINE`): `off` the
    /// default, `test` or `on`.
    pub returns_online: ReturnsOnline,
    /// Whether an account whose person has not chosen keeps its returns
    /// online (`RETURNS_ONLINE_START`: `on`, or unset for no).
    pub returns_online_start: bool,
    /// Whether the end of an account's cover counts (`COVERS_END`: `on`, or
    /// unset for no). Off, returns are kept online for every account.
    pub covers_end: bool,
    /// Who is offered sharing by form (`SHARING_FORMS`): `off` the default,
    /// `test` or `on`.
    pub sharing_forms: SharingForms,
    /// Whose accounts may file for clients whose TIN no account has proven
    /// (`MANAGED_TINS`): `off` the default, `test` or `on`. Off also stops the
    /// sends for the clients there are.
    pub managed_tins: ManagedTins,
    /// Whose app keeps the tax facts of each year on the account (`YEAR_FACTS`):
    /// `off` the default, `test` or `on`. Where `SHARING_FORMS` is, it does too.
    pub year_facts: YearFacts,
    /// Whether a personal TIN's claim takes the details of its person, and staff check
    /// claims with the BIR (`CLAIM_PERSON`): off by default.
    pub claim_person: bool,
    /// Whom the daily mail about changes on a managed share goes to
    /// (`CHANGES_MAIL`): `off` the default, `test` or `on`.
    pub changes_mail: ChangesMail,
    /// Whether a suggestion may carry a note and an account may name itself for owners
    /// (`SHARING_WORDS`): off by default. Taking a name away always works.
    pub sharing_words: bool,
    /// Whether a return filed for the owner of a TIN may go to the owner, once who
    /// filed it agreed (`HAND_OVER`): `off` the default, `test` or `on`.
    pub hand_over: HandOver,
}

/// `RETURNS_ONLINE`: whole returns kept online ([`crate::filing::returns`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReturnsOnline {
    #[default]
    Off,
    /// Accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account.
    On,
}

/// `SHARING_FORMS`: sharing a TIN form by form ([`crate::account::access`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SharingForms {
    #[default]
    Off,
    /// Accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account but a practice one.
    On,
}

/// `MANAGED_TINS`: a firm files for clients ([`crate::account::clients`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ManagedTins {
    #[default]
    Off,
    /// Accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account but a practice one.
    On,
}

/// `YEAR_FACTS`: the tax facts of each year on the account
/// ([`crate::account::year_facts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum YearFacts {
    #[default]
    Off,
    /// Accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account but a practice one.
    On,
}

/// `HAND_OVER`: returns filed for the owner of a TIN go to the owner whole
/// ([`crate::filing::hand_over`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HandOver {
    #[default]
    Off,
    /// Between accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account but a practice one.
    On,
}

/// `CHANGES_MAIL`: the daily mail to an owner about a managed share
/// ([`crate::account::changes_mail`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChangesMail {
    #[default]
    Off,
    /// Accounts with the test label alone, but for practice accounts.
    Test,
    /// Every account but a practice one.
    On,
}

/// `FILING_RECORD`: the filing record ([`crate::filing::record`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilingRecord {
    /// No record is written or looked at.
    #[default]
    Off,
    /// Every send is written down; a ticket for a return that seems filed
    /// already is given with a warning.
    Warn,
    /// As `warn`, and a second original is refused.
    Refuse,
}

/// `TIN_MAIL` (D47): who the TIN's Buwiz address, its letters and Mail
/// show for. Receiving never depends on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TinMail {
    /// No account is shown the address or its letters, and no copy goes
    /// out.
    #[default]
    Off,
    /// Only the test TINs of practice accounts, whose letters are test
    /// letters. Nobody is shown an address, and no copy goes out.
    Test,
    /// As `test`, and accounts with a staff role (`ADMIN_EMAILS` included,
    /// as [`crate::account::roles`] decides) with all of theirs.
    Staff,
    /// Every account.
    On,
}

#[derive(Clone)]
pub enum MailConfig {
    /// Writes sign-in codes to the log. Development only.
    Log,
    Resend {
        api_key: String,
        from: String,
    },
    Ses(SesConfig),
}

/// Amazon SES, and a key that may only send (`deploy/ec2/ses-setup.sh`).
#[derive(Clone)]
pub struct SesConfig {
    /// `SES_REGION`, such as `ap-southeast-1`.
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: Zeroizing<String>,
    pub from: String,
    /// `https://email.<region>.amazonaws.com`, or a test's own.
    pub endpoint: String,
}

/// A Turnstile widget's keys (`TURNSTILE_SITE_KEY`, `TURNSTILE_SECRET_KEY`).
#[derive(Clone)]
pub struct TurnstileConfig {
    /// Public: the sign-in pages carry it.
    pub site_key: String,
    pub secret_key: String,
    /// Where a form post's token is checked: [`TURNSTILE_VERIFY_URL`],
    /// or a test's own.
    pub verify_url: String,
}

/// What `Debug` prints in place of a secret.
struct Redacted;

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

impl std::fmt::Debug for Config {
    /// Every field by name; the database URL (it holds a password), the
    /// document key, the push secret and the tester's own address read
    /// `[redacted]`. A field added later prints only once it is named here.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database_url", &Redacted)
            .field("account_origin", &self.account_origin)
            .field("extra_origins", &self.extra_origins)
            .field("secure_cookies", &self.secure_cookies)
            .field("document_key", &Redacted)
            .field("admin_emails", &self.admin_emails)
            .field("mail", &self.mail)
            .field("turnstile", &self.turnstile)
            .field("trust_list", &self.trust_list)
            .field("downloads_url", &self.downloads_url)
            .field("forms_origin", &self.forms_origin)
            .field("github_api_url", &self.github_api_url)
            .field("app_sign_in_minutes", &self.app_sign_in_minutes)
            .field("app_sign_in_resend_seconds", &self.app_sign_in_resend_seconds)
            .field("sign_in_limits", &self.sign_in_limits)
            .field("stores", &self.stores)
            .field("tin_push_secret", &self.tin_push_secret.as_ref().map(|_| Redacted))
            .field("tin_mail", &self.tin_mail)
            .field("tin_test_sender", &self.tin_test_sender.as_ref().map(|_| Redacted))
            .field("filing_record", &self.filing_record)
            .field("filing_record_firms", &self.filing_record_firms)
            .field("returns_online", &self.returns_online)
            .field("returns_online_start", &self.returns_online_start)
            .field("covers_end", &self.covers_end)
            .field("sharing_forms", &self.sharing_forms)
            .field("managed_tins", &self.managed_tins)
            .field("year_facts", &self.year_facts)
            .field("claim_person", &self.claim_person)
            .field("changes_mail", &self.changes_mail)
            .field("sharing_words", &self.sharing_words)
            .field("hand_over", &self.hand_over)
            .finish()
    }
}

impl std::fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Log => f.write_str("Log"),
            Self::Resend { from, .. } => {
                f.debug_struct("Resend").field("api_key", &Redacted).field("from", from).finish()
            }
            Self::Ses(SesConfig { region, from, endpoint, .. }) => f
                .debug_struct("Ses")
                .field("region", region)
                .field("access_key_id", &Redacted)
                .field("secret_access_key", &Redacted)
                .field("from", from)
                .field("endpoint", endpoint)
                .finish(),
        }
    }
}

impl std::fmt::Debug for TurnstileConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnstileConfig")
            .field("site_key", &self.site_key)
            .field("secret_key", &Redacted)
            .field("verify_url", &self.verify_url)
            .finish()
    }
}

/// Cloudflare's endpoint that checks a Turnstile token.
pub const TURNSTILE_VERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

impl Config {
    /// The one public/lab switch: secure cookies on — an https
    /// `ACCOUNT_ORIGIN` forces it, and `SECURE_COOKIES=true` sets it over
    /// http. The papers store and the v1 retirement both read it: object
    /// storage for papers and the v1 retirement are public-only, and the lab
    /// keeps the database store and v1.
    pub fn public_deployment(&self) -> bool {
        self.secure_cookies
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let sharing_forms = sharing_forms(optional("SHARING_FORMS").as_deref())?;
        let account_origin = origin(&var_or("ACCOUNT_ORIGIN", "http://localhost:3008"))?;
        let secure_cookies = secure_cookies(&account_origin, std::env::var("SECURE_COOKIES").ok().as_deref())?;
        let mail = mail_config(optional)?;
        if secure_cookies && matches!(mail, MailConfig::Log) {
            bail!("MAIL_TRANSPORT=log would print sign-in codes on a public deployment");
        }
        let turnstile = match (optional("TURNSTILE_SITE_KEY"), optional("TURNSTILE_SECRET_KEY")) {
            (Some(site_key), Some(secret_key)) => {
                Some(TurnstileConfig { site_key, secret_key, verify_url: TURNSTILE_VERIFY_URL.into() })
            }
            (None, None) => {
                if secure_cookies {
                    tracing::warn!(
                        "TURNSTILE_SITE_KEY and TURNSTILE_SECRET_KEY are not set: the sign-in forms have no check against scripts"
                    );
                }
                None
            }
            // Not a reason to stay down: a key that went missing would
            // take the whole site with it. The other limits still apply.
            _ => {
                tracing::error!(
                    "only one of TURNSTILE_SITE_KEY and TURNSTILE_SECRET_KEY is set: the sign-in forms go without Turnstile until both are"
                );
                None
            }
        };
        let app_sign_in_minutes = app_sign_in_minutes(optional("APP_SIGN_IN_MINUTES").as_deref())?;
        Ok(Self {
            host: var_or("HOST", "127.0.0.1"),
            port: var_or("PORT", "3008").parse().context("PORT")?,
            database_url: required("DATABASE_URL")?,
            account_origin,
            extra_origins: list("EXTRA_ORIGINS").iter().map(|raw| origin(raw)).collect::<anyhow::Result<_>>()?,
            secure_cookies,
            document_key: document_key(&required("DOCUMENT_KEY")?)?,
            admin_emails: admin_emails(),
            mail,
            turnstile,
            trust_list: std::env::var("TRUST_LIST_JWS")
                .ok()
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty()),
            downloads_url: origin(&var_or("DOWNLOADS_URL", "https://downloads.buwiz.com")).context("DOWNLOADS_URL")?,
            forms_origin: origin(&var_or("FORMS_ORIGIN", "https://forms.buwiz.com")).context("FORMS_ORIGIN")?,
            github_api_url: origin(&var_or("GITHUB_API_URL", "https://api.github.com")).context("GITHUB_API_URL")?,
            app_sign_in_minutes,
            app_sign_in_resend_seconds: app_sign_in_resend_seconds(
                optional("APP_SIGN_IN_RESEND_SECONDS").as_deref(),
                app_sign_in_minutes,
            )?,
            sign_in_limits: sign_in_limits(optional)?,
            stores: store_links(optional)?,
            tin_push_secret: tin_push_secret()?,
            tin_mail: tin_mail()?,
            tin_test_sender: tin_test_sender(optional("TIN_TEST_SENDER"))?,
            filing_record: filing_record(optional("FILING_RECORD").as_deref())?,
            filing_record_firms: on_or_off("FILING_RECORD_FIRMS", optional("FILING_RECORD_FIRMS").as_deref())?,
            returns_online: returns_online(optional("RETURNS_ONLINE").as_deref())?,
            returns_online_start: on_or_off("RETURNS_ONLINE_START", optional("RETURNS_ONLINE_START").as_deref())?,
            covers_end: on_or_off("COVERS_END", optional("COVERS_END").as_deref())?,
            sharing_forms,
            managed_tins: managed_tins(optional("MANAGED_TINS").as_deref(), sharing_forms)?,
            year_facts: year_facts(optional("YEAR_FACTS").as_deref())?,
            claim_person: on_or_off("CLAIM_PERSON", optional("CLAIM_PERSON").as_deref())?,
            changes_mail: changes_mail(optional("CHANGES_MAIL").as_deref())?,
            sharing_words: on_or_off("SHARING_WORDS", optional("SHARING_WORDS").as_deref())?,
            hand_over: hand_over(optional("HAND_OVER").as_deref())?,
        })
    }

    pub fn session_cookie(&self) -> &'static str {
        if self.secure_cookies { "__Host-buwiz_session" } else { "buwiz_session" }
    }

    pub fn is_admin(&self, email: &str) -> bool {
        crate::account::roles::in_list(&self.admin_emails, email)
    }

    pub fn is_own_origin(&self, origin: &str) -> bool {
        origin == self.account_origin || self.extra_origins.iter().any(|extra| extra == origin)
    }
}

fn var_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| default.to_owned())
}

/// A setting that may be left out; surrounding spaces are dropped.
fn optional(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
}

fn required(name: &str) -> anyhow::Result<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty()).with_context(|| format!("{name} is not set"))
}

/// The service that carries every mail. `SES_REGION` decides: with it that is
/// Amazon SES, without it Resend when it has a key, and else sign-in codes are
/// printed to the log. An explicit `MAIL_TRANSPORT` (`log`, `resend`) goes
/// first. If SES is asked for and cannot be used, Resend carries the mails
/// when it has a key: a setting that went missing would else take the whole
/// site with it.
fn mail_config(setting: impl Fn(&str) -> Option<String>) -> anyhow::Result<MailConfig> {
    let needed = |name: &str| setting(name).with_context(|| format!("{name} is not set"));
    let resend = || anyhow::Ok(MailConfig::Resend { api_key: needed("RESEND_API_KEY")?, from: needed("MAIL_FROM")? });
    match setting("MAIL_TRANSPORT").as_deref() {
        Some("log") => return Ok(MailConfig::Log),
        Some("resend") => return resend(),
        Some(other) => bail!("MAIL_TRANSPORT must be `log` or `resend`, not `{other}`"),
        None => {}
    }
    let has_resend_key = setting("RESEND_API_KEY").is_some();
    if let Some(region) = setting("SES_REGION") {
        let ses = || {
            let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
            anyhow::ensure!(region.chars().all(plain), "SES_REGION is not the name of a region: `{region}`");
            let from = needed("MAIL_FROM")?;
            anyhow::ensure!(from.is_ascii(), "MAIL_FROM has a letter that is not ASCII");
            Ok(MailConfig::Ses(SesConfig {
                access_key_id: needed("SES_ACCESS_KEY_ID")?,
                secret_access_key: Zeroizing::new(needed("SES_SECRET_ACCESS_KEY")?),
                from,
                endpoint: format!("https://email.{region}.amazonaws.com"),
                region: region.clone(),
            }))
        };
        match ses() {
            Err(error) if has_resend_key => {
                tracing::error!(error = ?error, "mails cannot go through Amazon SES: Resend carries them");
            }
            decided => return decided,
        }
    }
    if has_resend_key { resend() } else { Ok(MailConfig::Log) }
}

/// `ADMIN_EMAILS`, split on commas, trimmed and lowercased. An entry that
/// is not an email address (a list separated by spaces or semicolons, a
/// quoted value) is logged, so nobody is left believing it makes an Admin;
/// the server still starts.
pub fn admin_emails() -> Vec<String> {
    let (list, bad) = parse_admin_emails(&std::env::var("ADMIN_EMAILS").unwrap_or_default());
    for entry in &bad {
        tracing::warn!(%entry, "ADMIN_EMAILS has an entry that is not an email address; separate addresses with commas");
    }
    list
}

/// `raw` as `ADMIN_EMAILS` reads it: (every entry, those that are not an
/// email address).
pub fn parse_admin_emails(raw: &str) -> (Vec<String>, Vec<String>) {
    let list: Vec<String> =
        raw.split(',').map(str::trim).filter(|item| !item.is_empty()).map(str::to_lowercase).collect();
    // A sign-in address as Buwiz keeps it, in the characters addresses
    // use: a quote, a space or a semicolon means the list was written in
    // another way.
    let address = |entry: &str| {
        entry.chars().all(|ch| ch.is_ascii_alphanumeric() || "._+-@".contains(ch))
            && crate::account::accounts::normalize_email(entry).ok().as_deref() == Some(entry)
    };
    let bad = list.iter().filter(|entry| !address(entry)).cloned().collect();
    (list, bad)
}

/// `APP_SIGN_IN_MINUTES` as read: 10 when unset, else 1 to 30. Only the
/// apps' sign-in codes: the web's last ten minutes whatever this says.
pub fn app_sign_in_minutes(raw: Option<&str>) -> anyhow::Result<i64> {
    let Some(raw) = raw else {
        return Ok(10);
    };
    match raw.parse::<i64>() {
        Ok(minutes) if (1..=30).contains(&minutes) => Ok(minutes),
        _ => bail!("APP_SIGN_IN_MINUTES must be a whole number of minutes from 1 to 30, not `{raw}`"),
    }
}

/// `APP_SIGN_IN_RESEND_SECONDS` as read: 60 when unset, else from 30 to the
/// `minutes` a code works. Longer than that, nobody could get a new code when
/// the last one has run out.
pub fn app_sign_in_resend_seconds(raw: Option<&str>, minutes: i64) -> anyhow::Result<i64> {
    let Some(raw) = raw else {
        return Ok(60);
    };
    let life = minutes * 60;
    match raw.parse::<i64>() {
        Ok(seconds) if (30..=life).contains(&seconds) => Ok(seconds),
        _ => bail!(
            "APP_SIGN_IN_RESEND_SECONDS must be a whole number of seconds from 30 to {life} (APP_SIGN_IN_MINUTES), \
             not `{raw}`"
        ),
    }
}

/// The store links as set. Every URL has the listed default; every `live`
/// is `true` or `false`, with today's state when unset. `var` reads a
/// setting (trimmed, `None` when unset).
pub fn store_links(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<StoreLinks> {
    let today = StoreLinks::default();
    let read = |url_name: &str, live_name: &str, host: &str, today: &StoreLink| -> anyhow::Result<StoreLink> {
        let url = var(url_name).unwrap_or_else(|| today.url.clone());
        let parsed = url::Url::parse(&url).with_context(|| format!("{url_name} must be an absolute URL"))?;
        if parsed.scheme() != "https" {
            bail!("{url_name} must be an https URL");
        }
        if parsed.host_str() != Some(host) {
            bail!("{url_name} must be on {host}");
        }
        let live = match var(live_name).as_deref() {
            None => today.live,
            Some("true") => true,
            Some("false") => false,
            Some(raw) => bail!("{live_name} must be true or false, not `{raw}`"),
        };
        // Store the serialized URL, not the raw setting: parsing strips
        // tabs and newlines and completes `https:host`, and the redirect
        // header must carry the safe resolved form.
        Ok(StoreLink { url: parsed.to_string(), live })
    };
    Ok(StoreLinks {
        app_store: read("APP_STORE_URL", "APP_STORE_LIVE", "apps.apple.com", &today.app_store)?,
        mac_app_store: read("MAC_APP_STORE_URL", "MAC_APP_STORE_LIVE", "apps.apple.com", &today.mac_app_store)?,
        microsoft_store: read(
            "MICROSOFT_STORE_URL",
            "MICROSOFT_STORE_LIVE",
            "apps.microsoft.com",
            &today.microsoft_store,
        )?,
        google_play: read("GOOGLE_PLAY_URL", "GOOGLE_PLAY_LIVE", "play.google.com", &today.google_play)?,
    })
}

/// `SECURE_COOKIES` as read: when unset, on for an https account origin.
/// Off with an https origin stops the server at start-up: off means "not a
/// public deployment", which also lets a loopback host take sign-in.
pub fn secure_cookies(account_origin: &str, raw: Option<&str>) -> anyhow::Result<bool> {
    let public = account_origin.starts_with("https://");
    let on = raw.map_or(public, |value| value == "true");
    if public && !on {
        bail!("SECURE_COOKIES must be true with an https ACCOUNT_ORIGIN; leave it unset");
    }
    Ok(on)
}

/// The sign-in limits as set, each a whole number in its range, else
/// today's value ([`SignInLimits::default`]). Any other value stops the
/// server at start-up. `var` reads a setting (trimmed, `None` when unset).
pub fn sign_in_limits(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<SignInLimits> {
    let today = SignInLimits::default();
    let read = |name: &str, default: u32, low: u32, high: u32| -> anyhow::Result<u32> {
        let Some(raw) = var(name) else {
            return Ok(default);
        };
        match raw.parse::<u32>() {
            Ok(value) if (low..=high).contains(&value) => Ok(value),
            _ => bail!("{name} must be a whole number from {low} to {high}, not `{raw}`"),
        }
    };
    Ok(SignInLimits {
        starts_per_network: read("APP_SIGN_IN_STARTS_PER_NETWORK", today.starts_per_network, 1, 1_000_000)?,
        verifies_per_network: read("SIGN_IN_VERIFIES_PER_NETWORK", today.verifies_per_network, 1, 1_000_000)?,
        starts_past_full: read("APP_SIGN_IN_STARTS_PAST_FULL", today.starts_past_full, 0, 10_000_000)?,
        verifies_past_full: read("SIGN_IN_VERIFIES_PAST_FULL", today.verifies_past_full, 0, 10_000_000)?,
        refusals_alert_at: read("SIGN_IN_REFUSALS_ALERT_AT", today.refusals_alert_at, 1, 10_000_000)?,
        token_failures_per_network: read("TOKEN_FAILURES_PER_NETWORK", today.token_failures_per_network, 1, 1_000_000)?,
        token_failures_past_full: read("TOKEN_FAILURES_PAST_FULL", today.token_failures_past_full, 0, 10_000_000)?,
        app_codes_per_hour: read("APP_SIGN_IN_CODES_PER_HOUR", today.app_codes_per_hour, 1, 1_000_000)?,
        app_codes_per_day: read("APP_SIGN_IN_CODES_PER_DAY", today.app_codes_per_day, 1, 1_000_000)?,
        app_unused_codes_per_hour: read(
            "APP_SIGN_IN_UNUSED_CODES_PER_HOUR",
            today.app_unused_codes_per_hour,
            1,
            1_000_000,
        )?,
        app_unused_codes_per_day: read(
            "APP_SIGN_IN_UNUSED_CODES_PER_DAY",
            today.app_unused_codes_per_day,
            1,
            1_000_000,
        )?,
        app_unused_codes_per_network: read(
            "APP_SIGN_IN_UNUSED_CODES_PER_NETWORK",
            today.app_unused_codes_per_network,
            1,
            1_000_000,
        )?,
    })
}

fn list(name: &str) -> Vec<String> {
    std::env::var(name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `scheme://host[:port]` without a trailing slash or path.
fn origin(raw: &str) -> anyhow::Result<String> {
    let uri: http::Uri = raw.parse().with_context(|| format!("not a URL: {raw}"))?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
        bail!("not an absolute URL: {raw}");
    };
    if uri.path() != "/" && !uri.path().is_empty() {
        bail!("an origin has no path: {raw}");
    }
    Ok(format!("{scheme}://{authority}"))
}

fn document_key(raw: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(raw.trim()).context("DOCUMENT_KEY must be base64")?;
    bytes.try_into().map_err(|_| anyhow::anyhow!("DOCUMENT_KEY must be 32 bytes"))
}

/// `BIR_RELAY_MODE`: `dry_run` (default), `lab` or `live`.
pub fn relay_mode() -> anyhow::Result<Mode> {
    Ok(match var_or("BIR_RELAY_MODE", "dry_run").as_str() {
        "dry_run" => Mode::DryRun,
        "lab" => Mode::Lab,
        "live" => Mode::Live,
        other => bail!("BIR_RELAY_MODE must be dry_run, lab or live, not `{other}`"),
    })
}

/// Built without the `bir` feature: only `BIR_RELAY_MODE` is read, and
/// every send fails with [`crate::sender::NOT_BUILT_IN`].
#[cfg(not(feature = "bir"))]
pub fn relay_settings() -> anyhow::Result<RelaySettings> {
    let mode = relay_mode()?;
    tracing::warn!(mode = mode.as_str(), "built without the `bir` feature: every send fails, nothing reaches BIR");
    Ok(RelaySettings { mode })
}

/// Relay settings: [`relay_mode`] and the other `BIR_*` settings.
/// `BIR_SFTP_HOSTS` has no default and is required in `live`.
#[cfg(feature = "bir")]
pub fn relay_settings() -> anyhow::Result<RelaySettings> {
    let mode = relay_mode()?;
    let secret = |name: &str| -> anyhow::Result<Zeroizing<String>> {
        match std::env::var(name).ok().filter(|value| !value.is_empty()) {
            Some(value) => Ok(Zeroizing::new(value)),
            // A dry run encrypts with a placeholder: nothing is sent.
            None if mode == Mode::DryRun => Ok(Zeroizing::new("dry-run".to_owned())),
            None => bail!("{name} is required when BIR_RELAY_MODE={}", mode.as_str()),
        }
    };
    let pinned_keys = list("BIR_SSH_HOST_KEYS");
    if mode != Mode::DryRun && pinned_keys.is_empty() {
        bail!("BIR_SSH_HOST_KEYS must list the upload server's SHA256:… host-key fingerprints");
    }
    let lab = match mode {
        Mode::Lab => Some(lab_server(&required("BIR_LAB_SFTP")?)?),
        _ => None,
    };
    let sftp_hosts = list("BIR_SFTP_HOSTS");
    if mode == Mode::Live && sftp_hosts.is_empty() {
        bail!("BIR_SFTP_HOSTS must list the upload hosts BIR's dispatcher may name (see the BIR relay's docs)");
    }
    Ok(bir::Settings {
        mode,
        iaf_passphrase: secret("BIR_IAF_PASSPHRASE")?,
        dispatcher_passphrase: match mode {
            Mode::Live => secret("BIR_DISPATCHER_PASSPHRASE")?,
            _ => Zeroizing::new(String::new()),
        },
        dispatchers: bir::bir_dispatchers(),
        sftp_hosts,
        pinned_keys,
        lab,
        tls: bir::Settings::tls_config(),
        sftp_timeout: bir::sftp::TIMEOUT,
    })
}

/// `user:password@host:port`.
#[cfg(feature = "bir")]
fn lab_server(raw: &str) -> anyhow::Result<bir::LabServer> {
    let (login, address) = raw.rsplit_once('@').context("BIR_LAB_SFTP is user:password@host:port")?;
    let (username, password) = login.split_once(':').context("BIR_LAB_SFTP is user:password@host:port")?;
    let (host, port) = address.rsplit_once(':').context("BIR_LAB_SFTP is user:password@host:port")?;
    Ok(bir::LabServer {
        host: host.to_owned(),
        port: port.parse().context("BIR_LAB_SFTP port")?,
        username: username.to_owned(),
        password: Zeroizing::new(password.to_owned()),
    })
}

/// Where certificates of registration go: a bucket of their own beside the
/// claim documents', with a key pair that opens no other. Unset, a public
/// deployment keeps none, and any other keeps them in Postgres.
pub fn cor_store(public: bool) -> anyhow::Result<Option<DocumentStore>> {
    let Some(bucket) = std::env::var("COR_S3_BUCKET").ok().filter(|value| !value.is_empty()) else {
        return Ok((!public).then_some(DocumentStore::Database));
    };
    if std::env::var("S3_BUCKET").is_ok_and(|papers| papers == bucket) {
        bail!("COR_S3_BUCKET must be another bucket than S3_BUCKET");
    }
    let store = ObjectStore::new(
        &required("S3_ENDPOINT")?,
        &var_or("S3_REGION", "auto"),
        &bucket,
        &required("COR_S3_ACCESS_KEY_ID")?,
        &required("COR_S3_SECRET_ACCESS_KEY")?,
    )?;
    Ok(Some(DocumentStore::Objects(Box::new(store))))
}

/// Where claim documents go: object storage when `S3_ENDPOINT` is set
/// (required on a public deployment), otherwise Postgres.
pub fn document_store(public: bool) -> anyhow::Result<DocumentStore> {
    let Some(endpoint) = std::env::var("S3_ENDPOINT").ok().filter(|value| !value.is_empty()) else {
        if public {
            bail!("S3_ENDPOINT and the other S3_* settings are required on a public deployment");
        }
        return Ok(DocumentStore::Database);
    };
    let store = ObjectStore::new(
        &endpoint,
        &var_or("S3_REGION", "auto"),
        &required("S3_BUCKET")?,
        &required("S3_ACCESS_KEY_ID")?,
        &required("S3_SECRET_ACCESS_KEY")?,
    )?;
    Ok(DocumentStore::Objects(Box::new(store)))
}

/// Ed25519 key that signs receipts (`RECEIPT_SIGNING_KEY`, a base64 32-byte
/// seed). Without one, development servers make a throwaway key.
pub fn receipt_key(public: bool) -> anyhow::Result<SigningKey> {
    signing_key("RECEIPT_SIGNING_KEY", public)
}

/// Ed25519 key that signs tickets (`TICKET_SIGNING_KEY`). The Sender trusts
/// its public half (`TICKET_PUBLIC_KEYS`).
pub fn ticket_key(public: bool) -> anyhow::Result<SigningKey> {
    signing_key("TICKET_SIGNING_KEY", public)
}

fn signing_key(name: &str, required: bool) -> anyhow::Result<SigningKey> {
    match std::env::var(name).ok().filter(|value| !value.is_empty()) {
        Some(raw) => {
            let seed: Zeroizing<Vec<u8>> = Zeroizing::new(
                base64::engine::general_purpose::STANDARD
                    .decode(raw.trim())
                    .with_context(|| format!("{name} must be base64"))?,
            );
            let seed: [u8; 32] = seed.as_slice().try_into().map_err(|_| anyhow::anyhow!("{name} must be 32 bytes"))?;
            Ok(SigningKey::from_bytes(&seed))
        }
        None if required => bail!("{name} is required on a public deployment"),
        None => {
            let mut seed = [0u8; 32];
            rand::RngCore::fill_bytes(&mut rand::rng(), &mut seed);
            tracing::warn!("{name} is not set; signing with a throwaway key");
            Ok(SigningKey::from_bytes(&seed))
        }
    }
}

/// Where the Sender is: `SENDER_URL` and `SENDER_SECRET`. `None` when
/// unset, which only a development server accepts.
pub fn sender_url(public: bool) -> anyhow::Result<Option<(String, Zeroizing<String>)>> {
    match std::env::var("SENDER_URL").ok().filter(|value| !value.is_empty()) {
        Some(url) => {
            let secret = Zeroizing::new(required("SENDER_SECRET")?);
            if secret.len() < 32 {
                bail!("SENDER_SECRET must be at least 32 characters");
            }
            Ok(Some((url, secret)))
        }
        None if public => bail!("SENDER_URL and SENDER_SECRET are required on a public deployment"),
        None => Ok(None),
    }
}

/// `TIN_PUSH_SECRET`, empty as unset: at least 32 characters when set, as
/// `SENDER_SECRET` is.
pub fn tin_push_secret() -> anyhow::Result<Option<Zeroizing<String>>> {
    match std::env::var("TIN_PUSH_SECRET").ok().filter(|value| !value.is_empty()) {
        Some(secret) => {
            let secret = Zeroizing::new(secret);
            if secret.len() < 32 {
                bail!("TIN_PUSH_SECRET must be at least 32 characters");
            }
            Ok(Some(secret))
        }
        None => Ok(None),
    }
}

/// `TIN_MAIL`: `off` (default), `test`, `staff` or `on`.
pub fn tin_mail() -> anyhow::Result<TinMail> {
    Ok(match var_or("TIN_MAIL", "off").as_str() {
        "off" => TinMail::Off,
        "test" => TinMail::Test,
        "staff" => TinMail::Staff,
        "on" => TinMail::On,
        other => bail!("TIN_MAIL must be off, test, staff or on, not `{other}`"),
    })
}

/// `FILING_RECORD`: `off` (default), `warn` or `refuse`.
pub fn filing_record(raw: Option<&str>) -> anyhow::Result<FilingRecord> {
    Ok(match raw.unwrap_or("off") {
        "off" => FilingRecord::Off,
        "warn" => FilingRecord::Warn,
        "refuse" => FilingRecord::Refuse,
        other => bail!("FILING_RECORD must be off, warn or refuse, not `{other}`"),
    })
}

/// `RETURNS_ONLINE`: `off` (default), `test` or `on`.
pub fn returns_online(raw: Option<&str>) -> anyhow::Result<ReturnsOnline> {
    Ok(match raw.unwrap_or("off") {
        "off" => ReturnsOnline::Off,
        "test" => ReturnsOnline::Test,
        "on" => ReturnsOnline::On,
        other => bail!("RETURNS_ONLINE must be off, test or on, not `{other}`"),
    })
}

/// `SHARING_FORMS`: `off` (default), `test` or `on`.
pub fn sharing_forms(raw: Option<&str>) -> anyhow::Result<SharingForms> {
    Ok(match raw.unwrap_or("off") {
        "off" => SharingForms::Off,
        "test" => SharingForms::Test,
        "on" => SharingForms::On,
        other => bail!("SHARING_FORMS must be off, test or on, not `{other}`"),
    })
}

/// `MANAGED_TINS`: `off` (default), `test` or `on`, never for more accounts than
/// `SHARING_FORMS`: the owner of a client's TIN answers with a share.
pub fn managed_tins(raw: Option<&str>, sharing: SharingForms) -> anyhow::Result<ManagedTins> {
    let switch = match raw.unwrap_or("off") {
        "off" => ManagedTins::Off,
        "test" => ManagedTins::Test,
        "on" => ManagedTins::On,
        other => bail!("MANAGED_TINS must be off, test or on, not `{other}`"),
    };
    let shared = match switch {
        ManagedTins::Off => true,
        ManagedTins::Test => sharing != SharingForms::Off,
        ManagedTins::On => sharing == SharingForms::On,
    };
    anyhow::ensure!(shared, "MANAGED_TINS needs SHARING_FORMS to be on, or test for test");
    Ok(switch)
}

/// `YEAR_FACTS`: `off` (default), `test` or `on`.
pub fn year_facts(raw: Option<&str>) -> anyhow::Result<YearFacts> {
    Ok(match raw.unwrap_or("off") {
        "off" => YearFacts::Off,
        "test" => YearFacts::Test,
        "on" => YearFacts::On,
        other => bail!("YEAR_FACTS must be off, test or on, not `{other}`"),
    })
}

/// `HAND_OVER`: `off` (default), `test` or `on`.
pub fn hand_over(raw: Option<&str>) -> anyhow::Result<HandOver> {
    Ok(match raw.unwrap_or("off") {
        "off" => HandOver::Off,
        "test" => HandOver::Test,
        "on" => HandOver::On,
        other => bail!("HAND_OVER must be off, test or on, not `{other}`"),
    })
}

/// `CHANGES_MAIL`: `off` (default), `test` or `on`.
pub fn changes_mail(raw: Option<&str>) -> anyhow::Result<ChangesMail> {
    Ok(match raw.unwrap_or("off") {
        "off" => ChangesMail::Off,
        "test" => ChangesMail::Test,
        "on" => ChangesMail::On,
        other => bail!("CHANGES_MAIL must be off, test or on, not `{other}`"),
    })
}

/// A setting that is `on` or `off`, off when unset.
fn on_or_off(name: &str, raw: Option<&str>) -> anyhow::Result<bool> {
    match raw.unwrap_or("off") {
        "off" => Ok(false),
        "on" => Ok(true),
        other => bail!("{name} must be on or off, not `{other}`"),
    }
}

/// `TIN_TEST_SENDER`, empty as unset: one plain address. The BIR's own is
/// refused, so a test TIN never takes a real letter.
pub fn tin_test_sender(raw: Option<String>) -> anyhow::Result<Option<String>> {
    match raw {
        Some(address) if crate::filing::bir_mail::Sender::tester(&address).is_none() => {
            // The value is a person's address: the message never shows it.
            bail!("TIN_TEST_SENDER must be one plain email address, and not the BIR's")
        }
        address => Ok(address),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filing_record_is_off_unless_a_setting_says_otherwise() {
        assert_eq!(filing_record(None).unwrap(), FilingRecord::Off);
        assert_eq!(filing_record(Some("warn")).unwrap(), FilingRecord::Warn);
        assert_eq!(filing_record(Some("refuse")).unwrap(), FilingRecord::Refuse);
        assert!(filing_record(Some("on")).is_err());
        assert_eq!(returns_online(None).unwrap(), ReturnsOnline::Off);
        assert_eq!(returns_online(Some("test")).unwrap(), ReturnsOnline::Test);
        assert!(returns_online(Some("staff")).is_err());
        assert!(!on_or_off("X", None).unwrap() && on_or_off("X", Some("on")).unwrap());
        assert!(on_or_off("X", Some("yes")).is_err());
    }

    #[test]
    fn debug_prints_every_secret_as_redacted() {
        // Every field is named, so a new one breaks this literal until it is
        // added here and, if it is a secret, redacted in Debug.
        let config = Config {
            host: "127.0.0.1".into(),
            port: 3008,
            database_url: "postgres://buwiz:SECRET-database-password@db/buwiz".into(),
            account_origin: "https://account.example".into(),
            extra_origins: vec!["https://api.example".into()],
            secure_cookies: true,
            document_key: [0xA5; 32],
            admin_emails: vec!["staff@example.test".into()],
            mail: MailConfig::Resend { api_key: "SECRET-resend-key".into(), from: "noreply@example.test".into() },
            turnstile: Some(TurnstileConfig {
                site_key: "public-site-key".into(),
                secret_key: "SECRET-turnstile-key".into(),
                verify_url: TURNSTILE_VERIFY_URL.into(),
            }),
            trust_list: Some("public.trust.list".into()),
            downloads_url: "https://downloads.example".into(),
            forms_origin: "https://forms.example".into(),
            github_api_url: "https://api.github.example".into(),
            app_sign_in_minutes: 10,
            app_sign_in_resend_seconds: 60,
            sign_in_limits: Default::default(),
            stores: Default::default(),
            tin_push_secret: Some(Zeroizing::new("SECRET-push-secret-of-32-characters!".into())),
            tin_mail: TinMail::On,
            tin_test_sender: Some("SECRET-tester@example.test".into()),
            filing_record: FilingRecord::Refuse,
            filing_record_firms: true,
            returns_online: ReturnsOnline::On,
            returns_online_start: false,
            covers_end: false,
            sharing_forms: SharingForms::Off,
            managed_tins: ManagedTins::Off,
            year_facts: YearFacts::Off,
            claim_person: false,
            changes_mail: ChangesMail::Off,
            sharing_words: false,
            hand_over: HandOver::Off,
        };
        let printed = format!("{config:?}");
        assert!(!printed.contains("SECRET-"), "a secret printed: {printed}");
        // The document key's bytes (0xA5 = 165) never print either.
        assert!(!printed.contains("165, 165"), "the document key printed: {printed}");
        for redacted in [
            "database_url: [redacted]",
            "document_key: [redacted]",
            "api_key: [redacted]",
            "secret_key: [redacted]",
            "tin_push_secret: Some([redacted])",
            "tin_test_sender: Some([redacted])",
        ] {
            assert!(printed.contains(redacted), "{redacted} missing: {printed}");
        }
        // The rest still prints, so the output stays useful.
        for shown in ["public-site-key", "noreply@example.test", "https://account.example", "port: 3008"] {
            assert!(printed.contains(shown), "{shown} missing: {printed}");
        }
        let unset = Config { tin_push_secret: None, mail: MailConfig::Log, turnstile: None, ..config.clone() };
        let printed = format!("{unset:?}");
        assert!(printed.contains("tin_push_secret: None") && printed.contains("mail: Log"), "{printed}");
        let ses = MailConfig::Ses(SesConfig {
            region: "ap-southeast-1".into(),
            access_key_id: "SECRET-key-id".into(),
            secret_access_key: Zeroizing::new("SECRET-ses-key".into()),
            from: "noreply@example.test".into(),
            endpoint: "https://email.example".into(),
        });
        let printed = format!("{:?}", Config { mail: ses, ..config });
        assert!(!printed.contains("SECRET-"), "a secret printed: {printed}");
        for shown in ["region: \"ap-southeast-1\"", "secret_access_key: [redacted]", "from: \"noreply@example.test\""] {
            assert!(printed.contains(shown), "{shown} missing: {printed}");
        }
    }

    /// The service of these settings: "log", "resend" or the SES endpoint.
    fn carrier(settings: &[(&str, &str)]) -> Result<String, String> {
        let setting = |name: &str| settings.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned());
        match mail_config(setting) {
            Ok(MailConfig::Log) => Ok("log".into()),
            Ok(MailConfig::Resend { .. }) => Ok("resend".into()),
            Ok(MailConfig::Ses(ses)) => Ok(ses.endpoint),
            Err(error) => Err(error.to_string()),
        }
    }

    #[test]
    fn ses_region_alone_moves_the_mails_to_amazon_and_back() {
        let from = ("MAIL_FROM", "Buwiz <noreply@example.test>");
        let resend = [("RESEND_API_KEY", "a key"), from];
        let keys = [("SES_ACCESS_KEY_ID", "an id"), ("SES_SECRET_ACCESS_KEY", "a secret")];
        let region = ("SES_REGION", "ap-southeast-1");
        let amazon = "https://email.ap-southeast-1.amazonaws.com";
        let with = |more: &[(&'static str, &'static str)]| [&resend[..], more].concat();
        assert_eq!(carrier(&[]).unwrap(), "log");
        assert_eq!(carrier(&resend).unwrap(), "resend");
        // The keys lie there and change nothing yet.
        assert_eq!(carrier(&with(&keys)).unwrap(), "resend");
        assert_eq!(carrier(&with(&[keys[0], keys[1], region])).unwrap(), amazon);
        assert_eq!(carrier(&[from, keys[0], keys[1], region]).unwrap(), amazon, "Resend is not needed");
        // The explicit setting goes first.
        for transport in ["log", "resend"] {
            let explicit = with(&[keys[0], keys[1], region, ("MAIL_TRANSPORT", transport)]);
            assert_eq!(carrier(&explicit).unwrap(), transport);
        }
        assert!(carrier(&with(&[("MAIL_TRANSPORT", "ses")])).is_err());
    }

    #[test]
    fn without_a_usable_ses_setting_resend_carries_the_mails_or_the_server_does_not_start() {
        let from = ("MAIL_FROM", "Buwiz <noreply@example.test>");
        let whole = [
            from,
            ("SES_ACCESS_KEY_ID", "an id"),
            ("SES_SECRET_ACCESS_KEY", "a secret"),
            ("SES_REGION", "ap-southeast-1"),
        ];
        let mut broken: Vec<Vec<(&str, &str)>> = vec![[&whole[..3], &[("SES_REGION", "x.example/")]].concat()];
        for missing in ["SES_ACCESS_KEY_ID", "SES_SECRET_ACCESS_KEY"] {
            broken.push(whole.into_iter().filter(|(name, _)| *name != missing).collect());
        }
        for mut settings in broken {
            assert!(carrier(&settings).is_err(), "{settings:?}");
            settings.push(("RESEND_API_KEY", "a key"));
            assert_eq!(carrier(&settings).unwrap(), "resend", "{settings:?}");
        }
    }

    #[test]
    fn the_in_app_code_lasts_ten_minutes_unless_set_from_one_to_thirty() {
        assert_eq!(app_sign_in_minutes(None).unwrap(), 10);
        assert_eq!(app_sign_in_minutes(Some("1")).unwrap(), 1);
        assert_eq!(app_sign_in_minutes(Some("30")).unwrap(), 30);
        for bad in ["0", "31", "-5", "ten", "2.5"] {
            assert!(app_sign_in_minutes(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_test_sender_is_one_plain_address_and_never_the_birs() {
        assert_eq!(tin_test_sender(None).unwrap(), None);
        let address = "ana.b+buwiz@mail.example.test";
        assert_eq!(tin_test_sender(Some(address.into())).unwrap().as_deref(), Some(address));
        for bad in
            ["ana", "Ana <ana@example.test>", "ana@example.test,ben@example.test", "ebirforms-noreply@bir.gov.ph"]
        {
            let error = tin_test_sender(Some(bad.into())).unwrap_err().to_string();
            assert!(error.starts_with("TIN_TEST_SENDER") && !error.contains(bad), "{error}");
        }
    }

    #[test]
    fn a_new_in_app_code_waits_a_minute_unless_set_from_thirty_seconds_to_a_codes_life() {
        for minutes in [1, 10] {
            assert_eq!(app_sign_in_resend_seconds(None, minutes).unwrap(), 60);
        }
        assert_eq!(app_sign_in_resend_seconds(Some("30"), 1).unwrap(), 30);
        assert_eq!(app_sign_in_resend_seconds(Some("600"), 10).unwrap(), 600);
        for bad in ["29", "601", "-60", "a minute", "60.5", ""] {
            assert!(app_sign_in_resend_seconds(Some(bad), 10).is_err(), "{bad}");
        }
        assert!(app_sign_in_resend_seconds(Some("61"), 1).is_err());
    }

    #[cfg(feature = "bir")]
    #[test]
    fn lab_servers_parse_with_a_colon_in_the_password() {
        let lab = lab_server("lab:pa:ss@127.0.0.1:2222").unwrap();
        assert_eq!((lab.username.as_str(), lab.password.as_str()), ("lab", "pa:ss"));
        assert_eq!((lab.host.as_str(), lab.port), ("127.0.0.1", 2222));
        assert!(lab_server("127.0.0.1:22").is_err());
    }

    #[test]
    fn admin_emails_split_on_commas_and_name_what_is_not_an_address() {
        let (list, bad) = parse_admin_emails(" Root@Example.test ,ops@example.test,, ");
        assert_eq!((list, bad), (vec!["root@example.test".to_owned(), "ops@example.test".to_owned()], Vec::new()));
        for raw in ["a@example.test; b@example.test", "a@example.test b@example.test", "\"a@example.test\"", "admin"] {
            let (list, bad) = parse_admin_emails(raw);
            assert_eq!(bad, list, "{raw}");
            assert_eq!(bad.len(), 1, "{raw}");
        }
    }

    #[test]
    fn sign_in_limits_are_todays_unless_set_to_a_whole_number_in_range() {
        let from = |pairs: &[(&str, &str)]| {
            let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            sign_in_limits(move |name| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()))
        };
        assert_eq!(from(&[]).unwrap(), SignInLimits::default());
        assert_eq!(
            from(&[]).unwrap(),
            SignInLimits {
                starts_per_network: 200,
                verifies_per_network: 300,
                starts_past_full: 20_000,
                verifies_past_full: 30_000,
                refusals_alert_at: 100,
                token_failures_per_network: 300,
                token_failures_past_full: 30_000,
                app_codes_per_hour: 20,
                app_codes_per_day: 50,
                app_unused_codes_per_hour: 10,
                app_unused_codes_per_day: 30,
                app_unused_codes_per_network: 10,
            }
        );
        let set = from(&[
            ("APP_SIGN_IN_STARTS_PER_NETWORK", "1000"),
            ("SIGN_IN_VERIFIES_PER_NETWORK", "1500"),
            ("APP_SIGN_IN_STARTS_PAST_FULL", "0"),
            ("SIGN_IN_VERIFIES_PAST_FULL", "10000000"),
            ("SIGN_IN_REFUSALS_ALERT_AT", "1"),
            ("TOKEN_FAILURES_PER_NETWORK", "5000"),
            ("TOKEN_FAILURES_PAST_FULL", "0"),
            ("APP_SIGN_IN_CODES_PER_HOUR", "200"),
            ("APP_SIGN_IN_CODES_PER_DAY", "800"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_HOUR", "100"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_DAY", "300"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_NETWORK", "20"),
        ])
        .unwrap();
        assert_eq!(
            set,
            SignInLimits {
                starts_per_network: 1000,
                verifies_per_network: 1500,
                starts_past_full: 0,
                verifies_past_full: 10_000_000,
                refusals_alert_at: 1,
                token_failures_per_network: 5000,
                token_failures_past_full: 0,
                app_codes_per_hour: 200,
                app_codes_per_day: 800,
                app_unused_codes_per_hour: 100,
                app_unused_codes_per_day: 300,
                app_unused_codes_per_network: 20,
            }
        );
        for (name, bad) in [
            ("APP_SIGN_IN_STARTS_PER_NETWORK", "0"),
            ("APP_SIGN_IN_STARTS_PER_NETWORK", "1000001"),
            ("SIGN_IN_VERIFIES_PER_NETWORK", "-1"),
            ("SIGN_IN_VERIFIES_PER_NETWORK", "2.5"),
            ("APP_SIGN_IN_STARTS_PAST_FULL", "20,000"),
            ("SIGN_IN_VERIFIES_PAST_FULL", "10000001"),
            ("SIGN_IN_REFUSALS_ALERT_AT", "0"),
            ("SIGN_IN_REFUSALS_ALERT_AT", "many"),
            ("TOKEN_FAILURES_PER_NETWORK", "0"),
            ("TOKEN_FAILURES_PER_NETWORK", " 300"),
            ("TOKEN_FAILURES_PAST_FULL", "10000001"),
            ("APP_SIGN_IN_CODES_PER_HOUR", "0"),
            ("APP_SIGN_IN_CODES_PER_DAY", "1000001"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_HOUR", "0"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_DAY", "none"),
            ("APP_SIGN_IN_UNUSED_CODES_PER_NETWORK", "0"),
        ] {
            let error = from(&[(name, bad)]).unwrap_err().to_string();
            assert!(error.starts_with(name) && error.contains(bad), "{name}={bad}: {error}");
        }
    }

    #[test]
    fn store_links_are_todays_state_unless_configured() {
        let from = |pairs: &[(&str, &str)]| {
            let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            store_links(move |name| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()))
        };
        let today = from(&[]).unwrap();
        assert!(today.app_store.live);
        assert!(!today.mac_app_store.live);
        assert!(today.microsoft_store.live);
        assert!(!today.google_play.live);
        assert_eq!(today.app_store.url, "https://apps.apple.com/ph/app/ebirforms/id6767850225");
        assert_eq!(today.google_play.url, "https://play.google.com/store/apps/details?id=com.buwiz.forms");

        let set = from(&[
            ("GOOGLE_PLAY_LIVE", "true"),
            ("MAC_APP_STORE_LIVE", "true"),
            ("MICROSOFT_STORE_LIVE", "false"),
            ("APP_STORE_URL", "https://apps.apple.com/us/app/example/id1"),
        ])
        .unwrap();
        assert!(set.google_play.live && set.mac_app_store.live && !set.microsoft_store.live);
        assert_eq!(set.app_store.url, "https://apps.apple.com/us/app/example/id1");
        // The stored redirect target is the serialized URL, never the raw
        // operator input with its tabs or a missing `//`.
        let resolved = from(&[("APP_STORE_URL", "https:apps.apple.com/ph/app/ebirforms/id6767850225	")]).unwrap();
        assert_eq!(resolved.app_store.url, "https://apps.apple.com/ph/app/ebirforms/id6767850225");
        for (name, value) in [
            ("GOOGLE_PLAY_LIVE", "yes"),
            ("APP_STORE_URL", "not a url"),
            ("MICROSOFT_STORE_URL", "ftp://example.test/app"),
            ("MICROSOFT_STORE_URL", "http://apps.microsoft.com/detail/9N1V7GD74NBG"),
            ("MICROSOFT_STORE_URL", "https://example.test/detail/9N1V7GD74NBG"),
            ("APP_STORE_URL", "https://play.google.com/store/apps/details?id=dev.goldcoders.bir"),
            ("GOOGLE_PLAY_URL", "https://apps.apple.com/ph/app/ebirforms/id6767850225"),
        ] {
            let error = from(&[(name, value)]).unwrap_err().to_string();
            assert!(error.starts_with(name), "{name}: {error}");
        }
    }

    #[test]
    fn an_https_origin_needs_secure_cookies() {
        assert!(secure_cookies("https://account.buwiz.com", None).unwrap());
        assert!(secure_cookies("https://account.buwiz.com", Some("true")).unwrap());
        for off in ["false", "", "1", "TRUE"] {
            assert!(secure_cookies("https://account.buwiz.com", Some(off)).is_err(), "{off}");
        }
        assert!(!secure_cookies("http://localhost:3008", None).unwrap());
        assert!(!secure_cookies("http://localhost:3008", Some("false")).unwrap());
        assert!(secure_cookies("http://localhost:3008", Some("true")).unwrap());
    }

    #[test]
    fn year_facts_are_off_until_set() {
        assert_eq!(year_facts(None).unwrap(), YearFacts::Off);
        assert_eq!(year_facts(Some("test")).unwrap(), YearFacts::Test);
        assert_eq!(year_facts(Some("on")).unwrap(), YearFacts::On);
        assert!(year_facts(Some("yes")).is_err());
    }

    #[test]
    fn the_daily_mail_is_off_until_set() {
        assert_eq!(hand_over(None).unwrap(), HandOver::Off);
        assert_eq!(hand_over(Some("test")).unwrap(), HandOver::Test);
        assert_eq!(hand_over(Some("on")).unwrap(), HandOver::On);
        assert!(hand_over(Some("yes")).is_err());
        assert_eq!(changes_mail(None).unwrap(), ChangesMail::Off);
        assert_eq!(changes_mail(Some("test")).unwrap(), ChangesMail::Test);
        assert_eq!(changes_mail(Some("on")).unwrap(), ChangesMail::On);
        assert!(changes_mail(Some("yes")).is_err());
    }

    #[test]
    fn clients_need_sharing_by_form() {
        assert_eq!(managed_tins(None, SharingForms::Off).unwrap(), ManagedTins::Off);
        assert_eq!(managed_tins(Some("test"), SharingForms::Test).unwrap(), ManagedTins::Test);
        assert_eq!(managed_tins(Some("on"), SharingForms::On).unwrap(), ManagedTins::On);
        for (raw, sharing) in [("test", SharingForms::Off), ("on", SharingForms::Test), ("yes", SharingForms::On)] {
            assert!(managed_tins(Some(raw), sharing).is_err(), "{raw}");
        }
    }

    #[test]
    fn origins_drop_the_trailing_slash_and_refuse_paths() {
        assert_eq!(origin("https://account.buwiz.com/").unwrap(), "https://account.buwiz.com");
        assert_eq!(origin("http://localhost:3008").unwrap(), "http://localhost:3008");
        assert!(origin("https://account.buwiz.com/login").is_err());
        assert!(origin("account.buwiz.com").is_err());
    }
}
