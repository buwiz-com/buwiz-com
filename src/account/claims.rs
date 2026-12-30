//! TIN claims: an account proves it owns a TIN. A personal TIN is proved
//! with a TIN ID and a selfie (a National ID photo makes the check
//! stronger); a business TIN with Form 2303 and a government ID, plus proof
//! of authority when the 2303 is in a company's name. Staff review each
//! claim by hand. With automatic activation off (the default), staff
//! decide every claim. With `AUTO_VERIFY=on` ([`crate::account::verify`]),
//! a personal TIN whose TIN ID photo matches what was typed can be approved
//! first; staff then confirm it, and one still unconfirmed after 30 days is
//! paused. An approved claim is an active tax profile, and active
//! tax profiles are what license the Buwiz apps (`GET /api/tax-profiles`).
//!
//! Lifecycle: `pending` → `approved` | `rejected` | `needs_fix` (staff) |
//! `withdrawn` (claimant). A claim sent back (`needs_fix`) is resent with
//! new files and is `pending` again. A TIN added without its papers
//! ("Skip for now") is `unverified`: it can prepare returns but not send
//! them, and becomes `pending` when its papers are sent. Any number of
//! accounts may hold an unverified row for one TIN; one TIN has at most
//! one approved owner. Document bytes are dropped when a claim ends (after
//! an automatic activation, when staff confirm it); the hash and metadata
//! stay. An unverified row's papers are deleted, rows and all, 30 days
//! after upload.
//!
//! Ending: a claim that never became active can be deleted, rows, files
//! and all (by the claimant, or by staff with a reason). An approved claim
//! keeps its row for the returns sent with it: `removed` when the owner
//! gives the TIN up, `revoked` when staff end the ownership. Either way the
//! TIN can be claimed again. Each of these, and each file the claimant
//! replaces or removes on an open claim, leaves a line in `claim_audit`;
//! so does a TIN the BIR app adds ([`add_tax_profile`], source `app`).

use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::access::{self, Access};
use crate::account::accounts::Account;
use crate::account::clients;
use crate::account::firm_questions;
use crate::account::firms;
use crate::account::managed;
use crate::account::notice::Notice;
use crate::account::oauth::Bearer;
use crate::account::person::{self, Person, Typed};
use crate::account::profile_details;
use crate::account::roles::{self, Power, Role};
use crate::account::sharing;
use crate::account::suggestions;
use crate::account::tin::Tin;
use crate::account::year_facts;
use crate::base::config::Config;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::base::storage::DocumentStore;
use crate::filing::firm_drafts;
use crate::filing::gate;
use crate::filing::hand_over;
use crate::filing::returns;
use crate::uptime::keys::RateLimiter;

// The limits are macros too, so the notices that name them (notice.rs) are
// written from the same numbers.
macro_rules! max_file_mb {
    () => {
        10
    };
}
macro_rules! max_supporting_files {
    () => {
        5
    };
}
macro_rules! max_unverified {
    () => {
        20
    };
}
pub(crate) use {max_file_mb, max_supporting_files, max_unverified};

pub const MAX_FILE_BYTES: usize = max_file_mb!() * 1024 * 1024;
pub const MAX_SUPPORTING_FILES: usize = max_supporting_files!();
/// TINs an account may have waiting to be verified at once.
pub const MAX_UNVERIFIED: i64 = max_unverified!();
/// Permissions an approved TIN grants in the Buwiz BIR app.
pub const PROFILE_PERMISSIONS: &[&str] = &["profile.view", "filing.prepare", "filing.submit"];
/// What a TIN still being checked allows in the BIR app: preparing
/// returns, not sending them.
pub const OPEN_PERMISSIONS: &[&str] = &["profile.view", "filing.prepare"];
/// What other clients (Buwiz Books, AI agents) may do with a profile.
pub const VIEW_PERMISSIONS: &[&str] = &["profile.view"];

/// Whose TIN it is, which decides the documents that prove it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimKind {
    /// An employee or individual taxpayer: a TIN ID and a selfie.
    Personal,
    /// Any TIN with a Form 2303: the 2303 and a government ID.
    Business,
}

impl ClaimKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "personal" => Some(Self::Personal),
            "business" => Some(Self::Business),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Business => "business",
        }
    }

    pub fn label(kind: &str) -> &'static str {
        if kind == "personal" { "Personal" } else { "Business" }
    }

    /// The documents a claim of this kind cannot do without.
    pub fn required(self) -> &'static [DocumentKind] {
        match self {
            Self::Personal => &[DocumentKind::TinId, DocumentKind::Selfie],
            Self::Business => &[DocumentKind::Form2303, DocumentKind::GovernmentId],
        }
    }

    /// The documents a claim of this kind may carry.
    pub fn accepts(self, document: DocumentKind) -> bool {
        use DocumentKind::*;
        match self {
            Self::Personal => matches!(document, TinId | Selfie | NationalId | Supporting),
            Self::Business => matches!(document, Form2303 | GovernmentId | Authority | Supporting),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentKind {
    Form2303,
    GovernmentId,
    Supporting,
    /// The TIN ID card or the digital TIN ID from ORUS.
    TinId,
    Selfie,
    /// A photo of the National ID (PhilSys). Its QR signature is not
    /// checked yet.
    NationalId,
    /// Secretary's certificate, board resolution or SPA, for a 2303 in a
    /// company's name.
    Authority,
}

impl DocumentKind {
    pub const ALL: [Self; 7] = [
        Self::TinId,
        Self::Selfie,
        Self::NationalId,
        Self::Form2303,
        Self::GovernmentId,
        Self::Authority,
        Self::Supporting,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Form2303 => "form_2303",
            Self::GovernmentId => "government_id",
            Self::Supporting => "supporting",
            Self::TinId => "tin_id",
            Self::Selfie => "selfie",
            Self::NationalId => "national_id",
            Self::Authority => "authority",
        }
    }

    /// The upload field with this name, which is also the stored kind.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == raw)
    }

    /// The one kind that is always a photograph, never a scan: the selfie
    /// takes images only. Every other kind also takes a PDF, so scanned
    /// IDs and the ORUS digital TIN ID file work (the server design, D19).
    pub fn photos_only(self) -> bool {
        matches!(self, Self::Selfie)
    }

    pub fn label(kind: &str) -> &'static str {
        match kind {
            "form_2303" => "Form 2303",
            "government_id" => "Government ID",
            "tin_id" => "TIN ID",
            "selfie" => "Selfie",
            "national_id" => "National ID",
            "authority" => "Proof of authority",
            _ => "Other papers",
        }
    }

    pub fn icon(kind: &str) -> &'static str {
        match kind {
            "form_2303" => "description",
            "government_id" | "tin_id" => "badge",
            "selfie" => "face",
            "national_id" => "id_card",
            "authority" => "gavel",
            _ => "attach_file",
        }
    }
}

/// The reason that asks for the [`Person`] behind a personal TIN. Such a
/// claim comes back only with one.
const PERSON_DETAILS_MISSING: &str = "person_details_missing";

/// Why staff send a claim back: (code, chip label, what the claimant reads).
pub const FIX_REASONS: &[(&str, &str, &str)] = &[
    ("blurry", "Blurry photo", "A photo is too blurry to read."),
    ("name_mismatch", "Name doesn't match", "The name you typed doesn't match the document."),
    ("wrong_document", "Wrong document", "A file isn't the document we asked for."),
    ("tin_mismatch", "TIN doesn't match", "The TIN you typed doesn't match the document."),
    (
        "authority_missing",
        "Proof of authority missing",
        "The Form 2303 is in a company's name: add proof you can act for it.",
    ),
    (
        PERSON_DETAILS_MISSING,
        "Personal details missing",
        "We need your first, middle and last name, suffix, gender and birth date. Add them on the Buwiz website or in the newest Buwiz Forms app.",
    ),
];

/// The [`FIX_REASONS`] staff may give for a claim of `kind` (as stored):
/// only a personal TIN is asked for a [`Person`], and only by `CLAIM_PERSON`.
pub fn fix_reasons_for(
    kind: &str,
    claim_person: bool,
) -> impl Iterator<Item = &'static (&'static str, &'static str, &'static str)> {
    let personal = claim_person && kind == ClaimKind::Personal.as_str();
    FIX_REASONS.iter().filter(move |(code, ..)| personal || *code != PERSON_DETAILS_MISSING)
}

/// Whether a claim takes the details of its person: by `CLAIM_PERSON`, or because it has
/// some (`kept`) or was sent back for them in `reasons` while that was on.
pub fn takes_person(claim_person: bool, kept: bool, reasons: &[String]) -> bool {
    claim_person || kept || reasons.iter().any(|reason| reason == PERSON_DETAILS_MISSING)
}

/// The reasons that flag a paper itself. A fix sent back for one must carry
/// at least one file uploaded since it was sent back, here or on the files
/// page, so the flagged paper cannot simply go back with a new name. The
/// reasons are claim-wide (they do not say which paper), so any new file
/// counts.
const REASONS_NEEDING_A_FILE: &[&str] = &["blurry", "wrong_document"];

/// The row a resend locks: status, kind, the registered and trade names on
/// file, whether files changed since the send-back, the fix reasons, and
/// whether a live paper was uploaded since it.
type ResendRow = (String, String, String, Option<String>, bool, Vec<String>, bool);

/// Whether the send-back's reasons ask for a new file. A paper is new when
/// its row was created after `sent_back_at`: every upload (the files page,
/// the app's PUT, the phone hand-off) deletes the old row and inserts a new
/// one through [`store_documents`]. Both times are their transaction's
/// start, and both transactions lock the claim row first, so only an upload
/// begun in the instant before a send-back took the lock is dated before it.
/// That person is asked for the file again; nothing is lost.
fn needs_a_new_file(reasons: &[String]) -> bool {
    reasons.iter().any(|reason| REASONS_NEEDING_A_FILE.contains(&reason.as_str()))
}

pub fn fix_reason(code: &str) -> Option<(&'static str, &'static str)> {
    FIX_REASONS.iter().find(|(known, ..)| *known == code).map(|(_, label, message)| (*label, *message))
}

/// A file as uploaded, before it is stored.
#[derive()]
pub struct Upload {
    pub kind: DocumentKind,
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// The media type, judged from the first bytes rather than the browser's
/// claim. Only scans and photos are accepted.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && matches!(&bytes[8..12], b"heic" | b"heix" | b"mif1") {
        Some("image/heic")
    } else {
        None
    }
}

/// A file name safe to show and to put in `Content-Disposition`.
fn clean_filename(raw: &str) -> String {
    let name: String = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' '))
        .take(100)
        .collect();
    let name = name.trim();
    if name.is_empty() { "document".to_owned() } else { name.to_owned() }
}

/// A new claim as the person sent it.
pub struct NewClaim {
    pub kind: ClaimKind,
    pub tin: Tin,
    pub registered_name: String,
    pub trade_name: String,
    /// The person behind a personal TIN. The site asks for it; an app may
    /// leave it out.
    pub person: Option<Person>,
    pub uploads: Vec<Upload>,
    /// "Skip for now": saved as not verified, without papers. Any uploads
    /// are dropped.
    pub papers_later: bool,
}

/// The most bytes (UTF-8) a registered or trade name may have once
/// trimmed: fewer than this many letters when it has accents like ñ.
pub const MAX_NAME_BYTES: usize = 200;

/// Trimmed registered and trade names, or why they cannot be used: no
/// registered name ([`Notice::NameMissing`]), or one of them over
/// [`MAX_NAME_BYTES`] ([`Notice::NameTooLong`]).
pub(crate) fn check_names(registered_name: &str, trade_name: &str) -> Result<(String, Option<String>), Notice> {
    let registered_name = registered_name.trim();
    let trade_name = trade_name.trim();
    if registered_name.is_empty() {
        return Err(Notice::NameMissing);
    }
    if registered_name.len() > MAX_NAME_BYTES || trade_name.len() > MAX_NAME_BYTES {
        return Err(Notice::NameTooLong);
    }
    Ok((registered_name.to_owned(), Some(trade_name.to_owned()).filter(|name| !name.is_empty())))
}

/// The details of a person go with a personal TIN only.
fn check_person_kind(kind: ClaimKind, given: bool) -> Result<(), Notice> {
    if given && kind != ClaimKind::Personal { Err(Notice::PersonNotAsked) } else { Ok(()) }
}

/// Whether `person` differs from the details the claim has. A claim sent
/// back for them ([`PERSON_DETAILS_MISSING`] in `reasons`) must end up
/// with some.
async fn check_person_fix(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    key: &[u8; 32],
    claim_id: Uuid,
    reasons: &[String],
    person: Option<&Person>,
) -> Result<bool, SubmitError> {
    let before = person::of_claim(&mut **tx, key, claim_id).await?;
    if person.is_none() && before.is_none() && reasons.iter().any(|reason| reason == PERSON_DETAILS_MISSING) {
        return Err(SubmitError::Invalid(Notice::PersonMissing));
    }
    Ok(person.is_some_and(|person| before.as_ref() != Some(person)))
}

/// Checks each file against the claim's kind, its size and its real type.
fn check_uploads(kind: ClaimKind, uploads: Vec<Upload>) -> Result<Vec<(Upload, &'static str)>, Notice> {
    if uploads.iter().any(|upload| !kind.accepts(upload.kind)) {
        return Err(Notice::WrongDocuments);
    }
    if uploads.iter().filter(|upload| upload.kind == DocumentKind::Supporting).count() > MAX_SUPPORTING_FILES {
        return Err(Notice::TooManySupporting);
    }
    let mut checked = Vec::with_capacity(uploads.len());
    for upload in uploads {
        if upload.bytes.len() > MAX_FILE_BYTES {
            return Err(Notice::FileTooBig);
        }
        let Some(content_type) = sniff(&upload.bytes) else {
            return Err(Notice::FileType);
        };
        if upload.kind.photos_only() && content_type == "application/pdf" {
            return Err(Notice::PhotosOnly);
        }
        checked.push((upload, content_type));
    }
    Ok(checked)
}

fn missing_notice(document: DocumentKind) -> Notice {
    match document {
        DocumentKind::TinId => Notice::NeedTinId,
        DocumentKind::Selfie => Notice::NeedSelfie,
        DocumentKind::Form2303 => Notice::Need2303,
        _ => Notice::NeedId,
    }
}

/// The documents of `kind` missing from `kinds`, as the notice to show.
fn check_required(kind: ClaimKind, kinds: &[DocumentKind]) -> Result<(), Notice> {
    match kind.required().iter().find(|required| !kinds.contains(*required)) {
        Some(missing) => Err(missing_notice(*missing)),
        None => Ok(()),
    }
}

/// Opens a claim with its files, or saves the TIN as not verified without
/// any ([`NewClaim::papers_later`]). Errors are messages for the person.
/// Nothing here looks at other accounts' rows: adding a TIN reads the same
/// whoever else has it.
pub async fn submit(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    account_id: Uuid,
    claim: NewClaim,
) -> Result<Uuid, SubmitError> {
    save(db, store, key, account_id, claim, None).await
}

/// The reason on the audit line of a TIN the BIR app added.
pub const ADDED_FROM_APP: &str = "added from the app";

/// The BIR app adds a TIN to `account` as not verified, as the site's "add
/// papers later" does ([`submit`], the same checks under the same lock:
/// `claim` is saved without papers, its uploads dropped), and writes its
/// `created` audit line (source `app`, reason [`ADDED_FROM_APP`]) in the
/// same transaction.
pub async fn add_from_app(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    account: &Account,
    claim: NewClaim,
) -> Result<Uuid, SubmitError> {
    let claim = NewClaim { uploads: Vec::new(), papers_later: true, ..claim };
    save(db, store, key, account.id, claim, Some(account)).await
}

