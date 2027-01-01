//! The question a TIN's owner answers about each firm that files for it as for a
//! client ([`crate::account::clients`]): let it go on, choose form by form, end
//! it, or say that the firm is not theirs.
//!
//! Nothing is written when a TIN becomes active: a question is a client's live line
//! beside the active row of the same TIN, read when it is asked for. So an approval
//! never waits for it, and one that staff take back leaves the line as it was.

use std::collections::{BTreeMap, HashMap};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::account::access::{self, Access, Level, Wish};
use crate::account::accounts::Account;
use crate::account::blocks;
use crate::account::client_notes;
use crate::account::clients::{self, ANSWER_DUE, Ended, OWNER, ROW};
use crate::account::firms;
use crate::account::oauth::Bearer;
use crate::account::profile_forms::{self, Listed};
use crate::account::rules;
use crate::account::sharing::{self, Audit};
use crate::base::config::ManagedTins;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::sender::identity::ReturnKey;

/// The lines `m` of the firms' rows `c` (account `a`) that ask the owner's active
/// row `o`. Nothing is asked between two accounts of which one blocked the other, and the
/// firm's sending waits as for a late answer.
pub(super) fn asking_sql(switch: ManagedTins) -> String {
    format!(
        "managed_tins m JOIN tin_claims c ON c.id = m.claim_id AND m.ended_at IS NULL AND {ROW}
         JOIN accounts a ON a.id = c.account_id AND {}
         JOIN tin_claims o ON {OWNER} AND {}",
        clients::offered_sql(switch),
        blocks::none_between("o", "c")
    )
}

/// How many questions wait on these rows, those with none left out.
pub async fn open_on(db: impl PgExecutor<'_>, rows: &[Uuid], switch: ManagedTins) -> sqlx::Result<HashMap<Uuid, i64>> {
    let counts: Vec<(Uuid, i64)> = sqlx::query_as(&format!(
        "SELECT o.id, count(*) FROM {} WHERE o.id = ANY($1) GROUP BY o.id",
        asking_sql(switch)
    ))
    .bind(rows)
    .fetch_all(db)
    .await?;
    Ok(counts.into_iter().collect())
}

/// One firm that files for the owner's TIN.
#[derive(Debug, sqlx::FromRow)]
pub struct Question {
    pub id: Uuid,
    pub firm_name: Option<String>,
    /// The name of its own business TIN, which Buwiz checked.
    pub registered_name: Option<String>,
    pub email: String,
    pub since: OffsetDateTime,
    pub answer_due_at: OffsetDateTime,
    /// Where the firm's sending stands, as its own row says.
    pub state: String,
    /// The forms it filed for the TIN and how many of each.
    #[sqlx(json)]
    pub filed: Vec<Filed>,
}

#[derive(Debug, Deserialize)]
pub struct Filed {
    pub form: String,
    pub count: i64,
}

impl Question {
    /// The forms to choose among: what the firm filed, marked, and the others of
    /// the owner's tax profile, or every form while that names none.
    pub fn choice(&self, listed: Option<&Listed>) -> Vec<(String, bool)> {
        let mut forms: BTreeMap<String, bool> = match listed {
            Some(listed) => listed.forms().map(|form| (form.to_owned(), false)).collect(),
            None => ReturnKey::families().into_iter().map(|form| (form.to_owned(), false)).collect(),
        };
        forms.extend(self.filed.iter().map(|filed| (filed.form.clone(), true)));
        forms.into_iter().collect()
    }
}

/// The questions on the owner's active row, the oldest first.
pub async fn on_row(db: &PgPool, owner_claim_id: Uuid, switch: ManagedTins) -> sqlx::Result<Vec<Question>> {
    sqlx::query_as(&format!(
        "SELECT m.id, a.firm_name, a.email, m.started_at AS since, {ANSWER_DUE} AS answer_due_at, {} AS state,
                (SELECT fc.registered_name FROM tin_claims fc
                 WHERE fc.id = m.firm_claim_id AND fc.status = 'approved') AS registered_name,
                (SELECT coalesce(json_agg(json_build_object('form', f.form_family, 'count', f.n) ORDER BY f.form_family), '[]')
                 FROM (SELECT form_family, count(*) AS n FROM filed_returns r
                       WHERE r.owner_claim_id = c.id AND r.managed_id IS NOT NULL
                         AND r.state IN ('filed', 'confirmed', 'maybe')
                       GROUP BY form_family) f) AS filed
         FROM {} WHERE o.id = $1 ORDER BY m.started_at, m.id",
        clients::state_sql(switch),
        asking_sql(switch)
    ))
    .bind(owner_claim_id)
    .fetch_all(db)
    .await
}

/// What the owner says about a firm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It goes on as before: a managed share.
    Manage,
    /// These forms at these levels, and the tax profile or not.
    Forms(Access),
    End,
    /// The firm is not theirs: Buwiz stops the firm and looks at it.
    NotHired,
}

