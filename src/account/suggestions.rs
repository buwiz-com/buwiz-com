//! What an account of a share suggests for the owner's tax profile
//! (relay-protocol.md, section 10): a detail, or a form or a fact of a year. Nothing of
//! it is in effect until the owner approves it, one by one, and each keeps the
//! value it was made against: once that changed, it can no longer be approved.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::{StatusCode, header::CACHE_CONTROL};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access;
use crate::account::cor::{self, Certificates};
use crate::account::oauth::Bearer;
use crate::account::profile_details::{OwnerDetails, bad_field, check_suggested};
use crate::account::profile_forms::{self, ProfileForms};
use crate::account::rules;
use crate::account::sharing::own_row;
use crate::account::year_facts::{self, YearFacts};
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;
use crate::sender::identity::ReturnKey;

/// The open suggestions of one share.
const MAX_OPEN: usize = 50;
const MAX_NOTE_CHARS: usize = 200;
/// The `field` of a certificate of registration, which has a year too.
const COR: &str = "cor";
/// What the other account reads of its own: every open one, then the newest.
const MAX_LISTED: i64 = 200;
const BAD_POST: &str = "Send items, each a field or a year's fact and its value, or a form, its year and on, with the versions they were made from.";

/// The condition on a share `g` of the owner's row `oc` with the row `gc` that
/// lets the other account suggest: it is live and shows the tax profile by the
/// owner's own word. A share of the whole TIN is from before there were
/// suggestions.
fn suggests_sql() -> String {
    format!(
        "g.revoked_at IS NULL AND g.left_at IS NULL AND oc.status = 'approved' AND gc.{}
         AND (g.access = 'managed' OR (g.access = 'forms' AND g.profile))
         AND EXISTS (SELECT 1 FROM accounts oa WHERE oa.id = oc.account_id AND oa.banned_at IS NULL)",
        gate::LIVE_SQL
    )
}

const SHARES: &str = "claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id
                      JOIN tin_claims gc ON gc.id = g.grantee_claim_id";

/// What one suggestion is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum About {
    Detail(String),
    Form(String, i32),
    /// The certificate of registration a year uses, by its id.
    Cor(i32),
    /// A tax fact of a year.
    Fact(String, i32),
}

/// What is sealed of one.
#[derive(Serialize, Deserialize)]
struct Content {
    value: Value,
    was: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

fn context(id: Uuid) -> Vec<u8> {
    format!("profile-suggestion/{id}").into_bytes()
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    grant_id: Uuid,
    field: Option<String>,
    form_family: Option<String>,
    year: Option<i32>,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    state: String,
    reason: Option<String>,
    created_at: OffsetDateTime,
    answered_at: Option<OffsetDateTime>,
    email: String,
    firm_name: Option<String>,
}

fn rows_sql() -> String {
    format!(
        "SELECT s.id, s.grant_id, s.field, s.form_family, s.year, s.nonce, s.ciphertext, s.state, s.reason,
                s.created_at, s.answered_at, fa.email, fa.firm_name
         FROM {SHARES} JOIN profile_suggestions s ON s.grant_id = g.id JOIN accounts fa ON fa.id = gc.account_id
         WHERE {}",
        suggests_sql()
    )
}

impl Row {
    fn about(&self) -> About {
        match (&self.field, &self.form_family, self.year) {
            (None, Some(form), Some(year)) => About::Form(form.clone(), year),
            (Some(field), None, Some(year)) if field == COR => About::Cor(year),
            (Some(field), None, Some(year)) => About::Fact(field.clone(), year),
            (field, ..) => About::Detail(field.clone().unwrap_or_default()),
        }
    }

    fn content(&self, key: &[u8; 32]) -> anyhow::Result<Content> {
        Ok(serde_json::from_slice(&crypto::open(key, &context(self.id), &self.nonce, &self.ciphertext)?)?)
    }
}

/// The owner's profile as suggestions are read against it.
struct Profile {
    details: OwnerDetails,
    forms: Option<ProfileForms>,
    certificates: Certificates,
    facts: YearFacts,
}

impl Profile {
    async fn read(tx: &mut PgConnection, key: &[u8; 32], claim_id: Uuid) -> Result<Self, ApiError> {
        let details = OwnerDetails::read(&mut *tx, key, claim_id).await?;
        Self::with_lists(tx, key, details, claim_id).await
    }

