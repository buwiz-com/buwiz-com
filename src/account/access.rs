//! What a share allows, form by form (docs/relay-protocol.md, section 10):
//! the forms and their levels (`grant_forms`), the tax profile, and whether
//! the share is a managed one. A share made before this is `legacy`: the
//! whole TIN at its `role`.
//!
//! What is stored always holds, whatever `SHARING_FORMS` says; the setting
//! decides who is told of it.

use std::collections::{BTreeMap, HashMap};

use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

use crate::account::profile_forms::Listed;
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

/// The `403` of a call that names forms, for an account that is not offered
/// them.
pub async fn check_offered(state: &AppState, account_id: Uuid) -> Result<(), ApiError> {
    if offered(state, account_id).await? {
        return Ok(());
    }
    Err(ApiError::forbidden("sharing_forms_off", "Sharing form by form is not available for this account."))
}

/// The `403` of words of a person's own for another account, while `SHARING_WORDS` is off.
pub fn check_words(state: &AppState) -> Result<(), ApiError> {
    if state.config.sharing_words {
        return Ok(());
    }
    Err(ApiError::forbidden("words_off", "A name or a note of your own is not available."))
}

/// What a share lets be done with a form. Each includes the ones before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    View,
    Prepare,
    File,
}

impl Level {
    pub fn parse(raw: &str) -> Option<Self> {
        [Self::View, Self::Prepare, Self::File].into_iter().find(|level| level.name() == raw)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Prepare => "prepare",
            Self::File => "file",
        }
    }
}

/// What one share allows, or what an ask or an invite is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// The whole TIN at the role, 'view' or 'file', with its tax profile.
    Legacy { role: String },
    /// These forms by their code without the version, and the tax profile or
    /// not.
    Forms { forms: BTreeMap<String, Level>, profile: bool },
    /// Every form at [`Level::File`], and the tax profile.
    Managed,
}

