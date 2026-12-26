//! The BIR-confirmation push (`POST /hooks/bir-confirmations`,
//! relay-protocol.md §11), D45's routing, ticket matching and storing, the
//! test letters of the test TINs (D53), and D46's retention in the hourly
//! upkeep. The push stays dark while
//! `TIN_PUSH_SECRET` is unset. Log lines and staff alerts name ids only
//! (D50, §11.4): never the root, the address, the file name, a header or
//! the mail.

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, body};
use base64::Engine as _;
use http::{StatusCode, header};
use serde_json::json;
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::tin::is_test_root;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::bir_mail::{self, Answer, Sender};
use crate::filing::{gate, submissions};
use crate::uptime::keys::{MANILA, hmac_sha256};

/// The push's body limit (§11).
pub const MAX_BODY: usize = 262_144;

/// How close a send must be to the BIR's receipt minute to be named (D45).
const MATCH_WINDOW: Duration = Duration::minutes(10);

/// The cap past which a row's confirmations raise a staff alert (D45).
const CAP: i64 = 1_000;

/// How much of a tester's own words is kept, in bytes: as base64 they stay
/// under the largest mail there is (§12.2).
const TEST_TEXT_MAX: usize = 65_536;

/// A letter's file name when it has none: a tester's own words.
const NO_FILE_NAME: &str = "";

/// The seal's context: bound to the confirmation's id and its row (D26).
pub fn context(id: Uuid, claim_id: Uuid) -> Vec<u8> {
    format!("tin-confirmation/{id}/{claim_id}").into_bytes()
}

fn client(status: StatusCode, code: &'static str, message: &'static str) -> ApiError {
    ApiError::Client { status, code, message }
}

fn try_later() -> ApiError {
    client(StatusCode::SERVICE_UNAVAILABLE, "try_later", "try again later")
}

fn not_bir() -> ApiError {
    client(StatusCode::UNPROCESSABLE_ENTITY, "not_bir", "this is not the BIR's mail")
}

fn no_address() -> ApiError {
    client(StatusCode::NOT_FOUND, "no_address", "this address receives no confirmations")
}

fn stored_response(status: StatusCode, id: Uuid) -> Response {
    (status, Json(json!({"confirmation": {"id": id}}))).into_response()
}