    async fn hold(tx: &mut PgConnection, key: &[u8; 32], claim_id: Uuid) -> Result<Self, ApiError> {
        let details = OwnerDetails::hold(&mut *tx, key, claim_id).await?;
        Self::with_lists(tx, key, details, claim_id).await
    }

    async fn with_lists(
        tx: &mut PgConnection,
        key: &[u8; 32],
        details: OwnerDetails,
        claim_id: Uuid,
    ) -> Result<Self, ApiError> {
        let (account_id, tin_root, branch_code) = details.key();
        let forms = profile_forms::read(&mut *tx, account_id, tin_root, branch_code).await?;
        let facts = YearFacts::read(&mut *tx, key, details.key()).await?;
        let certificates = Certificates::read(tx, claim_id).await?;
        Ok(Self { details, forms, certificates, facts })
    }

    fn now(&self, about: &About) -> Value {
        match about {
            About::Detail(field) => self.details.value(field),
            About::Form(form, year) => {
                json!(self.forms.as_ref().is_some_and(|forms| profile_forms::names(&forms.years, *year, form)))
            }
            About::Cor(year) => self.certificates.of(*year),
            About::Fact(fact, year) => self.facts.value(*year, fact),
        }
    }

    /// One suggestion as both sides read it; what stays the owner's alone is
    /// named to the owner only.
    fn json(&self, row: &Row, key: &[u8; 32], owner_reads: bool) -> anyhow::Result<Value> {
        let content = row.content(key)?;
        let about = row.about();
        let now = self.now(&about);
        let stale = row.state == "open" && now != content.was && now != content.value;
        let mut answer = json!({
            "id": row.id,
            "state": if stale { "stale" } else { row.state.as_str() },
            "at": row.created_at.unix_timestamp(),
            "answered_at": row.answered_at.map(OffsetDateTime::unix_timestamp),
            "now": now,
        });
        match about {
            About::Detail(field) => {
                let clears = self.details.cleared_by(&field, &content.value, owner_reads);
                if row.state == "open" && !clears.is_empty() {
                    answer["also_clears"] = json!(clears);
                }
                answer["field"] = json!(field);
                answer["value"] = content.value;
            }
            About::Form(form, year) => {
                answer["form"] = json!(form);
                answer["year"] = json!(year);
                answer["on"] = content.value;
            }
            About::Cor(year) => {
                answer["field"] = json!(COR);
                answer["year"] = json!(year);
                if let Some(pages) = self.certificates.pages(&content.value) {
                    answer["pages"] = pages.clone();
                }
                answer["value"] = content.value;
            }
            About::Fact(fact, year) => {
                answer["fact"] = json!(fact);
                answer["year"] = json!(year);
                answer["value"] = content.value;
            }
        }
        if let Some(reason) = &row.reason {
            answer["reason"] = json!(reason);
        }
        if let Some(note) = content.note {
            answer["note"] = json!(note);
        }
        Ok(answer)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    field: Option<String>,
    #[serde(default)]
    value: Value,
    form: Option<String>,
    fact: Option<String>,
    year: Option<i32>,
    on: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    details_version: Option<i64>,
    forms_version: Option<i32>,
    facts_version: Option<i32>,
    note: Option<String>,
    items: Vec<Item>,
}

fn bad_post() -> ApiError {
    ApiError::bad_request("bad_request", BAD_POST)
}

/// The items of a post for a profile of this branch, each about one thing and
/// none twice.
fn asked(items: Vec<Item>, branch_code: &str) -> Result<Vec<(About, Value)>, ApiError> {
    let mut asked: Vec<(About, Value)> = Vec::new();
    for item in items {
        let (about, value) = match item {
            Item { field: Some(field), value, form: None, fact: None, year: None, on: None } => {
                check_suggested(&field)?;
                (About::Detail(field), value)
            }
            Item { field: None, value: Value::Null, form: Some(form), fact: None, year: Some(year), on: Some(on) } => {
                profile_forms::check_year(year)?;
                if !ReturnKey::is_family(&form) {
                    let message = "A form is named by its code without the version, such as 1701Q.";
                    return Err(ApiError::bad_request("bad_form", message));
                }
                (About::Form(form, year), json!(on))
            }
            Item { field: None, value, form: None, fact: Some(fact), year: Some(year), on: None } => {
                profile_forms::check_year(year)?;
                let value = year_facts::checked(&fact, &value, branch_code)?;
                (About::Fact(fact, year), value)
            }
            _ => return Err(bad_post()),
        };
        if asked.iter().any(|(named, _)| *named == about) {
            return Err(ApiError::bad_request(
                "bad_request",
                "Name each detail, and each form and fact of a year, once.",
            ));
        }
        asked.push((about, value));
    }
    if asked.is_empty() {
        return Err(bad_post());
    }
    Ok(asked)
}

fn note(note: Option<String>) -> Result<Option<String>, ApiError> {
    let note = note.map(|note| note.trim().to_owned()).filter(|note| !note.is_empty());
    if note.as_ref().is_some_and(|note| note.chars().count() > MAX_NOTE_CHARS || note.chars().any(char::is_control)) {
        return Err(bad_field("note", "A note is one line of at most 200 characters."));
    }
    Ok(note)
}

/// The share of the caller's own row `profile_id`, and the owner's row, while
/// it lets the caller suggest. Held until the transaction ends, so that two
/// posts of one share follow each other.
pub(crate) async fn share(tx: &mut PgConnection, firm: Uuid, profile_id: Uuid) -> Result<(Uuid, Uuid), ApiError> {
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(&format!(
        "SELECT g.id, oc.id FROM {SHARES} WHERE gc.id = $1 AND gc.account_id = $2 AND {} FOR NO KEY UPDATE OF g",
        suggests_sql()
    ))
    .bind(profile_id)
    .bind(firm)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(found) = found {
        return Ok(found);
    }
    let shared: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM {SHARES} WHERE gc.id = $1 AND gc.account_id = $2 AND gc.{}
           AND oc.status = 'approved' AND g.revoked_at IS NULL AND g.left_at IS NULL)",
        gate::LIVE_SQL
    ))
    .bind(profile_id)
    .bind(firm)
    .fetch_one(tx)
    .await?;
    if shared {
        return Err(ApiError::forbidden(
            "profile_not_shared",
            "The owner of this TIN has not shared its tax profile with you.",
        ));
    }
    Err(ApiError::not_found())
}

