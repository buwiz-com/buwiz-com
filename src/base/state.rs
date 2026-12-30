//! Shared, long-lived values: settings, database pool, mailer.

use std::ops::Deref;
use std::sync::Arc;

use ed25519_dalek::SigningKey;
use sqlx::PgPool;

use crate::account::claims::ProfileLimits;
use crate::account::guard::SignInGuard;
use crate::account::mail::Mailer;
use crate::account::pin_reset::PinResetLimits;
use crate::account::sharing::RequestLimits;
use crate::account::tin_claims_api::ClaimLimits;
use crate::account::verify::Verification;
use crate::base::config::Config;
use crate::base::storage::DocumentStore;
use crate::filing::bir_mail;
use crate::filing::link::SenderLink;
use crate::ocr::Reader;
use crate::sites::downloads::{self, Downloads};
use crate::sites::github::Stars;
use crate::uptime::Uptime;

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

/// The Gatekeeper's state. It holds no BIR secret and no HPKE private key:
/// sends go to the Sender through [`SenderLink`].
pub struct Inner {
    pub config: Config,
    pub db: PgPool,
    pub mailer: Mailer,
    /// What a request for a sign-in code passes before one is mailed.
    pub sign_in_guard: SignInGuard,
    /// Places for the database work of the apps' `/auth/email/start` and
    /// `/resend` ([`crate::account::app_sign_in::DATABASE_SLOTS`] of them,
    /// below the pool's 10): a flood of them waits here, holding no
    /// connection, and the rest of the site keeps the pool.
    pub app_sign_in_slots: tokio::sync::Semaphore,
    /// Places for the database work of `/auth/email/verify`, the apps' and
    /// the web form's ([`crate::account::app_sign_in::VERIFY_SLOTS`]): their
    /// own, so a flood of guesses never takes start's.
    pub verify_slots: tokio::sync::Semaphore,
    /// Places for the database work of an `authorization_code` exchange on
    /// `/oauth/token` ([`crate::account::agents::TOKEN_SLOTS`]): their own,
    /// so a flood of made-up codes never takes start's or verify's.
    pub token_slots: tokio::sync::Semaphore,
    /// The limits on `GET` and `POST /api/tax-profiles`, per sign-in.
    pub profile_limits: ProfileLimits,
    /// The limits on the app's per-TIN writes under `/api/tax-profiles`, per sign-in.
    pub claim_limits: ClaimLimits,
    /// The limits on `POST /api/pin-reset/start` and `/verify` kept in
    /// memory, per device and per account.
    pub pin_reset_limits: PinResetLimits,
    /// The limits on `POST …/access-request` and `POST …/invites`, per
    /// sign-in.
    pub request_limits: RequestLimits,
    pub documents: DocumentStore,
    /// Where certificates of registration are kept ([`crate::account::cor`]),
    /// a store of their own; none where they are not kept.
    pub cor: Option<DocumentStore>,
    /// Signs tickets.
    pub ticket_key: SigningKey,
    pub sender: SenderLink,
    /// Reads claim documents on this server, one at a time.
    pub ocr: Reader,
    /// `AUTO_VERIFY`: whether a clear TIN ID photo activates its TIN
    /// automatically ([`crate::account::verify`]). Off unless `on`.
    pub verification: Verification,
    /// The released version of the app (eBIRForms), if any.
    pub downloads: Downloads,
    /// The released version of Buwiz Bot, if any, for buwiz.com's download
    /// button.
    pub bot_downloads: Downloads,
    /// Buwiz Bot's GitHub stars, for buwiz.com's GitHub links.
    pub stars: Stars,
    /// BIR uptime (`BIR_UPTIME`, [`crate::uptime`]): day keys, rate
    /// limiters, the record's settings.
    pub uptime: Arc<Uptime>,
    /// The BIR-confirmation push's DKIM checker (`TIN_PUSH_SECRET`,
    /// [`crate::filing::bir_mail`]). `None` while the secret is unset: the
    /// push stays dark.
    pub bir_mail: Option<Arc<bir_mail::Checker>>,
    /// Set when the server is told to stop: a request that would start a
    /// send is refused from then on ([`crate::account::web`]).
    pub stopping: Stopping,
}