/// `POST /hooks/bir-confirmations` (§11.2). Every answer is its own JSON;
/// the first matching check answers, in order.
pub async fn push(State(state): State<AppState>, request: Request) -> Response {
    // 1. The API host only; anything else is a plain 404.
    let host = request.headers().get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let api_host = (!state.config.secure_cookies && crate::account::web::is_loopback_host(host))
        || crate::sites::canonical::Site::for_host(host) == crate::sites::canonical::Site::Api;
    if !api_host {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    match checked(&state, request).await {
        Ok(response) => response,
        Err(ApiError::Internal(internal)) => {
            // Any database or other server error, at any step, is
            // `503 try_later`, never a 500 (§11.2).
            tracing::error!(error = ?internal, "bir-confirmations: a push failed inside");
            try_later().into_response()
        }
        Err(client_error) => client_error.into_response(),
    }
}

async fn checked(state: &AppState, request: Request) -> Result<Response, ApiError> {
    // 2. Dark while the secret is unset; nothing else is read.
    let Some(secret) = state.config.tin_push_secret.as_deref() else {
        return Err(client(StatusCode::SERVICE_UNAVAILABLE, "not_ready", "this endpoint is not ready"));
    };
    let Some(checker) = state.bir_mail.clone() else {
        // A state with the secret and no checker is a server fault.
        tracing::error!("bir-confirmations: the secret is set without a checker");
        return Err(try_later());
    };

    // The signature headers, read before the body is taken.
    let timestamp = request.headers().get("buwiz-timestamp").and_then(|value| value.to_str().ok()).map(str::to_owned);
    let signature = request.headers().get("buwiz-signature").and_then(|value| value.to_str().ok()).map(str::to_owned);

    // 3. The body, with its own limit, before the signature check.
    let too_big = || client(StatusCode::PAYLOAD_TOO_LARGE, "file_too_big", "the body is over 262,144 bytes");
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > MAX_BODY)
    {
        return Err(too_big());
    }
    let body = body::to_bytes(request.into_body(), MAX_BODY).await.map_err(|_| too_big())?;

    // 4. The HMAC and the timestamp.
    let bad_signature =
        || client(StatusCode::UNAUTHORIZED, "bad_signature", "the signature or timestamp does not check out");
    let (Some(timestamp), Some(signature)) = (timestamp, signature) else { return Err(bad_signature()) };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let stamped: i64 = match timestamp.bytes().all(|byte| byte.is_ascii_digit()) {
        true => timestamp.parse().unwrap_or(i64::MAX),
        false => return Err(bad_signature()),
    };
    if (now - stamped).abs() > 300 {
        return Err(bad_signature());
    }
    let Some(hex) = signature.strip_prefix("sha256=") else { return Err(bad_signature()) };
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(bad_signature());
    }
    let mut message = timestamp.as_bytes().to_vec();
    message.push(b'.');
    message.extend_from_slice(&body);
    let expected = crypto::hex(&hmac_sha256(secret.as_bytes(), &message));
    if !crypto::same(expected.as_bytes(), hex.as_bytes()) {
        return Err(bad_signature());
    }

    // 5. The JSON shape.
    let bad_request = || client(StatusCode::BAD_REQUEST, "bad_request", "the body must be the push's JSON object");
    let parsed: serde_json::Value = serde_json::from_slice(&body).map_err(|_| bad_request())?;
    let object = parsed.as_object().ok_or_else(bad_request)?;
    let delivery_id = object.get("delivery_id").and_then(|value| value.as_str()).ok_or_else(bad_request)?;
    if delivery_id.is_empty()
        || delivery_id.len() > 128
        || !delivery_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(bad_request());
    }
    let envelope_to = object.get("envelope_to").and_then(|value| value.as_str()).ok_or_else(bad_request)?;
    let root = envelope_to.strip_suffix("@buwiz.com").ok_or_else(bad_request)?;
    if root.len() != 9 || !root.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad_request());
    }
    let received_seconds = object.get("received_at").and_then(|value| value.as_i64()).ok_or_else(bad_request)?;
    let received_at = OffsetDateTime::from_unix_timestamp(received_seconds).map_err(|_| bad_request())?;
    let raw64 = object.get("raw").and_then(|value| value.as_str()).ok_or_else(bad_request)?;
    let raw = base64::engine::general_purpose::STANDARD.decode(raw64).map_err(|_| bad_request())?;
    let delivery_id = delivery_id.to_owned();
    let envelope_to = envelope_to.to_owned();
    let root = root.to_owned();

    // 6. D44, keys included. A refusal waits for the repeat check. A test
    // TIN takes the tester's mail and never the BIR's (D53).
    let test = is_test_root(&root);
    let sender = match test {
        true => state.config.tin_test_sender.as_deref().and_then(Sender::tester),
        false => Some(Sender::BIR),
    };
    let Some(sender) = sender else { return Err(not_bir()) };
    let accepted = match bir_mail::check(&checker, &raw, &sender, &envelope_to, received_at).await {
        Answer::Accepted(accepted) => Some(*accepted),
        Answer::NotBir => None,
        Answer::TryLater => return Err(try_later()),
    };

    // 7. Repeats: the same mail is the same decoded `b=`. Every signature
    // that verified is stored, so a mail signed twice is known by any one
    // it still carries, whichever comes first this time.
    if let Some(accepted) = &accepted
        && let Some(id) = stored_under(&state.db, &accepted.signatures).await?
    {
        return Ok(stored_response(StatusCode::OK, id));
    }
    let by_delivery: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM tin_confirmations WHERE delivery_id = $1")
        .bind(&delivery_id)
        .fetch_optional(&state.db)
        .await?;
    if let Some((id,)) = by_delivery {
        // A refused mail can still be the same mail: the key record gone or
        // the signature's own x= passed, the b= no longer verifies, but a
        // stored signature is one of its decoded b= values for the domain.
        if accepted.is_none() {
            let known: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tin_confirmation_signatures
                                WHERE confirmation_id = $1 AND signature = ANY($2))
                     OR EXISTS (SELECT 1 FROM tin_confirmations WHERE id = $1 AND signature = ANY($2))",
            )
            .bind(id)
            .bind(bir_mail::signatures(&raw, &sender))
            .fetch_one(&state.db)
            .await?;
            if known {
                return Ok(stored_response(StatusCode::OK, id));
            }
        }
        return Err(client(StatusCode::UNPROCESSABLE_ENTITY, "delivery_conflict", "another mail has this delivery id"));
    }
    let Some(accepted) = accepted else { return Err(not_bir()) };
    if test {
        return store_test(state, &delivery_id, received_at, &root, &raw, &accepted, sender.address).await;
    }

    // 8. The BIR's lines.
    let Some(file_name) = accepted.lines.file_name.clone() else {
        return Err(client(StatusCode::UNPROCESSABLE_ENTITY, "not_confirmation", "this mail is not a confirmation"));
    };
    if let Some(name) = &accepted.lines.name
        && name.tin.root() != root
    {
        return Err(client(
            StatusCode::UNPROCESSABLE_ENTITY,
            "file_tin_mismatch",
            "the file name is not this address's",
        ));
    }

    // 9. D45: routing, matching and storing, in one transaction.
    store(state, delivery_id, received_at, &root, raw, accepted, file_name).await
}