/// How an answer ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    /// With the share it made, if any.
    Done(Option<Uuid>),
    /// It was answered before, on another device perhaps, and how.
    Before(&'static str),
    /// There is no such question for this account.
    Gone,
    /// The row's 20 live shares are all taken.
    TooMany,
}

/// The owner's answer: the line ends and the share starts in one transaction,
/// so the firm is without neither. `year_facts` is the owner's word on the tax facts of
/// the years, if the page asked for it.
pub async fn answer(
    state: &AppState,
    owner: &Account,
    owner_claim_id: Uuid,
    question: Uuid,
    answer: &Answer,
    year_facts: Option<bool>,
) -> Result<Answered, ApiError> {
    if matches!(answer, Answer::Manage | Answer::Forms(_)) {
        access::check_offered(state, owner.id).await?;
    }
    let mut tx = state.db.begin().await?;
    // The order of everybody who takes these locks: the firm's account, as staff
    // who decide about it, its open ask, as the answer to that, then the owner's
    // row and the line, as every share that is made.
    if *answer == Answer::NotHired {
        sqlx::query(
            "SELECT 1 FROM accounts a JOIN tin_claims c ON c.account_id = a.id JOIN managed_tins m ON m.claim_id = c.id
             WHERE m.id = $1 FOR UPDATE OF a",
        )
        .bind(question)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "SELECT 1 FROM claim_access_requests r JOIN managed_tins m ON m.claim_id = r.claim_id
         JOIN tin_claims o ON o.id = r.owner_claim_id AND o.account_id = $3
         WHERE m.id = $1 AND o.id = $2 AND r.state = 'open' FOR UPDATE OF r",
    )
    .bind(question)
    .bind(owner_claim_id)
    .bind(owner.id)
    .execute(&mut *tx)
    .await?;
    let row: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM tin_claims WHERE id = $1 AND account_id = $2 AND status = 'approved' FOR UPDATE",
    )
    .bind(owner_claim_id)
    .bind(owner.id)
    .fetch_optional(&mut *tx)
    .await?;
    if row.is_none() {
        return Ok(Answered::Gone);
    }
    let line: Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(&format!(
        "SELECT c.id, c.account_id, m.ended_as
         FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id JOIN accounts a ON a.id = c.account_id AND {}
         JOIN tin_claims o ON {OWNER} AND (m.ended_at IS NOT NULL OR {})
         WHERE m.id = $1 AND o.id = $2
           AND ((m.ended_at IS NULL AND {ROW}) OR m.ended_at >= o.decided_at)
         FOR UPDATE OF m",
        clients::offered_sql(state.config.managed_tins),
        blocks::none_between("o", "c")
    ))
    .bind(question)
    .bind(owner_claim_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((claim_id, firm, ended_as)) = line else { return Ok(Answered::Gone) };
    match ended_as.as_deref() {
        None => {}
        Some("managed") => return Ok(Answered::Before("manage")),
        Some("forms") => return Ok(Answered::Before("forms")),
        Some("ended") => return Ok(Answered::Before("end")),
        Some("not_hired") => return Ok(Answered::Before("not_hired")),
        // The firm stopped, or staff did.
        Some(_) => return Ok(Answered::Gone),
    }
    let (access, ended) = match answer {
        Answer::Manage => (Some(&Access::Managed), None),
        Answer::Forms(access) => {
            // What the firm filed may be chosen beside the owner's own forms.
            let filed: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT form_family FROM filed_returns
                 WHERE owner_claim_id = $1 AND managed_id IS NOT NULL AND state IN ('filed', 'confirmed', 'maybe')",
            )
            .bind(claim_id)
            .fetch_all(&mut *tx)
            .await?;
            let filed =
                Access::Forms { forms: filed.into_iter().map(|form| (form, Level::File)).collect(), profile: false };
            let listed = profile_forms::listed(&mut *tx, owner_claim_id).await?;
            access.check_listed(Some(&filed), listed.as_ref())?;
            (Some(access), None)
        }
        Answer::End => (None, Some(Ended::Ended)),
        Answer::NotHired => (None, Some(Ended::NotHired)),
    };
    let grant_id = match access {
        Some(access) => match sharing::share_new(&mut tx, owner_claim_id, claim_id, access).await? {
            Some(grant_id) => Some(grant_id),
            None => return Ok(Answered::TooMany),
        },
        None => None,
    };
    if let Some(grant_id) = grant_id {
        access::store_facts(&mut tx, grant_id, year_facts).await?;
    }
    if let Some(ended) = ended {
        clients::end(&mut *tx, claim_id, ended).await?;
    }
    let detail = match answer {
        Answer::Manage | Answer::Forms(_) => access.map(Access::summary).unwrap_or_default(),
        Answer::End => "ended".to_owned(),
        Answer::NotHired => "not_hired".to_owned(),
    };
    let line = || Audit {
        owner_account_id: Some(owner.id),
        grantee_account_id: Some(firm),
        owner_claim_id: Some(owner_claim_id),
        grantee_claim_id: Some(claim_id),
        grant_id,
        detail: detail.clone(),
        ..Audit::default()
    };
    sharing::audit(&mut *tx, "answered", line()).await?;
    // What the firm asked for meanwhile is answered with it.
    sharing::answer_ask(&mut tx, access.map_or("declined", Access::role), access.map(Access::json).as_ref(), line())
        .await?;
    if *answer == Answer::NotHired {
        // Read again by the owner's apps, now with its mark.
        sqlx::query("UPDATE filed_returns SET changed_at = now() WHERE owner_claim_id = $1 AND managed_id IS NOT NULL")
            .bind(claim_id)
            .execute(&mut *tx)
            .await?;
    }
    let frozen = *answer == Answer::NotHired && firms::freeze_reported(&mut tx, firm).await?;
    tx.commit().await?;
    tracing::info!(%question, account = %owner.id, "a firm's question answered");
    client_notes::soon(state);
    if frozen {
        let state = state.clone();
        tokio::spawn(async move { firms::mail_frozen(&state, firm).await });
    }
    Ok(Answered::Done(grant_id))
}