impl Access {
    /// Whether it shows the certificates of registration: with the tax profile,
    /// but never on a share from before there were any.
    pub fn shows_cor(&self) -> bool {
        matches!(self, Self::Managed | Self::Forms { profile: true, .. })
    }

    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy { .. })
    }

    /// Whether a return of any form may be prepared in the owner's account.
    pub fn prepares(&self) -> bool {
        match self {
            Self::Legacy { .. } => false,
            Self::Forms { forms, .. } => forms.values().any(|level| *level >= Level::Prepare),
            Self::Managed => true,
        }
    }

    /// What an app that does not know forms reads.
    pub fn role(&self) -> &str {
        match self {
            Self::Legacy { role } => role,
            Self::Forms { forms, .. } if !forms.values().any(|level| *level == Level::File) => "view",
            Self::Forms { .. } | Self::Managed => "file",
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Legacy { .. } => json!({ "kind": "legacy", "profile": true }),
            Self::Managed => json!({ "kind": "managed", "profile": true }),
            Self::Forms { forms, profile } => {
                let forms: Vec<Value> =
                    forms.iter().map(|(form, level)| json!({ "form": form, "level": level.name() })).collect();
                json!({ "kind": "forms", "profile": profile, "forms": forms })
            }
        }
    }

    /// [`Access::json`] of an ask or an invite, read back; None of one of an
    /// app that does not know forms. One that cannot be read is an error,
    /// never the whole TIN.
    pub fn stored(json: Option<&Value>) -> sqlx::Result<Option<Self>> {
        let Some(json) = json else { return Ok(None) };
        let read = || match json["kind"].as_str()? {
            "managed" => Some(Self::Managed),
            "forms" => {
                let forms = json["forms"].as_array()?.iter();
                let forms = forms
                    .map(|line| Some((line["form"].as_str()?.to_owned(), Level::parse(line["level"].as_str()?)?)))
                    .collect::<Option<_>>()?;
                Some(Self::Forms { forms, profile: json["profile"] == true })
            }
            _ => None,
        };
        match read() {
            Some(access) => Ok(Some(access)),
            None => Err(sqlx::Error::Decode("an ask or an invite whose forms cannot be read".into())),
        }
    }

    /// The audit's words for it.
    pub fn summary(&self) -> String {
        match self {
            Self::Legacy { role } => role.clone(),
            Self::Managed => "managed".to_owned(),
            Self::Forms { forms, profile } => {
                let forms = forms.iter().map(|(form, level)| format!("{form}:{}", level.name()));
                forms.chain(profile.then(|| "profile".to_owned())).collect::<Vec<_>>().join(",")
            }
        }
    }

    /// As the website says it to the owner.
    pub fn words(&self) -> String {
        match self {
            Self::Legacy { role } => role.clone(),
            Self::Managed => "every form and the tax profile".to_owned(),
            Self::Forms { forms, profile } => {
                let forms = forms.iter().map(|(form, level)| format!("{form} ({})", level.name()));
                forms.chain(profile.then(|| "the tax profile".to_owned())).collect::<Vec<_>>().join(", ")
            }
        }
    }

    /// What of this is above what `has` allows, or None. A `legacy` side
    /// says nothing of single forms: against one, all of this is above.
    pub fn beyond(&self, has: &Self) -> Option<Self> {
        match (self, has) {
            (Self::Forms { .. } | Self::Managed, Self::Managed) => None,
            (Self::Forms { forms, profile }, Self::Forms { forms: allowed, profile: allows_profile }) => {
                let forms: BTreeMap<_, _> = forms
                    .iter()
                    .filter(|(form, level)| allowed.get(*form).is_none_or(|has| has < *level))
                    .map(|(form, level)| (form.clone(), *level))
                    .collect();
                let profile = *profile && !allows_profile;
                (profile || !forms.is_empty()).then_some(Self::Forms { forms, profile })
            }
            _ => Some(self.clone()),
        }
    }

    /// Both together, each form at the higher level.
    pub fn merged(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Forms { forms, profile }, Self::Forms { forms: more, profile: more_profile }) => {
                let mut forms = forms.clone();
                for (form, level) in more {
                    let held = forms.entry(form.clone()).or_insert(*level);
                    *held = (*held).max(*level);
                }
                Self::Forms { forms, profile: *profile || *more_profile }
            }
            (_, Self::Managed) | (Self::Managed, _) => Self::Managed,
            _ => self.clone(),
        }
    }

    /// Whether anything is named by both.
    pub fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Forms { forms, profile }, Self::Forms { forms: others, profile: other_profile }) => {
                (*profile && *other_profile) || forms.keys().any(|form| others.contains_key(form))
            }
            (Self::Legacy { .. }, _) | (_, Self::Legacy { .. }) => false,
            // Everything has every form in it.
            _ => true,
        }
    }

    /// `Ok`, or the `400` for a form that is not in the owner's profile. One
    /// may stay at the level the share `has` it, or go lower.
    pub fn check_listed(&self, has: Option<&Self>, listed: Option<&Listed>) -> Result<(), ApiError> {
        let (Self::Forms { forms, .. }, Some(listed)) = (self, listed) else { return Ok(()) };
        let held = |form: &str| match has? {
            Self::Forms { forms, .. } => forms.get(form).copied(),
            Self::Managed => Some(Level::File),
            Self::Legacy { role } => Level::parse(role),
        };
        match forms.iter().find(|(form, level)| !listed.has(form) && held(form) < Some(**level)) {
            None => Ok(()),
            Some((form, _)) => Err(ApiError::WithFields {
                status: StatusCode::BAD_REQUEST,
                code: "form_not_in_profile",
                message: "This form is not in the tax profile. Add it there first.".to_owned(),
                fields: Map::from_iter([("form".to_owned(), json!(form))]),
            }),
        }
    }

    /// The same forms, to view alone.
    fn viewing(&self) -> Self {
        match self {
            Self::Forms { forms, profile } => {
                Self::Forms { forms: forms.keys().map(|form| (form.clone(), Level::View)).collect(), profile: *profile }
            }
            Self::Legacy { .. } | Self::Managed => Self::Legacy { role: "view".to_owned() },
        }
    }
}