fn no_store(status: StatusCode, answer: Value) -> Response {
    (status, [(CACHE_CONTROL, "no-store")], Json(answer)).into_response()
}

/// `POST /api/tax-profiles/{id}/suggestions`: what the caller suggests for the
/// owner's profile, all of it or nothing.
pub async fn post(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    access::check_offered(&state, bearer.account.id).await?;
    rules::check(&state.db, bearer.account.id).await?;
    let post: Post = serde_json::from_slice(&body).map_err(|_| bad_post())?;
    let note = note(post.note)?;
    if note.is_some() {
        access::check_words(&state)?;
    }
    let key = &state.config.document_key;

    let mut tx = state.db.begin().await?;
    let (grant_id, owner_claim_id) = share(&mut tx, bearer.account.id, profile_id).await?;
    let profile = Profile::read(&mut tx, key, owner_claim_id).await?;
    let asked = asked(post.items, profile.details.key().2)?;
    let details: Vec<(&str, &Value)> = asked
        .iter()
        .filter_map(|(about, value)| match about {
            About::Detail(field) => Some((field.as_str(), value)),
            _ => None,
        })
        .collect();
    if !details.is_empty() && post.details_version.ok_or_else(bad_post)? != profile.details.version() {
        return Err(moved_on());
    }
    let names_fact = asked.iter().any(|(about, _)| matches!(about, About::Fact(..)));
    if names_fact {
        year_facts::check_shared(&mut tx, grant_id).await?;
    }
    if names_fact && post.facts_version.ok_or_else(bad_post)? != profile.facts.version {
        return Err(moved_on());
    }
    if names_fact {
        profile.facts.check_written()?;
    }
    if asked.iter().any(|(about, _)| matches!(about, About::Form(..))) {
        let version = post.forms_version.ok_or_else(bad_post)?;
        // Without a list nothing is known of the owner's forms, and one made
        // of a single suggestion would say that there are no others.
        let Some(forms) = &profile.forms else {
            return Err(ApiError::conflict("no_forms_list", "The owner's app has not sent the forms of this TIN yet."));
        };
        if version != forms.version {
            return Err(moved_on());
        }
        forms.check_written()?;
    }
    let written = if details.is_empty() { Map::new() } else { profile.details.with(&details)? };
    let mut saved = Vec::new();
    for (about, value) in &asked {
        // As it would be stored: trimmed, and null for what clears it.
        let value = match about {
            About::Detail(field) => written.get(field).cloned().unwrap_or(Value::Null),
            _ => value.clone(),
        };
        let was = profile.now(about);
        if value == was {
            return Err(ApiError::bad_request("no_change", "The tax profile says this already."));
        }
        let content = Content { value, was, note: note.clone() };
        saved.push(json!({ "id": save(&mut tx, key, grant_id, about, &content).await? }));
    }
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM profile_suggestions WHERE grant_id = $1 AND state = 'open'")
            .bind(grant_id)
            .fetch_one(&mut *tx)
            .await?;
    if open > MAX_OPEN as i64 {
        return Err(ApiError::conflict(
            "too_many_suggestions",
            "50 suggestions for this TIN wait for the owner. Take some back first.",
        ));
    }
    tx.commit().await?;
    Ok(no_store(StatusCode::CREATED, json!({ "suggestions": saved })))
}

