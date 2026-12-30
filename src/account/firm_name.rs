//! The name an account shows to the owners of TINs it asked for or that are
//! shared with it (relay-protocol.md, section 10). It is the person's own word,
//! so an owner never reads it without the email beside it.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::account::access;
use crate::account::oauth::Bearer;
use crate::base::error::ApiError;
use crate::base::state::AppState;

const MIN_CHARS: usize = 2;
const MAX_CHARS: usize = 80;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    #[serde(deserialize_with = "Option::deserialize")]
    name: Option<String>,
}

/// The name as it is kept: single spaces, and nothing that could pass for an
/// address or changes how the text around it reads.
fn kept(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let reads_plain = name.chars().all(|ch| {
        !ch.is_control()
            && !matches!(ch, '@' | '<' | '>' | '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    });
    let named = name.chars().any(char::is_alphanumeric) && !name.contains("://");
    (reads_plain && named && (MIN_CHARS..=MAX_CHARS).contains(&name.chars().count())).then_some(name)
}

/// `PUT /api/account/firm-name`: sets the account's own, or takes it away with
/// null.
pub async fn put(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Json<Value>, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    access::check_offered(&state, bearer.account.id).await?;
    let asked: Name = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send name, a text or null."))?;
    let name = match asked.name.as_deref() {
        None => None,
        Some(name) => Some(kept(name).ok_or_else(|| {
            ApiError::bad_request("bad_name", "Use a name of 2 to 80 characters, without an address in it.")
        })?),
    };
    sqlx::query("UPDATE accounts SET firm_name = $2 WHERE id = $1")
        .bind(bearer.account.id)
        .bind(&name)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({ "firm_name": name })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_reads_plain() {
        assert_eq!(kept("  Cruz  &  Reyes\tCPAs "), Some("Cruz & Reyes CPAs".to_owned()));
        assert_eq!(kept("Peña Accounting"), Some("Peña Accounting".to_owned()));
        for bad in [
            "",
            "A",
            " - . ",
            "ana@example.test",
            "see https://example.test",
            "Cruz\u{202e}sAPC",
            "a\u{200b}b",
            "a\u{7}b",
        ] {
            assert_eq!(kept(bad), None, "{bad:?}");
        }
        assert!(kept(&"ñ".repeat(80)).is_some());
        assert_eq!(kept(&"ñ".repeat(81)), None);
    }
}
