//! Tax profile details sync: the small, explicit registration record the
//! BIR app keeps on the account so a new device can bring a profile back.
//! The whole details object is encrypted as one AES-256-GCM document, as
//! claim documents are. PINs, authenticator secrets, keys, mail passwords
//! and OAuth tokens are not representable here: the field list is closed.
//! See `docs/relay-protocol.md`, section 9.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header::CACHE_CONTROL};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::claims::{MAX_NAME_BYTES, check_names};
use crate::account::notice::Notice;
use crate::account::oauth::Bearer;
use crate::account::person::{GENDERS, SUFFIXES, is_choice};
use crate::account::profile_forms::{self, ProfileForms};
use crate::account::year_facts;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;

const FIELDS: [&str; 16] = [
    "taxpayer_type",
    "registered_name",
    "trade_name",
    "registered_address",
    "zip_code",
    "rdo_code",
    "phone",
    "email",
    "line_of_business",
    "birth_date",
    "first_name",
    "middle_name",
    "no_middle_name",
    "last_name",
    "name_suffix",
    "gender",
];

/// The person behind an individual's profile, beside `birth_date`. An app
/// from before them replaces the details without naming them, so one left
/// out of a `PUT` keeps its value; `null` or an empty value clears it.
const PERSON_FIELDS: [&str; 6] = ["first_name", "middle_name", "no_middle_name", "last_name", "name_suffix", "gender"];

/// The facts a branch can take from its head office. On a branch row an
/// empty string for one of these is a deliberate blank, kept as `""` and
/// distinct from an absent key; on the head office it is stored as absent.
pub(crate) const BRANCH_BLANK_FIELDS: [&str; 5] = ["registered_address", "zip_code", "rdo_code", "phone", "email"];
pub(crate) const HEAD_OFFICE: &str = "00000";

const TAXPAYER_TYPES: [&str; 6] = ["individual", "corporation", "partnership", "cooperative", "estate", "trust"];
const VERSION_CONFLICT: &str = "The profile details changed on another device. Read them again before writing.";
const BAD_PUT: &str = "Send a JSON object with version and details.";

#[derive(Clone)]
struct Details {
    version: i64,
    updated_at: Option<OffsetDateTime>,
    fields: Map<String, Value>,
}

impl Details {
    fn empty() -> Self {
        Self { version: 0, updated_at: None, fields: Map::new() }
    }
}

#[derive(sqlx::FromRow)]
struct ProfileRow {
    id: Uuid,
    tin_root: String,
    branch_code: String,
    registered_name: String,
    trade_name: Option<String>,
    status: String,
}

#[derive(sqlx::FromRow)]
struct Sealed {
    version: i32,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    updated_at: OffsetDateTime,
}

fn context(account_id: Uuid, tin_root: &str, branch_code: &str) -> Vec<u8> {
    format!("tax-profile-details/{account_id}/{tin_root}/{branch_code}").into_bytes()
}

fn decrypt(
    key: &[u8; 32],
    account_id: Uuid,
    tin_root: &str,
    branch_code: &str,
    sealed: Sealed,
) -> anyhow::Result<Details> {
    let plaintext = crypto::open(key, &context(account_id, tin_root, branch_code), &sealed.nonce, &sealed.ciphertext)?;
    let fields: Map<String, Value> = serde_json::from_slice(&plaintext)?;
    Ok(Details { version: i64::from(sealed.version), updated_at: Some(sealed.updated_at), fields })
}