/// The confirmation stored under any of `signatures` (D45): any of its
/// kept signatures, or its own `signature`, which is all a release before
/// migration 31 stores.
async fn stored_under(db: &PgPool, signatures: &[Vec<u8>]) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT confirmation_id FROM tin_confirmation_signatures WHERE signature = ANY($1)
         UNION ALL
         SELECT id FROM tin_confirmations WHERE signature = ANY($1)
         LIMIT 1",
    )
    .bind(signatures)
    .fetch_optional(db)
    .await
}

/// A push that found its mail stored by another one meanwhile: the answer
/// of a repeat (§11.2).
async fn raced(state: &AppState, delivery_id: &str, signatures: &[Vec<u8>]) -> Result<Response, ApiError> {
    if let Some(id) = stored_under(&state.db, signatures).await? {
        return Ok(stored_response(StatusCode::OK, id));
    }
    let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tin_confirmations WHERE delivery_id = $1)")
        .bind(delivery_id)
        .fetch_one(&state.db)
        .await?;
    Err(match taken {
        true => client(StatusCode::UNPROCESSABLE_ENTITY, "delivery_conflict", "another mail has this delivery id"),
        false => try_later(),
    })
}

/// Holds the letters of one row for this transaction: who adds to them
/// after looking at them takes it first.
pub(crate) async fn lock_row(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, claim_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('tin-confirmations ' || $1, 0))")
        .bind(claim_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A letter to store.
pub(crate) struct NewLetter<'a> {
    pub claim_id: Uuid,
    pub delivery_id: &'a str,
    pub signature: &'a [u8],
    /// Every signature the letter is known again by, `signature` too.
    pub signatures: &'a [Vec<u8>],
    pub raw: &'a [u8],
    pub file_name: &'a str,
    /// The form and the period of a file name that reads.
    pub form: Option<(&'a str, &'a str)>,
    pub bir_received_at: Option<OffsetDateTime>,
    pub received_at: OffsetDateTime,
    pub signing_domain: &'a str,
    pub ticket_jti: Option<Uuid>,
    pub test: bool,
}