#[derive(Deserialize)]
struct WishedForm {
    form: String,
    level: String,
}

/// The forms, the tax profile or everything, as a call names them.
#[derive(Default, Deserialize)]
pub struct Wish {
    forms: Option<Vec<WishedForm>>,
    profile: Option<bool>,
    managed: Option<bool>,
    /// The owner's yes, where the tax profile is shared, to keeping the tax facts of
    /// each year online for it. None of an app that did not ask.
    pub year_facts: Option<bool>,
}

impl Wish {
    /// What it names; None of a body that names neither, as an app sends that
    /// does not know forms. `nothing` is the code of one that comes to
    /// nothing.
    pub fn access(self, nothing: &'static str) -> Result<Option<Access>, ApiError> {
        if self.forms.is_none() && self.profile.is_none() && self.managed.is_none() {
            return Ok(None);
        }
        let named = self.forms.unwrap_or_default();
        if self.managed == Some(true) {
            if !named.is_empty() {
                return Err(ApiError::bad_request("bad_request", "Send managed, or the forms, not both."));
            }
            return Ok(Some(Access::Managed));
        }
        let mut forms = BTreeMap::new();
        for WishedForm { form, level } in named {
            let level = Level::parse(&level)
                .ok_or(ApiError::bad_request("bad_level", "A form's level is view, prepare or file."))?;
            if !ReturnKey::is_family(&form) {
                return Err(ApiError::bad_request(
                    "bad_form",
                    "A form is named by its code without the version, such as 1701Q.",
                ));
            }
            if forms.insert(form, level).is_some() {
                return Err(ApiError::bad_request("bad_form", "A form is named once."));
            }
        }
        let profile = self.profile == Some(true);
        if forms.is_empty() && !profile {
            return Err(ApiError::bad_request(nothing, "Choose at least one form, or the tax profile."));
        }
        Ok(Some(Access::Forms { forms, profile }))
    }
}

/// The owner's answer to an ask for `asked` (None: by an app that does not
/// know forms): what is allowed now, or None for a decline.
///
/// `view` and `file` are the words of apps that do not know forms: `file`
/// allows what was asked, `view` the same forms to view alone. One word never
/// makes a share managed, and never allows a part unsaid: with a form that is
/// not in the owner's profile (`listed`) the ask is answered in the app.
pub fn answered(
    answer: &str,
    wish: Wish,
    asked: Option<&Access>,
    listed: Option<&Listed>,
) -> Result<Option<Access>, ApiError> {
    let in_app = || ApiError::bad_request("bad_request", "Answer this request in the newest Buwiz Forms.");
    let all_listed = |allowed: Access| match allowed.check_listed(None, listed) {
        Ok(()) => Ok(allowed),
        Err(_) => Err(in_app()),
    };
    Ok(Some(match (answer, asked) {
        ("decline", _) => return Ok(None),
        ("view" | "file", None) => Access::Legacy { role: answer.to_owned() },
        ("view", Some(asked)) => all_listed(asked.viewing())?,
        ("file", Some(Access::Managed)) => return Err(in_app()),
        ("file", Some(asked)) => all_listed(asked.clone())?,
        ("allow", asked) => {
            let allowed = wish
                .access("nothing_allowed")?
                .ok_or(ApiError::bad_request("nothing_allowed", "Choose at least one form, or the tax profile."))?;
            let above = match asked {
                Some(asked) => allowed.beyond(asked).is_some(),
                None => allowed == Access::Managed,
            };
            if above {
                return Err(ApiError::bad_request("above_what_was_asked", "That is more than was asked for."));
            }
            allowed.check_listed(None, listed)?;
            allowed
        }
        _ => return Err(ApiError::bad_request("bad_request", "answer is decline, allow, view or file.")),
    }))
}