/// `GET /api/tax-profiles/{id}/firm-questions`.
pub async fn list(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    sharing::own_row(&state.db, bearer.account.id, claim_id).await?;
    let questions: Vec<Value> = on_row(&state.db, claim_id, state.config.managed_tins)
        .await?
        .into_iter()
        .map(|question| {
            let filed: Vec<Value> =
                question.filed.iter().map(|filed| json!({ "form": filed.form, "count": filed.count })).collect();
            json!({
                "id": question.id,
                "firm_name": question.firm_name,
                "registered_name": question.registered_name,
                "email": question.email,
                "since": question.since.unix_timestamp(),
                "filed": filed,
                "answer_due_at": question.answer_due_at.unix_timestamp(),
            })
        })
        .collect();
    Ok(Json(json!({ "questions": questions })).into_response())
}

#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
    #[serde(flatten)]
    wish: Wish,
}

impl AnswerBody {
    fn read(self) -> Result<Answer, ApiError> {
        Ok(match self.answer.as_str() {
            "manage" => Answer::Manage,
            "end" => Answer::End,
            "not_hired" => Answer::NotHired,
            "forms" => match self.wish.access("nothing_allowed")? {
                Some(access @ Access::Forms { .. }) => Answer::Forms(access),
                Some(_) => return Err(ApiError::bad_request("bad_request", "Send the forms, or answer manage.")),
                None => {
                    return Err(ApiError::bad_request(
                        "nothing_allowed",
                        "Choose at least one form, or the tax profile.",
                    ));
                }
            },
            _ => return Err(ApiError::bad_request("bad_request", "answer is manage, forms, end or not_hired.")),
        })
    }
}

/// What the owner chose on My TINs, read as an app's answer: `answer`, and for
/// `forms` a level by `form_` and the form, empty for nothing, and `profile`.
pub fn read_web(fields: Vec<(String, String)>) -> Result<Answer, ApiError> {
    let mut said = String::new();
    let mut forms = Vec::new();
    let mut profile = false;
    for (name, value) in fields {
        match name.strip_prefix("form_") {
            Some(form) if !value.is_empty() => forms.push(json!({ "form": form, "level": value })),
            Some(_) => {}
            None if name == "answer" => said = value,
            None => profile |= name == "profile",
        }
    }
    let body = json!({ "answer": said, "forms": forms, "profile": profile });
    let body: AnswerBody = serde_json::from_value(body).map_err(|error| ApiError::Internal(error.into()))?;
    body.read()
}

/// `POST /api/tax-profiles/{id}/firm-questions/{question}/answer`: `200` with the
/// share that was made, or null.
pub async fn answer_app(
    State(state): State<AppState>,
    bearer: Bearer,
    Path((claim_id, question)): Path<(Uuid, Uuid)>,
    body: Bytes,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    sharing::practice_check(&state.db, bearer.account.id).await?;
    let body: AnswerBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("bad_request", "Send a JSON object with answer."))?;
    let year_facts = body.wish.year_facts;
    let said = body.read()?;
    if matches!(said, Answer::Manage | Answer::Forms(_)) {
        access::check_offered(&state, bearer.account.id).await?;
        rules::check(&state.db, bearer.account.id).await?;
    }
    match answer(&state, &bearer.account, claim_id, question, &said, year_facts).await? {
        Answered::Done(None) => Ok(Json(json!({ "grant": null })).into_response()),
        Answered::Done(Some(grant_id)) => {
            let grant = sharing::grant_of(&state, bearer.account.id, grant_id).await?;
            Ok(Json(json!({ "grant": grant })).into_response())
        }
        Answered::Before(said) => Err(ApiError::WithFields {
            status: StatusCode::CONFLICT,
            code: "already_answered",
            message: "This was answered already.".to_owned(),
            fields: Map::from_iter([("answer".to_owned(), json!(said))]),
        }),
        Answered::Gone => Err(ApiError::not_found()),
        Answered::TooMany => {
            Err(ApiError::conflict("too_many_shares", "This TIN is shared with too many accounts already."))
        }
    }
}
