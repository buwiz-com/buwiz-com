//! The forms of a tax profile, year by year (docs/relay-protocol.md, section
//! 9): the owner's app writes them, and an owner allows another account only
//! forms that are among them. Offered where sharing by form is
//! (`SHARING_FORMS`), and with the facts of the years (`YEAR_FACTS`). A profile without a stored list is one whose app never
//! sent it, which says nothing about its forms.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header::CACHE_CONTROL};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::oauth::Bearer;
use crate::account::profile_details::bad_field;
use crate::account::sharing::{OwnRow, own_row, practice_check, test_tin_check};
use crate::account::year_facts;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;
use crate::sender::identity::ReturnKey;

pub(crate) const MAX_YEARS: usize = 30;
const YEARS: std::ops::RangeInclusive<i32> = 1990..=2100;
const BAD_PUT: &str = "Send a JSON object with version and years, each a year and its forms.";

/// A stored list as it is answered.
#[derive(sqlx::FromRow)]
pub struct ProfileForms {
    pub version: i32,
    pub years: Value,
    /// It went with the yes to the tax facts, and nothing is written since.
    pub stopped: bool,
    /// The version it had when it went last, 0 when it never did: see the facts'.
    began: i32,
    updated_at: OffsetDateTime,
}

const COLUMNS: &str = "version, coalesce(years, '[]'::jsonb) AS years, years IS NULL AS stopped, began, updated_at";

impl ProfileForms {
    pub fn json(&self) -> Value {
        let mut said = json!({ "version": self.version, "updated_at": self.updated_at.unix_timestamp(), "years": self.years,
                "began": self.began });
        if self.stopped {
            said["stopped"] = json!(true);
        }
        said
    }

    /// The `409` of a change to one form, or of another account's list, while the owner's
    /// app has not written its own again: it would look as if the others were taken out.
    pub(crate) fn check_written(&self) -> Result<(), ApiError> {
        if self.stopped {
            return Err(ApiError::conflict("facts_waiting", "The owner's app has not sent its forms again yet."));
        }
        Ok(())
    }
}

/// The answer for a profile, `version` 0 before the first write.
pub fn answer(forms: Option<&ProfileForms>) -> Value {
    forms.map_or_else(|| json!({ "version": 0, "updated_at": null, "years": [], "began": 0 }), ProfileForms::json)
}

/// The forms a profile's list names, in any of its years.
pub struct Listed(BTreeSet<String>);

impl Listed {
    pub fn of(years: &Value) -> Self {
        let forms = years.as_array().into_iter().flatten().filter_map(|year| year["forms"].as_array()).flatten();
        Self(forms.filter_map(|form| form.as_str().map(str::to_owned)).collect())
    }

    pub fn forms(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    pub fn has(&self, form: &str) -> bool {
        self.0.contains(form)
    }

    /// `"in_profile": false` on each form of an ask, [`access::Access::json`],
    /// that is not among them.
    pub fn mark(&self, asked: &mut Value) {
        for line in asked["forms"].as_array_mut().into_iter().flatten() {
            if !line["form"].as_str().is_some_and(|form| self.has(form)) {
                line["in_profile"] = json!(false);
            }
        }
    }
}

/// The forms of the tax profile of this row's account, None without a list.
pub async fn listed(db: impl PgExecutor<'_>, claim_id: Uuid) -> sqlx::Result<Option<Listed>> {
    let years: Option<Value> = sqlx::query_scalar(
        "SELECT f.years FROM claim_forms f
         JOIN tin_claims c ON c.account_id = f.account_id AND c.tin_root = f.tin_root AND c.branch_code = f.branch_code
         WHERE c.id = $1 AND f.years IS NOT NULL",
    )
    .bind(claim_id)
    .fetch_optional(db)
    .await?;
    Ok(years.as_ref().map(Listed::of))
}

pub async fn read(
    db: impl PgExecutor<'_>,
    account_id: Uuid,
    tin_root: &str,
    branch_code: &str,
) -> sqlx::Result<Option<ProfileForms>> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM claim_forms
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3"
    ))
    .bind(account_id)
    .bind(tin_root)
    .bind(branch_code)
    .fetch_optional(db)
    .await
}