async fn read_details(
    db: impl sqlx::PgExecutor<'_>,
    key: &[u8; 32],
    account_id: Uuid,
    tin_root: &str,
    branch_code: &str,
) -> Result<Details, ApiError> {
    let row: Option<Sealed> = sqlx::query_as(
        "SELECT version, nonce, ciphertext, updated_at FROM claim_details
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .fetch_optional(db)
    .await?;
    match row {
        Some(sealed) => decrypt(key, account_id, tin_root, branch_code, sealed).map_err(Into::into),
        None => Ok(Details::empty()),
    }
}

fn details_object(registered_name: &str, trade_name: &str, stored: &Map<String, Value>) -> Map<String, Value> {
    let mut details = stored.clone();
    details.insert("registered_name".to_owned(), json!(registered_name));
    if !trade_name.is_empty() {
        details.insert("trade_name".to_owned(), json!(trade_name));
    }
    details
}

fn answer_json(registered_name: &str, trade_name: &str, details: &Details) -> Value {
    json!({
        "version": details.version,
        "updated_at": details.updated_at.map(OffsetDateTime::unix_timestamp),
        "details": Value::Object(details_object(registered_name, trade_name, &details.fields)),
    })
}

fn answer(registered_name: &str, trade_name: &str, details: &Details) -> Response {
    Json(answer_json(registered_name, trade_name, details)).into_response()
}

/// Read `account_id`'s stored details for one TIN and answer them in the
/// shape of `GET /api/tax-profiles/{id}/details`. No stored row is an empty
/// answer (`version` 0, `updated_at` null), never a 404; a row that cannot
/// be decrypted is an internal error rather than a partial answer. Sharing
/// uses this for the owner's row, `without` the fields that stay the owner's
/// and with the forms of the owner's list, and the facts of its years where the
/// share shows them.
pub(crate) async fn details_response(
    db: &PgPool,
    key: &[u8; 32],
    account_id: Uuid,
    tin_root: &str,
    branch_code: &str,
    (registered_name, trade_name): (&str, &str),
    (without, owner_forms, owner_facts): (&[&str], Option<&ProfileForms>, bool),
) -> Result<Response, ApiError> {
    let mut details = read_details(db, key, account_id, tin_root, branch_code).await?;
    details.fields.retain(|key, _| !without.contains(&key.as_str()));
    let mut answer = answer_json(registered_name, trade_name, &details);
    if let Some(forms) = owner_forms {
        answer["owner_forms"] = forms.json();
    }
    if owner_facts {
        year_facts::add_shared(db, key, (account_id, tin_root, branch_code), &mut answer).await?;
    }
    Ok(([(CACHE_CONTROL, "no-store")], Json(answer)).into_response())
}

fn with_fields(
    status: StatusCode,
    code: &'static str,
    message: impl Into<String>,
    fields: impl IntoIterator<Item = (&'static str, Value)>,
) -> ApiError {
    ApiError::WithFields {
        status,
        code,
        message: message.into(),
        fields: fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect(),
    }
}

pub(crate) fn unknown_field(field: &str) -> ApiError {
    with_fields(
        StatusCode::BAD_REQUEST,
        "unknown_field",
        "This profile detail is not one the server accepts.",
        [("field", json!(field))],
    )
}

pub(crate) fn bad_field(field: &str, message: impl Into<String>) -> ApiError {
    with_fields(StatusCode::BAD_REQUEST, "bad_field", message, [("field", json!(field))])
}

fn parse_row_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

async fn own_live_row(
    db: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    row_id: Uuid,
) -> Result<Option<ProfileRow>, ApiError> {
    Ok(sqlx::query_as(&format!(
        "SELECT id, tin_root, branch_code, registered_name, trade_name, status FROM tin_claims
         WHERE id = $1 AND account_id = $2 AND {}",
        gate::LIVE_SQL
    ))
    .bind(row_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?)
}

async fn own_live_row_for_update(
    db: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    row_id: Uuid,
) -> Result<Option<ProfileRow>, ApiError> {
    Ok(sqlx::query_as(&format!(
        "SELECT id, tin_root, branch_code, registered_name, trade_name, status FROM tin_claims
         WHERE id = $1 AND account_id = $2 AND {} FOR UPDATE",
        gate::LIVE_SQL
    ))
    .bind(row_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?)
}

/// `GET /api/tax-profiles/{id}/details`: the details as they were last
/// written, or version 0 with only the row's names before the first write.
pub async fn get_details(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row_id = parse_row_id(&raw)?;
    let Some(row) = own_live_row(&state.db, bearer.account.id, row_id).await? else {
        return Err(ApiError::not_found());
    };
    details_response(
        &state.db,
        &state.config.document_key,
        bearer.account.id,
        &row.tin_root,
        &row.branch_code,
        (&row.registered_name, row.trade_name.as_deref().unwrap_or("")),
        (&[], None, false),
    )
    .await
}

fn parse_put_body(body: &[u8]) -> Result<(i64, Map<String, Value>), ApiError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| ApiError::bad_request("bad_request", BAD_PUT))?;
    let object = value.as_object().ok_or(ApiError::bad_request("bad_request", BAD_PUT))?;
    if object.keys().any(|key| key != "version" && key != "details") {
        return Err(ApiError::bad_request("bad_request", BAD_PUT));
    }
    let details =
        object.get("details").and_then(Value::as_object).ok_or(ApiError::bad_request("bad_request", BAD_PUT))?.clone();
    let Some(version) = object.get("version") else {
        return Err(ApiError::bad_request("bad_request", BAD_PUT));
    };
    match version.as_i64() {
        Some(version) if version >= 0 && version <= i64::from(i32::MAX) => Ok((version, details)),
        _ => Err(bad_field("version", "The details version must be a whole number from 0 up.")),
    }
}

pub(crate) fn text(value: &str, field: &str, max: usize) -> Result<Option<String>, ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max {
        return Err(bad_field(field, format!("This profile detail is over {max} bytes.")));
    }
    Ok(Some(trimmed.to_owned()))
}

fn valid_zip(zip: &str) -> bool {
    zip.len() == 4 && zip.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Deserialize)]
struct Rdo {
    code: String,
}

fn rdo_codes() -> &'static HashSet<String> {
    static CODES: OnceLock<HashSet<String>> = OnceLock::new();
    CODES.get_or_init(|| {
        let list: Vec<Rdo> = serde_json::from_str(include_str!("rdo.json")).expect("the embedded RDO list is JSON");
        list.into_iter().map(|rdo| rdo.code).collect()
    })
}

fn valid_email(email: &str) -> bool {
    if email.len() > 254 || email.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else { return false };
    if local.is_empty() || domain.contains('@') || domain.is_empty() {
        return false;
    }
    let Some((before, after)) = domain.split_once('.') else { return false };
    !before.is_empty() && !after.is_empty()
}

