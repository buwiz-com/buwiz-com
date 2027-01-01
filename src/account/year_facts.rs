//! The tax facts of a tax profile, year by year (docs/relay-protocol.md,
//! section 9): the kind of taxpayer, the income tax choice, the size and so on.
//! Written by the owner's app, or by an account with a managed share; sealed as
//! the profile's details are. A fact that is absent is not set. Offered by
//! `YEAR_FACTS`, and where sharing by form is; what a share reads or suggests of
//! them goes by the share alone.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header::CACHE_CONTROL};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::oauth::Bearer;
use crate::account::profile_details::{HEAD_OFFICE, bad_field, text, unknown_field, valid_date};
use crate::account::profile_forms::{self, MAX_YEARS, check_year};
use crate::account::sharing::{OwnRow, practice_check};
use crate::base::config::{SharingForms, YearFacts as Switch};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;

const CLASSIFICATIONS: [&str; 8] = [
    "purely_compensation",
    "self_employed",
    "mixed_income",
    "corporation",
    "cooperative_exempt",
    "cooperative_taxable",
    "cooperative_mixed",
    "estate_or_trust",
];
const ELECTIONS: [&str; 4] = ["eight_percent", "graduated", "graduated_osd", "graduated_itemized"];
const TIERS: [&str; 4] = ["micro", "small", "medium", "large"];
/// The facts of the taxpayer as a whole: set on the head office, for all its
/// branches.
const OF_HEAD_OFFICE: [&str; 3] = ["tax_classification", "income_tax_election", "eopt_tier"];
const MAX_CODES: usize = 100;
const BAD_PUT: &str = "Send a JSON object with version and years, each a year and its facts.";

/// The account, TIN root and branch a profile is kept under.
pub(crate) type Key<'a> = (Uuid, &'a str, &'a str);

type Years = BTreeMap<i32, Map<String, Value>>;

/// The facts of one profile; `version` 0 before the first write.
#[derive(Default)]
pub(crate) struct YearFacts {
    pub(crate) version: i32,
    updated_at: Option<OffsetDateTime>,
    years: Years,
    /// The yes to them was taken back, and nothing is written since.
    stopped: bool,
    /// The version they had when they went with the yes last, 0 when they never did: what
    /// a device read before it says nothing about what was taken out since.
    began: i32,
}

/// Its version, nonce and ciphertext, when it was written, and `began`.
type Stored = (i32, Option<Vec<u8>>, Option<Vec<u8>>, OffsetDateTime, i32);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Year {
    year: i32,
    facts: Map<String, Value>,
}

fn context((account_id, tin_root, branch_code): Key) -> Vec<u8> {
    format!("tax-profile-year-facts/{account_id}/{tin_root}/{branch_code}").into_bytes()
}

fn list(years: &Years) -> Vec<Year> {
    years.iter().map(|(year, facts)| Year { year: *year, facts: facts.clone() }).collect()
}

impl YearFacts {
    pub(crate) async fn read(db: impl PgExecutor<'_>, key: &[u8; 32], of: Key<'_>) -> Result<Self, ApiError> {
        let row: Option<Stored> = sqlx::query_as(
            "SELECT version, nonce, ciphertext, updated_at, began FROM claim_year_facts
             WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3",
        )
        .bind(of.0)
        .bind(of.1)
        .bind(of.2)
        .fetch_optional(db)
        .await?;
        let Some((version, nonce, ciphertext, updated_at, began)) = row else { return Ok(Self::default()) };
        // Taken back: the version alone is left.
        let (Some(nonce), Some(ciphertext)) = (nonce, ciphertext) else {
            return Ok(Self { version, updated_at: Some(updated_at), years: Years::new(), stopped: true, began });
        };
        let opened = crypto::open(key, &context(of), &nonce, &ciphertext)?;
        let years: Vec<Year> = serde_json::from_slice(&opened).map_err(anyhow::Error::from)?;
        let years = years.into_iter().map(|Year { year, facts }| (year, facts)).collect();
        Ok(Self { version, updated_at: Some(updated_at), years, stopped: false, began })
    }