/// The caller's own live row, of an account that is offered this.
async fn profile(state: &AppState, bearer: &Bearer, claim_id: Uuid) -> Result<OwnRow, ApiError> {
    practice_check(&state.db, bearer.account.id).await?;
    if year_facts::kept(state, bearer.account.id, &[claim_id]).await?.is_empty() {
        access::check_offered(state, bearer.account.id).await?;
    }
    live_row(state, bearer, claim_id).await
}

/// The caller's own live row, but for a test TIN's.
pub(crate) async fn live_row(state: &AppState, bearer: &Bearer, claim_id: Uuid) -> Result<OwnRow, ApiError> {
    let row = own_row(&state.db, bearer.account.id, claim_id).await?;
    if !gate::is_live(&row.status) {
        return Err(ApiError::not_found());
    }
    test_tin_check(&row)?;
    Ok(row)
}

/// `GET /api/tax-profiles/{id}/forms`.
pub async fn get_forms(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row = profile(&state, &bearer, claim_id).await?;
    let forms = read(&state.db, bearer.account.id, &row.tin_root, &row.branch_code).await?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(answer(forms.as_ref()))).into_response())
}

#[derive(Deserialize)]
struct Year {
    year: i32,
    forms: Vec<String>,
}

#[derive(Deserialize)]
struct FormsBody {
    version: i32,
    years: Vec<Year>,
}

pub(crate) fn check_year(year: i32) -> Result<(), ApiError> {
    if YEARS.contains(&year) {
        return Ok(());
    }
    Err(bad_field("year", "A year is a whole number from 1990 to 2100."))
}

/// The list as it is stored: years and forms in order, neither twice.
fn checked(years: Vec<Year>) -> Result<Value, ApiError> {
    if years.len() > MAX_YEARS {
        return Err(bad_field("years", "A tax profile keeps the forms of at most 30 years."));
    }
    let mut list = BTreeMap::new();
    for Year { year, forms } in years {
        check_year(year)?;
        let mut named = BTreeSet::new();
        for form in forms {
            if !ReturnKey::is_family(&form) {
                return Err(ApiError::bad_request(
                    "bad_form",
                    "A form is named by its code without the version, such as 1701Q.",
                ));
            }
            if !named.insert(form) {
                return Err(ApiError::bad_request("bad_form", "A form is named once in a year."));
            }
        }
        if list.insert(year, named).is_some() {
            return Err(bad_field("year", "A year is named once."));
        }
    }
    Ok(list.into_iter().map(|(year, forms)| json!({ "year": year, "forms": forms })).collect())
}

/// The version and the list of a write.
pub fn put_body(body: &[u8]) -> Result<(i32, Value), ApiError> {
    let body: FormsBody = serde_json::from_slice(body).map_err(|_| ApiError::bad_request("bad_request", BAD_PUT))?;
    if body.version < 0 {
        return Err(bad_field("version", "The version must be a whole number from 0 up."));
    }
    Ok((body.version, checked(body.years)?))
}

/// The forms of a list, each with its year; a year without a form as itself
/// with an empty one, since it says that there is none.
pub fn picks(years: &Value) -> BTreeSet<(i32, String)> {
    let years: Vec<Year> = serde_json::from_value(years.clone()).unwrap_or_default();
    let mut picks = BTreeSet::new();
    for Year { year, mut forms } in years {
        if forms.is_empty() {
            forms.push(String::new());
        }
        picks.extend(forms.into_iter().map(|form| (year, form)));
    }
    picks
}

