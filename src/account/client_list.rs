//! A firm adds clients whose TIN no account has proven, one or a list
//! (docs/relay-protocol.md, section 10). What a client may then send is
//! [`clients`]'s.
//!
//! The answers tell a firm one thing about others: that a TIN's owner uses
//! Buwiz. Never who it is, that papers of theirs wait, that another firm has
//! the TIN as a client, or whether the typed name is right. So only a firm whose
//! own business TIN is active asks, and the TINs it looks at in a day are
//! counted and kept.

use std::collections::HashSet;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::account::accounts::{Account, normalize_email};
use crate::account::claims::check_names;
use crate::account::clients;
use crate::account::firms;
use crate::account::oauth::Bearer;
use crate::account::tin::{Tin, test_roots_sql};
use crate::base::config::ManagedTins;
use crate::base::crypto;
use crate::base::error::ApiError;
use crate::base::state::AppState;
use crate::filing::gate;

/// The rows of one call.
const MAX_ROWS: usize = 200;
/// The clients a firm has before staff look at it once.
const FIRST_CLIENTS: i64 = 20;
/// The different TINs a firm looks at in a day (Manila), before staff opened it
/// and after.
const LOOKS_PER_DAY: (i64, i64) = (40, 500);
const MAX_REF: usize = 64;

/// What a firm declares for each client, by version. A text once given is never
/// changed: a new one is added at the end.
const WORDS: &[&str] =
    &["I hold this client's written consent for my firm to prepare and file its returns with the BIR \
    through Buwiz and to give what I add about it here, and what I give is true."];

/// The version that is asked for now, and its text.
fn word() -> (usize, &'static str) {
    (WORDS.len(), WORDS[WORDS.len() - 1])
}

fn refused(code: &'static str, message: &str) -> ApiError {
    ApiError::Refused { status: StatusCode::FORBIDDEN, code, message: message.to_owned() }
}

/// `GET /api/clients/word`: the text the firm agrees to.
pub async fn read_word(State(state): State<AppState>, bearer: Bearer) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.reads.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let (version, text) = word();
    Ok(Json(json!({ "version": version, "text": text })).into_response())
}

/// The firm's own business TIN that its clients stand on: its first active one,
/// for which a certificate of registration was checked. Locks the account, so
/// calls at once count one after another.
async fn firm(tx: &mut PgConnection, account_id: Uuid, switch: ManagedTins) -> Result<Uuid, ApiError> {
    let (offered, frozen): (bool, bool) = sqlx::query_as(&format!(
        "SELECT {}, EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = a.id AND f.frozen_at IS NOT NULL)
         FROM accounts a WHERE a.id = $1 FOR UPDATE",
        clients::offered_sql(switch)
    ))
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if !offered {
        return Err(refused("clients_off", clients::Hold::Off.message()));
    }
    if frozen {
        return Err(refused("firm_frozen", clients::Hold::Frozen.message()));
    }
    let own: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM tin_claims WHERE account_id = $1 AND kind = 'business' AND status = 'approved'
           AND paused_at IS NULL AND tin_root NOT IN ({}) ORDER BY decided_at, id LIMIT 1",
        test_roots_sql()
    ))
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    own.ok_or_else(|| refused("firm_not_checked", "Verify your own business TIN first, then add clients."))
}

/// A transaction that holds the account's lock, with the firm's own TIN ([`firm`]). A
/// stopped firm that comes back with a new account is stopped here, before it adds any.
async fn begin(state: &AppState, account_id: Uuid) -> Result<(Transaction<'static, Postgres>, Uuid), ApiError> {
    let mut tx = state.db.begin().await?;
    let own = firm(&mut tx, account_id, state.config.managed_tins).await?;
    if firms::stop_returned(&mut tx, &state.config.document_key, account_id).await? {
        tx.commit().await?;
        firms::mail_returned(state, account_id);
        return Err(refused("firm_frozen", clients::Hold::Frozen.message()));
    }
    Ok((tx, own))
}

/// What a TIN is to the firm.
#[derive(sqlx::FromRow)]
struct Seen {
    /// The firm's own live row of it.
    claim_id: Option<Uuid>,
    /// That row is more than a TIN added without papers: active, in review, a
    /// client already, or shared with the firm.
    taken: bool,
    /// The `ref` its live line was added with, and whether that is open.
    asked_ref: Option<String>,
    opened: Option<bool>,
    /// Another account has it active.
    owned: bool,
}