/// [`submit`]; with `from_app`, the account that added it in the app, for
/// the audit line written before the commit.
async fn save(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    account_id: Uuid,
    claim: NewClaim,
    from_app: Option<&Account>,
) -> Result<Uuid, SubmitError> {
    let NewClaim { kind, tin, registered_name, trade_name, person, uploads, papers_later } = claim;
    let (registered_name, trade_name) = check_names(&registered_name, &trade_name).map_err(SubmitError::Invalid)?;
    check_person_kind(kind, person.is_some()).map_err(SubmitError::Invalid)?;
    let uploads = if papers_later { Vec::new() } else { uploads };
    let checked = check_uploads(kind, uploads).map_err(SubmitError::Invalid)?;
    if !papers_later {
        check_required(kind, &checked.iter().map(|(upload, _)| upload.kind).collect::<Vec<_>>())
            .map_err(SubmitError::Invalid)?;
    }

    let mut tx = db.begin().await?;
    let existing: Option<String> = sqlx::query_scalar(&format!(
        "SELECT status FROM tin_claims
         WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND {}",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_optional(&mut *tx)
    .await?;
    match existing.as_deref() {
        Some("approved") => return Err(SubmitError::Invalid(Notice::TinAlreadyActive)),
        Some("unverified") => return Err(SubmitError::Invalid(Notice::TinAlreadyAdded)),
        Some(_) => return Err(SubmitError::Invalid(Notice::ClaimAlreadyPending)),
        None => {}
    }
    if papers_later {
        // Locks the account, so requests at once count one after another.
        sqlx::query("SELECT 1 FROM accounts WHERE id = $1 FOR UPDATE").bind(account_id).execute(&mut *tx).await?;
        // Rows with a live grant do not count (D32): the grantee cannot
        // verify them — another account owns the TIN — so they must not
        // block adds. A grant is live only while its owner row lives and
        // the owner's account is unbanned (D30): one that died with the
        // owner row does not exempt the row. Nor does a firm's client count,
        // nor one it stopped working for: its returns keep the row.
        let waiting: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM tin_claims c WHERE c.account_id = $1 AND c.status = 'unverified'
             AND NOT EXISTS (SELECT 1 FROM claim_grants g
                             JOIN tin_claims ogc ON ogc.id = g.owner_claim_id
                             JOIN accounts oa ON oa.id = ogc.account_id
                             WHERE g.grantee_claim_id = c.id
                               AND g.revoked_at IS NULL AND g.left_at IS NULL
                               AND ogc.{live} AND oa.banned_at IS NULL)
             AND NOT EXISTS (SELECT 1 FROM managed_tins m WHERE m.claim_id = c.id)",
            live = gate::LIVE_SQL
        ))
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        if waiting >= MAX_UNVERIFIED {
            return Err(SubmitError::Invalid(Notice::TooManyUnverified));
        }
    }
    let inserted = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, trade_name, status, submitted_at)
         VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7 THEN 'unverified' ELSE 'pending' END,
                 CASE WHEN $7 THEN NULL ELSE now() END)
         RETURNING id",
    )
    .bind(account_id)
    .bind(kind.as_str())
    .bind(tin.root())
    .bind(tin.branch())
    .bind(&registered_name)
    .bind(&trade_name)
    .bind(papers_later)
    .fetch_one(&mut *tx)
    .await;
    let claim_id: Uuid = match inserted {
        // The same TIN sent twice at once: the second one loses the race.
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("tin_claims_one_live") => {
            let notice = if papers_later { Notice::TinAlreadyAdded } else { Notice::ClaimAlreadyPending };
            return Err(SubmitError::Invalid(notice));
        }
        other => other?,
    };
    if let Some(person) = &person {
        person::store(&mut *tx, key, claim_id, person).await?;
    }
    if let Some(actor) = from_app {
        sqlx::query(
            "INSERT INTO claim_audit
                 (claim_id, account_id, tin_masked, action, claim_status, actor_id, actor_email, reason, source, claim_kind)
             VALUES ($1, $2, $3, 'created', 'new', $4, $5, $6, 'app', $7)",
        )
        .bind(claim_id)
        .bind(account_id)
        .bind(tin.masked())
        .bind(actor.id)
        .bind(&actor.email)
        .bind(ADDED_FROM_APP)
        .bind(kind.as_str())
        .execute(&mut *tx)
        .await?;
    }
    let mut uploaded = Vec::new();
    let stored = store_documents(&mut tx, store, key, claim_id, checked, &mut uploaded).await;
    let committed = match stored {
        Ok(_) => tx.commit().await.map_err(SubmitError::from),
        Err(error) => {
            // End the transaction before the cleanup, so the cleanup never
            // holds two pool connections and this transaction's row locks
            // at once.
            if let Err(rollback) = tx.rollback().await {
                tracing::warn!(error = ?rollback, "could not roll back a failed save");
            }
            Err(error)
        }
    };
    if let Err(error) = committed {
        // The rows rolled back; drop the objects that made it to storage.
        delete_leftover_objects(db, store, &uploaded).await;
        return Err(error);
    }
    tracing::info!(%claim_id, %account_id, kind = kind.as_str(), papers_later, "tin claim submitted");
    Ok(claim_id)
}

/// The papers for a TIN saved without them, and the names as they read now.
pub struct Papers {
    pub registered_name: String,
    pub trade_name: String,
    /// Asked for on a personal TIN, passed over on a business one.
    pub person: Typed,
    pub uploads: Vec<Upload>,
}