/// What each of these shares allows.
pub async fn of_grants(db: impl PgExecutor<'_>, grants: &[Uuid]) -> sqlx::Result<HashMap<Uuid, Access>> {
    type Row = (Uuid, String, String, bool, Vec<String>, Vec<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT g.id, g.access, g.role, g.profile,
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
        .map(|(id, kind, role, profile, forms, levels)| {
            let access = match kind.as_str() {
                "legacy" => Access::Legacy { role },
                "managed" => Access::Managed,
                _ => {
                    let levels = levels.iter().filter_map(|level| Level::parse(level));
                    Access::Forms { forms: forms.into_iter().zip(levels).collect(), profile }
                }
            };
            (id, access)
        })
        .collect())
}

/// The share allows this from now on, and nothing else. Its row is locked
/// from here to the end of the transaction, so a send that is being checked
/// is before this change or after it.
pub async fn store(tx: &mut PgConnection, grant_id: Uuid, access: &Access) -> sqlx::Result<()> {
    let (kind, profile) = match access {
        Access::Legacy { .. } => ("legacy", true),
        Access::Forms { profile, .. } => ("forms", *profile),
        Access::Managed => ("managed", true),
    };
    sqlx::query(
        "UPDATE claim_grants SET access = $2, profile = $3, role = $4, year_facts = year_facts AND $3 AND $2 <> 'legacy'
         WHERE id = $1",
    )
        .bind(grant_id)
        .bind(kind)
        .bind(profile)
        .bind(access.role())
        .execute(&mut *tx)
        .await?;
    drop_fact_suggestions(&mut *tx, grant_id).await?;
    sqlx::query("DELETE FROM grant_forms WHERE grant_id = $1").bind(grant_id).execute(&mut *tx).await?;
    if let Access::Forms { forms, .. } = access {
        sqlx::query(
            "INSERT INTO grant_forms (grant_id, form_family, level) SELECT $1, * FROM unnest($2::text[], $3::text[])",
        )
        .bind(grant_id)
        .bind(forms.keys().map(String::as_str).collect::<Vec<_>>())
        .bind(forms.values().map(|level| level.name()).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Stores what the owner said of the year's tax facts with a share that shows the tax
/// profile. An app that did not ask changes nothing.
pub async fn store_facts(tx: &mut PgConnection, grant_id: Uuid, said: Option<bool>) -> sqlx::Result<()> {
    if let Some(yes) = said {
        // A word that changes something is on the record of the share.
        sqlx::query(
            "WITH changed AS (
                 UPDATE claim_grants SET year_facts = NOT year_facts
                 WHERE id = $1 AND year_facts <> ($2 AND profile AND access <> 'legacy')
                 RETURNING id, owner_claim_id, grantee_claim_id, year_facts)
             INSERT INTO grant_audit (action, owner_account_id, grantee_account_id, owner_claim_id, grantee_claim_id,
                                      grant_id, detail)
             SELECT 'role_changed', oc.account_id, gc.account_id, oc.id, gc.id, g.id,
                    CASE WHEN g.year_facts THEN 'tax facts on' ELSE 'tax facts off' END
             FROM changed g JOIN tin_claims oc ON oc.id = g.owner_claim_id JOIN tin_claims gc ON gc.id = g.grantee_claim_id",
        )
            .bind(grant_id)
            .bind(yes)
            .execute(&mut *tx)
            .await?;
        drop_fact_suggestions(tx, grant_id).await?;
    }
    Ok(())
}

/// Without the owner's yes to the years' facts the share's suggestions about them go: each
/// reads what the owner has now, and an approved one would write it.
async fn drop_fact_suggestions(tx: &mut PgConnection, grant_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM profile_suggestions s USING claim_grants g
         WHERE g.id = $1 AND s.grant_id = g.id AND NOT g.year_facts
           AND s.field IS NOT NULL AND s.field <> 'cor' AND s.year IS NOT NULL",
    )
    .bind(grant_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// The condition on a share `g` that lets a return of `form` be sent, an SQL
/// text without the version. Asked beside `g.role = 'file'`.
pub fn may_file_sql(form: &str) -> String {
    format!(
        "(g.access <> 'forms' OR EXISTS (
            SELECT 1 FROM grant_forms gf WHERE gf.grant_id = g.id AND gf.form_family = {form} AND gf.level = 'file'))"
    )
}

/// The condition on a share `g` that lets the other account view what there is
/// of `form`, an SQL text without the version: a form the owner allowed, at any
/// level, or everything. A share of the whole TIN says nothing of viewing, so
/// there `legacy`, an SQL boolean, decides.
pub fn may_view_sql(form: &str, legacy: &str) -> String {
    format!(
        "(g.access = 'managed' OR (g.access = 'legacy' AND {legacy}) OR EXISTS (
            SELECT 1 FROM grant_forms gf WHERE gf.grant_id = g.id AND gf.form_family = {form}))"
    )
}