impl Seen {
    fn refusal(&self) -> Option<&'static str> {
        match (self.taken, self.owned) {
            (true, _) => Some("yours"),
            (false, true) => Some("owner_uses_buwiz"),
            (false, false) => None,
        }
    }
}

/// Holds the firm's rows of `tins`: none is sent for review or deleted while it
/// becomes a client's.
async fn hold(tx: &mut PgConnection, account_id: Uuid, tins: &[Tin]) -> sqlx::Result<()> {
    let (roots, branches): (Vec<&str>, Vec<&str>) = tins.iter().map(|tin| (tin.root(), tin.branch())).unzip();
    sqlx::query(&format!(
        "SELECT 1 FROM tin_claims c WHERE c.account_id = $1 AND c.{} AND (c.tin_root, c.branch_code) IN (
             SELECT * FROM unnest($2::text[], $3::text[])) ORDER BY c.id FOR UPDATE",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .bind(roots)
    .bind(branches)
    .execute(tx)
    .await?;
    Ok(())
}

/// Looks at `tins`, all different, within the day's limit.
async fn look(tx: &mut PgConnection, account_id: Uuid, tins: &[Tin]) -> Result<Vec<Seen>, ApiError> {
    let (roots, branches): (Vec<&str>, Vec<&str>) = tins.iter().map(|tin| (tin.root(), tin.branch())).unzip();
    let seen: Vec<Seen> = sqlx::query_as(&format!(
        "SELECT c.id AS claim_id, m.asked_ref, m.opened_at IS NOT NULL AS opened,
                c.id IS NOT NULL AND (c.status <> 'unverified' OR m.id IS NOT NULL OR EXISTS (
                    SELECT 1 FROM claim_grants g JOIN tin_claims oc ON oc.id = g.owner_claim_id AND oc.status = 'approved'
                    WHERE g.grantee_claim_id = c.id AND g.revoked_at IS NULL AND g.left_at IS NULL)) AS taken,
                EXISTS (SELECT 1 FROM tin_claims o WHERE o.tin_root = t.root AND o.branch_code = t.branch
                          AND o.status = 'approved' AND o.account_id <> $1) AS owned
         FROM unnest($2::text[], $3::text[]) WITH ORDINALITY t (root, branch, n)
         LEFT JOIN tin_claims c ON c.account_id = $1 AND c.tin_root = t.root AND c.branch_code = t.branch AND c.{}
         LEFT JOIN managed_tins m ON m.claim_id = c.id AND m.ended_at IS NULL
         ORDER BY t.n",
        gate::LIVE_SQL
    ))
    .bind(account_id)
    .bind(&roots)
    .bind(&branches)
    .fetch_all(&mut *tx)
    .await?;
    let owned: Vec<bool> = seen.iter().map(|seen| seen.owned).collect();
    sqlx::query(
        "INSERT INTO client_looks (account_id, day, tin_root, branch_code, owned)
         SELECT $1, (now() AT TIME ZONE 'Asia/Manila')::date, t.root, t.branch, t.owned
         FROM unnest($2::text[], $3::text[], $4::boolean[]) t (root, branch, owned)
         ON CONFLICT (account_id, day, tin_root, branch_code) DO UPDATE SET owned = excluded.owned",
    )
    .bind(account_id)
    .bind(&roots)
    .bind(&branches)
    .bind(&owned)
    .execute(&mut *tx)
    .await?;
    let (today, left, opened): (i64, f64, bool) = sqlx::query_as(
        "SELECT count(*), extract(epoch FROM date_trunc('day', now() AT TIME ZONE 'Asia/Manila') + interval '1 day'
                                             - now() AT TIME ZONE 'Asia/Manila')::float8,
                EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = $1 AND f.opened_at IS NOT NULL)
         FROM client_looks WHERE account_id = $1 AND day = (now() AT TIME ZONE 'Asia/Manila')::date",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if today > if opened { LOOKS_PER_DAY.1 } else { LOOKS_PER_DAY.0 } {
        // The caller's transaction ends without this look, which told nothing.
        return Err(ApiError::rate_limited(Duration::seconds_f64(left.max(1.0))));
    }
    Ok(seen)
}

