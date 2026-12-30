//! What My TINs shows an owner of its tax profiles: what others suggest, and
//! what accounts with a managed share changed (relay-protocol.md, section 10).

use serde_json::Value;
use uuid::Uuid;

use crate::account::profile_details::{BRANCH_BLANK_FIELDS, HEAD_OFFICE};
use crate::account::sharing::OwnRow;
use crate::account::tin::Tin;
use crate::account::{access, managed, suggestions};
use crate::base::error::ApiError;
use crate::base::state::AppState;

/// The changes on one page, whose form names each.
const MAX_CHANGES: usize = 200;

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
    // A TIN whose news can't be read is left out: the page has what ends an
    // access, so it must always show.
    for row in &rows {
        if open.iter().any(|(id, _)| *id == row.id) {
            match suggestions::open_for_owner(&mut *db.acquire().await?, key, row.id).await {
                Ok(listed) => news.suggested.extend(listed.iter().map(|item| suggested(row, item))),
                Err(error) => tracing::error!(claim = %row.id, error = ?error, "suggestions left out of My TINs"),
            }
        }
        if unread.iter().any(|(id, _)| *id == row.id) {
            match managed::told(db, key, account_id, (&row.tin_root, &row.branch_code), None, true).await {
                Ok((told, _)) => news.changed.extend(told.iter().map(|item| changed(row, item))),
                Err(error) => tracing::error!(claim = %row.id, error = ?error, "changes left out of My TINs"),
            }
        }
    }
    // The others show once these are marked as read.
    news.changed.truncate(MAX_CHANGES);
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
        None => from_to(row, item, &item["now"], &item["value"]),
    };
    let is_fact = item["fact"].is_string();
    let mut line = line(row, item, what);
    if item["state"] == "stale" {
        line.hint = Some("Your tax profile changed since. It can only be declined.".to_owned());
    } else if item["field"] == "cor" {
        line.hint = Some("Open the Buwiz app to see the paper and approve it.".to_owned());
    } else if is_fact {
        line.hint =
            Some("Open the Buwiz app to approve it: a return you filed can have settled this already.".to_owned());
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
        None if item["fact"].is_string() => from_to(row, item, &item["was"], &item["now"]),
        None if !year.is_null() && item["now"] == true => format!("Listed {year} without a form"),
        None if !year.is_null() => format!("Took back that {year} has no form"),
        None => from_to(row, item, &item["was"], &item["now"]),
    };
    line(row, item, what)
}

fn from_to(row: &OwnRow, item: &Value, was: &Value, now: &Value) -> String {
    let fact = item["fact"].as_str();
    let field = fact.or(item["field"].as_str()).unwrap_or_default();
    let of_branch = row.branch_code != HEAD_OFFICE && BRANCH_BLANK_FIELDS.contains(&field);
    let said = |value: &Value| said(value, of_branch);
    let field = match fact {
        Some(_) => format!("{} for {}", label(field), item["year"]),
        None => label(field).to_owned(),
    };
    match (said(was), said(now)) {
        (None, Some(now)) => format!("{field}: {now}"),
        (Some(was), Some(now)) => format!("{field}: from {was} to {now}"),
        (Some(was), None) => format!("{field}: cleared, it was {was}"),
        (None, None) => field,
    }
}

/// A value as a person reads it, none for an empty one. A branch says of some
/// details that it has none, which is not the same as taking the head
/// office's.
fn said(value: &Value, of_branch: bool) -> Option<String> {
    match value {
        Value::Bool(true) => Some("yes".to_owned()),
        Value::Bool(false) => Some("no".to_owned()),
        Value::Array(list) => Some(list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
        Value::String(text) if !text.is_empty() => Some(choice(text).to_owned()),
        Value::String(_) if of_branch => Some("blank for this branch".to_owned()),
        Value::Null if of_branch => Some("the head office's".to_owned()),
        _ => None,
    }
}

/// A choice of a fact in words; any other text as it is.
fn choice(value: &str) -> &str {
    match value {
        "purely_compensation" => "employee only",
        "self_employed" => "self-employed",
        "mixed_income" => "mixed income",
        "cooperative_exempt" => "cooperative, exempt",
        "cooperative_taxable" => "cooperative, taxable",
        "cooperative_mixed" => "cooperative, mixed",
        "estate_or_trust" => "estate or trust",
        "eight_percent" => "8% income tax",
        "graduated" => "graduated rates",
        "graduated_osd" => "graduated rates, standard deduction",
        "graduated_itemized" => "graduated rates, itemized deductions",
        other => other,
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
        "tax_classification" => "Kind of taxpayer",
        "income_tax_election" => "Income tax choice",
        "eopt_tier" => "Size of the business",
        "business_start_date" => "Start of the business",
        "government_withholding" => "Withholds for the government",
        "atc_codes" => "Tax codes (ATC)",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_branch_says_blank_and_the_head_offices() {
        let row = |branch: &str| OwnRow {
            id: Uuid::nil(),
            tin_root: "000555051".into(),
            branch_code: branch.into(),
            kind: "business".into(),
            registered_name: "A".into(),
            trade_name: None,
            status: "approved".into(),
            paused: false,
        };
        let item = json!({ "field": "rdo_code" });
        let words = |branch: &str, was: Value, now: Value| from_to(&row(branch), &item, &was, &now);
        assert_eq!(words("00001", Value::Null, json!("")), "RDO: from the head office's to blank for this branch");
        assert_eq!(words("00001", json!("044"), Value::Null), "RDO: from 044 to the head office's");
        assert_eq!(words("00000", json!("044"), Value::Null), "RDO: cleared, it was 044");
    }
}