/// The condition on a share `g` that lets the other account prepare returns of
/// `form`, an SQL text without the version, in the owner's account. A share
/// of the whole TIN says nothing of it.
pub fn may_prepare_sql(form: &str) -> String {
    format!(
        "(g.access = 'managed' OR EXISTS (
            SELECT 1 FROM grant_forms gf WHERE gf.grant_id = g.id AND gf.form_family = {form}
              AND gf.level IN ('prepare', 'file')))"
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
/// TIN and a client's send every form, a shared one those the share has at
/// `file`.
pub async fn may_file(db: impl PgExecutor<'_>, claim_id: Uuid, form_type: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM tin_claims c WHERE c.id = $1 AND c.status = 'approved')
             OR EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = $1 AND m.ended_at IS NULL)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn forms(forms: &[(&str, Level)], profile: bool) -> Access {
        Access::Forms { forms: forms.iter().map(|(form, level)| ((*form).to_owned(), *level)).collect(), profile }
    }

    #[test]
    fn what_is_above_what_is_allowed() {
        use Level::{File, Prepare, View};
        let has = forms(&[("1701Q", Prepare), ("2550Q", File)], false);
        let asked = forms(&[("1701Q", File), ("2550Q", View), ("0619E", View)], true);
        assert_eq!(asked.beyond(&has), Some(forms(&[("1701Q", File), ("0619E", View)], true)));
        assert_eq!(asked.merged(&has), forms(&[("1701Q", File), ("2550Q", File), ("0619E", View)], true));
        assert_eq!(has.beyond(&has), None);
        assert_eq!(asked.beyond(&Access::Managed), None);
        assert_eq!(Access::Managed.beyond(&asked), Some(Access::Managed));
        assert_eq!(has.merged(&Access::Managed), Access::Managed);
        assert_eq!((has.role(), forms(&[("1701Q", Prepare)], true).role()), ("file", "view"));
    }

    #[test]
    fn what_is_stored_reads_back() {
        for access in [forms(&[("1701Q", Level::File)], true), forms(&[], true), Access::Managed] {
            assert_eq!(Access::stored(Some(&access.json())).unwrap(), Some(access));
        }
        assert_eq!(Access::stored(None).unwrap(), None);
        let unknown = json!({ "kind": "forms", "profile": true, "forms": [{ "form": "1701Q", "level": "own" }] });
        for unreadable in [unknown, json!({ "kind": "other" }), json!({})] {
            assert!(Access::stored(Some(&unreadable)).is_err(), "never read as the whole TIN: {unreadable}");
        }
    }
}