    /// Replaces them at the version they were read at; false where another
    /// version is there.
    pub(crate) async fn write(
        &mut self,
        db: impl PgExecutor<'_>,
        key: &[u8; 32],
        of: Key<'_>,
        years: Years,
    ) -> Result<bool, ApiError> {
        let sealed = serde_json::to_vec(&list(&years)).map_err(anyhow::Error::from)?;
        let (nonce, ciphertext) = crypto::seal(key, &context(of), &sealed)?;
        let statement = if self.version == 0 {
            "INSERT INTO claim_year_facts (account_id, tin_root, branch_code, version, nonce, ciphertext)
             VALUES ($1, $2, $3, $4 + 1, $5, $6) ON CONFLICT DO NOTHING RETURNING version, updated_at"
        } else {
            "UPDATE claim_year_facts SET version = version + 1, nonce = $5, ciphertext = $6, updated_at = now()
             WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND version = $4
             RETURNING version, updated_at"
        };
        let written: Option<(i32, OffsetDateTime)> = sqlx::query_as(statement)
            .bind(of.0)
            .bind(of.1)
            .bind(of.2)
            .bind(self.version)
            .bind(&nonce)
            .bind(&ciphertext)
            .fetch_optional(db)
            .await?;
        let Some((version, updated_at)) = written else { return Ok(false) };
        *self = Self { version, updated_at: Some(updated_at), years, stopped: false, began: self.began };
        Ok(true)
    }

    pub(crate) fn json(&self) -> Value {
        let mut said = json!({
            "version": self.version,
            "updated_at": self.updated_at.map(OffsetDateTime::unix_timestamp),
            "years": list(&self.years),
            "began": self.began,
        });
        if self.stopped {
            said["stopped"] = json!(true);
        }
        said
    }

    /// A fact of a year, null where it is not set.
    pub(crate) fn value(&self, year: i32, fact: &str) -> Value {
        self.years.get(&year).and_then(|facts| facts.get(fact)).cloned().unwrap_or(Value::Null)
    }

    /// These years with one fact in place, a null one taken out.
    pub(crate) fn with(&self, year: i32, fact: &str, value: &Value) -> Result<Years, ApiError> {
        let mut years = self.years.clone();
        let facts = years.entry(year).or_default();
        facts.remove(fact);
        if !value.is_null() {
            facts.insert(fact.to_owned(), value.clone());
        }
        years.retain(|_, facts| !facts.is_empty());
        at_most(years.len())?;
        Ok(years)
    }

    /// What differs in `years`: the year, the fact, its value here and there.
    pub(crate) fn changes(&self, years: &Years) -> Vec<(i32, String, Value, Value)> {
        let there = Self { years: years.clone(), ..Self::default() };
        let mut named: Vec<(i32, &String)> = Vec::new();
        for (year, facts) in self.years.iter().chain(years) {
            named.extend(facts.keys().map(|fact| (*year, fact)));
        }
        named.sort_unstable();
        named.dedup();
        named
            .into_iter()
            .map(|(year, fact)| (year, fact.clone(), self.value(year, fact), there.value(year, fact)))
            .filter(|(_, _, was, now)| was != now)
            .collect()
    }

    /// The `409` of another account while the owner's app has not written them again after
    /// a new yes: a write before it would look as if the owner's own were taken out.
    pub(crate) fn check_written(&self) -> Result<(), ApiError> {
        if self.stopped {
            return Err(ApiError::conflict("facts_waiting", "The owner's app has not sent its tax facts again yet."));
        }
        Ok(())
    }