/// The person sends the papers for their own TIN saved as not verified. It
/// is the same claim, now waiting for review from this moment. The details of the
/// person count by [`takes_person`].
pub async fn send_papers(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    account_id: Uuid,
    claim_id: Uuid,
    papers: Papers,
    claim_person: bool,
) -> Result<(), SubmitError> {
    let mut tx = db.begin().await?;
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT status, kind FROM tin_claims WHERE id = $1 AND account_id = $2 FOR UPDATE")
            .bind(claim_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((status, kind)) = row else {
        return Err(SubmitError::Invalid(Notice::ClaimMissing));
    };
    if status != "unverified" {
        return Err(SubmitError::Invalid(Notice::NotUnverified));
    }
    let kind = ClaimKind::parse(&kind).expect("stored kinds are valid");
    let (registered_name, trade_name) =
        check_names(&papers.registered_name, &papers.trade_name).map_err(SubmitError::Invalid)?;
    let takes_person = takes_person(claim_person, person::is_kept(&mut *tx, claim_id).await?, &[]);
    let person = match kind {
        ClaimKind::Personal if takes_person => {
            Some(papers.person.check().map_err(|_| SubmitError::Invalid(Notice::PersonMissing))?)
        }
        _ => None,
    };
    let checked = check_uploads(kind, papers.uploads).map_err(SubmitError::Invalid)?;
    check_required(kind, &checked.iter().map(|(upload, _)| upload.kind).collect::<Vec<_>>())
        .map_err(SubmitError::Invalid)?;
    sqlx::query(
        "UPDATE tin_claims SET status = 'pending', submitted_at = now(), registered_name = $2, trade_name = $3
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(&registered_name)
    .bind(&trade_name)
    .execute(&mut *tx)
    .await?;
    if let Some(person) = &person {
        person::store(&mut *tx, key, claim_id, person).await?;
    }
    let mut uploaded = Vec::new();
    let stored = store_documents(&mut tx, store, key, claim_id, checked, &mut uploaded).await;
    let committed = match stored {
        Ok(_) => tx.commit().await.map_err(SubmitError::from),
        Err(error) => {
            // End the transaction before the cleanup, so the cleanup never
            // holds two pool connections and this transaction's row locks
            // at once.
            if let Err(rollback) = tx.rollback().await {
                tracing::warn!(error = ?rollback, "could not roll back a failed save");
            }
            Err(error)
        }
    };
    if let Err(error) = committed {
        delete_leftover_objects(db, store, &uploaded).await;
        return Err(error);
    }
    tracing::info!(%claim_id, %account_id, "papers sent for a tin saved without them");
    Ok(())
}

/// What the claimant changes on a claim sent back to them.
pub struct Resend {
    pub registered_name: String,
    pub trade_name: String,
    /// On a personal TIN: all of it, or nothing to leave it as it is.
    pub person: Typed,
    /// New files. Each replaces the files of its kind; other papers are
    /// added.
    pub uploads: Vec<Upload>,
}

/// The claimant fixes a claim staff sent back, and it waits for review
/// again. Replaced files are deleted like those of a decided claim. The details of
/// the person count by [`takes_person`].
pub async fn resend(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    account_id: Uuid,
    claim_id: Uuid,
    fix: Resend,
    claim_person: bool,
) -> Result<(), SubmitError> {
    let mut tx = db.begin().await?;
    // Files replaced on the claim's files page since it was sent back count
    // as a change.
    let row: Option<ResendRow> = sqlx::query_as(
        "SELECT status, kind, registered_name, trade_name, coalesce(files_changed_at > sent_back_at, false),
             fix_reasons, EXISTS (SELECT 1 FROM claim_documents d WHERE d.claim_id = tin_claims.id
                 AND d.purged_at IS NULL AND d.created_at > tin_claims.sent_back_at)
         FROM tin_claims WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((status, kind, old_name, old_trade, files_changed, reasons, new_file_since)) = row else {
        return Err(SubmitError::Invalid(Notice::ClaimMissing));
    };
    if status != "needs_fix" {
        return Err(SubmitError::Invalid(Notice::NotSentBack));
    }
    let kind = ClaimKind::parse(&kind).expect("stored kinds are valid");
    let (registered_name, trade_name) =
        check_names(&fix.registered_name, &fix.trade_name).map_err(SubmitError::Invalid)?;
    let kept = person::is_kept(&mut *tx, claim_id).await?;
    let takes_person = kind == ClaimKind::Personal && takes_person(claim_person, kept, &reasons);
    let person = if takes_person && !fix.person.is_empty() {
        Some(fix.person.check().map_err(|_| SubmitError::Invalid(Notice::PersonMissing))?)
    } else {
        None
    };
    let person_changed = check_person_fix(&mut tx, key, claim_id, &reasons, person.as_ref()).await?;
    let no_new_files = fix.uploads.is_empty();
    let checked = check_uploads(kind, fix.uploads).map_err(SubmitError::Invalid)?;

    let mut replaced: Vec<&str> = checked
        .iter()
        .map(|(upload, _)| upload.kind)
        .filter(|kind| *kind != DocumentKind::Supporting)
        .map(DocumentKind::as_str)
        .collect();
    replaced.sort_unstable();
    replaced.dedup();
    // The fix page's rule is the verify page's: the papers the claim carries
    // after the resend — the kinds kept, the replaced ones gone, the new ones
    // added — must cover what the kind requires (a personal TIN its TIN ID
    // and a selfie), or the fix is refused before anything changes. Checked
    // first, as the app's send-for-review checks it first: both surfaces
    // give the answer the person can act on.
    let kept: Vec<DocumentKind> = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT kind FROM claim_documents WHERE claim_id = $1 AND purged_at IS NULL",
    )
    .bind(claim_id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .filter_map(|kind| DocumentKind::parse(kind))
    .filter(|kind| !replaced.contains(&kind.as_str()))
    .collect();
    let mut after: Vec<DocumentKind> = checked.iter().map(|(upload, _)| upload.kind).collect();
    after.extend(kept);
    check_required(kind, &after).map_err(SubmitError::Invalid)?;
    let names_kept = registered_name == old_name && trade_name == old_trade;
    if no_new_files && !files_changed && names_kept && !person_changed {
        return Err(SubmitError::Invalid(Notice::FixNeedsChange));
    }
    if no_new_files && !new_file_since && needs_a_new_file(&reasons) {
        return Err(SubmitError::Invalid(Notice::FixNeedsNewFile));
    }
    let purged: Vec<Option<String>> = sqlx::query_scalar(
        "UPDATE claim_documents SET ciphertext = NULL, nonce = NULL, purged_at = now()
         WHERE claim_id = $1 AND kind = ANY($2) AND purged_at IS NULL
         RETURNING object_key",
    )
    .bind(claim_id)
    .bind(&replaced)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE tin_claims SET status = 'pending', resent_at = now(), registered_name = $2, trade_name = $3
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(&registered_name)
    .bind(&trade_name)
    .execute(&mut *tx)
    .await?;
    if let Some(person) = &person {
        person::store(&mut *tx, key, claim_id, person).await?;
    }
    let mut uploaded = Vec::new();
    let stored = store_documents(&mut tx, store, key, claim_id, checked, &mut uploaded).await;
    let committed = match stored {
        Ok(_) => tx.commit().await.map_err(SubmitError::from),
        Err(error) => {
            // End the transaction before the cleanup, so the cleanup never
            // holds two pool connections and this transaction's row locks
            // at once.
            if let Err(rollback) = tx.rollback().await {
                tracing::warn!(error = ?rollback, "could not roll back a failed save");
            }
            Err(error)
        }
    };
    if let Err(error) = committed {
        delete_leftover_objects(db, store, &uploaded).await;
        return Err(error);
    }
    delete_objects(db, store, &purged.into_iter().flatten().collect::<Vec<_>>()).await;
    tracing::info!(%claim_id, %account_id, "tin claim resent");
    Ok(())
}

async fn store_documents(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    store: &DocumentStore,
    key: &[u8; 32],
    claim_id: Uuid,
    checked: Vec<(Upload, &'static str)>,
    uploaded: &mut Vec<String>,
) -> Result<Vec<Uuid>, SubmitError> {
    let mut ids = Vec::with_capacity(checked.len());
    for (upload, content_type) in checked {
        let document_id = Uuid::new_v4();
        ids.push(document_id);
        let (nonce, ciphertext) = crypto::seal(key, &document_context(claim_id, document_id), &upload.bytes)?;
        let (in_row, object_key) = match store {
            DocumentStore::Database => (Some(ciphertext), None),
            DocumentStore::Objects(objects) => {
                let object_key = format!("claims/{claim_id}/{document_id}");
                // In the cleanup list before the PUT: an answer lost on the
                // wire still leaves the object to the rollback cleanup.
                uploaded.push(object_key.clone());
                objects.put(&object_key, ciphertext).await?;
                (None, Some(object_key))
            }
        };
        sqlx::query(
            "INSERT INTO claim_documents
                 (id, claim_id, kind, filename, content_type, size_bytes, sha256, nonce, ciphertext, object_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(document_id)
        .bind(claim_id)
        .bind(upload.kind.as_str())
        .bind(clean_filename(&upload.filename))
        .bind(content_type)
        .bind(i32::try_from(upload.bytes.len()).unwrap_or(i32::MAX))
        .bind(crypto::sha256(&upload.bytes))
        .bind(nonce)
        .bind(in_row)
        .bind(object_key)
        .execute(&mut **tx)
        .await?;
    }
    Ok(ids)
}

#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("{0:?}")]
    Invalid(Notice),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for SubmitError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

fn document_context(claim_id: Uuid, document_id: Uuid) -> Vec<u8> {
    format!("{claim_id}/{document_id}").into_bytes()
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct ClaimRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub email: String,
    pub kind: String,
    pub tin_root: String,
    pub branch_code: String,
    pub registered_name: String,
    pub trade_name: Option<String>,
    pub status: String,
    pub decision_note: Option<String>,
    pub fix_reasons: Vec<String>,
    pub fix_note: Option<String>,
    pub created_at: OffsetDateTime,
    pub sent_back_at: Option<OffsetDateTime>,
    pub resent_at: Option<OffsetDateTime>,
    pub decided_at: Option<OffsetDateTime>,
    pub removed_at: Option<OffsetDateTime>,
    pub removal_note: Option<String>,
    pub files_changed_at: Option<OffsetDateTime>,
    /// When the papers were sent; `None` while not verified.
    pub submitted_at: Option<OffsetDateTime>,
    /// `staff`, `auto`, `admin` or `seed`, once the TIN was ever active;
    /// `unknown` for one active before a rollback that named no reviewer.
    pub verified_by: Option<String>,
    /// An active TIN staff paused: still owned, but nothing sends.
    pub paused_at: Option<OffsetDateTime>,
    pub pause_reason: Option<String>,
    /// What the automatic check saw, and when staff confirmed its activation.
    pub auto_check: Option<Value>,
    pub auto_confirmed_at: Option<OffsetDateTime>,
    /// Who decided it: the reviewer, or the Admin who activated it.
    pub decided_by: Option<Uuid>,
    /// Who confirmed its automatic activation.
    pub auto_confirmed_by: Option<Uuid>,
}

impl ClaimRow {
    pub fn tin(&self) -> Tin {
        Tin::parse_any(&self.tin_root, &self.branch_code).expect("stored TINs have the shape of one")
    }

    /// The status as people read it: an active TIN staff paused is
    /// `paused`.
    pub fn shown_status(&self) -> &str {
        if self.status == "approved" && self.paused_at.is_some() { "paused" } else { &self.status }
    }

    /// Waiting for staff or for the claimant's fix.
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "needs_fix")
    }

    /// It became active on its owner's own say: an Admin activated it
    /// without papers (on the staff pages, or as the `--as` of a seed run),
    /// approved it, or confirmed its automatic activation, on their own
    /// account.
    pub fn self_activated(&self) -> bool {
        self.verified_by.is_some()
            && (self.decided_by == Some(self.account_id) || self.auto_confirmed_by == Some(self.account_id))
    }

    /// When it last went into the review queue: resent, or its papers sent.
    pub fn waiting_since(&self) -> OffsetDateTime {
        self.resent_at.or(self.submitted_at).unwrap_or(self.created_at)
    }

    /// When the claimant changed files on a claim already waiting for
    /// review, after it went into the queue.
    pub fn files_changed_while_waiting(&self) -> Option<OffsetDateTime> {
        self.files_changed_at.filter(|at| self.status == "pending" && *at > self.waiting_since())
    }
}

pub const CLAIM_COLUMNS: &str = "c.id, c.account_id, a.email, c.kind, c.tin_root, c.branch_code, c.registered_name, \
     c.trade_name, c.status, c.decision_note, c.fix_reasons, c.fix_note, c.created_at, c.sent_back_at, c.resent_at, \
     c.decided_at, c.removed_at, c.removal_note, c.files_changed_at, c.submitted_at, c.verified_by, c.paused_at, \
     c.pause_reason, c.auto_check, c.auto_confirmed_at, c.decided_by, c.auto_confirmed_by";

pub async fn for_account(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<ClaimRow>> {
    sqlx::query_as(&format!(
        "SELECT {CLAIM_COLUMNS} FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.account_id = $1 ORDER BY c.created_at DESC"
    ))
    .bind(account_id)
    .fetch_all(db)
    .await
}

pub async fn find(db: &PgPool, claim_id: Uuid) -> sqlx::Result<Option<ClaimRow>> {
    sqlx::query_as(&format!(
        "SELECT {CLAIM_COLUMNS} FROM tin_claims c JOIN accounts a ON a.id = c.account_id WHERE c.id = $1"
    ))
    .bind(claim_id)
    .fetch_optional(db)
    .await
}

/// Other open or approved claims on the same TIN: the reviewer must see a
/// dispute.
pub async fn rivals(db: &PgPool, claim: &ClaimRow) -> sqlx::Result<Vec<ClaimRow>> {
    sqlx::query_as(&format!(
        "SELECT {CLAIM_COLUMNS} FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.tin_root = $1 AND c.branch_code = $2 AND c.id <> $3
           AND c.status IN ('pending', 'needs_fix', 'approved')
         ORDER BY c.created_at"
    ))
    .bind(&claim.tin_root)
    .bind(&claim.branch_code)
    .bind(claim.id)
    .fetch_all(db)
    .await
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct DocumentRow {
    pub id: Uuid,
    pub claim_id: Uuid,
    pub kind: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i32,
    pub purged_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
}

impl DocumentRow {
    /// Still stored, and a photo a browser can show in `<img>`.
    pub fn is_viewable_image(&self) -> bool {
        self.purged_at.is_none() && matches!(self.content_type.as_str(), "image/jpeg" | "image/png" | "image/webp")
    }
}

const DOCUMENT_COLUMNS: &str =
    "d.id, d.claim_id, d.kind, d.filename, d.content_type, d.size_bytes, d.purged_at, d.created_at";

/// A claim's files in the order a reviewer reads them, required ones first.
pub async fn documents(db: &PgPool, claim_id: Uuid) -> sqlx::Result<Vec<DocumentRow>> {
    let mut rows: Vec<DocumentRow> = sqlx::query_as(&format!(
        "SELECT {DOCUMENT_COLUMNS} FROM claim_documents d WHERE d.claim_id = $1 ORDER BY d.created_at"
    ))
    .bind(claim_id)
    .fetch_all(db)
    .await?;
    rows.sort_by_key(|row| DocumentKind::ALL.iter().position(|kind| kind.as_str() == row.kind));
    Ok(rows)
}

/// Every file sent with the account's claims, newest first.
pub async fn account_documents(db: &PgPool, account_id: Uuid) -> sqlx::Result<Vec<DocumentRow>> {
    sqlx::query_as(&format!(
        "SELECT {DOCUMENT_COLUMNS} FROM claim_documents d JOIN tin_claims c ON c.id = d.claim_id
         WHERE c.account_id = $1 ORDER BY d.created_at DESC"
    ))
    .bind(account_id)
    .fetch_all(db)
    .await
}

pub struct OpenedDocument {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Decrypts one stored document, if its bytes still exist.
pub async fn open_document(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    document_id: Uuid,
) -> anyhow::Result<Option<OpenedDocument>> {
    #[derive(sqlx::FromRow)]
    struct Stored {
        claim_id: Uuid,
        filename: String,
        content_type: String,
        nonce: Option<Vec<u8>>,
        ciphertext: Option<Vec<u8>>,
        object_key: Option<String>,
    }
    let row: Option<Stored> = sqlx::query_as(
        "SELECT claim_id, filename, content_type, nonce, ciphertext, object_key FROM claim_documents WHERE id = $1",
    )
    .bind(document_id)
    .fetch_optional(db)
    .await?;
    let Some(Stored { claim_id, filename, content_type, nonce: Some(nonce), ciphertext, object_key }) = row else {
        return Ok(None);
    };
    let ciphertext = match (ciphertext, object_key, store) {
        (Some(ciphertext), _, _) => ciphertext,
        (None, Some(object_key), DocumentStore::Objects(objects)) => match objects.get(&object_key).await? {
            Some(ciphertext) => ciphertext,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    let bytes = crypto::open(key, &document_context(claim_id, document_id), &nonce, &ciphertext)?;
    Ok(Some(OpenedDocument { filename, content_type, bytes }))
}

#[derive(Debug, thiserror::Error)]
pub enum DecideError {
    #[error("{0:?}")]
    Refused(Notice),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for DecideError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

/// What staff decide about a claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The account becomes the TIN's only owner.
    Approve,
    Reject,
    /// Back to the claimant with reason codes from [`FIX_REASONS`].
    SendBack(Vec<String>),
}

/// Staff approve, reject or send back a claim. Approving and rejecting end
/// it (also a claim waiting for a fix that never came); only a claim
/// waiting for review can be sent back. Each decision writes a line in
/// `claim_audit` in the same transaction (who, the decision, the reasons),
/// so neither a later send-back nor the claimant deleting the claim erases
/// who decided. Approving a TIN that was ever paused, on any account, is an
/// Admin's call, and so is deciding one's own claim (its audit line names
/// the owner as the actor); approving one's own takes a written reason
/// (`note`), kept on that line. The reviewer's role is checked again inside
/// the transaction.
pub async fn decide(
    db: &PgPool,
    config: &Config,
    store: &DocumentStore,
    claim_id: Uuid,
    reviewer: &Account,
    decision: &Decision,
    note: &str,
) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    if note.trim().chars().count() > crate::account::admin::MAX_REASON_CHARS {
        return Err(DecideError::Refused(Notice::ReasonTooLong));
    }
    let role = roles::recheck(&mut tx, config, reviewer.id).await?;
    if !role.is_some_and(|role| role.can(Power::Review)) {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if claim.account_id == reviewer.id && role != Some(Role::Admin) {
        return Err(DecideError::Refused(Notice::OwnClaim));
    }
    if *decision == Decision::Approve && is_banned(&mut tx, claim.account_id).await? {
        return Err(DecideError::Refused(Notice::ClaimantBanned));
    }
    if *decision == Decision::Approve && role != Some(Role::Admin) && was_paused(&mut tx, &claim.tin).await? {
        return Err(DecideError::Refused(Notice::AdminMustDecide));
    }
    let note = note.trim();
    let status = claim.status.as_str();
    if let Decision::SendBack(reasons) = decision {
        if status != "pending" {
            return Err(DecideError::Refused(Notice::AlreadyDecided));
        }
        if reasons.iter().any(|reason| fix_reason(reason).is_none()) {
            return Err(DecideError::Refused(Notice::FixNeedsReason));
        }
        if reasons
            .iter()
            .any(|reason| !fix_reasons_for(&claim.kind, config.claim_person).any(|(code, ..)| code == reason))
        {
            return Err(DecideError::Refused(Notice::PersonNotAsked));
        }
        if reasons.is_empty() && note.is_empty() {
            return Err(DecideError::Refused(Notice::FixNeedsReason));
        }
        sqlx::query(
            "UPDATE tin_claims SET status = 'needs_fix', fix_reasons = $2, fix_note = NULLIF($3, ''),
                 sent_back_at = now(), sent_back_by = $4
             WHERE id = $1",
        )
        .bind(claim_id)
        .bind(reasons)
        .bind(note)
        .bind(reviewer.id)
        .execute(&mut *tx)
        .await?;
        let labels: Vec<&str> = reasons.iter().filter_map(|code| fix_reason(code)).map(|(label, _)| label).collect();
        let why = match (labels.join(", "), note) {
            (labels, "") => labels,
            (labels, note) if labels.is_empty() => note.to_owned(),
            (labels, note) => format!("{labels}: {note}"),
        };
        audit(&mut tx, &claim, reviewer, "sent_back", None, Some(&why), "web").await?;
        tx.commit().await?;
        tracing::info!(%claim_id, reviewer = %reviewer.id, "tin claim sent back");
        return Ok(Notice::ClaimSentBack);
    }
    if !matches!(status, "pending" | "needs_fix") {
        return Err(DecideError::Refused(Notice::AlreadyDecided));
    }
    let approve = *decision == Decision::Approve;
    if !approve && note.is_empty() {
        return Err(DecideError::Refused(Notice::RejectNeedsNote));
    }
    // As visible as activating it without papers: the reason is on record.
    if approve && claim.account_id == reviewer.id && note.is_empty() {
        return Err(DecideError::Refused(Notice::OwnNeedsReason));
    }
    let status = if approve { "approved" } else { "rejected" };
    let updated = sqlx::query(
        "UPDATE tin_claims SET status = $2, decided_at = now(), decided_by = $3, decision_note = NULLIF($4, ''),
             verified_by = CASE WHEN $2 = 'approved' THEN 'staff' END
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(status)
    .bind(reviewer.id)
    .bind(note)
    .execute(&mut *tx)
    .await;
    match updated {
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("tin_claims_one_owner") => {
            return Err(DecideError::Refused(Notice::TinOwnedElsewhere));
        }
        other => {
            other?;
        }
    }
    let objects = purge_documents(&mut tx, claim_id).await?;
    audit(&mut tx, &claim, reviewer, status, None, Some(note).filter(|note| !note.is_empty()), "web").await?;
    if status == "rejected" {
        crate::account::sharing::audit_grants_ended(&mut tx, claim_id).await?;
    }
    tx.commit().await?;
    delete_objects(db, store, &objects).await;
    tracing::info!(%claim_id, reviewer = %reviewer.id, status, "tin claim decided");
    Ok(Notice::ClaimDecided)
}

/// [`was_paused`], outside a transaction (for the pages).
pub async fn paused_ever(db: &PgPool, tin: &Tin) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let paused = was_paused(&mut tx, tin).await?;
    tx.rollback().await?;
    Ok(paused)
}

/// Whether sending for this TIN was ever paused, on any account's claim.
pub async fn was_paused(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, tin: &Tin) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM claim_audit a JOIN tin_claims c ON c.id = a.claim_id
                        WHERE c.tin_root = $1 AND c.branch_code = $2 AND a.action = 'paused')
             OR EXISTS (SELECT 1 FROM tin_claims WHERE tin_root = $1 AND branch_code = $2 AND paused_at IS NOT NULL)",
    )
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_one(&mut **tx)
    .await
}

/// Whether the account is banned, read with a share lock: a ban under way
/// commits first and is seen, or waits until this transaction ends. A
/// banned account gets no active TIN.
async fn is_banned(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT banned_at IS NOT NULL FROM accounts WHERE id = $1 FOR SHARE")
        .bind(account_id)
        .fetch_one(&mut **tx)
        .await
}

/// An Admin makes a TIN active without its papers: one saved without them,
/// or one still waiting for review or a fix (its papers are deleted as on
/// any decision). Unlike [`decide`], it works on the Admin's own TIN. The
/// reason goes only into the claim's audit line, never into anything the
/// owner or an app reads. Refused for a banned account, and while another
/// account owns the TIN: end that ownership first. The route checks the
/// power ([`crate::account::roles::Power::ActivateWithoutPapers`]).
pub async fn activate_without_papers(
    db: &PgPool,
    config: &Config,
    store: &DocumentStore,
    claim_id: Uuid,
    actor: &Account,
    reason: &str,
) -> Result<Notice, DecideError> {
    let reason = crate::account::admin::required_reason(reason)?;
    let reason = reason.as_str();
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    if !roles::may(&mut tx, config, actor.id, Power::ActivateWithoutPapers).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if !matches!(claim.status.as_str(), "unverified" | "pending" | "needs_fix") {
        return Err(DecideError::Refused(Notice::AlreadyDecided));
    }
    if is_banned(&mut tx, claim.account_id).await? {
        return Err(DecideError::Refused(Notice::ClaimantBanned));
    }
    let updated = sqlx::query(
        "UPDATE tin_claims SET status = 'approved', decided_at = now(), decided_by = $2, verified_by = 'admin'
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(actor.id)
    .execute(&mut *tx)
    .await;
    match updated {
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("tin_claims_one_owner") => {
            return Err(DecideError::Refused(Notice::TinOwnedElsewhere));
        }
        other => {
            other?;
        }
    }
    let objects = purge_documents(&mut tx, claim_id).await?;
    audit(&mut tx, &claim, actor, "activated", None, Some(reason), "web").await?;
    tx.commit().await?;
    delete_objects(db, store, &objects).await;
    tracing::info!(%claim_id, actor = %actor.id, "tin activated without papers");
    Ok(Notice::TinActivated)
}

/// A test TIN an Admin adds to a test account.
pub struct NewTestTin<'a> {
    /// As typed: a reserved root (`000-000-000` or `111-111-114`), or with
    /// its branch.
    pub tin: &'a str,
    pub kind: ClaimKind,
    pub registered_name: &'a str,
    pub reason: &'a str,
}

/// An Admin adds a test TIN ([`Tin::is_test`]) to an account that carries
/// the test label, active at once and without papers (`verified_by =
/// 'admin'`), with a reason in its audit line. It sends as a dry run only:
/// the Sender never lets one reach the BIR. Refused for a TIN that is not a test TIN
/// (that one is added the usual way, and verified), for an account without
/// the label or banned, one in `ADMIN_EMAILS`, and for a test TIN already
/// active anywhere. Locks
/// as the test label does (the roles lock, the actor, then the account), so
/// the label cannot come off while one is being added.
pub async fn add_test_tin(
    db: &PgPool,
    config: &Config,
    actor: &Account,
    account_id: Uuid,
    entry: &NewTestTin<'_>,
) -> Result<Notice, DecideError> {
    let reason = crate::account::admin::required_reason(entry.reason)?;
    let tin = Tin::parse_fields_any(entry.tin, "").map_err(DecideError::Refused)?;
    if !tin.is_test() {
        return Err(DecideError::Refused(Notice::NotTestTin));
    }
    let name = entry.registered_name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(DecideError::Refused(Notice::NameMissing));
    }
    let mut tx = db.begin().await?;
    roles::lock(&mut tx).await?;
    if !roles::may(&mut tx, config, actor.id, Power::ActivateWithoutPapers).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    let account: Option<(String, bool, bool)> =
        sqlx::query_as("SELECT email, test_account, banned_at IS NOT NULL FROM accounts WHERE id = $1 FOR UPDATE")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
    match account {
        None => return Err(DecideError::Refused(Notice::AccountMissing)),
        Some((_, false, _)) => return Err(DecideError::Refused(Notice::NotTestAccount)),
        Some((_, _, true)) => return Err(DecideError::Refused(Notice::ClaimantBanned)),
        // Their page has no test-label controls: the label, held in place
        // by the test TIN, could not come off.
        Some((email, _, _)) if roles::in_server_setting(config, &email) => {
            return Err(DecideError::Refused(Notice::TestLabelFromServer));
        }
        Some(_) => {}
    }
    let there: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM tin_claims WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND {})",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_one(&mut *tx)
    .await?;
    if there {
        return Err(DecideError::Refused(Notice::TestTinThere));
    }
    let inserted: Result<Uuid, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO tin_claims
             (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, decided_by, verified_by)
         VALUES ($1, $2, $3, $4, $5, 'approved', now(), $6, 'admin')
         RETURNING id",
    )
    .bind(account_id)
    .bind(entry.kind.as_str())
    .bind(tin.root())
    .bind(tin.branch())
    .bind(name)
    .bind(actor.id)
    .fetch_one(&mut *tx)
    .await;
    let claim_id = match inserted {
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("tin_claims_one_owner") => {
            return Err(DecideError::Refused(Notice::TestTinOwnedElsewhere));
        }
        // Added at the same moment by another Admin.
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("tin_claims_one_live") => {
            return Err(DecideError::Refused(Notice::TestTinThere));
        }
        other => other?,
    };
    // A row this action made had no status before.
    let claim = Locked {
        id: claim_id,
        account_id,
        kind: entry.kind.as_str().to_owned(),
        status: "new".to_owned(),
        tin_masked: tin.masked(),
        tin,
    };
    audit(&mut tx, &claim, actor, "activated", None, Some(&reason), "web").await?;
    tx.commit().await?;
    tracing::info!(%claim_id, actor = %actor.id, "test tin added");
    Ok(Notice::TestTinAdded)
}

/// The claimant gives up a claim that is still open.
pub async fn withdraw(db: &PgPool, store: &DocumentStore, claim_id: Uuid, account_id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let updated = sqlx::query(
        "UPDATE tin_claims SET status = 'withdrawn', decided_at = now()
         WHERE id = $1 AND account_id = $2 AND status IN ('pending', 'needs_fix')",
    )
    .bind(claim_id)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    let objects = if updated.rows_affected() == 1 { purge_documents(&mut tx, claim_id).await? } else { Vec::new() };
    if updated.rows_affected() == 1 {
        crate::account::sharing::audit_grants_ended(&mut tx, claim_id).await?;
    }
    tx.commit().await?;
    delete_objects(db, store, &objects).await;
    Ok(updated.rows_affected() == 1)
}

/// Marks a claim's documents deleted, drops the details of its person and returns the object keys to remove
/// once the transaction commits.
async fn purge_documents(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<Vec<String>> {
    let keys: Vec<Option<String>> = sqlx::query_scalar(
        "UPDATE claim_documents SET ciphertext = NULL, nonce = NULL, purged_at = now()
         WHERE claim_id = $1 AND purged_at IS NULL
         RETURNING object_key",
    )
    .bind(claim_id)
    .fetch_all(&mut **tx)
    .await?;
    person::purge(&mut **tx, claim_id).await?;
    Ok(keys.into_iter().flatten().collect())
}

/// Who ends a claim: its owner, or staff, who must say why (and whose
/// power is checked again inside the transaction, against `config`).
pub enum By<'a> {
    Owner,
    Staff { reason: &'a str, config: &'a Config },
}

impl By<'_> {
    /// For staff, whether the actor still has `power` now.
    async fn may(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        actor: &Account,
        power: Power,
    ) -> sqlx::Result<bool> {
        match self {
            Self::Owner => Ok(true),
            Self::Staff { config, .. } => roles::may(tx, config, actor.id, power).await,
        }
    }
}

/// Statuses of a claim that never became an active TIN, so nothing refers
/// to it and it can be deleted outright.
pub const DELETABLE: &[&str] = &["unverified", "pending", "needs_fix", "rejected", "withdrawn"];

/// A claim locked for a change, with what its audit line needs.
struct Locked {
    id: Uuid,
    account_id: Uuid,
    kind: String,
    status: String,
    tin: Tin,
    tin_masked: String,
}

async fn lock_claim(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<Option<Locked>> {
    let row: Option<(Uuid, String, String, String, String)> = sqlx::query_as(
        "SELECT account_id, kind, status, tin_root, branch_code FROM tin_claims WHERE id = $1 FOR UPDATE",
    )
    .bind(claim_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(account_id, kind, status, root, branch)| {
        let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
        Locked { id: claim_id, account_id, kind, status, tin_masked: tin.masked(), tin }
    }))
}

/// The owner acts on their own claim; staff with a reason, on their own
/// claim too when `own` is the notice to refuse it with (`None`: allowed;
/// the Admin-only actions, whose audit line names the owner as the actor).
/// Returns the trimmed reason.
fn check_actor(claim: &Locked, actor: &Account, by: &By<'_>, own: Option<Notice>) -> Result<Option<String>, Notice> {
    match by {
        By::Owner if claim.account_id != actor.id => Err(Notice::ClaimMissing),
        By::Owner => Ok(None),
        By::Staff { .. } if claim.account_id == actor.id && own.is_some() => Err(own.expect("checked")),
        By::Staff { reason, .. } => crate::account::admin::reason_text(reason).map(Some),
    }
}

async fn audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claim: &Locked,
    actor: &Account,
    action: &str,
    document_kind: Option<&str>,
    reason: Option<&str>,
    source: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO claim_audit
             (claim_id, account_id, tin_masked, action, claim_status, document_kind, actor_id, actor_email, reason, source,
              claim_kind)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(claim.id)
    .bind(claim.account_id)
    .bind(&claim.tin_masked)
    .bind(action)
    .bind(&claim.status)
    .bind(document_kind)
    .bind(actor.id)
    .bind(&actor.email)
    .bind(reason)
    .bind(source)
    .bind(&claim.kind)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The line for a waiting claim given to the staff's TIN check helper
/// ([`crate::account::tin_check`]), under the staff member who let it in.
pub(crate) async fn audit_tin_check(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claim_id: Uuid,
    actor: &Account,
) -> sqlx::Result<()> {
    match lock_claim(tx, claim_id).await? {
        Some(claim) => audit(tx, &claim, actor, "tin_check_read", None, None, "app").await,
        None => Ok(()),
    }
}

/// What a check of a claim with the BIR found, as the history keeps it.
fn bir_check_action(matched: bool) -> &'static str {
    if matched { "bir_matched" } else { "bir_differs" }
}

/// Staff checked a claim still to decide with the BIR and say what they
/// found. It changes nothing on the claim: the decision is a step of its
/// own. As with that one, Support leave their own claim to someone else.
pub async fn record_bir_check(
    db: &PgPool,
    config: &Config,
    claim_id: Uuid,
    actor: &Account,
    matched: bool,
) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    let role = roles::recheck(&mut tx, config, actor.id).await?;
    if !role.is_some_and(|role| role.can(Power::Review)) {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if claim.account_id == actor.id && role != Some(Role::Admin) {
        return Err(DecideError::Refused(Notice::OwnClaim));
    }
    if !matches!(claim.status.as_str(), "pending" | "needs_fix") {
        return Err(DecideError::Refused(Notice::AlreadyDecided));
    }
    audit(&mut tx, &claim, actor, bir_check_action(matched), None, None, "web").await?;
    tx.commit().await?;
    tracing::info!(%claim_id, actor = %actor.id, "claim checked with the BIR");
    Ok(Notice::BirCheckSaved)
}

/// A line of [`record_bir_check`].
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct BirCheckLine {
    pub matched: bool,
    pub actor_email: String,
    pub created_at: OffsetDateTime,
    /// The claim was sent again, or its personal details were typed again,
    /// after this check.
    pub outdated: bool,
}

/// The checks of a claim with the BIR, oldest first.
pub async fn bir_checks(db: &PgPool, claim_id: Uuid) -> sqlx::Result<Vec<BirCheckLine>> {
    sqlx::query_as(
        "SELECT a.action = 'bir_matched' AS matched, a.actor_email, a.created_at,
                a.created_at < greatest(coalesce(c.resent_at, c.submitted_at, c.created_at), p.typed_at) AS outdated
         FROM claim_audit a
         JOIN tin_claims c ON c.id = a.claim_id
         LEFT JOIN claim_people p ON p.claim_id = c.id
         WHERE a.claim_id = $1 AND a.action IN ('bir_matched', 'bir_differs')
         ORDER BY a.created_at, a.id",
    )
    .bind(claim_id)
    .fetch_all(db)
    .await
}

/// Deletes a claim that never became an active TIN: its row, its document
/// rows and their stored objects. Only the audit line is left.
pub async fn delete(
    db: &PgPool,
    store: &DocumentStore,
    claim_id: Uuid,
    actor: &Account,
    by: By<'_>,
) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    // Their own claim, staff delete as its owner, on My TINs.
    let reason = check_actor(&claim, actor, &by, Some(Notice::OwnClaimDelete)).map_err(DecideError::Refused)?;
    if !by.may(&mut tx, actor, Power::DeleteClaim).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if !DELETABLE.contains(&claim.status.as_str()) {
        return Err(DecideError::Refused(Notice::ClaimNotDeletable));
    }
    // A row with a ticket or a return of its own stays with them: since
    // sharing, a grantee's deletable row can carry sends made through a
    // file grant on its own id (D31), and neither table's reference
    // cascades. The website says so with its own notice; the api answers
    // claim_not_deletable, so the closed list doesn't change.
    let keeps_returns: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM submissions WHERE claim_id = $1) OR EXISTS (SELECT 1 FROM tickets WHERE claim_id = $1)",
    )
    .bind(claim_id)
    .fetch_one(&mut *tx)
    .await?;
    if keeps_returns {
        return Err(DecideError::Refused(Notice::ClaimKeepsReturns));
    }
    let objects: Vec<String> = sqlx::query_scalar(
        "SELECT object_key FROM claim_documents WHERE claim_id = $1 AND purged_at IS NULL AND object_key IS NOT NULL",
    )
    .bind(claim_id)
    .fetch_all(&mut *tx)
    .await?;
    // The document rows go with it (ON DELETE CASCADE).
    // A live grant ends with the row it joined, in the same transaction
    // (D34) — the row may join a grant as its owner or as its grantee.
    // Before the delete: the audit's join reads the row.
    crate::account::sharing::audit_grants_ended(&mut tx, claim_id).await?;
    sqlx::query("DELETE FROM tin_claims WHERE id = $1").bind(claim_id).execute(&mut *tx).await?;
    audit(&mut tx, &claim, actor, "deleted", None, reason.as_deref(), "web").await?;
    tx.commit().await?;
    delete_objects(db, store, &objects).await;
    tracing::info!(%claim_id, actor = %actor.id, "tin claim deleted");
    Ok(Notice::ClaimDeleted)
}