/// How many more clients are open at once: any number once staff opened the
/// firm.
async fn first_left(tx: &mut PgConnection, account_id: Uuid) -> sqlx::Result<i64> {
    let (opened, firm_open): (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
                 WHERE c.account_id = $1 AND m.opened_at IS NOT NULL),
                EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = $1 AND f.opened_at IS NOT NULL)",
    )
    .bind(account_id)
    .fetch_one(tx)
    .await?;
    Ok(if firm_open { MAX_ROWS as i64 } else { FIRST_CLIENTS - opened })
}

/// Whether the firm waits for staff's look already, or staff said not now.
async fn staff_know(tx: &mut PgConnection, account_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM managed_tins m JOIN tin_claims c ON c.id = m.claim_id
                        WHERE c.account_id = $1 AND m.ended_at IS NULL AND m.opened_at IS NULL AND {})
             OR EXISTS (SELECT 1 FROM managing_firms f WHERE f.account_id = $1 AND f.refused_at IS NOT NULL)",
        clients::ROW
    ))
    .bind(account_id)
    .fetch_one(tx)
    .await
}

#[derive(Deserialize)]
struct Row {
    #[serde(rename = "ref")]
    name: String,
    tin: String,
    #[serde(default)]
    branch: String,
}

/// The rows' TINs, each at its first row; the rows after it, and those whose TIN
/// does not read, have their state already.
fn read_tins(rows: &[Row]) -> (Vec<Result<usize, &'static str>>, Vec<Tin>) {
    let mut seen = HashSet::new();
    let mut tins = Vec::new();
    let read = rows
        .iter()
        .map(|row| {
            let tin =
                Tin::parse_fields_any(&row.tin, &row.branch).ok().filter(|tin| !tin.is_test()).ok_or("bad_tin")?;
            if !seen.insert((tin.root().to_owned(), tin.branch().to_owned())) {
                return Err("twice");
            }
            tins.push(tin);
            Ok(tins.len() - 1)
        })
        .collect();
    (read, tins)
}

fn check_rows(rows: &[Row]) -> Result<(), ApiError> {
    if rows.len() > MAX_ROWS {
        return Err(ApiError::bad_request("too_many_rows", "Send at most 200 rows at a time."));
    }
    let mut names = HashSet::new();
    if !rows.iter().all(|row| {
        let plain = !row.name.is_empty() && row.name.len() <= MAX_REF && !row.name.contains(char::is_control);
        plain && names.insert(&row.name)
    }) {
        return Err(ApiError::bad_request("bad_request", "Each row needs a ref of its own, of at most 64 bytes."));
    }
    Ok(())
}

fn bad_body(_: serde_json::Error) -> ApiError {
    ApiError::bad_request("bad_request", "Send a JSON object with rows.")
}

#[derive(Deserialize)]
struct Check {
    rows: Vec<Row>,
}

/// `POST /api/clients/check`: what adding each row would do. Adds nothing.
pub async fn check(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.clients.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let asked: Check = serde_json::from_slice(&body).map_err(bad_body)?;
    check_rows(&asked.rows)?;
    let account_id = bearer.account.id;
    let (mut tx, _) = begin(&state, account_id).await?;
    let (read, tins) = read_tins(&asked.rows);
    let seen = look(&mut tx, account_id, &tins).await?;
    let mut left = first_left(&mut tx, account_id).await?;
    tx.commit().await?;
    let rows: Vec<Value> = asked
        .rows
        .iter()
        .zip(read)
        .map(|(row, read)| {
            let state = match read.map(|at| seen[at].refusal()) {
                Err(state) | Ok(Some(state)) => state,
                Ok(None) => {
                    left -= 1;
                    if left >= 0 { "ready" } else { "waits" }
                }
            };
            json!({ "ref": row.name, "state": state })
        })
        .collect();
    Ok(Json(json!({ "rows": rows })).into_response())
}

