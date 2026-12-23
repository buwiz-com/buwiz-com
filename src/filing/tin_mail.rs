//! `TIN_MAIL` (D47): who the TIN's Buwiz address and the letters at it
//! show for. One setting on the config, read where the address is shown,
//! where the feed lists and where a copy is sent; the boxes themselves read
//! it in [`crate::filing::mail_box`]. Receiving never depends on it.

use sqlx::PgExecutor;
use uuid::Uuid;

use crate::account::oauth::{AppVersion, Bearer};
use crate::account::roles;
use crate::base::config::{Config, TinMail};
use crate::base::state::AppState;
use crate::filing::gate;

/// The first Buwiz Forms app that is given the address (D57). One from
/// before it would put the address into a return and has no place to show
/// the letter that comes back.
const ADDRESS_FROM: AppVersion = (1, 0, 3);

/// Whether the account may see the address and the BIR's letters now
/// (D47): every account when the setting is `on`, the staff — a stored role
/// or `ADMIN_EMAILS`, as [`roles`] decides — when `staff`, and none when
/// `off` or `test`. Never a practice account: it reads test letters alone,
/// so it is not given an address whose letters it could not open.
pub async fn visible(db: impl PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    let who = match config.tin_mail {
        TinMail::Off | TinMail::Test => return Ok(false),
        TinMail::Staff => roles::is_staff_sql("a", "$2"),
        TinMail::On => "$2::text[] IS NOT NULL".to_owned(),
    };
    let visible: Option<bool> =
        sqlx::query_scalar(&format!("SELECT ({who}) AND NOT ({}) FROM accounts a WHERE a.id = $1", gate::PRACTICE_SQL))
            .bind(account_id)
            .bind(&config.admin_emails)
            .fetch_optional(db)
            .await?;
    Ok(visible.unwrap_or(false))
}

/// Whether the app behind `bearer` is given the address: its account may
/// see it, and the app has Mail ([`ADDRESS_FROM`]). For any other app the
/// answer is the one it always had.
pub async fn address_visible(state: &AppState, bearer: &Bearer) -> sqlx::Result<bool> {
    let has_mail = bearer.app_version.is_some_and(|version| version >= ADDRESS_FROM);
    Ok(has_mail && visible(&state.db, &state.config, bearer.account.id).await?)
}