fn valid_phone(phone: &str) -> bool {
    let phone = phone.trim();
    if phone.chars().count() > 32
        || !phone.chars().all(|ch| ch.is_ascii_digit() || matches!(ch, ' ' | '+' | '-' | '(' | ')' | '.'))
    {
        return false;
    }
    let compact: String = phone.chars().filter(|ch| ch.is_ascii_digit() || *ch == '+').collect();
    if compact.matches('+').count() > 1 || compact.contains('+') && !compact.starts_with('+') {
        return false;
    }
    let digits: String = compact.chars().filter(|ch| ch.is_ascii_digit()).collect();
    // Mobile: 0917…, 63917… or +63917….
    if digits.len() == 11 && digits.starts_with("09") || digits.len() == 12 && digits.starts_with("639") {
        return true;
    }
    // Metro Manila landline: an eight-digit number, optionally with 02,
    // 632 or +632 in front.
    if digits.len() == 8
        || digits.len() == 10 && digits.starts_with("02")
        || digits.len() == 11 && digits.starts_with("632")
    {
        return true;
    }
    // Provincial landline: 0 or 63, an area digit 3–8, one or two
    // further area digits, then seven digits.
    let provincial = |prefixed: &str, prefix: &str| {
        let Some(rest) = prefixed.strip_prefix(prefix) else { return false };
        (rest.len() == 9 || rest.len() == 10) && matches!(rest.as_bytes().first(), Some(b'3'..=b'8'))
    };
    provincial(&digits, "0") || provincial(&digits, "63")
}

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub(crate) fn valid_birth_date(raw: &str) -> bool {
    valid_date(raw, OffsetDateTime::now_utc().date())
}

/// A date from 1900 to `latest`, written YYYY-MM-DD.
pub(crate) fn valid_date(raw: &str, latest: time::Date) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes.iter().enumerate().all(|(at, byte)| matches!(at, 4 | 7) || byte.is_ascii_digit())
    {
        return false;
    }
    let number = |from: usize, to: usize| raw[from..to].parse::<i64>().unwrap_or(0);
    let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap(year) => 29,
        2 => 28,
        _ => return false,
    };
    if year < 1900 || day < 1 || day > days {
        return false;
    }
    let Some(date) = time::Date::from_calendar_date(
        year as i32,
        time::Month::try_from(month as u8).ok().unwrap_or(time::Month::January),
        day as u8,
    )
    .ok() else {
        return false;
    };
    date <= latest
}

#[derive(Debug)]
struct ValidatedDetails {
    fields: Map<String, Value>,
    /// Present when the input names a registered name. `null` is a bad
    /// value, never a clear: the name is required.
    registered_name: Option<String>,
    /// Outer `Some` when the input names a trade name; inner `None` for
    /// `null`, which means no trade name, as an empty string does.
    trade_name: Option<Option<String>>,
    /// The [`BRANCH_BLANK_FIELDS`] sent as text that is empty after
    /// trimming. They are not in `fields`: a branch row keeps each as
    /// `""`, the head office leaves them absent. `null` is not a blank.
    blanks: Vec<String>,
}

fn is_individual(fields: &Map<String, Value>) -> bool {
    fields.get("taxpayer_type").and_then(Value::as_str) == Some("individual")
}

