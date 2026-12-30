//! Whether an account's returns are kept online by a cover, and since when
//! (relay-protocol.md, section 5.6). Every account has one from its sign-up,
//! or from the day returns online began for one that was there before.
//!
//! `COVERS_END` says whether a cover's end counts. While it is off no cover
//! ends, whatever is stored.

use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::base::config::{Config, ReturnsOnline};

/// The condition on an account, an SQL text for its id, that it is covered
/// now. One whose start is not recorded yet is.
pub fn covered_sql(config: &Config, account: &str) -> String {
    if !config.covers_end {
        return "true".to_owned();
    }
    format!(
        "(NOT EXISTS (SELECT 1 FROM covers v WHERE v.account_id = {account})
          OR EXISTS (SELECT 1 FROM covers v WHERE v.account_id = {account} AND v.started_at <= now()
                       AND (v.ends_at IS NULL OR v.ends_at > now())))"
    )
}

pub async fn covered(db: impl PgExecutor<'_>, config: &Config, account_id: Uuid) -> sqlx::Result<bool> {
    if !config.covers_end {
        return Ok(true);
    }
    sqlx::query_scalar(&format!("SELECT {}", covered_sql(config, "$1::uuid"))).bind(account_id).fetch_one(db).await
}

/// The hourly upkeep, which also runs at the start: records when each account's
/// cover began, once returns are kept online for everybody. That is the day of
/// the first record for the accounts there are, and the sign-up for later ones.
pub async fn upkeep(db: &PgPool, config: &Config) -> sqlx::Result<()> {
    if config.returns_online != ReturnsOnline::On {
        return Ok(());
    }
    let begun = sqlx::query(
        "INSERT INTO covers (account_id, why, started_at)
         SELECT a.id, 'start', greatest(a.created_at, (SELECT coalesce(min(started_at), now()) FROM covers))
         FROM accounts a WHERE NOT EXISTS (SELECT 1 FROM covers v WHERE v.account_id = a.id AND v.why = 'start')
         ON CONFLICT DO NOTHING",
    )
    .execute(db)
    .await?
    .rows_affected();
    if begun > 0 {
        tracing::info!(begun, "covers of accounts began");
    }
    Ok(())
}