/// Ends the ownership of an active TIN: `removed` by its owner, `revoked`
/// by staff. The row stays for the returns sent with it. Tax profiles,
/// tickets and the relay only take `approved` claims, and the one-owner
/// index only counts those, so the TIN is inactive at once and free to be
/// claimed again.
pub async fn end_ownership(db: &PgPool, claim_id: Uuid, actor: &Account, by: By<'_>) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    let reason = check_actor(&claim, actor, &by, None).map_err(DecideError::Refused)?;
    if !by.may(&mut tx, actor, Power::EndOwnership).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if claim.status != "approved" {
        return Err(DecideError::Refused(Notice::TinNotActive));
    }
    // Removing a paused TIN and adding it again would get round the pause:
    // only staff end it. (The pause stays on record in claim_audit.)
    if matches!(by, By::Owner) && is_paused(&mut tx, claim_id).await? {
        return Err(DecideError::Refused(Notice::PausedLocked));
    }
    let (status, notice) = match by {
        By::Owner => ("removed", Notice::TinRemoved),
        By::Staff { .. } => ("revoked", Notice::OwnershipRevoked),
    };
    sqlx::query(
        "UPDATE tin_claims SET status = $2, removed_at = now(), removed_by = $3, removal_note = $4,
             paused_at = NULL, paused_by = NULL, pause_reason = NULL
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(status)
    .bind(actor.id)
    .bind(&reason)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, &claim, actor, status, None, reason.as_deref(), "web").await?;
    crate::account::sharing::audit_grants_ended(&mut tx, claim_id).await?;
    // The copy ends with the row (§13.1): no cascade fires on an UPDATE.
    crate::filing::copy::end_for(&mut tx, claim_id, claim.account_id).await?;
    tx.commit().await?;
    tracing::info!(%claim_id, actor = %actor.id, status, "tin ownership ended");
    Ok(notice)
}

async fn is_paused(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT paused_at IS NOT NULL FROM tin_claims WHERE id = $1")
        .bind(claim_id)
        .fetch_one(&mut **tx)
        .await
}

/// An Admin pauses an active TIN: it stays owned (nobody else can be
/// approved for it) but nothing sends until it is resumed. The owner reads
/// the reason on My TINs. An Admin may pause their own TIN too.
pub async fn pause(
    db: &PgPool,
    config: &Config,
    claim_id: Uuid,
    actor: &Account,
    reason: &str,
) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    let by = By::Staff { reason, config };
    let reason = check_actor(&claim, actor, &by, None).map_err(DecideError::Refused)?;
    if !by.may(&mut tx, actor, Power::Pause).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if claim.status != "approved" || is_paused(&mut tx, claim_id).await? {
        return Err(DecideError::Refused(Notice::NotPausable));
    }
    sqlx::query("UPDATE tin_claims SET paused_at = now(), paused_by = $2, pause_reason = $3 WHERE id = $1")
        .bind(claim_id)
        .bind(actor.id)
        .bind(&reason)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &claim, actor, "paused", None, reason.as_deref(), "web").await?;
    tx.commit().await?;
    tracing::info!(%claim_id, actor = %actor.id, "tin paused");
    Ok(Notice::TinPaused)
}

/// An Admin resumes a paused TIN: it is exactly as before the pause.
pub async fn resume(
    db: &PgPool,
    config: &Config,
    claim_id: Uuid,
    actor: &Account,
    reason: &str,
) -> Result<Notice, DecideError> {
    let mut tx = db.begin().await?;
    let Some(claim) = lock_claim(&mut tx, claim_id).await? else {
        return Err(DecideError::Refused(Notice::ClaimMissing));
    };
    let by = By::Staff { reason, config };
    let reason = check_actor(&claim, actor, &by, None).map_err(DecideError::Refused)?;
    if !by.may(&mut tx, actor, Power::Pause).await? {
        return Err(DecideError::Refused(Notice::AdminOnly));
    }
    if claim.status != "approved" || !is_paused(&mut tx, claim_id).await? {
        return Err(DecideError::Refused(Notice::NotPaused));
    }
    sqlx::query("UPDATE tin_claims SET paused_at = NULL, paused_by = NULL, pause_reason = NULL WHERE id = $1")
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &claim, actor, "resumed", None, reason.as_deref(), "web").await?;
    tx.commit().await?;
    tracing::info!(%claim_id, actor = %actor.id, "tin resumed");
    Ok(Notice::TinResumed)
}

/// A line of `claim_audit` about pausing a TIN, on any of its claims.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct PauseLine {
    pub action: String,
    pub actor_email: String,
    /// `auto` for a pause Buwiz made itself.
    pub source: String,
    pub reason: Option<String>,
    pub created_at: OffsetDateTime,
}

/// Every pause and resume of this TIN, on any account's claim, oldest
/// first: what a reviewer should know before making it active again.
pub async fn pauses(db: &PgPool, tin: &Tin) -> sqlx::Result<Vec<PauseLine>> {
    sqlx::query_as(
        "SELECT a.action, a.actor_email, a.source, a.reason, a.created_at
         FROM claim_audit a JOIN tin_claims c ON c.id = a.claim_id
         WHERE c.tin_root = $1 AND c.branch_code = $2 AND a.action IN ('paused', 'resumed')
         ORDER BY a.created_at, a.id",
    )
    .bind(tin.root())
    .bind(tin.branch())
    .fetch_all(db)
    .await
}

/// One stored file of the claimant's own open claim, locked for a change.
struct OpenFile {
    claim: Locked,
    kind: String,
    object_key: Option<String>,
}

async fn lock_open_file(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &Account,
    claim_id: Uuid,
    document_id: Uuid,
) -> Result<OpenFile, SubmitError> {
    let claim = lock_claim(tx, claim_id)
        .await?
        .filter(|claim| claim.account_id == actor.id)
        .ok_or(SubmitError::Invalid(Notice::ClaimMissing))?;
    if !matches!(claim.status.as_str(), "pending" | "needs_fix") {
        return Err(SubmitError::Invalid(Notice::FilesLocked));
    }
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT kind, object_key FROM claim_documents WHERE id = $1 AND claim_id = $2 AND purged_at IS NULL",
    )
    .bind(document_id)
    .bind(claim_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (kind, object_key) = row.ok_or(SubmitError::Invalid(Notice::DocumentMissing))?;
    Ok(OpenFile { claim, kind, object_key })
}

/// Notes the change for staff and in the audit.
async fn record_file_change(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    file: &OpenFile,
    actor: &Account,
    action: &str,
    source: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE tin_claims SET files_changed_at = now() WHERE id = $1")
        .bind(file.claim.id)
        .execute(&mut **tx)
        .await?;
    audit(tx, &file.claim, actor, action, Some(&file.kind), None, source).await
}

/// The claimant swaps one file of an open claim for a new one of the same
/// kind, checked like the files of a new claim. The old file is deleted at
/// once, row and object. A claim sent back still goes through
/// [`resend`]; the change counts as a fix there. Returns the new file's id,
/// for OCR to read it ([`crate::ocr::queue_document`]).
pub async fn replace_document(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    actor: &Account,
    claim_id: Uuid,
    document_id: Uuid,
    upload: Upload,
) -> Result<Uuid, SubmitError> {
    let mut tx = db.begin().await?;
    let file = lock_open_file(&mut tx, actor, claim_id, document_id).await?;
    if upload.kind.as_str() != file.kind {
        return Err(SubmitError::Invalid(Notice::WrongDocuments));
    }
    let kind = ClaimKind::parse(&file.claim.kind).expect("stored kinds are valid");
    let checked = check_uploads(kind, vec![upload]).map_err(SubmitError::Invalid)?;
    sqlx::query("DELETE FROM claim_documents WHERE id = $1").bind(document_id).execute(&mut *tx).await?;
    let mut uploaded = Vec::new();
    let committed = async {
        let ids = store_documents(&mut tx, store, key, claim_id, checked, &mut uploaded).await?;
        record_file_change(&mut tx, &file, actor, "file_replaced", "web").await?;
        tx.commit().await?;
        Ok::<_, SubmitError>(ids[0])
    }
    .await;
    let new_id = match committed {
        Ok(new_id) => new_id,
        Err(error) => {
            delete_leftover_objects(db, store, &uploaded).await;
            return Err(error);
        }
    };
    delete_objects(db, store, &file.object_key.into_iter().collect::<Vec<_>>()).await;
    tracing::info!(%claim_id, %document_id, %new_id, "claim document replaced");
    Ok(new_id)
}