/// Carries the [`PERSON_FIELDS`] that `input` does not name over from
/// `stored`, for an individual; any other type has none. A middle name just
/// sent ends a stored "no middle name", and the other way round.
fn keep_person_fields(fields: &mut Map<String, Value>, stored: &Map<String, Value>, input: &Map<String, Value>) {
    if !is_individual(fields) {
        return;
    }
    for key in PERSON_FIELDS {
        let ended = match key {
            "middle_name" => fields.contains_key("no_middle_name"),
            "no_middle_name" => fields.contains_key("middle_name"),
            _ => false,
        };
        if let Some(value) = stored.get(key).filter(|_| !ended && !input.contains_key(key)) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
}

fn validate_details(input: &Map<String, Value>) -> Result<ValidatedDetails, ApiError> {
    for key in input.keys() {
        if !FIELDS.contains(&key.as_str()) {
            return Err(unknown_field(key));
        }
    }
    let mut output = Map::new();
    let mut registered_name = None;
    let mut trade_name = None;
    let mut blanks = Vec::new();
    for (key, value) in input {
        if value.is_null() {
            match key.as_str() {
                "registered_name" => {
                    return Err(bad_field(key, "The registered name must not be null or empty."));
                }
                "trade_name" => trade_name = Some(None),
                _ => {}
            }
            continue;
        }
        if key == "no_middle_name" {
            match value.as_bool() {
                Some(true) => {
                    output.insert(key.clone(), json!(true));
                }
                Some(false) => {}
                None => return Err(bad_field(key, "no_middle_name must be true, false or null.")),
            }
            continue;
        }
        let raw = value.as_str().ok_or_else(|| bad_field(key, "This profile detail must be text or null."))?;
        let stored = match key.as_str() {
            "taxpayer_type" => {
                let kind = raw.trim();
                if !TAXPAYER_TYPES.contains(&kind) {
                    return Err(bad_field(
                        key,
                        "Taxpayer type must be individual, corporation, partnership, cooperative, estate or trust.",
                    ));
                }
                Some(kind.to_owned())
            }
            "registered_name" => {
                registered_name = Some(raw.to_owned());
                None
            }
            "trade_name" => {
                trade_name = Some(Some(raw.to_owned()));
                None
            }
            "line_of_business" => text(raw, key, 200)?,
            "registered_address" => text(raw, key, 500)?,
            "zip_code" => {
                let zip = raw.trim();
                if zip.is_empty() {
                    None
                } else if valid_zip(zip) {
                    Some(zip.to_owned())
                } else {
                    return Err(bad_field(key, "The ZIP code must be exactly 4 digits."));
                }
            }
            "rdo_code" => {
                let code = raw.trim().to_ascii_uppercase();
                if code.is_empty() {
                    None
                } else if rdo_codes().contains(&code) {
                    Some(code)
                } else {
                    return Err(bad_field(key, "The RDO code is not in the official list."));
                }
            }
            "phone" => {
                let phone = text(raw, key, 32)?;
                match phone {
                    Some(phone) if valid_phone(&phone) => Some(phone),
                    Some(_) => {
                        return Err(bad_field(key, "The phone number must be a Philippine mobile or landline number."));
                    }
                    None => None,
                }
            }
            "email" => {
                let email = raw.trim();
                if email.is_empty() {
                    None
                } else if valid_email(email) {
                    Some(email.to_owned())
                } else {
                    return Err(bad_field(key, "The email address must have the shape name@host.domain."));
                }
            }
            "birth_date" => {
                let date = raw.trim();
                if date.is_empty() {
                    None
                } else if valid_birth_date(date) {
                    Some(date.to_owned())
                } else {
                    return Err(bad_field(key, "The birth date must be a real YYYY-MM-DD not in the future."));
                }
            }
            "first_name" | "middle_name" | "last_name" => text(raw, key, MAX_NAME_BYTES)?,
            "name_suffix" | "gender" => {
                let (choices, message) = if key == "gender" {
                    (GENDERS, "The gender must be male or female.")
                } else {
                    (SUFFIXES, "The suffix must be none, jr, sr, i, ii or iii.")
                };
                match raw.trim() {
                    "" => None,
                    choice if is_choice(choices, choice) => Some(choice.to_owned()),
                    _ => return Err(bad_field(key, message)),
                }
            }
            _ => unreachable!("unknown fields were refused first"),
        };
        match stored {
            Some(stored) => {
                output.insert(key.clone(), Value::String(stored));
            }
            None if BRANCH_BLANK_FIELDS.contains(&key.as_str()) => blanks.push(key.clone()),
            None => {}
        }
    }
    if !is_individual(&output) {
        if output.contains_key("birth_date") {
            return Err(bad_field("birth_date", "A birth date is only for an individual taxpayer type."));
        }
        if let Some(field) = PERSON_FIELDS.iter().find(|field| output.contains_key(**field)) {
            return Err(bad_field(field, "This detail is only for an individual taxpayer type."));
        }
    }
    if output.contains_key("middle_name") && output.contains_key("no_middle_name") {
        return Err(bad_field("no_middle_name", "Send a middle name or no_middle_name, not both."));
    }
    Ok(ValidatedDetails { fields: output, registered_name, trade_name, blanks })
}

fn bad_name(notice: Notice, registered_name: &str) -> ApiError {
    match notice {
        Notice::NameMissing => bad_field("registered_name", notice.message()),
        Notice::NameTooLong => {
            let field = if registered_name.trim().len() > MAX_NAME_BYTES { "registered_name" } else { "trade_name" };
            bad_field(field, notice.message())
        }
        _ => bad_field("registered_name", notice.message()),
    }
}

async fn stored_details(
    connection: &mut PgConnection,
    key: &[u8; 32],
    account_id: Uuid,
    tin_root: &str,
    branch_code: &str,
) -> Result<Details, ApiError> {
    let stored_row: Option<Sealed> = sqlx::query_as(
        "SELECT version, nonce, ciphertext, updated_at FROM claim_details
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 FOR UPDATE",
    )
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .fetch_optional(connection)
    .await?;
    match stored_row {
        Some(sealed) => Ok(decrypt(key, account_id, tin_root, branch_code, sealed)?),
        None => Ok(Details::empty()),
    }
}

fn version_conflict(registered_name: &str, trade_name: &str, current: &Details) -> ApiError {
    with_fields(
        StatusCode::CONFLICT,
        "version_conflict",
        VERSION_CONFLICT,
        [("current", answer_json(registered_name, trade_name, current))],
    )
}

/// `PUT /api/tax-profiles/{id}/details`: replace the whole object at the
/// version the writer read. On a branch row, an empty string for a fact
/// the branch can take from its head office is kept as a deliberate
/// blank. The version check and increment happen in one transaction under
/// an advisory key lock, so two devices cannot both win.
pub async fn put_details(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row_id = parse_row_id(&raw)?;
    let (expected, input) = parse_put_body(&body)?;
    let validated = validate_details(&input)?;

    let mut tx = state.db.begin().await?;
    let Some(row) = own_live_row_for_update(&mut *tx, bearer.account.id, row_id).await? else {
        return Err(ApiError::not_found());
    };
    let lock_key = format!("{}:{}:{}", bearer.account.id, row.tin_root, row.branch_code);
    sqlx::query("SELECT pg_advisory_xact_lock(0, hashtext($1))").bind(&lock_key).execute(&mut *tx).await?;
    let stored =
        stored_details(&mut tx, &state.config.document_key, bearer.account.id, &row.tin_root, &row.branch_code).await?;
    let old_trade = row.trade_name.as_deref().unwrap_or("");
    if stored.version != expected {
        return Err(version_conflict(&row.registered_name, old_trade, &stored));
    }

    let input_registered = validated.registered_name.as_deref().unwrap_or(&row.registered_name);
    let input_trade = match &validated.trade_name {
        None => old_trade,
        Some(None) => "",
        Some(Some(name)) => name,
    };
    let (registered_name, trade_database_value) =
        check_names(input_registered, input_trade).map_err(|notice| bad_name(notice, input_registered))?;
    let trade_name = trade_database_value.as_deref().unwrap_or("");
    if row.status != "unverified" && (registered_name != row.registered_name || trade_name != old_trade) {
        return Err(ApiError::conflict(
            "name_locked",
            "The registered and trade names are locked once this tax profile leaves the unverified state.",
        ));
    }
    if row.status == "unverified" && (registered_name != row.registered_name || trade_name != old_trade) {
        sqlx::query("UPDATE tin_claims SET registered_name = $2, trade_name = $3 WHERE id = $1")
            .bind(row.id)
            .bind(&registered_name)
            .bind(&trade_database_value)
            .execute(&mut *tx)
            .await?;
    }

    let mut fields = validated.fields;
    if row.branch_code != HEAD_OFFICE {
        for key in validated.blanks {
            fields.insert(key, Value::String(String::new()));
        }
    }
    keep_person_fields(&mut fields, &stored.fields, &input);
    let owner = (bearer.account.id, row.tin_root.as_str(), row.branch_code.as_str());
    let Some(details) =
        write(&mut tx, &state.config.document_key, owner, stored.version, fields, bearer.grant_id).await?
    else {
        let current =
            stored_details(&mut tx, &state.config.document_key, bearer.account.id, &row.tin_root, &row.branch_code)
                .await?;
        return Err(version_conflict(&row.registered_name, old_trade, &current));
    };
    tx.commit().await?;
    Ok(answer(&registered_name, trade_name, &details))
}

/// Seals and stores the next version after `version`, by the sign-in
/// `written_by`. None where another version is there: the statement itself
/// defends the check, not only the transaction's locks. A first writer inserts
/// only when the tuple is still empty, and a later writer updates only the
/// version it read.
async fn write(
    tx: &mut PgConnection,
    key: &[u8; 32],
    (account_id, tin_root, branch_code): (Uuid, &str, &str),
    version: i64,
    fields: Map<String, Value>,
    written_by: Uuid,
) -> Result<Option<Details>, ApiError> {
    let plaintext = serde_json::to_vec(&fields).expect("serializing a JSON object cannot fail");
    let (nonce, ciphertext) = crypto::seal(key, &context(account_id, tin_root, branch_code), &plaintext)?;
    let statement = if version == 0 {
        "INSERT INTO claim_details (account_id, tin_root, branch_code, version, nonce, ciphertext, written_by)
         VALUES ($1, $2, $3, $7 + 1, $4, $5, $6) ON CONFLICT DO NOTHING RETURNING version, updated_at"
    } else {
        "UPDATE claim_details SET version = version + 1, nonce = $4, ciphertext = $5, written_by = $6, updated_at = now()
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND version = $7 RETURNING version, updated_at"
    };
    let written: Option<(i32, OffsetDateTime)> = sqlx::query_as(statement)
        .bind(account_id)
        .bind(tin_root)
        .bind(branch_code)
        .bind(&nonce)
        .bind(&ciphertext)
        .bind(written_by)
        .bind(i32::try_from(version).expect("a stored version fits the integer column"))
        .fetch_optional(tx)
        .await?;
    Ok(written.map(|(version, updated_at)| Details {
        version: i64::from(version),
        updated_at: Some(updated_at),
        fields,
    }))
}

/// The details of one owner's TIN, as another account's suggestions are made
/// against them and written into them.
pub(crate) struct OwnerDetails {
    account_id: Uuid,
    tin_root: String,
    branch_code: String,
    registered_name: String,
    trade_name: String,
    details: Details,
}

impl OwnerDetails {
    /// The details of the live row `claim_id`.
    pub(crate) async fn read(tx: &mut PgConnection, key: &[u8; 32], claim_id: Uuid) -> Result<Self, ApiError> {
        let row: Option<(Uuid, String, String, String, Option<String>)> = sqlx::query_as(&format!(
            "SELECT account_id, tin_root, branch_code, registered_name, trade_name FROM tin_claims WHERE id = $1 AND {}",
            gate::LIVE_SQL
        ))
        .bind(claim_id)
        .fetch_optional(&mut *tx)
        .await?;
        let (account_id, tin_root, branch_code, registered_name, trade_name) = row.ok_or_else(ApiError::not_found)?;
        let details = read_details(tx, key, account_id, &tin_root, &branch_code).await?;
        let trade_name = trade_name.unwrap_or_default();
        Ok(Self { account_id, tin_root, branch_code, registered_name, trade_name, details })
    }

    /// [`OwnerDetails::read`], held for a change until the transaction ends,
    /// in the order of [`put_details`].
    pub(crate) async fn hold(tx: &mut PgConnection, key: &[u8; 32], claim_id: Uuid) -> Result<Self, ApiError> {
        sqlx::query("SELECT 1 FROM tin_claims WHERE id = $1 FOR UPDATE").bind(claim_id).execute(&mut *tx).await?;
        let mut held = Self::read(&mut *tx, key, claim_id).await?;
        let lock_key = format!("{}:{}:{}", held.account_id, held.tin_root, held.branch_code);
        sqlx::query("SELECT pg_advisory_xact_lock(0, hashtext($1))").bind(&lock_key).execute(&mut *tx).await?;
        held.details = stored_details(tx, key, held.account_id, &held.tin_root, &held.branch_code).await?;
        Ok(held)
    }

    /// What the profile is kept under.
    pub(crate) fn key(&self) -> (Uuid, &str, &str) {
        (self.account_id, &self.tin_root, &self.branch_code)
    }

    pub(crate) fn version(&self) -> i64 {
        self.details.version
    }

    /// The value of a detail, null without one.
    pub(crate) fn value(&self, field: &str) -> Value {
        self.details.fields.get(field).cloned().unwrap_or(Value::Null)
    }

    pub(crate) fn json(&self) -> Value {
        answer_json(&self.registered_name, &self.trade_name, &self.details)
    }

    /// These details with `items` in place, by the rules of the owner's own
    /// write. What an item rules out goes: a middle name ends "no middle name"
    /// and the other way round, and a taxpayer that is not an individual has no
    /// birth date and no name in parts.
    pub(crate) fn with(&self, items: &[(&str, &Value)]) -> Result<Map<String, Value>, ApiError> {
        let mut fields = self.details.fields.clone();
        let set = |field: &str| {
            items.iter().any(|(named, value)| *named == field && !value.is_null() && **value != "" && **value != false)
        };
        let named = |field: &str| items.iter().any(|(named, _)| *named == field);
        for (field, value) in items {
            fields.insert((*field).to_owned(), (*value).clone());
        }
        if set("middle_name") && !named("no_middle_name") {
            fields.remove("no_middle_name");
        }
        if set("no_middle_name") && !named("middle_name") {
            fields.remove("middle_name");
        }
        if named("taxpayer_type") && !is_individual(&fields) {
            for field in PERSON_FIELDS.into_iter().chain(["birth_date"]).filter(|field| !named(field)) {
                fields.remove(field);
            }
        }
        let validated = validate_details(&fields)?;
        let mut fields = validated.fields;
        if self.branch_code != HEAD_OFFICE {
            fields.extend(validated.blanks.into_iter().map(|key| (key, Value::String(String::new()))));
        }
        Ok(fields)
    }

    /// These details as another account with a managed share replaces them, by
    /// the rules of [`put_details`]: the names of a verified TIN stay, and
    /// what is the owner's alone cannot be named.
    fn replaced(&self, input: &Map<String, Value>) -> Result<Map<String, Value>, ApiError> {
        if let Some(field) = OWNERS_ALONE.iter().find(|field| input.contains_key(**field)) {
            return Err(unknown_field(field));
        }
        let validated = validate_details(input)?;
        let registered_name = validated.registered_name.as_deref().unwrap_or(&self.registered_name);
        let trade_name = match &validated.trade_name {
            None => self.trade_name.as_str(),
            Some(name) => name.as_deref().unwrap_or(""),
        };
        let (registered, trade) =
            check_names(registered_name, trade_name).map_err(|notice| bad_name(notice, registered_name))?;
        if registered != self.registered_name || trade.as_deref().unwrap_or("") != self.trade_name {
            return Err(ApiError::conflict(
                "name_locked",
                "The registered and trade names of a verified TIN are locked.",
            ));
        }
        let mut fields = validated.fields;
        if self.branch_code != HEAD_OFFICE {
            fields.extend(validated.blanks.into_iter().map(|key| (key, Value::String(String::new()))));
        }
        keep_person_fields(&mut fields, &self.details.fields, input);
        Ok(fields)
    }

    /// The body of a write by another account with a managed share, checked
    /// against these details: the details after it.
    pub(crate) fn put(&self, body: &[u8]) -> Result<Map<String, Value>, ApiError> {
        let (expected, input) = parse_put_body(body)?;
        let fields = self.replaced(&input)?;
        if expected != self.details.version {
            return Err(self.conflict(false));
        }
        if OWNERS_ALONE.iter().any(|field| self.details.fields.contains_key(*field) && !fields.contains_key(*field)) {
            return Err(ApiError::conflict(
                "owner_must_approve",
                "This taxpayer type clears a detail that is the owner's alone. Suggest the change instead.",
            ));
        }
        Ok(fields)
    }

    /// The `409` of a write from another version; what stays the owner's alone
    /// is in it only for the owner.
    pub(crate) fn conflict(&self, owner_reads: bool) -> ApiError {
        let current = if owner_reads { self.json() } else { self.shared_json() };
        with_fields(StatusCode::CONFLICT, "version_conflict", VERSION_CONFLICT, [("current", current)])
    }

    /// The details that differ in `fields`: which, before and after.
    pub(crate) fn changes(&self, fields: &Map<String, Value>) -> Vec<(&'static str, Value, Value)> {
        let after = |field: &str| fields.get(field).cloned().unwrap_or(Value::Null);
        FIELDS
            .into_iter()
            .map(|field| (field, self.value(field), after(field)))
            .filter(|(_, was, now)| was != now)
            .collect()
    }

    /// As the accounts read them that the TIN is shared with.
    pub(crate) fn shared_json(&self) -> Value {
        let mut details = self.details.clone();
        details.fields.retain(|key, _| !OWNERS_ALONE.contains(&key.as_str()));
        answer_json(&self.registered_name, &self.trade_name, &details)
    }

    /// The other details that go when `field` gets this value, by the rules of
    /// [`OwnerDetails::with`]; the owner's alone are named only to the owner.
    pub(crate) fn cleared_by(&self, field: &str, value: &Value, owner_reads: bool) -> Vec<&'static str> {
        let Ok(after) = self.with(&[(field, value)]) else { return Vec::new() };
        FIELDS
            .into_iter()
            .filter(|kept| *kept != field && self.details.fields.contains_key(*kept) && !after.contains_key(*kept))
            .filter(|kept| owner_reads || !OWNERS_ALONE.contains(kept))
            .collect()
    }

    /// Stores `fields` as the next version, by the sign-in `written_by`; false
    /// where another version is there.
    pub(crate) async fn write(
        &mut self,
        tx: &mut PgConnection,
        key: &[u8; 32],
        fields: Map<String, Value>,
        written_by: Uuid,
    ) -> Result<bool, ApiError> {
        let written = write(tx, key, self.key(), self.details.version, fields, written_by).await?;
        let stored = written.is_some();
        if let Some(details) = written {
            self.details = details;
        }
        Ok(stored)
    }
}