/// Whether the server is stopping (SIGTERM came): from then on a request
/// that would start a send is answered `503` before anything starts, while
/// those already under way finish and their records are written.
#[derive(Default)]
pub struct Stopping(std::sync::atomic::AtomicBool);

impl Stopping {
    pub fn begin(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_on(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl AppState {
    pub fn new(
        config: Config,
        db: PgPool,
        documents: DocumentStore,
        ticket_key: SigningKey,
        sender: SenderLink,
    ) -> Self {
        let mailer = Mailer::new(config.mail.clone(), &config.account_origin);
        let account_host = crate::account::guard::account_host(&config.account_origin);
        let sign_in_guard = SignInGuard::with_limits(config.turnstile.clone(), &account_host, config.sign_in_limits);
        let downloads = Downloads::new(&config.downloads_url, downloads::APP, true);
        let bot_downloads = Downloads::new(&config.downloads_url, downloads::BOT_APP, false);
        let stars = Stars::new(&config.github_api_url);
        let uptime = Arc::new(Uptime::from_env(config.account_origin.starts_with("https://")));
        Self(Arc::new(Inner {
            config,
            db,
            mailer,
            sign_in_guard,
            app_sign_in_slots: tokio::sync::Semaphore::new(crate::account::app_sign_in::DATABASE_SLOTS),
            verify_slots: tokio::sync::Semaphore::new(crate::account::app_sign_in::VERIFY_SLOTS),
            token_slots: tokio::sync::Semaphore::new(crate::account::agents::TOKEN_SLOTS),
            profile_limits: ProfileLimits::default(),
            claim_limits: ClaimLimits::default(),
            pin_reset_limits: PinResetLimits::default(),
            request_limits: RequestLimits::default(),
            documents,
            cor: None,
            ticket_key,
            sender,
            ocr: Reader::from_env(),
            verification: Verification::from_env(),
            downloads,
            bot_downloads,
            stars,
            uptime,
            bir_mail: None,
            stopping: Stopping::default(),
        }))
    }
}

impl AppState {
    /// The same state with automatic activation set to `verification`, for
    /// tests. Only before the state is shared (cloned).
    pub fn with_verification(mut self, verification: Verification) -> Self {
        Arc::get_mut(&mut self.0).expect("set before the state is shared").verification = verification;
        self
    }

    /// The same state with `mailer` (a [`Mailer::recording`]), for tests.
    /// Only before the state is shared (cloned).
    pub fn with_mailer(mut self, mailer: Mailer) -> Self {
        Arc::get_mut(&mut self.0).expect("set before the state is shared").mailer = mailer;
        self
    }

    /// The same state with the store for certificates of registration set.
    /// Only before the state is shared (cloned).
    pub fn with_cor(mut self, store: Option<DocumentStore>) -> Self {
        Arc::get_mut(&mut self.0).expect("set before the state is shared").cor = store;
        self
    }

    /// The same state with BIR uptime set to `uptime`, for tests. Only
    /// before the state is shared (cloned).
    pub fn with_uptime(mut self, uptime: Uptime) -> Self {
        Arc::get_mut(&mut self.0).expect("set before the state is shared").uptime = Arc::new(uptime);
        self
    }

    /// The same state with the push's DKIM checker set. At start-up when
    /// `TIN_PUSH_SECRET` is set; never with a system-DNS checker in tests.
    /// Only before the state is shared (cloned).
    pub fn with_bir_mail(mut self, checker: bir_mail::Checker) -> Self {
        Arc::get_mut(&mut self.0).expect("set before the state is shared").bir_mail = Some(Arc::new(checker));
        self
    }
}

impl Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}