    pub(crate) fn conflict(&self) -> ApiError {
        ApiError::WithFields {
            status: StatusCode::CONFLICT,
            code: "version_conflict",
            message: "The facts of the years changed on another device. Read them again before writing.".to_owned(),
            fields: Map::from_iter([("current".to_owned(), self.json())]),
        }
    }
}

/// What a share that shows the tax profile reads of the owner's facts: those of
/// this row, and on a branch the head office's that count for it too.
pub(crate) async fn add_shared(
    db: &PgPool,
    key: &[u8; 32],
    (account_id, tin_root, branch_code): Key<'_>,
    details: &mut Value,
) -> Result<(), ApiError> {
    let own = YearFacts::read(db, key, (account_id, tin_root, branch_code)).await?;
    details["owner_year_facts"] = own.json();
    if branch_code != HEAD_OFFICE {
        let mut whole = YearFacts::read(db, key, (account_id, tin_root, HEAD_OFFICE)).await?;
        for facts in whole.years.values_mut() {
            facts.retain(|fact, _| OF_HEAD_OFFICE.contains(&fact.as_str()));
        }
        whole.years.retain(|_, facts| !facts.is_empty());
        details["head_office_facts"] = json!({ "years": list(&whole.years) });
    }
    Ok(())
}

fn at_most(years: usize) -> Result<(), ApiError> {
    if years > MAX_YEARS {
        return Err(bad_field("years", "A tax profile keeps the facts of at most 30 years."));
    }
    Ok(())
}

fn one_of(fact: &str, value: &Value, known: &[&str]) -> Result<Value, ApiError> {
    match value.as_str() {
        Some(named) if known.contains(&named) => Ok(value.clone()),
        _ => Err(bad_field(fact, format!("It is one of {}.", known.join(", ")))),
    }
}

/// A fact as it is stored, null for one that is not set.
pub(crate) fn checked(fact: &str, value: &Value, branch_code: &str) -> Result<Value, ApiError> {
    if OF_HEAD_OFFICE.contains(&fact) && branch_code != HEAD_OFFICE {
        return Err(ApiError::bad_request(
            "head_office_fact",
            "This is set on the head office, and counts for its branches.",
        ));
    }
    let known: &[&str] = match fact {
        "tax_classification" => &CLASSIFICATIONS,
        "income_tax_election" => &ELECTIONS,
        "eopt_tier" => &TIERS,
        "business_start_date" | "line_of_business" | "government_withholding" | "atc_codes" => &[],
        _ => return Err(unknown_field(fact)),
    };
    if value.is_null() {
        return Ok(Value::Null);
    }
    match fact {
        "business_start_date" => match value.as_str() {
            // One that starts later in the year can be known already.
            Some(date) if valid_date(date, time::Date::MAX) => Ok(value.clone()),
            _ => Err(bad_field(fact, "A date is written YYYY-MM-DD.")),
        },
        "line_of_business" => {
            let raw = value.as_str().ok_or_else(|| bad_field(fact, "This must be text or null."))?;
            Ok(json!(text(raw, fact, 200)?))
        }
        "government_withholding" if value.is_boolean() => Ok(value.clone()),
        "government_withholding" => Err(bad_field(fact, "This must be true, false or null.")),
        "atc_codes" => codes(value),
        _ => one_of(fact, value, known),
    }
}