/// Whether another account of a share may suggest a value for this detail:
/// not the names, which are locked on a verified TIN, and not what stays the
/// owner's alone.
pub(crate) fn check_suggested(field: &str) -> Result<(), ApiError> {
    if ["registered_name", "trade_name"].contains(&field) {
        return Err(with_fields(
            StatusCode::BAD_REQUEST,
            "name_locked",
            "The registered and trade names of a verified TIN are locked.",
            [("field", json!(field))],
        ));
    }
    if !FIELDS.contains(&field) || OWNERS_ALONE.contains(&field) {
        return Err(unknown_field(field));
    }
    Ok(())
}

/// One profile of the `include=all` list, with the row facts details need
/// but the public answer does not expose. The names come from the same
/// query and snapshot as the profile itself.
pub struct ProfileListEntry {
    pub json: Value,
    pub id: Uuid,
    pub tin_root: String,
    pub branch_code: String,
    pub registered_name: String,
    pub trade_name: String,
}

/// Add `details`, `details_version` and `details_updated_at` to every
/// profile of a tax-profile list. Rows are fetched and decrypted once per
/// list, not once per profile. One row that cannot be decrypted leaves only
/// that profile's details out: the list itself and every other profile
/// still answer. A row shared with this account also gets `owner_details`
/// ([`add_owner_details`]).
pub async fn add_details_to_profiles(
    db: &PgPool,
    key: &[u8; 32],
    account_id: Uuid,
    profiles: &mut [ProfileListEntry],
) -> Result<(), ApiError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        tin_root: String,
        branch_code: String,
        version: i32,
        nonce: Vec<u8>,
        ciphertext: Vec<u8>,
        updated_at: OffsetDateTime,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT tin_root, branch_code, version, nonce, ciphertext, updated_at
         FROM claim_details WHERE account_id = $1",
    )
    .bind(account_id)
    .fetch_all(db)
    .await?;
    let mut stored = HashMap::new();
    for row in rows {
        let key_tuple = (row.tin_root.clone(), row.branch_code.clone());
        let details = decrypt(
            key,
            account_id,
            &row.tin_root,
            &row.branch_code,
            Sealed { version: row.version, nonce: row.nonce, ciphertext: row.ciphertext, updated_at: row.updated_at },
        );
        stored.insert(key_tuple, details);
    }
    for profile in profiles.iter_mut() {
        let details = match stored.remove(&(profile.tin_root.clone(), profile.branch_code.clone())) {
            Some(Ok(details)) => details,
            Some(Err(error)) => {
                tracing::warn!(
                    profile_id = %profile.id,
                    error = ?error,
                    "tax profile details left out of the list: decrypting the stored row failed"
                );
                continue;
            }
            None => Details::empty(),
        };
        profile.json["details"] =
            Value::Object(details_object(&profile.registered_name, &profile.trade_name, &details.fields));
        profile.json["details_version"] = json!(details.version);
        profile.json["details_updated_at"] = json!(details.updated_at.map(OffsetDateTime::unix_timestamp));
    }
    add_owner_details(db, key, profiles).await
}

