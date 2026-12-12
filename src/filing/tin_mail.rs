//! `TIN_MAIL` (D47): who the TIN's Buwiz address and the confirmations
//! feed show for. One setting on the config, read where the address is
//! shown, where the feed lists and where a copy is sent. Receiving never
//! depends on it.

use sqlx::PgPool;
use uuid::Uuid;

use crate::base::config::{Config, TinMail};

/// Whether the account may see the address and its confirmations now
/// (D47): every account when the setting is `on`, none when `off`, and
/// the staff — a stored role or `ADMIN_EMAILS`, as [`crate::account::roles`]
/// decides — when `staff`.
pub async fn visible(db: &PgPool, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    match config.tin_mail {
        TinMail::On => Ok(true),
        TinMail::Off => Ok(false),
        TinMail::Staff => {
            let staff: Option<bool> = sqlx::query_scalar(&format!(
                "SELECT {} FROM accounts a WHERE a.id = $1",
                crate::account::roles::is_staff_sql("a", "$2")
            ))
            .bind(account_id)
            .bind(&config.admin_emails)
            .fetch_optional(db)
            .await?;
            Ok(staff.unwrap_or(false))
        }
    }
}

/// [`visible`] in a transaction, for the copy's queueing and sends.
pub async fn visible_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    config: &Config,
    account_id: Uuid,
) -> sqlx::Result<bool> {
    match config.tin_mail {
        TinMail::On => Ok(true),
        TinMail::Off => Ok(false),
        TinMail::Staff => {
            let staff: Option<bool> = sqlx::query_scalar(&format!(
                "SELECT {} FROM accounts a WHERE a.id = $1",
                crate::account::roles::is_staff_sql("a", "$2")
            ))
            .bind(account_id)
            .bind(&config.admin_emails)
            .fetch_optional(&mut **tx)
            .await?;
            Ok(staff.unwrap_or(false))
        }
    }
}