/// Seals a letter with the document key, bound to its id and its row (D26),
/// and stores it with its signatures. `None` when one of them, or its
/// delivery id, is stored already: the transaction is over then.
pub(crate) async fn insert(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    key: &[u8; 32],
    letter: &NewLetter<'_>,
) -> anyhow::Result<Option<Uuid>> {
    let id = Uuid::new_v4();
    let (nonce, ciphertext) = crypto::seal(key, &context(id, letter.claim_id), letter.raw)?;
    let mut stored = sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext,
            file_name, form_type, period, bir_received_at, received_at,
            signing_domain, size_bytes, ticket_jti, test)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(id)
    .bind(letter.claim_id)
    .bind(letter.delivery_id)
    .bind(letter.signature)
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(letter.file_name)
    .bind(letter.form.map(|(form, _)| form))
    .bind(letter.form.map(|(_, period)| period))
    .bind(letter.bir_received_at)
    .bind(letter.received_at)
    .bind(letter.signing_domain)
    .bind(letter.raw.len() as i32)
    .bind(letter.ticket_jti)
    .bind(letter.test)
    .execute(&mut **tx)
    .await;
    if stored.is_ok() {
        stored = sqlx::query(
            "INSERT INTO tin_confirmation_signatures (signature, confirmation_id)
             SELECT signature, $2 FROM unnest($1::bytea[]) AS signature",
        )
        .bind(letter.signatures)
        .bind(id)
        .execute(&mut **tx)
        .await;
    }
    match stored {
        Ok(_) => Ok(Some(id)),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A tester's mail to a test TIN (D53). Its words alone are kept: no
/// sender, no other header, and the tester's address in none of them, for
/// everybody who opens the practice account reads them. It names no return,
/// sends no copy and tells no staff.
async fn store_test(
    state: &AppState,
    delivery_id: &str,
    received_at: OffsetDateTime,
    root: &str,
    raw: &[u8],
    accepted: &bir_mail::Accepted,
    tester: &str,
) -> Result<Response, ApiError> {
    let mut tx = state.db.begin().await?;
    // A test root is on one account a branch: the practice account's row
    // when it has one, for that is the box people are shown.
    let claim_id: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT c.id FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.tin_root = $1 AND c.status = 'approved' AND a.banned_at IS NULL
         ORDER BY ({}) DESC, c.branch_code, c.id
         LIMIT 1 FOR SHARE OF c",
        gate::PRACTICE_SQL
    ))
    .bind(root)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(claim_id) = claim_id else { return Err(no_address()) };
    let words = test_words(raw, tester);
    let letter = NewLetter {
        claim_id,
        delivery_id,
        signature: &accepted.signature,
        signatures: &accepted.signatures,
        raw: &plain_mail(root, received_at, "Test letter", &words),
        file_name: NO_FILE_NAME,
        form: None,
        bir_received_at: None,
        received_at,
        signing_domain: "test",
        ticket_jti: None,
        test: true,
    };
    let Some(id) = insert(&mut tx, &state.config.document_key, &letter).await.map_err(ApiError::Internal)? else {
        let _ = tx.rollback().await;
        return raced(state, delivery_id, &accepted.signatures).await;
    };
    tx.commit().await?;
    tracing::info!(%id, %delivery_id, "bir-confirmations: a test letter stored");
    Ok(stored_response(StatusCode::CREATED, id))
}

/// What a tester wrote: the subject as the first line, then the text,
/// without their own address, cut at [`TEST_TEXT_MAX`].
fn test_words(raw: &[u8], tester: &str) -> String {
    let parsed = mail_parser::MessageParser::default().parse(raw);
    let subject = parsed.as_ref().and_then(|mail| mail.subject()).unwrap_or_default().trim().to_owned();
    let text = parsed.as_ref().and_then(bir_mail::body_text).unwrap_or_default();
    let mut words = match (subject.is_empty(), text.trim().is_empty()) {
        (false, false) => format!("{subject}\n\n{}", text.trim()),
        (false, true) => subject,
        _ => text.trim().to_owned(),
    };
    words = without(&words, tester);
    words.truncate(words.floor_char_boundary(TEST_TEXT_MAX));
    words
}

/// `text` with "your own address" wherever `address` stands in it, in
/// capitals or not. A quoted reply or a signature often names it.
fn without(text: &str, address: &str) -> String {
    let mut words = String::with_capacity(text.len());
    let mut from = 0;
    for (at, _) in text.to_ascii_lowercase().match_indices(&address.to_ascii_lowercase()) {
        words.push_str(&text[from..at]);
        words.push_str("your own address");
        from = at + address.len();
    }
    words.push_str(&text[from..]);
    words
}