fn moved_on() -> ApiError {
    ApiError::conflict("version_conflict", "The owner's tax profile changed. Read it again before suggesting.")
}

/// Stores one in the place of the share's open one about the same.
async fn save(
    tx: &mut PgConnection,
    key: &[u8; 32],
    grant_id: Uuid,
    about: &About,
    content: &Content,
) -> Result<Uuid, ApiError> {
    let (field, form, year) = match about {
        About::Detail(field) => (Some(field.as_str()), None, None),
        About::Form(form, year) => (None, Some(form.as_str()), Some(*year)),
        About::Cor(year) => (Some(COR), None, Some(*year)),
        About::Fact(fact, year) => (Some(fact.as_str()), None, Some(*year)),
    };
    let certificate_id: Option<Uuid> = match about {
        About::Cor(_) => serde_json::from_value(content.value.clone()).map_err(anyhow::Error::from)?,
        _ => None,
    };
    sqlx::query(
        "DELETE FROM profile_suggestions WHERE grant_id = $1 AND state = 'open' AND field IS NOT DISTINCT FROM $2
           AND form_family IS NOT DISTINCT FROM $3 AND year IS NOT DISTINCT FROM $4",
    )
    .bind(grant_id)
    .bind(field)
    .bind(form)
    .bind(year)
    .execute(&mut *tx)
    .await?;
    let id = Uuid::new_v4();
    let content = serde_json::to_vec(content).map_err(anyhow::Error::from)?;
    let (nonce, ciphertext) = crypto::seal(key, &context(id), &content)?;
    sqlx::query(
        "INSERT INTO profile_suggestions (id, grant_id, field, form_family, year, nonce, ciphertext, certificate_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(grant_id)
    .bind(field)
    .bind(form)
    .bind(year)
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(certificate_id)
    .execute(tx)
    .await?;
    Ok(id)
}

/// Stores the suggestion that `year` uses this certificate.
pub(crate) async fn suggest_cor(
    tx: &mut PgConnection,
    key: &[u8; 32],
    grant_id: Uuid,
    year: i32,
    certificate_id: Uuid,
    was: Value,
) -> Result<Uuid, ApiError> {
    save(tx, key, grant_id, &About::Cor(year), &Content { value: json!(certificate_id), was, note: None }).await
}

/// `GET /api/tax-profiles/{id}/suggestions`: on an owner's row the open ones
/// of every share, with who made each; on a shared row the caller's own, the
/// answered ones too.
pub async fn list(
    State(state): State<AppState>,
    Path(profile_id): Path<Uuid>,
    bearer: Bearer,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    access::check_offered(&state, bearer.account.id).await?;
    let key = &state.config.document_key;
    let row = own_row(&state.db, bearer.account.id, profile_id).await?;
    let mut tx = state.db.begin().await?;
    let listed = if row.status == "approved" {
        open_for_owner(&mut tx, key, profile_id).await?
    } else {
        let (grant_id, owner_claim_id) = share(&mut tx, bearer.account.id, profile_id).await?;
        let sql = format!(
            "{} AND g.id = $1 ORDER BY s.state = 'open' DESC, s.created_at DESC, s.id LIMIT {MAX_LISTED}",
            rows_sql()
        );
        let rows: Vec<Row> = sqlx::query_as(&sql).bind(grant_id).fetch_all(&mut *tx).await?;
        let profile = Profile::read(&mut tx, key, owner_claim_id).await?;
        rows.iter().map(|row| profile.json(row, key, false)).collect::<anyhow::Result<_>>()?
    };
    Ok(no_store(StatusCode::OK, json!({ "suggestions": listed })))
}

/// The open suggestions of every share of an owner's row, with who made each.
pub(crate) async fn open_for_owner(
    tx: &mut PgConnection,
    key: &[u8; 32],
    claim_id: Uuid,
) -> Result<Vec<Value>, ApiError> {
    let sql = format!("{} AND oc.id = $1 AND s.state = 'open' ORDER BY s.created_at, s.id", rows_sql());
    let rows: Vec<Row> = sqlx::query_as(&sql).bind(claim_id).fetch_all(&mut *tx).await?;
    let profile = Profile::read(tx, key, claim_id).await?;
    let mut listed = Vec::with_capacity(rows.len());
    for row in &rows {
        let mut answer = profile.json(row, key, true)?;
        answer["by"] = json!({ "grant_id": row.grant_id, "email": row.email });
        if let Some(name) = &row.firm_name {
            answer["by"]["name"] = json!(name);
        }
        listed.push(answer);
    }
    Ok(listed)
}

/// `DELETE /api/tax-profiles/{id}/suggestions/{suggestion_id}`: the caller
/// takes an open one back.
pub async fn take_back(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
) -> Result<StatusCode, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let mut tx = state.db.begin().await?;
    let owner_claim_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT g.owner_claim_id FROM profile_suggestions s JOIN claim_grants g ON g.id = s.grant_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id WHERE s.id = $1 AND gc.id = $2 AND gc.account_id = $3",
    )
    .bind(id)
    .bind(profile_id)
    .bind(bearer.account.id)
    .fetch_optional(&mut *tx)
    .await?;
    let owner_claim_id = owner_claim_id.ok_or_else(ApiError::not_found)?;
    cor::hold(&mut tx, owner_claim_id).await?;
    let gone = sqlx::query(
        "DELETE FROM profile_suggestions s USING claim_grants g, tin_claims gc
         WHERE s.id = $1 AND s.state = 'open' AND g.id = s.grant_id AND gc.id = g.grantee_claim_id
           AND gc.id = $2 AND gc.account_id = $3",
    )
    .bind(id)
    .bind(profile_id)
    .bind(bearer.account.id)
    .execute(&mut *tx)
    .await?;
    if gone.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    cor::drop_unkept(&mut tx, owner_claim_id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    answer: String,
    reason: Option<String>,
}

