//! What My TINs shows an owner of its tax profiles: what others suggest, and
//! what accounts with a managed share changed (relay-protocol.md, section 10).

use serde_json::Value;
use uuid::Uuid;

use crate::account::sharing::OwnRow;
use crate::account::tin::Tin;
use crate::account::{access, managed, suggestions};
use crate::base::error::ApiError;
use crate::base::state::AppState;

/// One suggestion that waits, or one change that is not read yet.
#[derive(Clone)]
pub struct Line {
    pub id: Uuid,
    pub claim_id: Uuid,
    pub tin: String,
    /// The other account's email, none once it is gone, and the name it gave
    /// itself.
    pub by: Option<String>,
    pub by_name: Option<String>,
    pub what: String,
    pub note: Option<String>,
    /// What to know before the answer.
    pub hint: Option<String>,
    /// Whether it can be approved here.
    pub approves: bool,
}

#[derive(Default)]
pub struct News {
    pub suggested: Vec<Line>,
    pub changed: Vec<Line>,
}

pub async fn of(state: &AppState, account_id: Uuid) -> Result<News, ApiError> {
    let mut news = News::default();
    if !access::offered(state, account_id).await? {
        return Ok(news);
    }
    let (db, key) = (&state.db, &state.config.document_key);
    let rows: Vec<OwnRow> = sqlx::query_as(
        "SELECT id, tin_root, branch_code, kind, registered_name, trade_name, status, paused_at IS NOT NULL AS paused
         FROM tin_claims WHERE account_id = $1 AND status = 'approved' ORDER BY created_at, id",
    )
    .bind(account_id)
    .fetch_all(db)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let open = suggestions::open_on(db, account_id, &ids).await?;
    let unread = managed::unread(db, account_id, &ids).await?;
    for row in &rows {
        if open.iter().any(|(id, _)| *id == row.id) {
            let listed = suggestions::open_for_owner(&mut *db.acquire().await?, key, row.id).await?;
            news.suggested.extend(listed.iter().map(|item| suggested(row, item)));
        }
        if unread.iter().any(|(id, _)| *id == row.id) {
            let (told, _) = managed::told(db, key, account_id, (&row.tin_root, &row.branch_code), None, true).await?;
            news.changed.extend(told.iter().map(|item| changed(row, item)));
        }
    }
    Ok(news)
}

fn line(row: &OwnRow, item: &Value, what: String) -> Line {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    Line {
        id: item["id"].as_str().and_then(|id| id.parse().ok()).unwrap_or_default(),
        claim_id: row.id,
        tin: Tin::parse_any(&row.tin_root, &row.branch_code).map(|tin| tin.masked()).unwrap_or_default(),
        by: text(&item["by"]["email"]),
        by_name: text(&item["by"]["name"]),
        what,
        note: text(&item["note"]),
        hint: None,
        approves: false,
    }
}

fn suggested(row: &OwnRow, item: &Value) -> Line {
    let what = match item["form"].as_str() {
        Some(form) if item["on"] == true => format!("Add {form} to the forms of {}", item["year"]),
        Some(form) => format!("Remove {form} from the forms of {}", item["year"]),
        None if item["field"] == "cor" => format!("A certificate of registration for {}", item["year"]),
        None => from_to(item, &item["now"], &item["value"]),
    };
    let mut line = line(row, item, what);
    if item["state"] == "stale" {
        line.hint = Some("Your tax profile changed since. It can only be declined.".to_owned());
    } else if item["field"] == "cor" {
        line.hint = Some("Open the Buwiz app to see the paper and approve it.".to_owned());
    } else {
        line.approves = true;
        if let Some(clears) = item["also_clears"].as_array() {
            let clears: Vec<_> = clears.iter().filter_map(Value::as_str).map(label).collect();
            line.hint = Some(format!("Approving it also clears: {}.", clears.join(", ")));
        }
    }
    line
}

fn changed(row: &OwnRow, item: &Value) -> Line {
    let year = &item["year"];
    let what = match item["form"].as_str() {
        Some(form) if item["now"] == true => format!("Added {form} to the forms of {year}"),
        Some(form) => format!("Removed {form} from the forms of {year}"),
        None if item["field"] == "cor" => format!("Another certificate of registration for {year}"),
        None if !year.is_null() && item["now"] == true => format!("Listed {year} without a form"),
        None if !year.is_null() => format!("Took back that {year} has no form"),
        None => from_to(item, &item["was"], &item["now"]),
    };
    line(row, item, what)
}

fn from_to(item: &Value, was: &Value, now: &Value) -> String {
    let field = label(item["field"].as_str().unwrap_or_default());
    match (said(was), said(now)) {
        (None, Some(now)) => format!("{field}: {now}"),
        (Some(was), Some(now)) => format!("{field}: from {was} to {now}"),
        (Some(was), None) => format!("{field}: cleared, it was {was}"),
        (None, None) => field.to_owned(),
    }
}

/// A value as a person reads it, none for an empty one.
fn said(value: &Value) -> Option<String> {
    match value {
        Value::Bool(true) => Some("yes".to_owned()),
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn label(field: &str) -> &str {
    match field {
        "taxpayer_type" => "Taxpayer type",
        "registered_name" => "Registered name",
        "trade_name" => "Trade name",
        "registered_address" => "Registered address",
        "zip_code" => "ZIP code",
        "rdo_code" => "RDO",
        "phone" => "Phone",
        "email" => "Email",
        "line_of_business" => "Line of business",
        "birth_date" => "Birth date",
        "first_name" => "First name",
        "middle_name" => "Middle name",
        "no_middle_name" => "No middle name",
        "last_name" => "Last name",
        "name_suffix" => "Suffix",
        "gender" => "Gender",
        other => other,
    }
}