/// `PUT /api/tax-profiles/{id}/forms`: replaces the whole list at the version
/// the writer read. The version is checked by the statement that writes, so
/// two devices cannot both win.
pub async fn put_forms(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let (version, years) = put_body(&body)?;
    let row = profile(&state, &bearer, claim_id).await?;
    let written = write(&state.db, (bearer.account.id, &row.tin_root, &row.branch_code), version, &years).await?;
    if written.is_none() {
        let current = read(&state.db, bearer.account.id, &row.tin_root, &row.branch_code).await?;
        return Err(version_conflict(current.as_ref()));
    }
    Ok(Json(answer(written.as_ref())).into_response())
}

/// The `409` of a write that was made from another version.
pub fn version_conflict(current: Option<&ProfileForms>) -> ApiError {
    ApiError::WithFields {
        status: StatusCode::CONFLICT,
        code: "version_conflict",
        message: "The forms changed on another device. Read them again before writing.".to_owned(),
        fields: Map::from_iter([("current".to_owned(), answer(current))]),
    }
}

/// Whether the list names the form in that year.
pub fn names(years: &Value, year: i32, form: &str) -> bool {
    years.as_array().into_iter().flatten().any(|listed| {
        listed["year"] == year
            && listed["forms"].as_array().is_some_and(|forms| forms.iter().any(|named| named == form))
    })
}

/// The list with the form in that year, or without it.
pub fn with(years: &Value, year: i32, form: &str, on: bool) -> Result<Value, ApiError> {
    let mut years: Vec<Year> = serde_json::from_value(years.clone()).map_err(anyhow::Error::from)?;
    let at = years.iter().position(|listed| listed.year == year).unwrap_or_else(|| {
        years.push(Year { year, forms: Vec::new() });
        years.len() - 1
    });
    years[at].forms.retain(|named| named != form);
    if on {
        years[at].forms.push(form.to_owned());
    }
    checked(years)
}

/// Replaces the list of (account, TIN root, branch) at `version`; None where
/// another version is there.
pub async fn write(
    db: impl PgExecutor<'_>,
    (account_id, tin_root, branch_code): (Uuid, &str, &str),
    version: i32,
    years: &Value,
) -> sqlx::Result<Option<ProfileForms>> {
    let statement = if version == 0 {
        "INSERT INTO claim_forms (account_id, tin_root, branch_code, version, years) VALUES ($1, $2, $3, $4 + 1, $5)
         ON CONFLICT DO NOTHING"
    } else {
        "UPDATE claim_forms SET version = version + 1, years = $5, updated_at = now()
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND version = $4"
    };
    sqlx::query_as(&format!("{statement} RETURNING {COLUMNS}"))
        .bind(account_id)
        .bind(tin_root)
        .bind(branch_code)
        .bind(version)
        .bind(years)
        .fetch_optional(db)
        .await
}

/// The lists of an account that sharing by form is not offered go with the yes to the
/// tax facts of the years: none stays once it is taken back. The version stays and moves
/// on, as that of the facts does.
pub(crate) async fn drop_unkept(db: impl PgExecutor<'_>, account_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE claim_forms SET version = version + 1, began = version + 1, years = NULL, updated_at = now()
         WHERE account_id = $1 AND years IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM accounts WHERE id = $1 AND year_facts_online)",
    )
    .bind(account_id)
    .execute(db)
    .await?;
    Ok(())
}

/// The hourly upkeep: a list goes once the account has no live row for its TIN
/// root and branch, as the details do.
pub async fn upkeep(db: &PgPool) -> anyhow::Result<u64> {
    let done = sqlx::query(&format!(
        "DELETE FROM claim_forms f
         WHERE NOT EXISTS (
             SELECT 1 FROM tin_claims c
             WHERE c.account_id = f.account_id AND c.tin_root = f.tin_root AND c.branch_code = f.branch_code
               AND c.{}
         )",
        gate::LIVE_SQL
    ))
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}