/// The claimant drops an optional file (National ID, proof of authority,
/// other papers) from an open claim. Required ones can only be replaced.
pub async fn remove_document(
    db: &PgPool,
    store: &DocumentStore,
    actor: &Account,
    claim_id: Uuid,
    document_id: Uuid,
) -> Result<(), SubmitError> {
    let mut tx = db.begin().await?;
    let file = lock_open_file(&mut tx, actor, claim_id, document_id).await?;
    let kind = ClaimKind::parse(&file.claim.kind).expect("stored kinds are valid");
    if kind.required().iter().any(|required| required.as_str() == file.kind) {
        return Err(SubmitError::Invalid(Notice::FileRequired));
    }
    sqlx::query("DELETE FROM claim_documents WHERE id = $1").bind(document_id).execute(&mut *tx).await?;
    record_file_change(&mut tx, &file, actor, "file_removed", "web").await?;
    tx.commit().await?;
    delete_objects(db, store, &file.object_key.into_iter().collect::<Vec<_>>()).await;
    tracing::info!(%claim_id, %document_id, "claim document removed");
    Ok(())
}

// ---- The app's documents API and the phone handoff (docs/relay-protocol.md, section 8) ----

/// The statuses a claim's files may change in through the app or a phone
/// handoff: saved without papers, waiting for review, or sent back. The
/// site's files page knows only the two review ones; an unverified claim
/// gets its first files through the API, one kind at a time.
const API_OPEN: [&str; 3] = ["unverified", "pending", "needs_fix"];

/// The claimant's own open claim for an API or handoff file change, or why
/// it cannot be touched: not theirs or no such claim ([`Notice::ClaimMissing`]),
/// decided or ended ([`Notice::FilesLocked`], as sections 8.2 and 8.5 promise).
async fn lock_api_open(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: Uuid,
    claim_id: Uuid,
) -> Result<Locked, SubmitError> {
    let claim = lock_claim(tx, claim_id)
        .await?
        .filter(|claim| claim.account_id == account_id)
        .ok_or(SubmitError::Invalid(Notice::ClaimMissing))?;
    if !API_OPEN.contains(&claim.status.as_str()) {
        return Err(SubmitError::Invalid(Notice::FilesLocked));
    }
    Ok(claim)
}

/// One document on the account's own open claim, from the app or the phone
/// handoff: the first of its kind (the audit line `file_added`) or a
/// replacement of it (`file_replaced`); anything of the kind already there
/// is deleted at once, row and object. Checked like the files of a new
/// claim. `source` is the audit line's: `app` or `handoff`. Returns the new
/// file's id and whether it is the kind's first, for OCR and the answer.
pub async fn put_document(
    db: &PgPool,
    store: &DocumentStore,
    key: &[u8; 32],
    actor: &Account,
    claim_id: Uuid,
    upload: Upload,
    source: &str,
) -> Result<(Uuid, bool), SubmitError> {
    let mut tx = db.begin().await?;
    let claim = lock_api_open(&mut tx, actor.id, claim_id).await?;
    let kind = ClaimKind::parse(&claim.kind).expect("stored kinds are valid");
    let checked = check_uploads(kind, vec![upload]).map_err(SubmitError::Invalid)?;
    let document_kind = checked[0].0.kind.as_str().to_owned();
    // Purge the kind's files, however many an earlier upload left.
    let purged: Vec<Option<String>> = sqlx::query_scalar(
        "UPDATE claim_documents SET ciphertext = NULL, nonce = NULL, purged_at = now()
         WHERE claim_id = $1 AND kind = $2 AND purged_at IS NULL
         RETURNING object_key",
    )
    .bind(claim_id)
    .bind(&document_kind)
    .fetch_all(&mut *tx)
    .await?;
    let first = purged.is_empty();
    sqlx::query("DELETE FROM claim_documents WHERE claim_id = $1 AND kind = $2")
        .bind(claim_id)
        .bind(&document_kind)
        .execute(&mut *tx)
        .await?;
    let file = OpenFile { claim, kind: document_kind, object_key: None };
    let mut uploaded = Vec::new();
    let committed = async {
        let ids = store_documents(&mut tx, store, key, claim_id, checked, &mut uploaded).await?;
        let action = if first { "file_added" } else { "file_replaced" };
        record_file_change(&mut tx, &file, actor, action, source).await?;
        tx.commit().await?;
        Ok::<_, SubmitError>(ids[0])
    }
    .await;
    let new_id = match committed {
        Ok(new_id) => new_id,
        Err(error) => {
            delete_leftover_objects(db, store, &uploaded).await;
            return Err(error);
        }
    };
    delete_objects(db, store, &purged.into_iter().flatten().collect::<Vec<_>>()).await;
    tracing::info!(%claim_id, %new_id, first, "claim document put through the api");
    Ok((new_id, first))
}

/// The claimant drops one kind's document from an open claim through the
/// app. A required kind is never removed; replace it instead.
pub async fn remove_document_by_kind(
    db: &PgPool,
    store: &DocumentStore,
    actor: &Account,
    claim_id: Uuid,
    document_kind: DocumentKind,
) -> Result<bool, SubmitError> {
    let mut tx = db.begin().await?;
    let claim = lock_api_open(&mut tx, actor.id, claim_id).await?;
    let kind = ClaimKind::parse(&claim.kind).expect("stored kinds are valid");
    // A required kind is locked only once the papers are in review: on an
    // unverified row any draft may be removed (the review of #94).
    if matches!(claim.status.as_str(), "pending" | "needs_fix") && kind.required().contains(&document_kind) {
        return Err(SubmitError::Invalid(Notice::FileRequired));
    }
    let file = OpenFile { claim, kind: document_kind.as_str().to_owned(), object_key: None };
    let objects: Vec<String> = sqlx::query_scalar(
        "SELECT object_key FROM claim_documents WHERE claim_id = $1 AND kind = $2 AND object_key IS NOT NULL",
    )
    .bind(claim_id)
    .bind(&file.kind)
    .fetch_all(&mut *tx)
    .await?;
    let removed = sqlx::query("DELETE FROM claim_documents WHERE claim_id = $1 AND kind = $2")
        .bind(claim_id)
        .bind(&file.kind)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        > 0;
    if removed {
        record_file_change(&mut tx, &file, actor, "file_removed", "app").await?;
    }
    tx.commit().await?;
    delete_objects(db, store, &objects).await;
    Ok(removed)
}

/// The names an app send-for-review may correct. Left out keeps the
/// claim's own; `trade_name` null or empty means none.
#[derive(Default)]
pub struct SubmitNames {
    pub registered_name: Option<String>,
    /// The person behind a personal TIN; `None` keeps what the claim has.
    pub person: Option<Person>,
    /// `None` unchanged, `Some(None)` cleared, `Some(Some(_))` set.
    pub trade_name: Option<Option<String>>,
}

/// The kinds a claim's unpurged files cover.
async fn present_kinds(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT DISTINCT kind FROM claim_documents WHERE claim_id = $1 AND purged_at IS NULL")
        .bind(claim_id)
        .fetch_all(&mut **tx)
        .await
}

/// Every required document of `kind` is among `present`, or the notice to
/// answer with.
fn check_required_present(kind: ClaimKind, present: &[String]) -> Result<(), Notice> {
    match kind.required().iter().find(|required| !present.iter().any(|kind| kind == required.as_str())) {
        Some(missing) => Err(missing_notice(*missing)),
        None => Ok(()),
    }
}

/// The app sends a claim for review whose papers it already uploaded one
/// kind at a time: a TIN saved as not verified waits for review from this
/// moment, and one sent back goes round again once something changed.
/// Exactly the site's send-papers and resend, but the files are already
/// stored, so nothing is purged or uploaded here.
pub async fn submit_stored(
    db: &PgPool,
    key: &[u8; 32],
    account_id: Uuid,
    claim_id: Uuid,
    mut names: SubmitNames,
    claim_person: bool,
) -> Result<(), SubmitError> {
    let mut tx = db.begin().await?;
    let row: Option<ResendRow> = sqlx::query_as(
        "SELECT status, kind, registered_name, trade_name, coalesce(files_changed_at > sent_back_at, false),
             fix_reasons, EXISTS (SELECT 1 FROM claim_documents d WHERE d.claim_id = tin_claims.id
                 AND d.purged_at IS NULL AND d.created_at > tin_claims.sent_back_at)
         FROM tin_claims WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(claim_id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((status, kind, old_name, old_trade, files_changed, reasons, new_file_since)) = row else {
        return Err(SubmitError::Invalid(Notice::ClaimMissing));
    };
    if status == "pending" {
        return Err(SubmitError::Invalid(Notice::ClaimAlreadyPending));
    }
    if !matches!(status.as_str(), "unverified" | "needs_fix") {
        return Err(SubmitError::Invalid(Notice::FilesLocked));
    }
    let kind = ClaimKind::parse(&kind).expect("stored kinds are valid");
    let registered_name = names.registered_name.as_deref().unwrap_or(&old_name).trim().to_owned();
    let trade_name = match &names.trade_name {
        Some(Some(trade)) => Some(trade.trim().to_owned()).filter(|name| !name.is_empty()),
        Some(None) => None,
        None => old_trade.clone(),
    };
    // Store what check_names normalises, as send_papers does: the app's
    // correction path must not keep a spelling the site would clean.
    let (registered_name, trade_name) =
        check_names(&registered_name, trade_name.as_deref().unwrap_or_default()).map_err(SubmitError::Invalid)?;
    check_person_kind(kind, names.person.is_some()).map_err(SubmitError::Invalid)?;
    if !takes_person(claim_person, person::is_kept(&mut *tx, claim_id).await?, &reasons) {
        names.person = None;
    }
    let present = present_kinds(&mut tx, claim_id).await?;
    check_required_present(kind, &present).map_err(SubmitError::Invalid)?;
    let asked = if status == "needs_fix" { reasons.as_slice() } else { &[] };
    let person_changed = check_person_fix(&mut tx, key, claim_id, asked, names.person.as_ref()).await?;
    let names_kept = registered_name == old_name && trade_name == old_trade;
    if status == "needs_fix" && !files_changed && names_kept && !person_changed {
        return Err(SubmitError::Invalid(Notice::FixNeedsChange));
    }
    if status == "needs_fix" && !new_file_since && needs_a_new_file(&reasons) {
        return Err(SubmitError::Invalid(Notice::FixNeedsNewFile));
    }
    sqlx::query(
        "UPDATE tin_claims SET status = 'pending', registered_name = $2, trade_name = $3,
             submitted_at = coalesce(submitted_at, now()),
             resent_at = CASE WHEN $4 THEN now() ELSE resent_at END
         WHERE id = $1",
    )
    .bind(claim_id)
    .bind(&registered_name)
    .bind(&trade_name)
    .bind(status == "needs_fix")
    .execute(&mut *tx)
    .await?;
    if let Some(person) = &names.person {
        person::store(&mut *tx, key, claim_id, person).await?;
    }
    tx.commit().await?;
    tracing::info!(%claim_id, %account_id, %status, "tin claim sent for review through the api");
    Ok(())
}

/// A one-time phone link for one open claim (`docs/relay-protocol.md`,
/// the phone handoff): random, stored hashed, dead after ten minutes or
/// its Done. The token in the answer exists only here.
pub struct HandoffLink {
    pub token: String,
    pub expires_at: OffsetDateTime,
}

/// The link's token stands alone in its URL, so its letters are URL-safe.
pub const HANDOFF_TTL: Duration = Duration::minutes(10);

/// The hourly upkeep: papers on a row never sent for review are drafts,
/// deleted — row and object — 30 days after upload (D20).
pub async fn upkeep(db: &PgPool, store: &DocumentStore) -> sqlx::Result<()> {
    person::upkeep(db).await?;
    // Hand-off links died long before their rows prune: a week past expiry.
    sqlx::query("DELETE FROM claim_handoffs WHERE expires_at < now() - make_interval(days => 7)").execute(db).await?;
    // The backstop: any reading whose paper is purged goes with the file,
    // whatever wrote it.
    sqlx::query(
        "DELETE FROM document_readings r USING claim_documents d
         WHERE d.id = r.document_id AND d.purged_at IS NOT NULL",
    )
    .execute(db)
    .await?;
    loop {
        let mut tx = db.begin().await?;
        // A send-for-review can land between reading the status and purging:
        // lock the claim row FOR SHARE and recheck before touching its drafts.
        let claims: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT c.id FROM tin_claims c JOIN claim_documents d ON d.claim_id = c.id
             WHERE c.status = 'unverified' AND d.created_at < now() - make_interval(days => 30) AND d.purged_at IS NULL
             LIMIT 10",
        )
        .fetch_all(&mut *tx)
        .await?;
        if claims.is_empty() {
            tx.commit().await?;
            break;
        }
        let mut keys: Vec<Option<String>> = Vec::new();
        for claim_id in claims {
            let status: Option<String> = sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1 FOR SHARE")
                .bind(claim_id)
                .fetch_optional(&mut *tx)
                .await?;
            if status.as_deref() != Some("unverified") {
                continue;
            }
            let rows: Vec<Option<String>> = sqlx::query_scalar(
                "DELETE FROM claim_documents
                 WHERE claim_id = $1 AND created_at < now() - make_interval(days => 30) AND purged_at IS NULL
                 RETURNING object_key",
            )
            .bind(claim_id)
            .fetch_all(&mut *tx)
            .await?;
            keys.extend(rows);
        }
        tx.commit().await?;
        delete_objects(db, store, &keys.into_iter().flatten().collect::<Vec<_>>()).await;
    }
    retry_object_deletes(db, store).await
}

/// Object deletes that failed at their purge, delete or rollback: retry
/// them now, last in the upkeep. The oldest untried first, failures to the
/// back of the rotation — a key that keeps failing can't starve the rest —
/// and the whole pass within a time budget: the budget is what keeps a
/// hung store from holding up the upkeeps that follow in the hourly loop. A record drops only once the store
/// confirms the object is gone — deleting a missing object already
/// counts as done — so "deleted" holds even against a store that was
/// down at the worst moment. An error looking up live papers ends the
/// pass with nothing deleted and no record touched: better one upkeep
/// skipped than a record lost without a delete tried.
pub async fn retry_object_deletes(db: &PgPool, store: &DocumentStore) -> sqlx::Result<()> {
    if !store.is_objects() {
        // With the database store no key here can name an object anything
        // still holds: whatever landed is cleared outright.
        sqlx::query("DELETE FROM document_object_retries").execute(db).await?;
        return Ok(());
    }
    let started = time::OffsetDateTime::now_utc();
    let deadline = started + time::Duration::seconds(240);
    loop {
        if time::OffsetDateTime::now_utc() > deadline {
            tracing::warn!("object delete retries over their time budget; the next upkeep retries the rest");
            break;
        }
        let batch: Vec<(String, i32)> = sqlx::query_as(
            "SELECT object_key, attempts FROM document_object_retries
             WHERE tried_at IS NULL OR tried_at < $1
             ORDER BY tried_at NULLS FIRST, created_at LIMIT 100",
        )
        .bind(started)
        .fetch_all(db)
        .await?;
        if batch.is_empty() {
            break;
        }
        let batch_keys: Vec<String> = batch.iter().map(|(key, _)| key.clone()).collect();
        let attempts_of: std::collections::HashMap<String, i32> = batch.into_iter().collect();
        // A key that names a live paper's object is never deleted; its
        // record is wrong and is cleared. On a lookup error the pass ends
        // here: nothing is deleted and no record is touched.
        let keys = without_live(db, &batch_keys).await?;
        let mut failed = Vec::new();
        let mut gone: Vec<String> = batch_keys.iter().filter(|key| !keys.contains(key)).cloned().collect();
        let mut over_budget = false;
        for key in &keys {
            if time::OffsetDateTime::now_utc() > deadline {
                // Skipped by the budget, not tried: no tried_at, no attempts.
                over_budget = true;
                break;
            }
            match store.delete_each(std::slice::from_ref(key)).await.into_iter().next() {
                Some((_, error)) => {
                    let attempts = attempts_of.get(key).copied().unwrap_or(0) + 1;
                    if attempts >= 10 {
                        tracing::error!(%key, attempts, error = ?error, "object delete keeps failing");
                    } else {
                        tracing::warn!(%key, attempts, error = ?error, "object delete still failing; the next upkeep retries it");
                    }
                    failed.push(key.clone());
                }
                None => gone.push(key.clone()),
            }
        }
        sqlx::query("DELETE FROM document_object_retries WHERE object_key = ANY($1)").bind(&gone).execute(db).await?;
        sqlx::query(
            "UPDATE document_object_retries SET tried_at = $2, attempts = attempts + 1 WHERE object_key = ANY($1)",
        )
        .bind(&failed)
        .bind(started)
        .execute(db)
        .await?;
        if over_budget || (!keys.is_empty() && failed.len() == keys.len()) {
            break;
        }
    }
    Ok(())
}

/// `keys` without any that name a live paper's object — one whose document
/// row (the key's last segment) exists and is unpurged. Such an object is
/// never deleted: the record or the cleanup that names it is wrong, and
/// deleting it would destroy the live paper.
async fn without_live(db: &PgPool, keys: &[String]) -> sqlx::Result<Vec<String>> {
    let ids: Vec<Uuid> =
        keys.iter().filter_map(|key| key.rsplit('/').next().and_then(|last| Uuid::parse_str(last).ok())).collect();
    if ids.is_empty() {
        return Ok(keys.to_vec());
    }
    let live: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM claim_documents WHERE id = ANY($1) AND purged_at IS NULL")
        .bind(&ids)
        .fetch_all(db)
        .await?;
    Ok(keys
        .iter()
        .filter(|key| {
            let id = key.rsplit('/').next().and_then(|last| Uuid::parse_str(last).ok());
            let skip = id.is_some_and(|id| live.contains(&id));
            if skip {
                tracing::warn!(%key, "not deleting an object a live paper uses");
            }
            !skip
        })
        .cloned()
        .collect())
}

/// The fast path of object deletion, after a purge or delete commits: try
/// each key now and clear its retry record once the store confirms it.
/// What fails keeps its record — the trigger wrote it in the same
/// transaction — for the hourly upkeep.
pub(crate) async fn delete_objects(db: &PgPool, store: &DocumentStore, keys: &[String]) {
    if keys.is_empty() || !store.is_objects() {
        return;
    }
    let keys = match without_live(db, keys).await {
        Ok(keys) => keys,
        Err(error) => {
            tracing::warn!(error = ?error, "could not check for live papers; deleting nothing, the records stay");
            return;
        }
    };
    if keys.is_empty() {
        return;
    }
    let failed = store.delete_each(&keys).await;
    for (key, error) in &failed {
        tracing::warn!(%key, error = ?error, "could not delete a claim document object; the upkeep retries it");
    }
    let gone: Vec<String> = keys.iter().filter(|key| !failed.iter().any(|(f, _)| f == *key)).cloned().collect();
    if gone.is_empty() {
        return;
    }
    if let Err(error) =
        sqlx::query("DELETE FROM document_object_retries WHERE object_key = ANY($1)").bind(&gone).execute(db).await
    {
        tracing::warn!(error = ?error, "could not clear object delete records; the upkeep clears them");
    }
}

/// Deletes `keys` from the store after a rollback — the rows normally
/// never landed, so no trigger saw them: keys the store refuses go into
/// `document_object_retries` here, exactly what the trigger writes for the
/// paths that have a row. The live-paper check stays: a key listed before
/// its PUT can name another claim's live paper.
pub async fn delete_leftover_objects(db: &PgPool, store: &DocumentStore, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let keys = match without_live(db, keys).await {
        Ok(keys) => keys,
        Err(error) => {
            // Whether a key names a live paper is unknown: delete nothing
            // and record every key, for the upkeep to sort out.
            tracing::warn!(error = ?error, "could not check for live papers; recording every leftover key");
            if let Err(error) = sqlx::query(
                "INSERT INTO document_object_retries (object_key) SELECT * FROM unnest($1::text[]) ON CONFLICT DO NOTHING",
            )
            .bind(keys)
            .execute(db)
            .await
            {
                tracing::error!(
                    error = ?error,
                    keys = ?keys,
                    "could not record the leftover object keys; delete each object by hand — check first whether                      the key's document row (the key's last segment) exists and is unpurged: a live paper's object                      is never deleted"
                );
            }
            return;
        }
    };
    if keys.is_empty() {
        return;
    }
    let failed = store.delete_each(&keys).await;
    if failed.is_empty() || !store.is_objects() {
        return;
    }
    let failed_keys: Vec<String> = failed.iter().map(|(key, _)| key.clone()).collect();
    let recorded = sqlx::query(
        "INSERT INTO document_object_retries (object_key) SELECT * FROM unnest($1::text[]) ON CONFLICT DO NOTHING",
    )
    .bind(&failed_keys)
    .execute(db)
    .await;
    let errors: std::collections::HashMap<&String, &anyhow::Error> =
        failed.iter().map(|(key, error)| (key, error)).collect();
    match recorded {
        Ok(_) => {
            for key in &failed_keys {
                tracing::warn!(%key, error = ?errors[key], "could not delete a claim document object; the upkeep retries it");
            }
        }
        Err(insert_error) => {
            for key in &failed_keys {
                tracing::error!(%key, error = ?errors[key], insert_error = ?insert_error,
                    "could not delete a claim document object, and could not record it: delete it by hand");
            }
        }
    }
}

/// The app asks for a phone link for the account's own open claim, for
/// `kinds` (by default its missing required papers). One live link per
/// row: making one ends the one before, in the same transaction as the
/// `handoff_created` audit line (source `app`).
pub async fn create_handoff(
    db: &PgPool,
    actor: &Account,
    grant_id: Uuid,
    claim_id: Uuid,
    kinds: Vec<DocumentKind>,
) -> Result<HandoffLink, SubmitError> {
    let mut tx = db.begin().await?;
    let claim = lock_api_open(&mut tx, actor.id, claim_id).await?;
    let kinds = if kinds.is_empty() {
        let present = present_kinds(&mut tx, claim_id).await?;
        let kind = ClaimKind::parse(&claim.kind).expect("stored kinds are valid");
        let missing: Vec<DocumentKind> = kind
            .required()
            .iter()
            .copied()
            .filter(|required| !present.iter().any(|present| present == required.as_str()))
            .collect();
        // Nothing missing: the default is the required kinds themselves
        // (section 8.5), so the phone never shows a Done alone.
        if missing.is_empty() { kind.required().to_vec() } else { missing }
    } else {
        kinds
    };
    let kinds: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    let token = crypto::new_token("bwh_");
    let expires_at = OffsetDateTime::now_utc() + HANDOFF_TTL;
    // One live link per row: the one before ends here.
    sqlx::query("UPDATE claim_handoffs SET used_at = now() WHERE claim_id = $1 AND used_at IS NULL")
        .bind(claim_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO claim_handoffs (claim_id, account_id, grant_id, token_hash, kinds, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(claim_id)
    .bind(actor.id)
    .bind(grant_id)
    .bind(crypto::hash(&token))
    .bind(&kinds)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    audit(&mut tx, &claim, actor, "handoff_created", None, None, "app").await?;
    tx.commit().await?;
    Ok(HandoffLink { token, expires_at })
}

/// A live phone link: its row, the claim it is for, the account that
/// owns the claim and the kinds it was made for. Dead and unknown links
/// read exactly alike everywhere (`None`).
pub struct OpenHandoff {
    pub id: Uuid,
    pub claim_id: Uuid,
    pub account_id: Uuid,
    pub kinds: Vec<String>,
    /// Whether a phone already opened it: from then on only that browser's
    /// cookie admits, and the token address itself reads dead.
    pub opened: bool,
}

type HandoffRow = (Uuid, Uuid, Uuid, Vec<String>, bool);

fn handoff_row(row: HandoffRow) -> OpenHandoff {
    let (id, claim_id, account_id, kinds, opened) = row;
    OpenHandoff { id, claim_id, account_id, kinds, opened }
}

// A link ends early when the account is banned or the sign-in that made
// it is revoked (the server design, D22): both read dead, as every dead
// case does.
const LIVE_HANDOFF: &str =
    "SELECT h.id, h.claim_id, h.account_id, h.kinds, h.opened_at IS NOT NULL FROM claim_handoffs h
     JOIN accounts a ON a.id = h.account_id AND a.banned_at IS NULL
     JOIN oauth_grants g ON g.id = h.grant_id AND g.revoked_at IS NULL
     WHERE h.used_at IS NULL AND h.expires_at > now()";

/// The live link of a token, whatever its binding. `None` for an unknown,
/// used-up, superseded or expired token — the phone cannot tell them
/// apart.
pub async fn handoff_by_token(db: &PgPool, token: &str) -> sqlx::Result<Option<OpenHandoff>> {
    if !crypto::is_token(token, "bwh_") {
        return Ok(None);
    }
    let row: Option<HandoffRow> = sqlx::query_as(&format!("{LIVE_HANDOFF} AND token_hash = $1"))
        .bind(crypto::hash(token))
        .fetch_optional(db)
        .await?;
    Ok(row.map(handoff_row))
}

/// The first open binds the link to its one phone: the binder secret's
/// hash is stored, and from then on the token address reads dead and only
/// the cookie admits. `false` when another browser won.
pub async fn bind_handoff(db: &PgPool, handoff_id: Uuid, binder: &str) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE claim_handoffs SET opened_at = now(), binder_hash = $2
         WHERE id = $1 AND opened_at IS NULL AND used_at IS NULL AND expires_at > now()",
    )
    .bind(handoff_id)
    .bind(crypto::hash(binder))
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows > 0)
}