/// A mail made here of plain text, to a TIN's address and from nobody.
pub(crate) fn plain_mail(root: &str, at: OffsetDateTime, subject: &str, text: &str) -> Vec<u8> {
    let at = at.to_offset(MANILA);
    let (weekday, month) = (at.weekday().to_string(), at.month().to_string());
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut mail = format!(
        "To: {root}@buwiz.com\r\n\
         Date: {}, {} {} {} {:02}:{:02}:{:02} +0800\r\n\
         Subject: {subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n",
        &weekday[..3],
        at.day(),
        &month[..3],
        at.year(),
        at.hour(),
        at.minute(),
        at.second(),
    );
    // Lines of 76, the most a mail's base64 may have; the text is ASCII.
    for line in encoded.as_bytes().chunks(76) {
        mail.extend(line.iter().map(|byte| char::from(*byte)));
        mail.push_str("\r\n");
    }
    mail.into_bytes()
}

/// One approved row of the root, read `FOR SHARE` (D45).
struct ClaimRow {
    id: Uuid,
    account_id: Uuid,
    branch_code: String,
}

/// One matching candidate: a send of the row or of a grantee through a
/// `file` grant (D45).
struct Candidate {
    jti: Uuid,
    status: String,
    sending_since: OffsetDateTime,
    sent_at: Option<OffsetDateTime>,
}