/// `owner_details` on every row a live share joins to an owner's, with what
/// `GET /api/tax-profiles/{id}/owner-details` answers for it. A row that
/// cannot be decrypted goes without.
async fn add_owner_details(db: &PgPool, key: &[u8; 32], profiles: &mut [ProfileListEntry]) -> Result<(), ApiError> {
    let shared: Vec<Uuid> =
        profiles.iter().filter(|profile| !profile.json["shared"].is_null()).map(|profile| profile.id).collect();
    if shared.is_empty() {
        return Ok(());
    }
    #[derive(sqlx::FromRow)]
    struct Owner {
        grantee_claim_id: Uuid,
        account_id: Uuid,
        tin_root: String,
        branch_code: String,
        registered_name: String,
        trade_name: Option<String>,
        version: Option<i32>,
        nonce: Option<Vec<u8>>,
        ciphertext: Option<Vec<u8>>,
        updated_at: Option<OffsetDateTime>,
        chosen: bool,
        year_facts: bool,
    }
    let owners: Vec<Owner> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (g.grantee_claim_id) g.grantee_claim_id, oc.account_id, oc.tin_root, oc.branch_code,
                oc.registered_name, oc.trade_name, d.version, d.nonce, d.ciphertext, d.updated_at,
                g.access <> 'legacy' AS chosen, g.year_facts
         FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
         LEFT JOIN claim_details d ON d.account_id = oc.account_id AND d.tin_root = oc.tin_root
              AND d.branch_code = oc.branch_code
         WHERE g.grantee_claim_id = ANY($1) AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND g.profile AND oc.status = 'approved' AND gc.{}
         ORDER BY g.grantee_claim_id, g.created_at DESC",
        gate::LIVE_SQL
    ))
    .bind(&shared)
    .fetch_all(db)
    .await?;
    for owner in owners {
        let Some(profile) = profiles.iter_mut().find(|profile| profile.id == owner.grantee_claim_id) else { continue };
        let mut details = match (owner.version, owner.nonce, owner.ciphertext, owner.updated_at) {
            (Some(version), Some(nonce), Some(ciphertext), Some(updated_at)) => {
                let sealed = Sealed { version, nonce, ciphertext, updated_at };
                match decrypt(key, owner.account_id, &owner.tin_root, &owner.branch_code, sealed) {
                    Ok(details) => details,
                    Err(error) => {
                        tracing::warn!(profile_id = %profile.id, error = ?error, "an owner's details left out of the list");
                        continue;
                    }
                }
            }
            _ => Details::empty(),
        };
        details.fields.retain(|key, _| !OWNERS_ALONE.contains(&key.as_str()));
        profile.json["owner_details"] =
            answer_json(&owner.registered_name, owner.trade_name.as_deref().unwrap_or(""), &details);
        if owner.chosen {
            let forms = profile_forms::read(db, owner.account_id, &owner.tin_root, &owner.branch_code).await?;
            if let Some(forms) = forms.filter(|forms| !forms.stopped) {
                profile.json["owner_details"]["owner_forms"] = forms.json();
            }
            let of = (owner.account_id, owner.tin_root.as_str(), owner.branch_code.as_str());
            if owner.year_facts
                && let Err(error) = year_facts::add_shared(db, key, of, &mut profile.json["owner_details"]).await
            {
                tracing::warn!(profile_id = %profile.id, error = ?error, "an owner's facts left out of the list");
            }
        }
    }
    Ok(())
}