#[derive(Deserialize)]
struct Word {
    version: usize,
    given: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Taxpayer {
    Person,
    Company,
}

impl Taxpayer {
    /// The name stored on the line, and the kind of a row made for it.
    fn stored(self) -> (&'static str, &'static str) {
        match self {
            Self::Person => ("person", "personal"),
            Self::Company => ("company", "business"),
        }
    }
}

#[derive(Deserialize)]
struct Client {
    #[serde(flatten)]
    row: Row,
    #[serde(default)]
    name: String,
    taxpayer: Taxpayer,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct Add {
    word: Option<Word>,
    rows: Vec<Client>,
}

/// What is kept of a client the firm typed.
struct Typed {
    name: String,
    email: Option<String>,
    taxpayer: Taxpayer,
}

impl Typed {
    fn read(client: &Client) -> Result<Self, &'static str> {
        let (name, _) = check_names(&client.name, "").map_err(|_| "bad_name")?;
        if name.contains(char::is_control) {
            return Err("bad_name");
        }
        let email = client.email.as_deref().map(str::trim).filter(|email| !email.is_empty());
        let email = email.map(normalize_email).transpose().map_err(|_| "bad_email")?;
        Ok(Self { name, email, taxpayer: client.taxpayer })
    }
}

/// `POST /api/clients`: adds each row that can be, with the firm's word for each.
/// One that cannot be never stops the others.
pub async fn add(State(state): State<AppState>, bearer: Bearer, body: Bytes) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.clients.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let asked: Add = serde_json::from_slice(&body).map_err(bad_body)?;
    let (typed, rows): (Vec<_>, Vec<Row>) =
        asked.rows.into_iter().map(|client| (Typed::read(&client), client.row)).unzip();
    check_rows(&rows)?;
    let (version, text) = word();
    match asked.word {
        Some(given) if given.given && given.version == version => {}
        Some(given) if given.given => {
            return Err(ApiError::WithFields {
                status: StatusCode::CONFLICT,
                code: "word_changed",
                message: "What you confirm for a client has a new text. Read it and confirm again.".to_owned(),
                fields: Map::from_iter([("version".to_owned(), json!(version)), ("text".to_owned(), json!(text))]),
            });
        }
        _ => {
            return Err(ApiError::bad_request(
                "no_word",
                "Confirm that you hold the written consent of these clients.",
            ));
        }
    }
    let account = &bearer.account;
    let (mut tx, firm_claim) = begin(&state, account.id).await?;
    let (read, tins) = read_tins(&rows);
    hold(&mut tx, account.id, &tins).await?;
    let seen = look(&mut tx, account.id, &tins).await?;
    let mut left = first_left(&mut tx, account.id).await?;
    let told = staff_know(&mut tx, account.id).await?;
    let mut answers = Vec::with_capacity(rows.len());
    for ((row, read), typed) in rows.iter().zip(read).zip(typed) {
        let mut answer = json!({ "ref": row.name });
        answer["state"] = match (read.map(|at| (&tins[at], &seen[at])), typed) {
            (Err(state), _) => json!(state),
            // The same row again, after an answer that was lost.
            (Ok((_, seen)), _) if seen.asked_ref.as_deref() == Some(&*row.name) => {
                answer["tax_profile_id"] = json!(seen.claim_id);
                json!(if seen.opened == Some(true) { "added" } else { "waits" })
            }
            (Ok((_, seen)), _) if seen.refusal().is_some() => json!(seen.refusal()),
            (Ok(_), Err(state)) => json!(state),
            (Ok((tin, seen)), Ok(typed)) => {
                let open = left > 0;
                let line = NewLine { firm_claim, tin, existing: seen.claim_id, typed: &typed, name: &row.name, open };
                match insert(&mut tx, &state.config.document_key, account, version, &line).await? {
                    Some(claim_id) => {
                        left -= 1;
                        answer["tax_profile_id"] = json!(claim_id);
                        json!(if open { "added" } else { "waits" })
                    }
                    None => json!("yours"),
                }
            }
        };
        answers.push(answer);
    }
    let look = !told && answers.iter().any(|answer| answer["state"] == "waits");
    tx.commit().await?;
    tracing::info!(account = %account.id, rows = answers.len(), "clients asked for");
    if look {
        let (state, account_id) = (state.clone(), account.id);
        tokio::spawn(async move { firms::mail_look(&state, account_id).await });
    }
    Ok(Json(json!({ "rows": answers })).into_response())
}