/// The owner's answer to one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Approve,
    Decline,
    /// A filed return fixes the fact, as the owner's app says.
    DeclineLocked,
}

/// `POST /api/tax-profiles/{id}/suggestions/{suggestion_id}/answer`: the owner
/// approves one, which writes it into the profile as the owner's own write
/// does, or declines it.
pub async fn answer(
    State(state): State<AppState>,
    Path((profile_id, id)): Path<(Uuid, Uuid)>,
    bearer: Bearer,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let bad =
        || ApiError::bad_request("bad_request", "answer is approve or decline, a decline with reason locked or none.");
    let asked: Answer = serde_json::from_slice(&body).map_err(|_| bad())?;
    let verdict = match (asked.answer.as_str(), asked.reason.as_deref()) {
        ("approve", None) => Verdict::Approve,
        ("decline", None) => Verdict::Decline,
        ("decline", Some("locked")) => Verdict::DeclineLocked,
        _ => return Err(bad()),
    };
    let answer = decide(&state, bearer.account.id, (profile_id, id), verdict, bearer.grant_id).await?;
    Ok(no_store(StatusCode::OK, answer))
}

/// The owner's answer, from the app or My TINs, by the sign-in `written_by`.
pub(crate) async fn decide(
    state: &AppState,
    owner: Uuid,
    (profile_id, id): (Uuid, Uuid),
    verdict: Verdict,
    written_by: Uuid,
) -> Result<Value, ApiError> {
    access::check_offered(state, owner).await?;
    let key = &state.config.document_key;
    if own_row(&state.db, owner, profile_id).await?.status != "approved" {
        return Err(ApiError::not_found());
    }
    let mut tx = state.db.begin().await?;
    let mut profile = Profile::hold(&mut tx, key, profile_id).await?;
    let sql = format!("{} AND s.id = $1 AND oc.id = $2 FOR UPDATE OF s", rows_sql());
    let found: Option<Row> = sqlx::query_as(&sql).bind(id).bind(profile_id).fetch_optional(&mut *tx).await?;
    let mut row = found.ok_or_else(ApiError::not_found)?;
    if row.state != "open" {
        return Err(ApiError::conflict("already_answered", "This suggestion was answered already."));
    }
    let mut answer = json!({});
    if verdict == Verdict::Approve {
        let content = row.content(key)?;
        let about = row.about();
        let now = profile.now(&about);
        // What the profile says already, by another one or by the owner's own
        // write, is approved without a new version.
        let done = now == content.value;
        if !done && now != content.was {
            return Err(ApiError::WithFields {
                status: StatusCode::CONFLICT,
                code: "suggestion_stale",
                message: "Your tax profile changed since this was suggested. It can only be declined.".to_owned(),
                fields: Map::from_iter([("suggestion".to_owned(), profile.json(&row, key, true)?)]),
            });
        }
        match &about {
            About::Detail(field) => {
                if !done {
                    let fields = profile.details.with(&[(field, &content.value)])?;
                    if !profile.details.write(&mut tx, key, fields, written_by).await? {
                        return Err(profile.details.conflict(true));
                    }
                }
                answer["details"] = profile.details.json();
            }
            About::Form(..) if done => answer["forms"] = profile_forms::answer(profile.forms.as_ref()),
            About::Form(form, year) => {
                let forms = profile.forms.as_ref().ok_or_else(ApiError::not_found)?;
                forms.check_written()?;
                let years = profile_forms::with(&forms.years, *year, form, content.value == true)?;
                let written = profile_forms::write(&mut *tx, profile.details.key(), forms.version, &years).await?;
                if written.is_none() {
                    let current = Profile::read(&mut tx, key, profile_id).await?.forms;
                    return Err(profile_forms::version_conflict(current.as_ref()));
                }
                profile.forms = written;
                answer["forms"] = profile_forms::answer(profile.forms.as_ref());
            }
            About::Cor(year) => {
                if !done {
                    let certificate = serde_json::from_value(content.value).map_err(anyhow::Error::from)?;
                    cor::use_for(&mut tx, profile_id, *year, certificate).await?;
                    profile.certificates = Certificates::read(&mut tx, profile_id).await?;
                }
                answer["cor"] = profile.certificates.json();
            }
            About::Fact(fact, year) => {
                if !done {
                    let years = profile.facts.with(*year, fact, &content.value)?;
                    if !profile.facts.write(&mut *tx, key, profile.details.key(), years).await? {
                        return Err(YearFacts::read(&mut *tx, key, profile.details.key()).await?.conflict());
                    }
                }
                answer["facts"] = profile.facts.json();
            }
        }
    }
    let state_now = if verdict == Verdict::Approve { "approved" } else { "declined" };
    let reason = (verdict == Verdict::DeclineLocked).then_some("locked");
    row.answered_at = sqlx::query_scalar(
        "UPDATE profile_suggestions SET state = $2, reason = $3, answered_at = now() WHERE id = $1 RETURNING answered_at",
    )
    .bind(id)
    .bind(state_now)
    .bind(reason)
    .fetch_one(&mut *tx)
    .await?;
    state_now.clone_into(&mut row.state);
    row.reason = reason.map(str::to_owned);
    answer["suggestion"] = profile.json(&row, key, true)?;
    cor::drop_unkept(&mut tx, profile_id).await?;
    tx.commit().await?;
    tracing::info!(suggestion = %id, grant = %row.grant_id, state = state_now, "a suggestion for a tax profile was answered");
    Ok(answer)
}

/// How many open ones wait for the owner on each of these rows of the account.
pub async fn open_on(db: &PgPool, account_id: Uuid, rows: &[Uuid]) -> sqlx::Result<Vec<(Uuid, i64)>> {
    sqlx::query_as(&format!(
        "SELECT oc.id, count(*) FROM {SHARES} JOIN profile_suggestions s ON s.grant_id = g.id
         WHERE oc.id = ANY($1) AND oc.account_id = $2 AND s.state = 'open' AND {} GROUP BY oc.id",
        suggests_sql()
    ))
    .bind(rows)
    .bind(account_id)
    .fetch_all(db)
    .await
}

/// The hourly upkeep: answered ones go after 90 days, and all of a share once
/// it ended.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "DELETE FROM profile_suggestions s WHERE s.answered_at < now() - interval '90 days'
           OR NOT EXISTS (SELECT 1 FROM {SHARES} WHERE g.id = s.grant_id AND g.revoked_at IS NULL AND g.left_at IS NULL
                            AND oc.{live} AND gc.{live})",
        live = gate::LIVE_SQL
    ))
    .execute(db)
    .await?;
    Ok(())
}