/// The details an owner keeps from the accounts a TIN is shared with: no
/// return asks for them.
pub(crate) const OWNERS_ALONE: &[&str] = &["gender"];

/// The hourly upkeep: details go once the account has no live row for
/// their TIN root and branch. Account deletion itself uses the foreign-key
/// cascade, so it never waits an hour.
pub async fn upkeep(db: &PgPool) -> anyhow::Result<u64> {
    let done = sqlx::query(&format!(
        "DELETE FROM claim_details d
         WHERE NOT EXISTS (
             SELECT 1 FROM tin_claims c
             WHERE c.account_id = d.account_id AND c.tin_root = d.tin_root AND c.branch_code = d.branch_code
               AND c.{}
         )",
        gate::LIVE_SQL
    ))
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn validate(input: Value) -> Result<ValidatedDetails, ApiError> {
        validate_details(input.as_object().unwrap())
    }

    #[test]
    fn validation_refuses_unknown_and_secret_like_fields() {
        for field in ["pin", "totp_secret", "private_key", "app_password", "unknown"] {
            let error = validate(json!({ field: "x" })).unwrap_err();
            assert!(matches!(error, ApiError::WithFields { code: "unknown_field", .. }), "{field}: {error:?}");
        }
    }

    #[test]
    fn validation_checks_each_format() {
        assert!(validate(json!({ "zip_code": "1600" })).is_ok());
        assert!(validate(json!({ "zip_code": "160" })).is_err());
        assert!(validate(json!({ "rdo_code": "040" })).is_ok());
        assert!(validate(json!({ "rdo_code": "999" })).is_err());
        assert!(validate(json!({ "email": "juan@example.test" })).is_ok());
        assert!(validate(json!({ "email": "not-an-email" })).is_err());
        assert!(validate(json!({ "phone": "09170000000" })).is_ok());
        assert!(validate(json!({ "phone": "02 8123 4567" })).is_ok());
        assert!(validate(json!({ "phone": "(032) 123 4567" })).is_ok());
        assert!(validate(json!({ "phone": "+632 8123 4567" })).is_ok());
        assert!(validate(json!({ "phone": "123" })).is_err());
        assert!(validate(json!({ "taxpayer_type": "individual", "birth_date": "1900-01-01" })).is_ok());
        assert!(validate(json!({ "taxpayer_type": "individual", "birth_date": "1899-12-31" })).is_err());
        assert!(validate(json!({ "taxpayer_type": "individual", "birth_date": "1990-01-15" })).is_ok());
        assert!(validate(json!({ "taxpayer_type": "corporation", "birth_date": "1990-01-15" })).is_err());
        assert!(validate(json!({ "taxpayer_type": "Individual" })).is_err());
    }

    #[test]
    fn validation_lists_blank_branch_facts_apart_from_the_fields() {
        let validated = validate(json!({
            "registered_address": "",
            "zip_code": "  ",
            "rdo_code": "",
            "phone": "",
            "email": " ",
            "line_of_business": "",
        }))
        .unwrap();
        let mut blanks = validated.blanks.clone();
        blanks.sort();
        assert_eq!(blanks, ["email", "phone", "rdo_code", "registered_address", "zip_code"]);
        assert!(
            validated.fields.is_empty(),
            "blanks and an empty line of business are not stored values: {validated:?}"
        );
        // null is no blank, and a blank skips the format checks while a
        // bad value is still refused.
        let validated = validate(json!({ "email": null, "zip_code": "" })).unwrap();
        assert_eq!(validated.blanks, ["zip_code"]);
        assert!(validate(json!({ "zip_code": "12" })).is_err());
    }
}