/// The live link of a phone's binder cookie.
pub async fn handoff_by_binder(db: &PgPool, binder: &str) -> sqlx::Result<Option<OpenHandoff>> {
    if !crypto::is_token(binder, "bwb_") {
        return Ok(None);
    }
    let row: Option<HandoffRow> = sqlx::query_as(&format!("{LIVE_HANDOFF} AND binder_hash = $1"))
        .bind(crypto::hash(binder))
        .fetch_optional(db)
        .await?;
    Ok(row.map(handoff_row))
}

/// Done was tapped, or a newer link ended this one: it never works again.
/// Returns whether it was still live.
pub async fn use_handoff(db: &PgPool, handoff_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query("UPDATE claim_handoffs SET used_at = now() WHERE id = $1 AND used_at IS NULL")
        .bind(handoff_id)
        .execute(db)
        .await?
        .rows_affected();
    Ok(rows > 0)
}

/// Where the row's latest phone link stands, for the computer's polling:
/// `waiting` unopened, `opened` bound to a phone, `done` used up,
/// `expired` out of time. `None` when the row never had one.
type HandoffStatusRow = (Option<OffsetDateTime>, Option<OffsetDateTime>, OffsetDateTime, Vec<String>);

pub async fn handoff_status(
    db: &PgPool,
    claim_id: Uuid,
) -> sqlx::Result<Option<(String, OffsetDateTime, Vec<String>)>> {
    let row: Option<HandoffStatusRow> = sqlx::query_as(
        "SELECT opened_at, used_at, expires_at, received FROM claim_handoffs WHERE claim_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(claim_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(opened_at, used_at, expires_at, received)| {
        let state = if used_at.is_some() {
            "done"
        } else if expires_at <= OffsetDateTime::now_utc() {
            "expired"
        } else if opened_at.is_some() {
            "opened"
        } else {
            "waiting"
        };
        (state.to_owned(), expires_at, received)
    }))
}

/// The upload gate of a phone link: at most 20 uploads, atomic, so two
/// phones-in-one cannot pass more. `false` when the link is spent, used
/// or expired — the file is refused before it is stored.
pub async fn take_handoff_upload(db: &PgPool, handoff_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE claim_handoffs SET uploads = uploads + 1
         WHERE id = $1 AND uploads < 20 AND used_at IS NULL AND expires_at > now()",
    )
    .bind(handoff_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows > 0)
}

/// A refused phone upload gives its slot back, so only a file that lands
/// counts toward the link's 20 (the review of #97).
pub async fn refund_handoff_upload(db: &PgPool, handoff_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE claim_handoffs SET uploads = greatest(uploads - 1, 0) WHERE id = $1")
        .bind(handoff_id)
        .execute(db)
        .await?;
    Ok(())
}

/// A paper the phone added through the link: the kind joins `received`,
/// for the computer's polling.
pub async fn note_handoff_received(db: &PgPool, handoff_id: Uuid, kind: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE claim_handoffs SET received = array_append(received, $2) WHERE id = $1 AND NOT $2 = ANY(received)",
    )
    .bind(handoff_id)
    .bind(kind)
    .execute(db)
    .await?;
    Ok(())
}

/// `GET /api/tax-profiles`: the account's active TINs. The Buwiz apps treat
/// any profile with permissions as a license to use their BIR tools. Only
/// the BIR app (scope `app`) sees the full TIN; everyone else gets the
/// opaque `id` and the masked TIN.
///
/// `?include=pending` also lists TINs still being checked or sent back for
/// a fix, and adds `status` to every profile. Those can prepare returns
/// but not send them; their `id` stays the same once approved.
///
/// Every mode counts toward one limit per sign-in
/// ([`PROFILE_READS_PER_SIGN_IN`] in [`PROFILE_READS_WINDOW`]): past it,
/// `429 rate_limited` with `Retry-After`. The app reads the list at start,
/// on foreground and before Queue, never on a timer.
pub async fn tax_profiles(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    bearer: Bearer,
) -> Result<Json<Value>, ApiError> {
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let full = bearer.sees_full_tins();
    let include: Vec<&str> =
        query.get("include").map(|include| include.split(',').map(str::trim).collect()).unwrap_or_default();
    // Other scopes read the list as before, without the 1.0.1 details fields.
    let wants_details = include.contains(&"all") && include.contains(&"details") && full;
    if include.contains(&"all") {
        let mail_visible = full && crate::filing::tin_mail::address_visible(&state, &bearer).await?;
        let mut entries = all_profiles(&state, bearer.account.id, full, mail_visible).await?;
        if wants_details {
            profile_details::add_details_to_profiles(
                &state.db,
                &state.config.document_key,
                bearer.account.id,
                &mut entries,
            )
            .await?;
        }
        let profiles: Vec<Value> = entries.into_iter().map(|entry| entry.json).collect();
        let mut answer = json!({ "include": "all", "profiles": profiles });
        // Whether an app that adds or verifies a personal TIN asks for its person.
        if full && state.config.claim_person {
            answer["takes_person"] = json!(true);
        }
        return Ok(Json(answer));
    }
    let profiles = if include.contains(&"pending") {
        profiles_with_open(&state.db, bearer.account.id, full).await?
    } else {
        active_profiles(&state.db, bearer.account.id, full).await?
    };
    Ok(Json(json!({ "profiles": profiles })))
}

/// Reads of `GET /api/tax-profiles` one sign-in (an app's grant: one per
/// device sign-in) may make in [`PROFILE_READS_WINDOW`], every mode
/// together. Start, foreground and Queue never come near it; a retry loop
/// does.
pub const PROFILE_READS_PER_SIGN_IN: u32 = 120;
pub const PROFILE_READS_WINDOW: Duration = Duration::minutes(10);
/// Tries at `POST /api/tax-profiles` one sign-in may make in
/// [`PROFILE_ADDS_WINDOW`], whatever comes of them: the app adds a TIN
/// only when the person presses its button.
pub const PROFILE_ADDS_PER_SIGN_IN: u32 = 10;
pub const PROFILE_ADDS_WINDOW: Duration = Duration::hours(1);
/// Writes of tax profile details one sign-in may make in
/// [`PROFILE_WRITES_WINDOW`]. They are small and explicit, but still
/// writes, so a retry loop does not turn into unlimited database work.
pub const PROFILE_WRITES_PER_SIGN_IN: u32 = 60;
pub const PROFILE_WRITES_WINDOW: Duration = Duration::hours(1);
/// Reads of returns kept online, in [`PROFILE_READS_WINDOW`].
const RETURN_READS_PER_SIGN_IN: u32 = 3_000;
/// Pages of certificates of registration one sign-in may read in the same time.
const COR_PAGES_PER_SIGN_IN: u32 = 600;
/// Saves of them, and as many deletes, in [`PROFILE_WRITES_WINDOW`].
const RETURN_SAVES_PER_ACCOUNT: u32 = 2_000;
/// Calls of `/api/mail/…` one sign-in may make in [`PROFILE_READS_WINDOW`].
/// The app asks every 10 minutes and after a letter was opened.
const MAIL_CALLS_PER_SIGN_IN: u32 = 60;
/// Looks at and adds of a firm's clients per sign-in, in [`PROFILE_READS_WINDOW`].
const CLIENT_CALLS_PER_SIGN_IN: u32 = 60;

/// Once a limiter's map of sign-ins is full (100,000 in one window), the
/// sign-ins new in that window share this many times one sign-in's
/// limit, not counted by sign-in. Each needs a signed-in token, so real
/// use never gets there.
const PAST_FULL_SIGN_INS: u32 = 100;

/// The limits on the TIN list and the app's add, per sign-in, in memory
/// ([`RateLimiter`]): a restart starts them again.
pub struct ProfileLimits {
    /// `GET /api/tax-profiles`.
    pub reads: RateLimiter<Uuid>,
    /// `POST /api/tax-profiles`.
    pub adds: RateLimiter<Uuid>,
    /// `PUT /api/tax-profiles/{id}/details`.
    pub writes: RateLimiter<Uuid>,
    /// The confirmations feed (`GET /api/bir-confirmations` and under),
    /// 120 in 10 minutes across its paths (relay-protocol.md §12.3).
    pub confirmations: RateLimiter<Uuid>,
    /// The filing record (`/api/filings` and a TIN's `/filings`), 120 in 10
    /// minutes (relay-protocol.md §5.5).
    pub filings: RateLimiter<Uuid>,
    /// Reads of the returns kept online (`/api/returns`), 3,000 in 10
    /// minutes: a new device reads each one (relay-protocol.md §5.6).
    pub returns: RateLimiter<Uuid>,
    /// Their saves, 2,000 an hour by account: the first upload
    /// is all of a device's.
    pub return_saves: RateLimiter<Uuid>,
    /// Deletes of one return, as many again.
    pub return_deletes: RateLimiter<Uuid>,
    /// Pages of certificates of registration, 600 in 10 minutes: a TIN has up
    /// to 300 (relay-protocol.md §10).
    pub cor_pages: RateLimiter<Uuid>,
    /// Looks at and adds of a firm's clients, 60 in 10 minutes
    /// (relay-protocol.md §10).
    pub clients: RateLimiter<Uuid>,
    /// Mail's boxes and read marks (`/api/mail/…`), 60 in 10 minutes
    /// (relay-protocol.md §14.5).
    pub mail: RateLimiter<Uuid>,
}

