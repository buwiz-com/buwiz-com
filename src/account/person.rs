//! The details of the person behind a personal TIN: the name in parts, the
//! suffix, the gender and the birth date, as BIR's own TIN verification asks
//! for them. They are typed by the person (never made from the registered
//! name, nor it from them) and sealed with the document key, one row per
//! claim. They are kept as the claim's papers are: gone once the claim is
//! decided or withdrawn, with the row when it is deleted, and 30 days after
//! they were typed on a TIN never sent for review. The details a tax profile
//! syncs between devices are a store of their own
//! ([`crate::account::profile_details`]).

use std::fmt;

use serde::{Deserialize, Serialize};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::account::claims::MAX_NAME_BYTES;
use crate::account::profile_details::valid_birth_date;
use crate::base::crypto;

/// The suffixes: (as stored and sent, as shown).
pub const SUFFIXES: &[(&str, &str)] =
    &[("none", "N/A"), ("jr", "Jr."), ("sr", "Sr."), ("i", "I"), ("ii", "II"), ("iii", "III")];
/// The genders: (as stored and sent, as shown).
pub const GENDERS: &[(&str, &str)] = &[("male", "Male"), ("female", "Female")];

/// How the choice `value` is shown.
pub fn choice_label(choices: &[(&str, &'static str)], value: &str) -> &'static str {
    choices.iter().find(|(code, _)| *code == value).map_or("", |(_, label)| label)
}

/// Whether `value` is one of the codes of `choices`.
pub fn is_choice(choices: &[(&str, &str)], value: &str) -> bool {
    choices.iter().any(|(code, _)| *code == value)
}

/// One person's checked details. A middle name and "no middle name" are
/// never both there, and never both missing.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub first_name: String,
    pub middle_name: Option<String>,
    pub no_middle_name: bool,
    pub last_name: String,
    pub name_suffix: String,
    pub gender: String,
    /// `YYYY-MM-DD`.
    pub birth_date: String,
}

/// No detail reaches a log.
impl fmt::Debug for Person {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Person(..)")
    }
}

/// The details as they arrive, from a form or as the `person` of an API
/// call, before [`Typed::check`].
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Typed {
    pub first_name: Option<String>,
    pub middle_name: Option<String>,
    pub no_middle_name: Option<bool>,
    pub last_name: Option<String>,
    pub name_suffix: Option<String>,
    pub gender: Option<String>,
    pub birth_date: Option<String>,
}

/// The first detail that cannot be used, and why.
#[derive(Debug, PartialEq, Eq)]
pub struct BadDetail {
    pub field: &'static str,
    pub message: &'static str,
}

fn trimmed(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
}

impl Typed {
    /// Nothing was typed or picked.
    pub fn is_empty(&self) -> bool {
        let texts =
            [&self.first_name, &self.middle_name, &self.last_name, &self.name_suffix, &self.gender, &self.birth_date];
        self.no_middle_name != Some(true)
            && texts.iter().all(|text| text.as_deref().is_none_or(|text| text.trim().is_empty()))
    }

    /// Every detail, trimmed, or the first one that is missing or wrong.
    pub fn check(self) -> Result<Person, BadDetail> {
        let bad = |field, message| Err(BadDetail { field, message });
        let Some(first_name) = trimmed(self.first_name) else {
            return bad("first_name", "Enter the first name.");
        };
        let middle_name = trimmed(self.middle_name);
        let no_middle_name = self.no_middle_name == Some(true);
        match (&middle_name, no_middle_name) {
            (None, false) => return bad("middle_name", "Enter the middle name, or say there is none."),
            (Some(_), true) => return bad("no_middle_name", "Send a middle name or no_middle_name, not both."),
            _ => {}
        }
        let Some(last_name) = trimmed(self.last_name) else {
            return bad("last_name", "Enter the last name.");
        };
        for (field, name) in
            [("first_name", Some(&first_name)), ("middle_name", middle_name.as_ref()), ("last_name", Some(&last_name))]
        {
            if name.is_some_and(|name| name.len() > MAX_NAME_BYTES) {
                return bad(field, "This name is over 200 bytes.");
            }
        }
        let Some(name_suffix) = trimmed(self.name_suffix).filter(|suffix| is_choice(SUFFIXES, suffix)) else {
            return bad("name_suffix", "The suffix must be none, jr, sr, i, ii or iii.");
        };
        let Some(gender) = trimmed(self.gender).filter(|gender| is_choice(GENDERS, gender)) else {
            return bad("gender", "The gender must be male or female.");
        };
        let Some(birth_date) = trimmed(self.birth_date).filter(|date| valid_birth_date(date)) else {
            return bad("birth_date", "The birth date must be a real YYYY-MM-DD not in the future.");
        };
        Ok(Person { first_name, middle_name, no_middle_name, last_name, name_suffix, gender, birth_date })
    }
}

/// What a claim's sealed details are bound to: they open as no paper and no
/// profile details, and on no other claim.
fn context(claim_id: Uuid) -> Vec<u8> {
    format!("claim-person/{claim_id}").into_bytes()
}

/// Keeps `person` as the details of `claim_id`, in place of any before.
pub async fn store(db: impl PgExecutor<'_>, key: &[u8; 32], claim_id: Uuid, person: &Person) -> anyhow::Result<()> {
    let (nonce, ciphertext) = crypto::seal(key, &context(claim_id), &serde_json::to_vec(person)?)?;
    sqlx::query(
        "INSERT INTO claim_people (claim_id, nonce, ciphertext) VALUES ($1, $2, $3)
         ON CONFLICT (claim_id) DO UPDATE SET nonce = $2, ciphertext = $3, typed_at = now()",
    )
    .bind(claim_id)
    .bind(nonce)
    .bind(ciphertext)
    .execute(db)
    .await?;
    Ok(())
}

/// The details kept for `claim_id`, if any.
pub async fn of_claim(db: impl PgExecutor<'_>, key: &[u8; 32], claim_id: Uuid) -> anyhow::Result<Option<Person>> {
    let row: Option<(Vec<u8>, Vec<u8>)> =
        sqlx::query_as("SELECT nonce, ciphertext FROM claim_people WHERE claim_id = $1")
            .bind(claim_id)
            .fetch_optional(db)
            .await?;
    let Some((nonce, ciphertext)) = row else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&crypto::open(key, &context(claim_id), &nonce, &ciphertext)?)?))
}

