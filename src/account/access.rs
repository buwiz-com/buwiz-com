//! What a share allows, form by form (docs/relay-protocol.md, section 10):
//! the forms and their levels (`grant_forms`), the tax profile, and whether
//! the share is a managed one. A share made before this is `legacy`: the
//! whole TIN at its `role`.
//!
//! What is stored always holds, whatever `SHARING_FORMS` says; the setting
//! decides who is told of it.

use std::collections::HashMap;

use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::base::config::SharingForms;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::sender::identity::ReturnKey;

/// Whether sharing by form is offered to the account (`SHARING_FORMS`).
/// Never to a practice account, which shares nothing.
pub async fn offered(state: &AppState, account_id: Uuid) -> sqlx::Result<bool> {
    let tests_only = match state.config.sharing_forms {
        SharingForms::Off => return Ok(false),
        SharingForms::Test => true,
        SharingForms::On => false,
    };
    sqlx::query_scalar("SELECT fixed_code_hash IS NULL AND (test_account OR NOT $2) FROM accounts WHERE id = $1")
        .bind(account_id)
        .bind(tests_only)
        .fetch_one(&state.db)
        .await
}

/// What one share allows.
pub struct Access {
    kind: String,
    profile: bool,
    /// By code; empty unless the share is by form.
    forms: Vec<(String, String)>,
}

impl Access {
    pub fn is_legacy(&self) -> bool {
        self.kind == "legacy"
    }

    pub fn json(&self) -> Value {
        let mut json = json!({ "kind": self.kind, "profile": self.profile });
        if self.kind == "forms" {
            json["forms"] = self
                .forms
                .iter()
                .map(|(form, level)| json!({ "form": form, "level": level }))
                .collect::<Vec<_>>()
                .into();
        }
        json
    }
}

/// What each of these shares allows.
pub async fn of_grants(db: &PgPool, grants: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Access>> {
    type Row = (Uuid, String, bool, Vec<String>, Vec<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT g.id, g.access, g.profile,
                coalesce(array_agg(f.form_family ORDER BY f.form_family) FILTER (WHERE f.level IS NOT NULL), '{}'),
                coalesce(array_agg(f.level ORDER BY f.form_family) FILTER (WHERE f.level IS NOT NULL), '{}')
         FROM claim_grants g LEFT JOIN grant_forms f ON f.grant_id = g.id
         WHERE g.id = ANY($1) GROUP BY g.id",
    )
    .bind(grants)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, profile, forms, levels)| {
            (id, Access { kind, profile, forms: forms.into_iter().zip(levels).collect() })
        })
        .collect())
}

/// The condition on a share `g` that lets a return of `form` be sent, an SQL
/// text without the version. Asked beside `g.role = 'file'`.
pub fn may_file_sql(form: &str) -> String {
    format!(
        "(g.access <> 'forms' OR EXISTS (
            SELECT 1 FROM grant_forms gf WHERE gf.grant_id = g.id AND gf.form_family = {form} AND gf.level = 'file'))"
    )
}

/// The form of a stored `form_type` without its version, in SQL: what
/// [`ReturnKey::family_of`] does.
pub fn family_sql(form_type: &str) -> String {
    format!("regexp_replace({form_type}, '[vV][0-9]{{4}}[A-Za-z]?$', '')")
}

/// The refusal of a form the owner has not allowed to be filed. Its code is
/// one that every app reads as final.
pub const FORM_NOT_SHARED_CODE: &str = "tin_view_only";
pub const FORM_NOT_SHARED_MESSAGE: &str = "The owner of this TIN has not allowed you to file this form.";

/// Whether the claim, one that can send, may send this form: its own active
/// TIN sends every form, a shared one those the share has at `file`.
pub async fn may_file(db: impl PgExecutor<'_>, claim_id: Uuid, form_type: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM tin_claims c WHERE c.id = $1 AND c.status = 'approved')
             OR EXISTS (SELECT 1 FROM claim_grants g
                        JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved' AND oc.paused_at IS NULL
                        JOIN accounts oa ON oa.id = oc.account_id AND oa.banned_at IS NULL
                        WHERE g.grantee_claim_id = $1 AND g.role = 'file' AND g.revoked_at IS NULL AND g.left_at IS NULL
                          AND {})",
        may_file_sql("$2")
    ))
    .bind(claim_id)
    .bind(ReturnKey::family_of(form_type))
    .fetch_one(db)
    .await
}

/// `Ok`, or the `403` for a form the share does not let this claim file.
pub async fn check_form(db: impl PgExecutor<'_>, claim_id: Uuid, form_type: &str) -> Result<(), ApiError> {
    if may_file(db, claim_id, form_type).await? {
        return Ok(());
    }
    Err(ApiError::WithFields {
        status: StatusCode::FORBIDDEN,
        code: FORM_NOT_SHARED_CODE,
        message: FORM_NOT_SHARED_MESSAGE.to_owned(),
        fields: Map::from_iter([
            ("reason".to_owned(), json!("form_not_shared")),
            ("form".to_owned(), json!(ReturnKey::family_of(form_type))),
        ]),
    })
}