/// The tax codes in order; an empty list is one that is not set.
fn codes(value: &Value) -> Result<Value, ApiError> {
    let is_code = |code: &str| {
        (3..=8).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    };
    let named: Option<Vec<&str>> = value
        .as_array()
        .and_then(|codes| codes.iter().map(|code| code.as_str().filter(|code| is_code(code))).collect());
    let Some(mut named) = named else {
        return Err(bad_field("atc_codes", "Tax codes are a list, each code such as WI010."));
    };
    let sent = named.len();
    named.sort_unstable();
    named.dedup();
    if named.len() < sent || sent > MAX_CODES {
        return Err(bad_field("atc_codes", "Name each tax code once, at most 100."));
    }
    Ok(if named.is_empty() { Value::Null } else { json!(named) })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Put {
    version: i32,
    years: Vec<Year>,
}

/// The version and the years of a write.
pub(crate) fn put_body(body: &[u8], branch_code: &str) -> Result<(i32, Years), ApiError> {
    let put: Put = serde_json::from_slice(body).map_err(|_| ApiError::bad_request("bad_request", BAD_PUT))?;
    if put.version < 0 {
        return Err(bad_field("version", "The version must be a whole number from 0 up."));
    }
    at_most(put.years.len())?;
    let mut years = Years::new();
    for Year { year, facts } in put.years {
        check_year(year)?;
        let mut kept = Map::new();
        for (fact, value) in facts {
            let value = checked(&fact, &value, branch_code)?;
            if !value.is_null() {
                kept.insert(fact, value);
            }
        }
        if years.insert(year, kept).is_some() {
            return Err(bad_field("year", "A year is named once."));
        }
    }
    years.retain(|_, facts| !facts.is_empty());
    Ok((put.version, years))
}

pub(crate) fn no_store(answer: Value) -> Response {
    ([(CACHE_CONTROL, "no-store")], Json(answer)).into_response()
}

/// The live shares `g` of the owner's rows `oc` whose facts are kept by the owner's yes.
fn shared_sql() -> String {
    format!(
        "SELECT 1 FROM claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.{live}
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id AND gc.{live}
         WHERE g.year_facts AND g.revoked_at IS NULL AND g.left_at IS NULL",
        live = gate::LIVE_SQL
    )
}

/// Of the account's rows, those whose facts its app keeps here: by `YEAR_FACTS` all of
/// them once the person said yes with returns kept online, and by sharing by form those
/// shared with the owner's yes to it, with the head office of a shared branch. Never a
/// practice account's.
pub(crate) async fn kept(state: &AppState, account_id: Uuid, rows: &[Uuid]) -> sqlx::Result<Vec<Uuid>> {
    let (own, forms) = (state.config.year_facts, state.config.sharing_forms);
    sqlx::query_scalar(&format!(
        "SELECT c.id FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.id = ANY($2) AND a.id = $1 AND a.fixed_code_hash IS NULL
           AND ((a.returns_online IS TRUE AND a.year_facts_online AND ($3 OR ($4 AND a.test_account)))
                OR (($5 OR ($6 AND a.test_account))
                    AND EXISTS ({} AND oc.account_id = a.id AND oc.tin_root = c.tin_root
                                  AND (oc.id = c.id OR c.branch_code = '{HEAD_OFFICE}'))))",
        shared_sql()
    ))
    .bind(account_id)
    .bind(rows)
    .bind(own == Switch::On)
    .bind(own == Switch::Test)
    .bind(forms == SharingForms::On)
    .bind(forms == SharingForms::Test)
    .fetch_all(&state.db)
    .await
}

/// What the person said of them with returns kept online, None where `YEAR_FACTS` does
/// not offer it and the app asks nothing.
pub(crate) async fn said(state: &AppState, account_id: Uuid) -> sqlx::Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT CASE WHEN fixed_code_hash IS NULL AND ($2 OR ($3 AND test_account)) THEN year_facts_online END
         FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .bind(state.config.year_facts == Switch::On)
    .bind(state.config.year_facts == Switch::Test)
    .fetch_one(&state.db)
    .await
}

/// The `403` of a share whose owner did not agree to keep them online for it.
pub(crate) async fn check_shared(tx: &mut PgConnection, grant_id: Uuid) -> Result<(), ApiError> {
    let shared: bool =
        sqlx::query_scalar("SELECT coalesce((SELECT year_facts FROM claim_grants WHERE id = $1), false)")
            .bind(grant_id)
            .fetch_one(tx)
            .await?;
    if shared {
        return Ok(());
    }
    Err(ApiError::forbidden("facts_not_shared", "The owner of this TIN has not shared the tax facts of its years."))
}