/// Whether details are kept for `claim_id`.
pub async fn is_kept(db: impl PgExecutor<'_>, claim_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM claim_people WHERE claim_id = $1)")
        .bind(claim_id)
        .fetch_one(db)
        .await
}

/// Drops the details of `claim_id`, as its papers are dropped.
pub async fn purge(db: impl PgExecutor<'_>, claim_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM claim_people WHERE claim_id = $1").bind(claim_id).execute(db).await?;
    Ok(())
}

/// The hourly upkeep: details on a TIN never sent for review are drafts,
/// gone 30 days after they were typed, as its papers are.
pub async fn upkeep(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM claim_people p USING tin_claims c
         WHERE c.id = p.claim_id AND c.status = 'unverified' AND p.typed_at < now() - make_interval(days => 30)",
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed() -> Typed {
        Typed {
            first_name: Some(" Ana Marie ".into()),
            middle_name: Some("Reyes".into()),
            no_middle_name: None,
            last_name: Some("Santos".into()),
            name_suffix: Some("none".into()),
            gender: Some("female".into()),
            birth_date: Some("1990-01-15".into()),
        }
    }

    #[test]
    fn details_are_trimmed_and_each_one_is_needed() {
        let person = typed().check().unwrap();
        assert_eq!((person.first_name.as_str(), person.middle_name.as_deref()), ("Ana Marie", Some("Reyes")));
        assert_eq!(format!("{person:?}"), "Person(..)");
        let none = Typed { middle_name: None, no_middle_name: Some(true), ..typed() }.check().unwrap();
        assert!(none.no_middle_name && none.middle_name.is_none());

        let refused: [(&str, Typed); 11] = [
            ("first_name", Typed { first_name: Some("  ".into()), ..typed() }),
            ("first_name", Typed { first_name: Some("a".repeat(201)), ..typed() }),
            ("middle_name", Typed { middle_name: None, ..typed() }),
            ("middle_name", Typed { middle_name: Some(String::new()), no_middle_name: Some(false), ..typed() }),
            ("no_middle_name", Typed { no_middle_name: Some(true), ..typed() }),
            ("last_name", Typed { last_name: None, ..typed() }),
            ("name_suffix", Typed { name_suffix: None, ..typed() }),
            ("name_suffix", Typed { name_suffix: Some("Jr.".into()), ..typed() }),
            ("gender", Typed { gender: Some("x".into()), ..typed() }),
            ("birth_date", Typed { birth_date: Some("1990-02-30".into()), ..typed() }),
            ("birth_date", Typed { birth_date: Some("2999-01-01".into()), ..typed() }),
        ];
        for (at, (field, typed)) in refused.into_iter().enumerate() {
            assert_eq!(typed.check().unwrap_err().field, field, "case {at}");
        }
    }

    #[test]
    fn empty_boxes_are_no_details() {
        assert!(Typed::default().is_empty());
        assert!(Typed { first_name: Some(" ".into()), no_middle_name: Some(false), ..Typed::default() }.is_empty());
        assert!(!Typed { no_middle_name: Some(true), ..Typed::default() }.is_empty());
        assert!(!Typed { gender: Some("male".into()), ..Typed::default() }.is_empty());
    }
}