impl Default for ProfileLimits {
    fn default() -> Self {
        Self {
            reads: RateLimiter::with_overflow_budget(
                PROFILE_READS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                PROFILE_READS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            adds: RateLimiter::with_overflow_budget(
                PROFILE_ADDS_PER_SIGN_IN,
                PROFILE_ADDS_WINDOW,
                PROFILE_ADDS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            writes: RateLimiter::with_overflow_budget(
                PROFILE_WRITES_PER_SIGN_IN,
                PROFILE_WRITES_WINDOW,
                PROFILE_WRITES_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            confirmations: RateLimiter::with_overflow_budget(
                PROFILE_READS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                PROFILE_READS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            filings: RateLimiter::with_overflow_budget(
                PROFILE_READS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                PROFILE_READS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            returns: RateLimiter::with_overflow_budget(
                RETURN_READS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                RETURN_READS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            cor_pages: RateLimiter::with_overflow_budget(
                COR_PAGES_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                COR_PAGES_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            return_saves: RateLimiter::with_overflow_budget(
                RETURN_SAVES_PER_ACCOUNT,
                PROFILE_WRITES_WINDOW,
                RETURN_SAVES_PER_ACCOUNT * PAST_FULL_SIGN_INS,
            ),
            return_deletes: RateLimiter::with_overflow_budget(
                RETURN_SAVES_PER_ACCOUNT,
                PROFILE_WRITES_WINDOW,
                RETURN_SAVES_PER_ACCOUNT * PAST_FULL_SIGN_INS,
            ),
            clients: RateLimiter::with_overflow_budget(
                CLIENT_CALLS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                CLIENT_CALLS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
            mail: RateLimiter::with_overflow_budget(
                MAIL_CALLS_PER_SIGN_IN,
                PROFILE_READS_WINDOW,
                MAIL_CALLS_PER_SIGN_IN * PAST_FULL_SIGN_INS,
            ),
        }
    }
}

/// What the app sends to add a TIN.
#[derive(Deserialize)]
struct AppAdd {
    kind: String,
    tin: String,
    registered_name: String,
    #[serde(default)]
    trade_name: Option<String>,
    #[serde(default)]
    person: Option<Typed>,
}

const BAD_ADD: &str = "Send a JSON object with kind, tin and registered_name.";
/// The refusal of a test TIN on `POST /api/tax-profiles`.
pub const TEST_TIN_REFUSED: &str =
    "This TIN is reserved for testing: only Buwiz staff add test TINs. If it is yours, write to support@buwiz.com.";

/// `POST /api/tax-profiles`: the BIR app (scope `app` only) adds a TIN to
/// the account as not verified, without papers, as the site's "add papers
/// later" does. The app calls it only from an explicit "Activate this TIN
/// to send" button on a tax profile that is not on the account; never
/// when a tax profile is created: a profile made on a device stays on the
/// device until the person asks to activate it.
///
/// The TIN is read as the site's add-a-TIN form reads it without a branch
/// field ([`Tin::parse_combined_any`]: 9 digits for head office, 12 or 14
/// with the branch, dashes and spaces allowed). A test TIN is refused
/// `test_tin` before the database is asked anything: staff add those.
/// Then [`add_from_app`]: the same checks as the site, which look at this
/// account's rows only, so adding a TIN another account holds answers as
/// adding a free one does. `201 {"profile": …}` is the row as
/// `include=all` lists it.
///
/// Names follow the site's rules ([`check_names`]): a registered name is
/// needed, and each name has at most [`MAX_NAME_BYTES`] bytes once
/// trimmed. A trade name is taken for either kind, as on the site.
///
/// Refusals: `403` as [`Bearer::require_app`]; `400` `bad_request` (not
/// the JSON asked for, or an unknown `kind`), `bad_tin`, `name_missing`
/// (no registered name), `name_too_long`, `test_tin`; `409` `tin_already_active`, `tin_already_added`,
/// `claim_already_pending`, `too_many_unverified`; `429 rate_limited` past
/// [`PROFILE_ADDS_PER_SIGN_IN`] tries in [`PROFILE_ADDS_WINDOW`].
pub async fn add_tax_profile(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.adds.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let request: AppAdd = serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad_request", BAD_ADD))?;
    let kind =
        ClaimKind::parse(&request.kind).ok_or(ApiError::bad_request("bad_request", Notice::KindMissing.message()))?;
    let tin =
        Tin::parse_combined_any(&request.tin).map_err(|notice| ApiError::bad_request("bad_tin", notice.message()))?;
    // Before the database: its check refuses such a row too, as an error.
    if tin.is_test() {
        return Err(ApiError::bad_request("test_tin", TEST_TIN_REFUSED));
    }
    let claim = NewClaim {
        kind,
        tin,
        registered_name: request.registered_name,
        trade_name: request.trade_name.unwrap_or_default(),
        person: request.person.map(checked_person).transpose()?.filter(|_| state.config.claim_person),
        uploads: Vec::new(),
        papers_later: true,
    };
    let added = add_from_app(&state.db, &state.documents, &state.config.document_key, &bearer.account, claim).await;
    let claim_id = match added {
        Ok(claim_id) => claim_id,
        Err(SubmitError::Invalid(notice)) => return Err(add_refusal(notice)),
        Err(SubmitError::Internal(error)) => return Err(ApiError::Internal(error)),
    };
    tracing::info!(%claim_id, account = %bearer.account.id, grant = %bearer.grant_id, "tin added from the app");
    let mail_visible = crate::filing::tin_mail::address_visible(&state, &bearer).await?;
    let profile = listed_profile(&state, bearer.account.id, claim_id, bearer.sees_full_tins(), mail_visible)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(json!({ "profile": profile }))).into_response())
}

/// The `person` of an API call, or `400 bad_field` with the `field` that
/// cannot be used.
pub fn checked_person(typed: Typed) -> Result<Person, ApiError> {
    typed.check().map_err(|bad| profile_details::bad_field(bad.field, bad.message))
}

/// A refusal of [`add_from_app`], as the app reads it: what this account
/// already holds is a `409`, the rest a `400`. Each code and message is the
/// site's notice's.
pub fn add_refusal(notice: Notice) -> ApiError {
    let status = match notice {
        Notice::TinAlreadyActive
        | Notice::TinAlreadyAdded
        | Notice::ClaimAlreadyPending
        | Notice::TooManyUnverified => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    ApiError::Client { status, code: notice.code(), message: notice.message() }
}

/// The longest staff note the TIN list hands the apps.
pub const SHOWN_NOTE_CHARS: usize = 200;

#[derive(sqlx::FromRow)]
struct ListedClaim {
    id: Uuid,
    tin_root: String,
    branch_code: String,
    registered_name: String,
    trade_name: Option<String>,
    status: String,
    paused: bool,
    decided_at: Option<OffsetDateTime>,
    fix_reasons: Vec<String>,
    fix_note: Option<String>,
}

/// The TIN's Buwiz address on one row (D42, D48): on the standing the
/// row reads — its own approved review, paused or not, or a live `file`
/// grant under an approved, unpaused owner — never on a test TIN's. The
/// one builder of it, so the list, the single row and the add answer
/// never disagree (D15). Only the `full` view ever carries it: the
/// builder itself keeps the TIN-bearing address away from masked scopes.
fn confirmation_email(
    json: &mut Value,
    effective: &gate::Standing,
    row: &ListedClaim,
    full: bool,
    mail_visible: bool,
    copy: Option<crate::filing::copy::State>,
) {
    if full
        && mail_visible
        && matches!(effective, gate::Standing::Sendable { .. } | gate::Standing::Paused)
        && !crate::account::tin::is_test_root(&row.tin_root)
    {
        json["confirmation_email"] = json!(format!("{}@buwiz.com", row.tin_root));
        // The copy (§13.5): only a row approved on its own review carries
        // it — paused or not — never one shared with the reader, file
        // grant or not. It is omitted wherever no copy can exist.
        if row.status == "approved" {
            json["copy"] = copy.unwrap_or(crate::filing::copy::State::Off).json();
        }
    }
}

/// `include=all`: every TIN on the account that is not ended, each with
/// where it stands for sending ([`gate::classify`], so the list and the
/// gate agree), what the app does next ([`gate::Standing::next`]), the
/// words for it and the link to its next step. TINs that
/// can send come first, then paused ones, both in the order they became
/// active; then the rest, oldest first. Only the BIR app (`full`) gets the
/// TIN, filing permissions, the links and the staff's note.
async fn all_profiles(
    state: &AppState,
    account_id: Uuid,
    full: bool,
    mail_visible: bool,
) -> sqlx::Result<Vec<profile_details::ProfileListEntry>> {
    let (db, document_key, origin) = (&state.db, &state.config.document_key, &state.config.account_origin);
    let rows: Vec<ListedClaim> = sqlx::query_as(&format!(
        "SELECT {LISTED_COLUMNS} FROM tin_claims
         WHERE account_id = $1 AND {}
         ORDER BY created_at, id",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    let mut listed: Vec<(gate::Standing, ListedClaim)> =
        rows.into_iter().map(|row| (gate::classify(row.id, &row.status, row.paused, &row.fix_reasons), row)).collect();
    // A stable sort keeps the oldest-first order within each group.
    listed.sort_by_key(|(standing, row)| match standing {
        gate::Standing::Sendable { .. } => (0, row.decided_at),
        gate::Standing::Paused => (1, row.decided_at),
        _ => (2, None),
    });
    let sharing = if full {
        sharing_of(state, account_id, &listed.iter().map(|(_, row)| row.id).collect::<Vec<_>>()).await?
    } else {
        std::collections::HashMap::new()
    };
    // The copy's state, read lazily after the promotion (§13.5): only
    // asked for when an address can show at all.
    let mut copies = std::collections::HashMap::new();
    if full && mail_visible {
        crate::filing::copy::promote(db, document_key).await?;
        copies = crate::filing::copy::settings_of_many(
            db,
            document_key,
            &listed.iter().map(|(_, row)| row.id).collect::<Vec<_>>(),
        )
        .await?;
    }
    listed
        .into_iter()
        .map(|(standing, row)| {
            let through = sharing.get(&row.id).map_or(&standing, |sharing| sharing.over(&standing));
            let mut json = listed_json(through, &row, full, origin);
            let effective = sharing.get(&row.id).map_or(&standing, |sharing| sharing.addressed(&standing));
            let copy = match copies.remove(&row.id) {
                // A failure to unseal is an error, never a silent "off".
                Some(settings) => Some(settings.state(document_key, row.id).map_err(|error| {
                    tracing::error!(error = ?error, "copy: the sealed addresses failed to unseal");
                    sqlx::Error::Decode(error.to_string().into())
                })?),
                None => None,
            };
            confirmation_email(&mut json, effective, &row, full, mail_visible, copy);
            if let Some(sharing) = sharing.get(&row.id) {
                sharing.add_to(&mut json, &row);
            }
            Ok(profile_details::ProfileListEntry {
                json,
                id: row.id,
                tin_root: row.tin_root.clone(),
                branch_code: row.branch_code.clone(),
                registered_name: row.registered_name.clone(),
                trade_name: row.trade_name.clone().unwrap_or_default(),
            })
        })
        .collect::<sqlx::Result<Vec<_>>>()
}

/// The sharing fields of one `include=all` row (D29), and the standing
/// the row takes through them (D31): a live `file` grant on an approved,
/// unpaused owner row makes the grantee's own row sendable — it reads
/// `approved` and `can_send` true, as the gate answers for it. Anything
/// less (a view grant, the owner's pause, a share that ended) changes
/// nothing of how the row reads: it keeps its own state.
struct Sharing {
    owned_elsewhere: bool,
    access_request: Value,
    shared: Value,
    /// The live file grant's standing override, when one applies.
    standing: Option<gate::Standing>,
    /// Whether the account is offered sharing by form.
    by_form: bool,
    /// Whether notes and a name of its own are taken from the account.
    words: bool,
    /// Whether the account's app keeps the tax facts of each year here.
    year_facts: bool,
    /// On an owner's row: suggestions that wait and changes not read yet.
    waiting: (i64, i64),
    /// Whether the server keeps certificates of registration.
    cor: bool,
    /// The firm's client on the row.
    client: Option<clients::Line>,
    /// On an owner's row: firms that ask whether they go on.
    firm_questions: i64,
    /// On a row that files for an owner, where that is offered: whether the owner gets
    /// the returns.
    gives_owner: Option<bool>,
}

impl Sharing {
    /// The standing the row takes, as the gate reads it: papers sent for review
    /// keep their own unless the row sends.
    fn over<'a>(&'a self, own: &'a gate::Standing) -> &'a gate::Standing {
        match &self.standing {
            Some(through) if through.can_send() || matches!(own, gate::Standing::Unverified) => through,
            _ => own,
        }
    }

    /// The standing the TIN's Buwiz address shows by: a client's TIN has no
    /// owner whose mail it is.
    fn addressed<'a>(&'a self, own: &'a gate::Standing) -> &'a gate::Standing {
        if self.client.is_some() { own } else { self.over(own) }
    }

    /// The sharing fields, on the row's JSON.
    fn add_to(&self, profile: &mut Value, row: &ListedClaim) {
        profile["owned_elsewhere"] = json!(self.owned_elsewhere);
        profile["access_request"] = self.access_request.clone();
        profile["shared"] = self.shared.clone();
        if let Some(client) = &self.client {
            profile["managed"] = client.json();
            // A word of its own: "approved" reads as proven by this account.
            if row.status == "unverified" || profile["can_send"] == true {
                profile["status"] = json!("managed");
            }
        }
        if let Some(gives_owner) = self.gives_owner {
            profile["gives_owner"] = json!(gives_owner);
        }
        if self.firm_questions > 0 {
            profile["firm_questions"] = json!(self.firm_questions);
        }
        let tin = Tin::parse_any(&row.tin_root, &row.branch_code);
        let real = tin.is_ok_and(|tin| !tin.is_test());
        if self.year_facts && real {
            profile["year_facts"] = json!(true);
        }
        if self.by_form && real {
            profile["sharing"] = json!(2);
            if self.words {
                profile["sharing_words"] = json!(true);
            }
            if row.status == "approved" {
                profile["open_suggestions"] = json!(self.waiting.0);
                profile["unread_changes"] = json!(self.waiting.1);
                if self.cor {
                    profile["cor"] = json!(true);
                }
            }
        }
    }
}

/// The sharing of every row `id` of this account, for `include=all`.
/// App scope only (D5, D33): callers of the plain and pending lists never
/// reach this.
async fn sharing_of(
    state: &AppState,
    account_id: Uuid,
    ids: &[Uuid],
) -> sqlx::Result<std::collections::HashMap<Uuid, Sharing>> {
    let db = &state.db;
    use std::collections::HashMap;
    let mut map = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    // owned_elsewhere: another account holds the same TIN and branch approved.
    let owned: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT c.id FROM tin_claims c
         WHERE c.id = ANY($1) AND c.status <> 'approved' AND EXISTS (
             SELECT 1 FROM tin_claims o WHERE o.tin_root = c.tin_root AND o.branch_code = c.branch_code
               AND o.status = 'approved' AND o.account_id <> c.account_id)",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let owned: std::collections::HashSet<Uuid> = owned.into_iter().map(|(id,)| id).collect();
    // The latest access request of each row.
    type Request = (Uuid, String, OffsetDateTime, Option<OffsetDateTime>, Option<Value>, Option<Value>);
    let requests: Vec<Request> = sqlx::query_as(
        "SELECT DISTINCT ON (claim_id) claim_id, state, asked_at, answered_at, asked, allowed
         FROM claim_access_requests WHERE claim_id = ANY($1) ORDER BY claim_id, asked_at DESC",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    // Live grants joining each row as the grantee.
    // `grant_live`'s conditions, as the gate reads them (D30): not
    // revoked, not left, the owner's account unbanned — and both rows
    // live. The grantee side matters where a row is read ended, as the
    // single-row read reads it: an ended row never reads sendable through
    // a grant that outlived it, so the list and the gate agree.
    #[derive(sqlx::FromRow)]
    struct Shared {
        id: Uuid,
        grantee_claim_id: Uuid,
        owner_claim_id: Uuid,
        role: String,
        created_at: OffsetDateTime,
        owner_status: String,
        owner_paused: bool,
    }
    let grants: Vec<Shared> = sqlx::query_as(&format!(
        "SELECT g.id, g.grantee_claim_id, g.owner_claim_id, g.role, g.created_at, oc.status AS owner_status,
                oc.paused_at IS NOT NULL AS owner_paused
         FROM claim_grants g
         JOIN tin_claims oc ON oc.id = g.owner_claim_id
         JOIN tin_claims gc ON gc.id = g.grantee_claim_id
         WHERE g.grantee_claim_id = ANY($1) AND g.revoked_at IS NULL AND g.left_at IS NULL
           AND gc.{live}
           AND NOT EXISTS (SELECT 1 FROM accounts oa WHERE oa.id = oc.account_id AND oa.banned_at IS NOT NULL)
         ORDER BY g.created_at DESC",
        live = gate::LIVE_SQL
    ))
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut accesses = access::of_grants(db, &grants.iter().map(|grant| grant.id).collect::<Vec<_>>()).await?;
    let by_form = access::offered(state, account_id).await?;
    let year_facts = year_facts::kept(state, account_id, ids).await?;
    let prepared: Vec<Uuid> = grants
        .iter()
        .filter(|grant| by_form && accesses.get(&grant.id).is_some_and(Access::prepares))
        .map(|grant| grant.owner_claim_id)
        .collect();
    let takers = firm_drafts::takers(db, &state.config, &prepared, Uuid::nil(), returns::MAX_BYTES).await?;
    let (open, unread) = if by_form {
        (suggestions::open_on(db, account_id, ids).await?, managed::unread(db, account_id, ids).await?)
    } else {
        Default::default()
    };
    let frozen = !grants.is_empty() && firms::is_frozen(db, account_id).await?;
    let questions = firm_questions::open_on(db, ids, state.config.managed_tins).await?;
    let gives = if hand_over::offered(db, &state.config, account_id).await? {
        hand_over::asked(db, ids).await?
    } else {
        Vec::new()
    };
    let mut lines = clients::live_of(db, ids, state.config.managed_tins).await?;
    let of =
        |counts: &[(Uuid, i64)], id: Uuid| counts.iter().find(|(row, _)| *row == id).map_or(0, |(_, count)| *count);
    for id in ids {
        let mut sharing = Sharing {
            owned_elsewhere: owned.contains(id),
            access_request: Value::Null,
            shared: Value::Null,
            standing: None,
            by_form,
            words: state.config.sharing_words,
            year_facts: year_facts.contains(id),
            waiting: (of(&open, *id), of(&unread, *id)),
            cor: state.cor.is_some(),
            client: None,
            firm_questions: questions.get(id).copied().unwrap_or(0),
            gives_owner: gives.iter().find(|(row, _)| row == id).map(|(_, agreed)| *agreed),
        };
        if let Some((_, state, asked_at, answered_at, asked, allowed)) =
            requests.iter().find(|request| request.0 == *id)
        {
            // An open ask expires 30 days after it was made; the lazy
            // expiry writes it on the next write, but the list already
            // reads it as expired.
            let expired = state == "open" && *asked_at < OffsetDateTime::now_utc() - time::Duration::days(30);
            sharing.access_request = json!({
                "state": if expired { "expired" } else { state.as_str() },
                "asked_at": asked_at.unix_timestamp(),
                "answered_at": answered_at.map(OffsetDateTime::unix_timestamp),
            });
            sharing::add_asked(&mut sharing.access_request, asked.clone(), allowed.clone());
        }
        if let Some(grant) = grants.iter().find(|grant| grant.grantee_claim_id == *id) {
            // The grant counts as shared only while its rows live: the
            // row itself is live here (it is listed), so ask the owner's.
            // The standing override applies exactly when the grant makes
            // the row sendable — anything less and the row keeps its own
            // fix or wait state, so the list and the send never disagree.
            if grant.owner_status == "approved" {
                sharing.shared = json!({ "role": grant.role, "since": grant.created_at.unix_timestamp() });
                if by_form {
                    sharing.shared["grant_id"] = json!(grant.id);
                }
                if let Some(access) = accesses.remove(&grant.id).filter(|access| by_form || !access.is_legacy()) {
                    sharing.shared["access"] = access.json();
                    if by_form && state.cor.is_some() && access.shows_cor() {
                        sharing.shared["cor"] = json!(true);
                    }
                    if by_form && access.prepares() {
                        sharing.shared["takes_drafts"] = json!(takers.contains(&grant.owner_claim_id));
                    }
                }
                if grant.role == "file" && !grant.owner_paused {
                    sharing.standing = Some(if frozen {
                        gate::Standing::Held(clients::Hold::Frozen)
                    } else {
                        gate::Standing::Sendable { claim_id: *id }
                    });
                }
            }
        }
        // A share comes first, as in the gate.
        if sharing.shared.is_null()
            && let Some(at) = lines.iter().position(|line| line.claim_id == *id)
        {
            let line = lines.swap_remove(at);
            sharing.standing = line.standing();
            sharing.client = Some(line);
        }
        map.insert(*id, sharing);
    }
    Ok(map)
}

/// The columns of a [`ListedClaim`].
const LISTED_COLUMNS: &str =
    "id, tin_root, branch_code, registered_name, trade_name, status, paused_at IS NOT NULL AS paused,
     decided_at, fix_reasons, fix_note";

/// One claim of this account as `include=all` lists it.
async fn listed_profile(
    state: &AppState,
    account_id: Uuid,
    claim_id: Uuid,
    full: bool,
    mail_visible: bool,
) -> sqlx::Result<Option<Value>> {
    let (db, document_key, origin) = (&state.db, &state.config.document_key, &state.config.account_origin);
    let row: Option<ListedClaim> =
        sqlx::query_as(&format!("SELECT {LISTED_COLUMNS} FROM tin_claims WHERE id = $1 AND account_id = $2"))
            .bind(claim_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let standing = gate::classify(row.id, &row.status, row.paused, &row.fix_reasons);
    let json = if full {
        let sharing = sharing_of(state, account_id, &[row.id]).await?;
        let through = sharing.get(&row.id).map_or(&standing, |sharing| sharing.over(&standing));
        let mut base = listed_json(through, &row, full, origin);
        if let Some(sharing) = sharing.get(&row.id) {
            sharing.add_to(&mut base, &row);
        }
        let effective = sharing.get(&row.id).map_or(&standing, |sharing| sharing.addressed(&standing));
        let copy = if mail_visible {
            crate::filing::copy::promote(db, document_key).await?;
            crate::filing::copy::settings_of(db, document_key, row.id)
                .await?
                .and_then(|settings| settings.state(document_key, row.id).ok())
        } else {
            None
        };
        confirmation_email(&mut base, effective, &row, full, mail_visible, copy);
        base
    } else {
        listed_json(&standing, &row, full, origin)
    };
    Ok(Some(json))
}

/// One claim of this account as the TIN list shows it — the one builder
/// of the list row, the add answer and the single-row read (the server
/// design, D15) — with an ended row reading its own status word
/// (`rejected`, `withdrawn`, `removed`, `revoked`) instead of
/// `not_active`.
pub async fn api_profile(
    state: &AppState,
    account_id: Uuid,
    claim_id: Uuid,
    full: bool,
    mail_visible: bool,
) -> sqlx::Result<Option<Value>> {
    let Some(mut profile) = listed_profile(state, account_id, claim_id, full, mail_visible).await? else {
        return Ok(None);
    };
    if profile["status"] == "not_active" {
        let status: Option<String> = sqlx::query_scalar("SELECT status FROM tin_claims WHERE id = $1")
            .bind(claim_id)
            .fetch_optional(&state.db)
            .await?;
        if let Some(status) = status {
            profile["status"] = json!(status);
        }
    }
    Ok(Some(profile))
}

fn listed_json(standing: &gate::Standing, row: &ListedClaim, full: bool, origin: &str) -> Value {
    let tin = Tin::parse_any(&row.tin_root, &row.branch_code).expect("stored TINs have the shape of one");
    let active = row.status == "approved";
    let action = match standing {
        gate::Standing::Unverified => Some(("Verify to send", "verify")),
        gate::Standing::NeedsFix { .. } => Some(("Fix and send again", "fix")),
        _ => None,
    };
    let mut profile = json!({
        "id": row.id,
        "tin_masked": tin.masked(),
        "registered_name": row.registered_name,
        "activated_at": row.decided_at.filter(|_| active).map(OffsetDateTime::unix_timestamp),
        "permissions": match (full, standing.can_send()) {
            (true, true) => PROFILE_PERMISSIONS,
            (true, false) => OPEN_PERMISSIONS,
            (false, _) => VIEW_PERMISSIONS,
        },
        "status": standing.api_status(),
        "can_send": standing.can_send(),
        // For the BIR app's token, `fix` exactly when the row has an
        // `action` (other clients get no links); `send` exactly when it can
        // send, for every token.
        "next": standing.next(),
        "message": standing.list_message(),
        "action": match action {
            Some((label, page)) if full => json!({ "label": label, "url": format!("{origin}/tins/claims/{}/{page}", row.id) }),
            _ => Value::Null,
        },
    });
    if full {
        profile["tin"] = json!(tin.to_string());
    }
    // Only on a test TIN, so every other row reads as before. One that can
    // send says its send is a dry run.
    if tin.is_test() {
        profile["test_only"] = json!(true);
        if standing.can_send() {
            profile["message"] = json!(gate::TEST_TIN_MESSAGE);
        }
    }
    if let gate::Standing::NeedsFix { reasons } = standing {
        profile["reasons"] = json!(reasons);
        profile["reason_codes"] = json!(row.fix_reasons);
        profile["note"] = json!(row.fix_note.as_deref().filter(|_| full).map(shown_note));
    }
    profile
}

/// A staff note as the apps show it: on one line, at most
/// [`SHOWN_NOTE_CHARS`] characters.
fn shown_note(note: &str) -> String {
    note.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(SHOWN_NOTE_CHARS).collect()
}

/// The account's active TINs that can send: a paused one is left out. A
/// test TIN is listed, with `test_only: true`: its sends are dry runs.
/// `full` adds the raw TIN and filing permissions, for the Buwiz BIR app
/// only.
pub async fn active_profiles(db: &PgPool, account_id: Uuid, full: bool) -> sqlx::Result<Vec<Value>> {
    let rows: Vec<(Uuid, String, String, String, OffsetDateTime)> = sqlx::query_as(&format!(
        "SELECT c.id, c.tin_root, c.branch_code, c.registered_name, c.decided_at FROM tin_claims c
         WHERE c.account_id = $1 AND {} ORDER BY c.decided_at",
        gate::SENDABLE_SQL
    ))
    .bind(account_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, root, branch, registered_name, activated_at)| {
            let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
            profile_json(id, &tin, &registered_name, activated_at, full)
        })
        .collect())
}

/// Active TINs, then open claims, each with its `status`.
async fn profiles_with_open(db: &PgPool, account_id: Uuid, full: bool) -> sqlx::Result<Vec<Value>> {
    let mut profiles = active_profiles(db, account_id, full).await?;
    for profile in &mut profiles {
        profile["status"] = json!("approved");
    }
    let open: Vec<(Uuid, String, String, String, String)> = sqlx::query_as(
        "SELECT id, tin_root, branch_code, registered_name, status FROM tin_claims
         WHERE account_id = $1 AND status IN ('pending', 'needs_fix') ORDER BY created_at",
    )
    .bind(account_id)
    .fetch_all(db)
    .await?;
    profiles.extend(open.into_iter().map(|(id, root, branch, registered_name, status)| {
        let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
        open_profile_json(id, &tin, &registered_name, &status, full)
    }));
    Ok(profiles)
}

fn profile_json(id: Uuid, tin: &Tin, registered_name: &str, activated_at: OffsetDateTime, full: bool) -> Value {
    let mut profile = json!({
        "id": id,
        "tin_masked": tin.masked(),
        "registered_name": registered_name,
        "activated_at": activated_at.unix_timestamp(),
        "permissions": if full { PROFILE_PERMISSIONS } else { VIEW_PERMISSIONS },
    });
    if full {
        profile["tin"] = json!(tin.to_string());
    }
    if tin.is_test() {
        profile["test_only"] = json!(true);
    }
    profile
}

fn open_profile_json(id: Uuid, tin: &Tin, registered_name: &str, status: &str, full: bool) -> Value {
    let mut profile = json!({
        "id": id,
        "tin_masked": tin.masked(),
        "registered_name": registered_name,
        "activated_at": null,
        "permissions": if full { OPEN_PERMISSIONS } else { VIEW_PERMISSIONS },
        "status": status,
    });
    if full {
        profile["tin"] = json!(tin.to_string());
    }
    profile
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bir_app_sees_the_full_tin() {
        let tin = Tin::parse("123456789", "").unwrap();
        let at = OffsetDateTime::UNIX_EPOCH;
        let limited = profile_json(Uuid::nil(), &tin, "Juan", at, false).to_string();
        assert!(!limited.contains("123456789") && !limited.contains("123-456-789"), "{limited}");
        assert!(!limited.contains("\"tin\""), "{limited}");
        assert!(limited.contains("***-***-789-00000"));
        assert!(!limited.contains("filing."), "{limited}");
        let full = profile_json(Uuid::nil(), &tin, "Juan", at, true);
        assert_eq!(full["tin"], "123-456-789-00000");
        assert_eq!(full["permissions"], json!(PROFILE_PERMISSIONS));
    }

    #[test]
    fn open_profiles_prepare_but_never_submit() {
        let tin = Tin::parse("123456789", "").unwrap();
        let open = open_profile_json(Uuid::nil(), &tin, "Juan", "pending", true);
        assert_eq!(open["status"], "pending");
        assert!(open["activated_at"].is_null());
        assert!(!open["permissions"].to_string().contains("filing.submit"), "{open}");
        let limited = open_profile_json(Uuid::nil(), &tin, "Juan", "needs_fix", false);
        assert_eq!(limited["permissions"], json!(VIEW_PERMISSIONS));
        assert!(limited.get("tin").is_none());
    }

    #[test]
    fn notes_are_shown_on_one_line_and_cut_short() {
        assert_eq!(shown_note("  Retake it\n in   daylight. "), "Retake it in daylight.");
        let long = "é".repeat(SHOWN_NOTE_CHARS + 50);
        assert_eq!(shown_note(&long).chars().count(), SHOWN_NOTE_CHARS);
    }

    #[test]
    fn each_kind_requires_and_accepts_its_own_papers() {
        assert_eq!(ClaimKind::Personal.required(), &[DocumentKind::TinId, DocumentKind::Selfie]);
        assert_eq!(ClaimKind::Business.required(), &[DocumentKind::Form2303, DocumentKind::GovernmentId]);
        assert!(ClaimKind::Personal.accepts(DocumentKind::NationalId));
        assert!(!ClaimKind::Personal.accepts(DocumentKind::Form2303));
        assert!(ClaimKind::Business.accepts(DocumentKind::Authority));
        assert!(!ClaimKind::Business.accepts(DocumentKind::Selfie));
        for kind in DocumentKind::ALL {
            assert_eq!(DocumentKind::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn sniffs_scans_and_photos_only() {
        assert_eq!(sniff(b"%PDF-1.7 ..."), Some("application/pdf"));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"\0\0\0\x18ftypheic...."), Some("image/heic"));
        assert_eq!(sniff(b"<html>"), None);
        assert_eq!(sniff(b"MZ\x90\0"), None);
    }

    #[test]
    fn filenames_lose_paths_and_odd_characters() {
        assert_eq!(clean_filename("C:\\scans\\2303 copy.pdf"), "2303 copy.pdf");
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename("\"evil\";.pdf"), "evil.pdf");
        assert_eq!(clean_filename("///"), "document");
    }
}

#[cfg(test)]
mod confirmation_email_tests {
    use super::*;

    /// The builder itself keeps the TIN-bearing address away from masked
    /// scopes: `full` false with mail visible still gives no
    /// confirmation_email. (Over HTTP the pair cannot happen, so this is
    /// a unit test, not a site test.)
    #[test]
    fn full_false_with_mail_visible_gives_no_address() {
        let row = ListedClaim {
            id: Uuid::new_v4(),
            tin_root: "123456789".into(),
            branch_code: "00000".into(),
            registered_name: "Juan".into(),
            trade_name: None,
            status: "approved".into(),
            paused: false,
            decided_at: None,
            fix_reasons: Vec::new(),
            fix_note: None,
        };
        let standing = gate::classify(row.id, &row.status, row.paused, &row.fix_reasons);
        assert!(matches!(standing, gate::Standing::Sendable { .. }), "an approved row is Sendable");
        let mut json = serde_json::json!({});
        confirmation_email(&mut json, &standing, &row, false, true, None);
        assert!(json.get("confirmation_email").is_none(), "masked: no address, {json}");
        let mut json = serde_json::json!({});
        confirmation_email(&mut json, &standing, &row, true, true, None);
        assert!(json.get("confirmation_email").is_some(), "full: the address, {json}");
    }
}