/// D45, in one transaction: the row, its lock, the ticket match, the
/// sealed insert with every accepted signature, and the cap. A unique
/// violation at insert means another push stored the mail meanwhile: read
/// the stored row and answer as a repeat (§11.2).
async fn store(
    state: &AppState,
    delivery_id: String,
    received_at: OffsetDateTime,
    root: &str,
    raw: Vec<u8>,
    accepted: bir_mail::Accepted,
    file_name: String,
) -> Result<Response, ApiError> {
    let mut tx = state.db.begin().await?;

    // 1. The root's approved rows, approved before the mail was accepted,
    // test roots never.
    let rows: Vec<ClaimRow> = sqlx::query_as::<_, (Uuid, Uuid, String)>(&format!(
        "SELECT id, account_id, branch_code FROM tin_claims
         WHERE tin_root = $1 AND status = 'approved' AND decided_at < $2
           AND tin_root NOT IN ({})
         FOR SHARE",
        crate::account::tin::test_roots_sql()
    ))
    .bind(root)
    .bind(received_at)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(id, account_id, branch_code)| ClaimRow { id, account_id, branch_code })
    .collect();
    if rows.is_empty() {
        return Err(no_address());
    }

    // 2. The row: the file name's branch when it gives one, else the head
    // office, else the one account's lowest branch. A branch that is on no
    // account goes to the head office (D54), which files for it; one that an
    // account was approved for only after the mail came does not.
    let head_office = || rows.iter().find(|row| row.branch_code == "00000");
    let own_branch = |name: &bir_mail::FileName| rows.iter().find(|row| row.branch_code == name.tin.branch());
    let row = match &accepted.lines.name {
        Some(name) => match own_branch(name) {
            Some(row) => Some(row),
            None => {
                let held: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM tin_claims
                     WHERE tin_root = $1 AND branch_code = $2 AND status = 'approved')",
                )
                .bind(root)
                .bind(name.tin.branch())
                .fetch_one(&mut *tx)
                .await?;
                if held { None } else { head_office() }
            }
        },
        None => head_office().or_else(|| {
            let one_account = rows.iter().all(|row| row.account_id == rows[0].account_id);
            one_account.then(|| rows.iter().min_by(|a, b| a.branch_code.cmp(&b.branch_code))).flatten()
        }),
    };
    let Some(row) = row else {
        return Err(client(StatusCode::NOT_FOUND, "no_owner", "no account holds this branch"));
    };
    let claim_id = row.id;

    // 3. The row's lock: matching, counting and the insert happen one at a
    // time per row.
    lock_row(&mut tx, claim_id).await?;

    // 4. The ticket match: only with a form, a period and a receipt minute,
    // and among the row's own returns, so never for another branch's letter.
    let mut stale_sending: Vec<Uuid> = Vec::new();
    let mut ticket_jti = None;
    if let (Some(name), Some(minute)) = (&accepted.lines.name, accepted.lines.bir_received_at)
        && name.tin.branch() == row.branch_code
    {
        let candidates: Vec<Candidate> = sqlx::query_as::<_, (Uuid, String, OffsetDateTime, Option<OffsetDateTime>)>(
            "SELECT t.jti, s.status, s.sending_since, s.sent_at
             FROM tickets t JOIN submissions s ON s.id = t.submission_id
             WHERE t.form_type = $2 AND t.period = $3
               AND (t.claim_id = $1 OR EXISTS (
                     SELECT 1 FROM grant_audit a
                     WHERE a.action = 'filed' AND a.owner_claim_id = $1 AND a.ticket_jti = t.jti))
               AND s.status IN ('sent', 'unknown', 'sending')
               AND s.sending_since IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM tin_confirmations c WHERE c.ticket_jti = t.jti)",
        )
        .bind(claim_id)
        .bind(&name.form_type)
        .bind(&name.period)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|(jti, status, sending_since, sent_at)| Candidate { jti, status, sending_since, sent_at })
        .collect();

        // Each send's span: `sent` runs to `sent_at` (a missing one reads
        // as `unknown`); `unknown` and `sending` to 10 minutes after they
        // started. The distance to the receipt minute is 0 when they
        // overlap.
        let end = minute + Duration::seconds(60);
        let distance = |candidate: &Candidate| {
            let span_end = match (candidate.status.as_str(), candidate.sent_at) {
                ("sent", Some(sent_at)) => sent_at,
                _ => candidate.sending_since + MATCH_WINDOW,
            };
            let start = candidate.sending_since;
            if start < end && minute < span_end {
                Duration::ZERO
            } else if minute >= span_end {
                minute - span_end
            } else {
                start - end
            }
        };
        let within: Vec<&Candidate> =
            candidates.iter().filter(|candidate| distance(candidate) <= MATCH_WINDOW).collect();
        // A return still `sending` that fits: under 10 minutes old the
        // push answers `503 try_later`; older, it counts as `unknown` and
        // staff are told.
        let now = OffsetDateTime::now_utc();
        if within.iter().any(|candidate| candidate.status == "sending" && now - candidate.sending_since < MATCH_WINDOW)
        {
            return Err(try_later());
        }
        let mut nearest: Option<&&Candidate> = None;
        let mut nearest_distance = MATCH_WINDOW;
        let mut tied = false;
        for candidate in &within {
            let gap = distance(candidate);
            match nearest {
                None => {
                    nearest = Some(candidate);
                    nearest_distance = gap;
                    tied = false;
                }
                Some(_) if gap < nearest_distance => {
                    nearest = Some(candidate);
                    nearest_distance = gap;
                    tied = false;
                }
                Some(_) if gap == nearest_distance => tied = true,
                _ => {}
            }
        }
        if !tied && let Some(candidate) = nearest {
            ticket_jti = Some(candidate.jti);
        }
        // Every `sending` candidate this near is past the 10-minute cap (a
        // younger one returned 503 above): each is marked `unknown` below,
        // as the hourly upkeep would, whether or not its ticket is named.
        stale_sending =
            within.iter().filter(|candidate| candidate.status == "sending").map(|candidate| candidate.jti).collect();
    }

    // 5. The insert: the raw mail, sealed, and each signature that verified,
    // so the mail is known again by any of them.
    let letter = NewLetter {
        claim_id,
        delivery_id: &delivery_id,
        signature: &accepted.signature,
        signatures: &accepted.signatures,
        raw: &raw,
        file_name: &file_name,
        form: accepted.lines.name.as_ref().map(|name| (name.form_type.as_str(), name.period.as_str())),
        bir_received_at: accepted.lines.bir_received_at,
        received_at,
        signing_domain: &accepted.signing_domain,
        ticket_jti,
        test: false,
    };
    let Some(id) = insert(&mut tx, &state.config.document_key, &letter).await.map_err(ApiError::Internal)? else {
        let _ = tx.rollback().await;
        return raced(state, &delivery_id, &accepted.signatures).await;
    };

    // A stale send is marked `unknown` in this transaction, by the same
    // statement as the hourly upkeep's, so it alerts once: a later
    // confirmation finds it `unknown`, no longer `sending`.
    // No row changed: the send left `sending` after the read above, or is
    // not yet 10 minutes old on the database's clock. When the hourly
    // upkeep marked it in between, silently, the alert is still due; a send
    // that finished meanwhile, or is not stale yet, raises none.
    let mut marked: Vec<Uuid> = Vec::new();
    for jti in stale_sending {
        if submissions::mark_stale_unknown(&mut *tx, Some(jti)).await? > 0
            || submissions::stopped_while_sending(&mut *tx, jti).await?
        {
            marked.push(jti);
        }
    }

    // 6. The cap: past 1,000 the insert still answers 201, and staff are
    // told once, when the count first passes it.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_confirmations WHERE claim_id = $1")
        .bind(claim_id)
        .fetch_one(&mut *tx)
        .await?;

    // The copy (§13.4): queued in this transaction when the row's copy is
    // on, after the lazy promotion — nothing is lost or doubled here.
    crate::filing::copy::queue_for(&mut tx, &state.config, id, claim_id, row.account_id).await?;

    tx.commit().await?;

    // The push tries each copy once after its commit (§13.4); the hourly
    // upkeep retries what is still queued. A failure here never turns the
    // push's answer: the copy stays queued either way.
    let copy_state = state.clone();
    tokio::spawn(async move {
        if let Err(error) =
            crate::filing::copy_worker::send_waiting(&copy_state, 10, Some(id), crate::filing::copy_worker::LEASE_SECS)
                .await
        {
            tracing::error!(error = ?error, "tin-copy: the first try after a push failed inside");
        }
    });

    // A `2xx` goes out only after the commit. Alerts name ids only.
    for jti in &marked {
        let how = match ticket_jti {
            Some(named) if named == *jti => format!("Confirmation {id} names ticket {jti} on claim {claim_id}."),
            Some(named) => format!(
                "Confirmation {id} fits ticket {jti} on claim {claim_id} but names ticket {named}, \
                 whose send was nearer the BIR's receipt minute."
            ),
            None => format!(
                "Confirmation {id} fits ticket {jti} on claim {claim_id} but names no ticket: another \
                 send was as near the BIR's receipt minute."
            ),
        };
        crate::account::app_sign_in::mail_staff(
            state,
            "A confirmation fits a send that never finished",
            &format!(
                "{how} That ticket's return was still `sending` over 10 minutes after it started, \
                 so it is now `unknown`, as the hourly upkeep would mark it.\n\n\
                 See docs/design/1.0.1-account-profiles.md, D45."
            ),
        )
        .await;
    }
    // The count includes this insert and the advisory lock keeps it exact:
    // the alert fires once, on the insert that first passes the cap.
    if count == CAP + 1 {
        crate::account::app_sign_in::mail_staff(
            state,
            "A TIN row passed 1,000 confirmations",
            &format!(
                "Claim {claim_id} now holds {count} confirmations (confirmation {id} was the one past \
                 the cap of {CAP}). Each one is a return the BIR received, so they are all stored; \
                 this is mailed once, as the count passes the cap.\n\n\
                 See docs/design/1.0.1-account-profiles.md, D45."
            ),
        )
        .await;
    }
    tracing::info!(%id, %delivery_id, "bir-confirmations: stored");
    Ok(stored_response(StatusCode::CREATED, id))
}

/// D46's retention as the one SQL predicate the upkeep and the feed's
/// reads share: a confirmation shows while it arrived within the 400
/// days. (`c` is the tin_confirmations row's alias in both.)
pub const RETENTION_SQL: &str = "c.received_at > now() - interval '400 days'";

/// D46's retention, in the hourly upkeep: a confirmation stays while its
/// row is approved (paused included) and at most 400 days.
pub async fn upkeep(db: &PgPool) -> anyhow::Result<()> {
    let deleted = sqlx::query(&format!(
        "DELETE FROM tin_confirmations c USING tin_claims t
         WHERE t.id = c.claim_id
           AND (t.status <> 'approved' OR NOT ({RETENTION_SQL}))",
    ))
    .execute(db)
    .await?
    .rows_affected();
    tracing::info!(deleted, "bir-confirmations: retention upkeep");
    Ok(())
}