/// The caller's own live row, of an account that is offered this.
async fn profile(state: &AppState, bearer: &Bearer, claim_id: Uuid) -> Result<OwnRow, ApiError> {
    practice_check(&state.db, bearer.account.id).await?;
    if kept(state, bearer.account.id, &[claim_id]).await?.is_empty() {
        return Err(ApiError::forbidden("year_facts_off", "The tax facts of a year are not kept for this account."));
    }
    profile_forms::live_row(state, bearer, claim_id).await
}

/// `GET /api/tax-profiles/{id}/year-facts`.
pub async fn get_facts(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row = profile(&state, &bearer, claim_id).await?;
    let of = (bearer.account.id, row.tin_root.as_str(), row.branch_code.as_str());
    Ok(no_store(YearFacts::read(&state.db, &state.config.document_key, of).await?.json()))
}

/// `PUT /api/tax-profiles/{id}/year-facts`: replaces them all at the version
/// the writer read.
pub async fn put_facts(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let row = profile(&state, &bearer, claim_id).await?;
    let (version, years) = put_body(&body, &row.branch_code)?;
    let of = (bearer.account.id, row.tin_root.as_str(), row.branch_code.as_str());
    let key = &state.config.document_key;
    let mut facts = YearFacts::read(&state.db, key, of).await?;
    if facts.version != version {
        return Err(facts.conflict());
    }
    if !facts.write(&state.db, key, of, years).await? {
        return Err(YearFacts::read(&state.db, key, of).await?.conflict());
    }
    Ok(no_store(facts.json()))
}

/// The hourly upkeep: they go once the account has no live row for its TIN root and
/// branch, as the details do, and once nothing says yes to them any more: neither the
/// person with returns kept online nor a live share.
pub async fn upkeep(db: &PgPool) -> anyhow::Result<u64> {
    let gone = sqlx::query(&format!(
        "DELETE FROM claim_year_facts f
         WHERE NOT EXISTS (
             SELECT 1 FROM tin_claims c
             WHERE c.account_id = f.account_id AND c.tin_root = f.tin_root AND c.branch_code = f.branch_code
               AND c.{}
         )",
        gate::LIVE_SQL
    ))
    .execute(db)
    .await?
    .rows_affected();
    Ok(gone + drop_unkept(db, None).await?)
}

/// The part of [`upkeep`] that goes by the yes, or the same at once for one account. The
/// changes made to them go too; the version stays and moves on, so that a device that was
/// away is told of it.
pub(crate) async fn drop_unkept(db: impl PgExecutor<'_>, account_id: Option<Uuid>) -> sqlx::Result<u64> {
    let dropped: i64 = sqlx::query_scalar(&format!(
        "WITH dropped AS (
             UPDATE claim_year_facts f SET version = version + 1, began = version + 1, nonce = NULL, ciphertext = NULL, updated_at = now()
             WHERE ($1::uuid IS NULL OR f.account_id = $1) AND f.ciphertext IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM accounts a
                               WHERE a.id = f.account_id AND a.returns_online IS TRUE AND a.year_facts_online)
               AND NOT EXISTS ({} AND oc.account_id = f.account_id AND oc.tin_root = f.tin_root
                                 AND (oc.branch_code = f.branch_code OR f.branch_code = '{HEAD_OFFICE}'))
             RETURNING f.account_id, f.tin_root, f.branch_code
         ), changes AS (
             DELETE FROM profile_changes p USING dropped d
             WHERE p.account_id = d.account_id AND p.tin_root = d.tin_root AND p.branch_code = d.branch_code
               AND p.field IS NOT NULL AND p.field <> 'cor' AND p.year IS NOT NULL
         )
         SELECT count(*) FROM dropped",
        shared_sql()
    ))
    .bind(account_id)
    .fetch_one(db)
    .await?;
    Ok(dropped.unsigned_abs())
}
