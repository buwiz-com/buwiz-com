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

/// The name as it is kept: single spaces, letters, digits and the marks that
/// firms' names have. No quotation mark, which would end the site's own around
/// it, nothing unseen, no address of the web or of mail, and not our name.
fn kept(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    // Letters by their kind that show nothing.
    let unseen = |ch| matches!(ch, '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{3164}' | '\u{ffa0}');
    let plain = name.chars().all(|ch| (ch.is_alphanumeric() && !unseen(ch)) || " &.,'\u{2019}-()/+#".contains(ch));
    // "label.tld"; initials such as "J.P." are one letter each.
    let address = name.split([' ', '/', ',', '(', ')']).any(|word| {
        word.to_lowercase().starts_with("www.")
            || word.trim_end_matches('.').rsplit_once('.').is_some_and(|(before, last)| {
                !before.is_empty() && last.chars().count() >= 2 && last.chars().all(char::is_alphabetic)
            })
    });
    let ours = name.to_lowercase().contains("buwiz");
    let named = name.chars().any(char::is_alphanumeric);
    (plain && named && !address && !ours && (MIN_CHARS..=MAX_CHARS).contains(&name.chars().count())).then_some(name)
}

/// `PUT /api/account/firm-name`: sets the account's own, or takes it away with
/// null.
pub async fn put(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Json<Value>, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let asked: Name = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send name, a text or null."))?;
    // Taking it away always works.
    if asked.name.is_some() {
        access::check_offered(&state, bearer.account.id).await?;
        access::check_words(&state)?;
    }
    let name = match asked.name.as_deref() {
        None => None,
        Some(name) => Some(kept(name).ok_or_else(|| {
            ApiError::bad_request(
                "bad_name",
                "Use a name of 2 to 80 letters, digits and simple marks, without an address in it.",
            )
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
        for good in ["Peña Accounting", "J.P. Cruz, CPA", "Reyes' Books (Cebu) #2", "Cruz & Co."] {
            assert_eq!(kept(good).as_deref(), Some(good));
        }
        for bad in [
            "",
            "A",
            " - . ",
            "ana@example.test",
            "see https://example.test",
            "Cruz\u{202e}sAPC",
            "a\u{200b}b",
            "a\u{7}b",
            "Cruz\". Checked. \"CPAs",
            "Cruz \u{201d}CPAs",
            "\u{3164}\u{3164}",
            "Cruz\u{e0041}",
            "Cruz\u{fe0f}",
            "Verify at example.com/tin",
            "www.example",
            "Example.PH",
            "Buwiz Support",
        ] {
            assert_eq!(kept(bad), None, "{bad:?}");
        }
        assert!(kept(&"ñ".repeat(80)).is_some());
        assert_eq!(kept(&"ñ".repeat(81)), None);
    }
}