struct NewLine<'a> {
    firm_claim: Uuid,
    tin: &'a Tin,
    /// The firm's row of the TIN, when it added it without papers before.
    existing: Option<Uuid>,
    typed: &'a Typed,
    name: &'a str,
    open: bool,
}

/// What a client's sealed email is bound to.
pub(super) fn email_context(managed_id: Uuid) -> Vec<u8> {
    format!("client-email/{managed_id}").into_bytes()
}

/// The client's line, its word and, where the firm has none, its row. None when
/// the firm added the TIN elsewhere at the same moment.
async fn insert(
    tx: &mut PgConnection,
    key: &[u8; 32],
    account: &Account,
    version: usize,
    line: &NewLine<'_>,
) -> Result<Option<Uuid>, ApiError> {
    let (taxpayer, kind) = line.typed.taxpayer.stored();
    let claim_id = match line.existing {
        // What was typed now holds: the row was the firm's own note.
        Some(claim_id) => {
            sqlx::query("UPDATE tin_claims SET registered_name = $2, kind = $3 WHERE id = $1")
                .bind(claim_id)
                .bind(&line.typed.name)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM claim_people WHERE claim_id = $1 AND $2 = 'business'")
                .bind(claim_id)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
            claim_id
        }
        None => {
            let made: Option<Uuid> = sqlx::query_scalar(
                "WITH made AS (
                     INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, submitted_at)
                     VALUES ($1, $2, $3, $4, $5, 'unverified', NULL)
                     ON CONFLICT DO NOTHING RETURNING id),
                 noted AS (
                     INSERT INTO claim_audit (claim_id, account_id, tin_masked, action, claim_status, actor_id,
                                              actor_email, reason, source, claim_kind)
                     SELECT id, $1, $6, 'created', 'new', $1, $7, 'added as a client', 'app', $2 FROM made)
                 SELECT id FROM made",
            )
            .bind(account.id)
            .bind(kind)
            .bind(line.tin.root())
            .bind(line.tin.branch())
            .bind(&line.typed.name)
            .bind(line.tin.masked())
            .bind(&account.email)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(made) = made else { return Ok(None) };
            made
        }
    };
    let id = Uuid::new_v4();
    let sealed = match &line.typed.email {
        Some(email) => Some(crypto::seal(key, &email_context(id), email.as_bytes()).map_err(ApiError::Internal)?),
        None => None,
    };
    let (nonce, ciphertext) = sealed.unzip();
    sqlx::query(
        "INSERT INTO managed_tins (id, claim_id, firm_claim_id, taxpayer, opened_at, cor_due_at, asked_ref,
                                   email_nonce, email_ciphertext)
         VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN now() END, now() + interval '30 days', $6, $7, $8)",
    )
    .bind(id)
    .bind(claim_id)
    .bind(line.firm_claim)
    .bind(taxpayer)
    .bind(line.open)
    .bind(line.name)
    .bind(nonce)
    .bind(ciphertext)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO managed_words (managed_id, account_id, account_email, tin_root, branch_code, version)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(account.id)
    .bind(&account.email)
    .bind(line.tin.root())
    .bind(line.tin.branch())
    .bind(version as i32)
    .execute(&mut *tx)
    .await?;
    Ok(Some(claim_id))
}

/// `DELETE /api/clients/{tax_profile_id}`: the firm stops working for the client.
/// Its email goes; the row and what was filed stay. The switch does not matter
/// here: a firm can always stop.
pub async fn stop(
    State(state): State<AppState>,
    bearer: Bearer,
    Path(claim_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    bearer.require_app()?;
    state.profile_limits.writes.check(bearer.grant_id, OffsetDateTime::now_utc()).map_err(ApiError::rate_limited)?;
    let ended = sqlx::query(
        "UPDATE managed_tins m SET ended_at = now(), ended_as = 'by_firm', email_nonce = NULL, email_ciphertext = NULL
         FROM tin_claims c
         WHERE m.claim_id = $1 AND m.ended_at IS NULL AND c.id = m.claim_id AND c.account_id = $2",
    )
    .bind(claim_id)
    .bind(bearer.account.id)
    .execute(&state.db)
    .await?;
    if ended.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}
