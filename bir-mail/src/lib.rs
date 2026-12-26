//! The receiver of the TINs' mail boxes: mail for [nine digits]@buwiz.com
//! comes in here, and the BIR's own letters go on to the Buwiz server.
//!
//! One letter, start to end:
//! 1. An address that is not exactly nine digits is refused.
//! 2. The letter must be the BIR's: its sender, its one recipient, its date
//!    and a signature made with the BIR's key, all read from the raw bytes
//!    ([check]). For a test TIN the one tester's own letters count instead,
//!    and nothing else.
//! 3. A letter that does not count is refused. If it names the BIR as its
//!    sender it must come again later instead, whatever is wrong with it: a
//!    refusal is for good, and the BIR's mail service may never write to that
//!    address again, not even once its TIN is verified. Such a letter is
//!    never let in and never kept: only its sender tries again.
//! 4. A letter that counts goes to the server at once, signed. The sending
//!    server is told that it is taken, whether the TIN has a mail box or not:
//!    so nobody learns from here which TIN has one, and the BIR's mail server
//!    never takes an address for a dead one.
//! 5. Only when the server gives no final answer, or cannot be asked yet, is
//!    the letter kept here. The scheduled run hands it over later, for at most
//!    28 days.
//!
//! Every path ends as taken, refused or "try again later". Logs name a
//! letter's own number, the reason and the answer. They never name the
//! address, a header or any part of the letter.

pub mod check;
#[cfg(target_arch = "wasm32")]
mod cloudflare;

use std::future::Future;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::future::{Either, select};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use check::{Sender, Verdict, Why};

/// The largest letter that is taken (128 KiB), the server's own limit.
pub const MAX_BYTES: usize = 131_072;
/// The one text of every refusal, so that it tells a stranger nothing.
pub const UNKNOWN_RECIPIENT: &str = "Unknown or unconfigured recipient";
/// The TINs that belong to nobody: the server's TEST_ROOTS in
/// src/account/tin.rs. The BIR never writes to them.
pub const TEST_ROOTS: [&str; 2] = ["000000000", "111111114"];

const MIN_SECRET_CHARS: usize = 32;
/// The sending server waits while the first push runs, so it is shorter.
const FIRST_PUSH_TIMEOUT: Duration = Duration::from_secs(15);
const PUSH_TIMEOUT: Duration = Duration::from_secs(30);
const DAY: i64 = 86_400;
/// A letter is kept for this long. The store's own rule has a day more, and
/// another day to carry it out: people are promised 30 days at most.
const KEEP_FOR: i64 = 28 * DAY;
/// An entry is written before its letter. One without a letter is cleared away
/// this long after it is due and not before: the letter may be on its way.
const LETTER_FOLLOWS: i64 = 600;
/// When a kept letter is tried again, in seconds after it came in. After the
/// last of these it is once a day until [KEEP_FOR].
const RETRY_AT: [i64; 7] = [60, 300, 900, 3_600, 3 * 3_600, 6 * 3_600, 12 * 3_600];
/// Letters handed over in one scheduled run.
const PUSH_BATCH: u32 = 20;
/// Pushes without any answer after which a scheduled run stops.
const MAX_UNANSWERED: u32 = 3;
/// Keys that one look at the store returns.
const LIST_LIMIT: u32 = 1_000;

/// A web request to the server or to the name service.
#[derive(Clone)]
pub struct Request {
    /// GET or POST.
    pub method: &'static str,
    /// The full https address.
    pub url: String,
    /// Header names and values.
    pub headers: Vec<(&'static str, String)>,
    /// The body, empty for a GET.
    pub body: String,
}

/// The answer to a [Request].
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The whole body.
    pub body: Vec<u8>,
}

/// Why something around the program did not work, in the platform's words.
#[derive(Debug)]
pub struct Fault(pub String);

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the program needs from around it: Cloudflare in the real one, a small
/// made-up world in the tests.
#[expect(async_fn_in_trait, reason = "both users run on one thread and need no Send")]
pub trait Outside {
    /// The time in Unix seconds.
    fn now(&self) -> i64;
    /// Ends after time.
    async fn sleep(&self, time: Duration);
    /// 128 random bits as 32 hexadecimal digits.
    fn random(&self) -> Result<String, Fault>;
    /// Sends one request. A redirect is an answer like any other.
    async fn send(&self, request: Request) -> Result<Response, Fault>;
    /// Writes an entry under key: a letter with the address it came to, or
    /// nothing at all, where the key says everything.
    async fn put(&self, key: &str, to: &str, raw: &[u8]) -> Result<(), Fault>;
    /// The address and the raw letter under key.
    async fn get(&self, key: &str) -> Result<Option<(String, Vec<u8>)>, Fault>;
    /// Deletes what is under key; nothing there is no fault.
    async fn delete(&self, key: &str) -> Result<(), Fault>;
    /// The first limit keys of the store, in the order of their text.
    async fn keys(&self, limit: u32) -> Result<Vec<String>, Fault>;
    /// Writes a line to the log.
    fn note(&self, line: &str);
    /// Writes an error to the log.
    fn complain(&self, line: &str);
}

/// The settings once the domain is known. There is no Debug: it holds the
/// secret and the tester's address.
pub struct Config {
    domain: String,
    tester: Option<String>,
    /// Where the letters go, or which setting is missing for that.
    server: Result<Server, &'static str>,
}

struct Server {
    url: String,
    secret: String,
}

/// What the deployment's settings amount to.
pub enum Settings {
    /// None is there: every address is refused.
    Off,
    /// Some are there, but not the domain: mail for a nine-digit address of
    /// any domain must come again later.
    NoDomain,
    /// Letters are checked and taken. While they cannot go to the server,
    /// they wait here.
    On(Config),
}

impl Settings {
    /// Reads the deployment's settings: BIR_MAIL_DOMAIN,
    /// BIR_MAIL_PUSH_URL, TIN_PUSH_SECRET and TIN_TEST_SENDER.
    ///
    /// A tester's address that cannot be used leaves the test TINs shut and
    /// nothing else: [Settings::test_door_note] says so.
    #[must_use]
    pub fn from_values(
        domain: Option<&str>,
        push_url: Option<&str>,
        secret: Option<&str>,
        tester: Option<&str>,
    ) -> Self {
        let domain = domain.map(str::trim).unwrap_or_default().to_ascii_lowercase();
        let push_url = push_url.map(str::trim).unwrap_or_default();
        // The key is the secret's text as it stands, so it is not trimmed.
        let secret = secret.unwrap_or_default();
        if domain.is_empty() {
            return if push_url.is_empty() && secret.is_empty() { Self::Off } else { Self::NoDomain };
        }
        let server = if !is_https(push_url) {
            Err("BIR_MAIL_PUSH_URL must be an https address")
        } else if secret.chars().count() < MIN_SECRET_CHARS {
            Err("TIN_PUSH_SECRET must be at least 32 characters")
        } else {
            Ok(Server { url: push_url.to_owned(), secret: secret.to_owned() })
        };
        let tester = tester.map(str::trim).filter(|tester| !tester.is_empty()).map(str::to_ascii_lowercase);
        Self::On(Config { domain, tester, server })
    }

    /// What the log should say about the test TINs, if anything is wrong.
    #[must_use]
    pub fn test_door_note(&self) -> Option<&'static str> {
        match self {
            Self::On(Config { tester: Some(tester), .. }) if Sender::tester(tester).is_none() => {
                Some("TIN_TEST_SENDER must be one plain address, so the test TINs take no mail")
            }
            _ => None,
        }
    }

    /// Who may write to this address.
    fn door(&self, to: &str) -> Door<'_> {
        let (Some(root), Some((_, domain))) = (tin_root(to), to.trim().rsplit_once('@')) else {
            return Door::Nowhere;
        };
        let config = match self {
            Self::On(config) if domain.eq_ignore_ascii_case(&config.domain) => config,
            // A mistyped setting looks the same as a stranger's domain, so the
            // BIR's letters must come again later and none is lost by it.
            Self::On(_) => return Door::Shut,
            Self::NoDomain => return Door::Later,
            Self::Off => return Door::Shut,
        };
        let sender = if TEST_ROOTS.contains(&root) {
            config.tester.as_deref().and_then(Sender::tester)
        } else {
            Some(Sender::BIR)
        };
        match sender {
            Some(sender) => Door::Open { config, sender, to: format!("{root}@{}", config.domain) },
            None => Door::Shut,
        }
    }
}

enum Door<'a> {
    /// The address cannot be a TIN's.
    Nowhere,
    /// A TIN's address that takes nothing for now, or one at another domain.
    Shut,
    /// Nobody can say yet.
    Later,
    Open {
        config: &'a Config,
        sender: Sender<'a>,
        to: String,
    },
}

fn is_https(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty() && !host.contains('@') && url.bytes().all(|byte| byte.is_ascii_graphic())
    })
}

/// The nine digits of a TIN's address, at any domain.
fn tin_root(address: &str) -> Option<&str> {
    let (local, _) = address.trim().rsplit_once('@')?;
    let local = local.strip_prefix('"').and_then(|local| local.strip_suffix('"')).unwrap_or(local);
    (local.len() == 9 && local.bytes().all(|byte| byte.is_ascii_digit())).then_some(local)
}

/// What the sending server is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Taken: the server has the letter or wants none of it, or it is safely
    /// kept here.
    Taken,
    /// Refused for good, with [UNKNOWN_RECIPIENT].
    Refused,
    /// Nothing is decided or kept: the sender must try again later.
    Later,
}

/// What the platform says of a letter before it is read.
#[derive(Clone, Copy)]
pub struct Arrival<'a> {
    /// The address it came to.
    pub to: &'a str,
    /// Its From header, empty when it has none.
    pub from: &'a str,
    /// Its size in bytes.
    pub size: usize,
}

/// Decides on one letter. read reads it.
pub async fn receive<O: Outside, E>(
    outside: &O,
    settings: &Settings,
    arrival: Arrival<'_>,
    read: impl AsyncFnOnce() -> Result<Vec<u8>, E>,
) -> Answer {
    let later = |why: &str| {
        outside.complain(&format!("a letter must come again later: {why}"));
        Answer::Later
    };
    let turn_away = |why: &str| {
        if check::names_the_bir(arrival.from) {
            outside.complain(&format!("a letter in the BIR's name must come again later: {why}"));
            return Answer::Later;
        }
        outside.note(&format!("refused: {why}"));
        Answer::Refused
    };
    let (config, sender, to) = match settings.door(arrival.to) {
        Door::Open { config, sender, to } => (config, sender, to),
        Door::Later => return later("BIR_MAIL_DOMAIN is missing"),
        Door::Shut => return turn_away("the address takes no mail"),
        Door::Nowhere => {
            outside.note("refused: no such address");
            return Answer::Refused;
        }
    };
    if arrival.size > MAX_BYTES {
        return turn_away(Why::Size.as_str());
    }
    let Ok(raw) = read().await else {
        return later("it could not be read");
    };
    let now = outside.now();
    match check::check(outside, &raw, &sender, &to, now).await {
        Verdict::Accepted => {}
        Verdict::Refused(why) => return turn_away(why.as_str()),
        Verdict::TryLater => return later("the sender's key could not be fetched"),
    }
    let id = match outside.random() {
        Ok(random) => format!("{now}-{random}"),
        Err(fault) => return later(&fault.to_string()),
    };
    let letter = Letter { id: &id, to: &to, received_at: now, raw: &raw };
    let pushed = match &config.server {
        Ok(server) => push(outside, server, &letter, FIRST_PUSH_TIMEOUT).await,
        // The scheduled run says which setting is missing.
        Err(_) => Pushed::Unsettled,
    };
    match pushed {
        Pushed::Stored | Pushed::Refused => Answer::Taken,
        // Not in the store until now: a sender that waited in vain sends the
        // letter again, and the server counts it once.
        Pushed::Unsettled | Pushed::Unanswered => match keep(outside, &letter).await {
            Ok(()) => Answer::Taken,
            Err(fault) => {
                outside.complain(&format!("letter {id} must come again later: it could not be kept: {fault}"));
                Answer::Later
            }
        },
    }
}

// Letters that wait. A letter is written once, under letter/[its number], and
// never again: the store's own rule counts from that moment, so it ends a
// letter in time even if this program should never run again. When a letter is
// due stands in the key of a second entry, which is empty. Those entries come
// before the letters and in the order of time, so the first keys of the store
// are the ones to look at, however many letters wait.

const LETTER: &str = "letter/";

fn letter_key(id: &str) -> String {
    format!("{LETTER}{id}")
}

fn due_key(due: i64, id: &str) -> String {
    format!("{due:012}/{id}")
}

/// When a letter is due, its number, and when it came in.
fn read_due_key(key: &str) -> Option<(i64, &str, i64)> {
    let (due, id) = key.split_once('/')?;
    let (received_at, _) = id.split_once('-')?;
    Some((due.parse().ok()?, id, received_at.parse().ok()?))
}

/// The next moment to try a letter that came in at received_at, or None
/// when its days are over.
fn next_try(received_at: i64, now: i64) -> Option<i64> {
    let age = now - received_at;
    let after = RETRY_AT
        .into_iter()
        .find(|at| *at > age)
        .unwrap_or_else(|| age.div_euclid(DAY).saturating_add(1).saturating_mul(DAY));
    (after <= KEEP_FOR).then(|| received_at + after)
}

/// Keeps a letter. Its entry is written first: an entry without its letter is
/// cleared away when it is due, but a letter without its entry would lie there
/// unseen.
async fn keep<O: Outside>(outside: &O, letter: &Letter<'_>) -> Result<(), Fault> {
    let due = next_try(letter.received_at, outside.now()).unwrap_or(letter.received_at);
    outside.put(&due_key(due, letter.id), "", &[]).await?;
    outside.put(&letter_key(letter.id), letter.to, letter.raw).await
}

/// Hands over the kept letters that are due. With the receiver off or a
/// setting missing none is handed over, and none outlives [KEEP_FOR].
pub async fn push_due<O: Outside>(outside: &O, settings: &Settings) -> Result<(), Fault> {
    if let Some(note) = settings.test_door_note() {
        outside.complain(note);
    }
    let server = match settings {
        Settings::On(Config { server: Ok(server), .. }) => server,
        Settings::On(Config { server: Err(reason), .. }) => {
            outside.complain(&format!("letters wait here: {reason}"));
            return delete_expired(outside).await;
        }
        Settings::NoDomain => {
            outside.complain("letters wait at their senders: BIR_MAIL_DOMAIN is missing");
            return delete_expired(outside).await;
        }
        Settings::Off => return delete_expired(outside).await,
    };
    let mut unanswered = 0;
    for key in outside.keys(PUSH_BATCH).await? {
        if key.starts_with(LETTER) {
            break;
        }
        let Some((due, id, received_at)) = read_due_key(&key) else {
            outside.complain("something in the store is not a letter");
            continue;
        };
        if due > outside.now() {
            break;
        }
        // One letter's fault must not hold back the others.
        let done = match outside.get(&letter_key(id)).await {
            Ok(Some((to, raw))) => {
                let letter = Letter { id, to: &to, received_at, raw: &raw };
                let pushed = push(outside, server, &letter, PUSH_TIMEOUT).await;
                unanswered = if matches!(pushed, Pushed::Unanswered) { unanswered + 1 } else { 0 };
                match pushed {
                    Pushed::Stored | Pushed::Refused => forget(outside, &key, id).await,
                    Pushed::Unsettled | Pushed::Unanswered => put_off(outside, &key, id, received_at).await,
                }
            }
            Ok(None) if outside.now() < due + LETTER_FOLLOWS => Ok(()),
            // Another run has finished it, or its letter was never written.
            Ok(None) => outside.delete(&key).await,
            Err(fault) => Err(fault),
        };
        if let Err(fault) = done {
            outside.complain(&format!("letter {id} stays as it is: {fault}"));
        }
        if unanswered >= MAX_UNANSWERED {
            break;
        }
    }
    Ok(())
}

/// Deletes a letter, then the entry that led to it: a fault in between leaves
/// an entry without a letter, and the next run clears that away.
async fn forget<O: Outside>(outside: &O, entry: &str, id: &str) -> Result<(), Fault> {
    outside.delete(&letter_key(id)).await?;
    outside.delete(entry).await
}

/// Moves a letter to its next moment, or deletes it when its days are over.
/// The new entry comes first, so a fault leaves two and never none; two runs
/// at once write the same one.
async fn put_off<O: Outside>(outside: &O, entry: &str, id: &str, received_at: i64) -> Result<(), Fault> {
    let Some(next) = next_try(received_at, outside.now()) else {
        outside.complain(&format!("letter {id} is deleted: the server did not take it in {} days", KEEP_FOR / DAY));
        return forget(outside, entry, id).await;
    };
    let next = due_key(next, id);
    if next == entry {
        return Ok(());
    }
    outside.put(&next, "", &[]).await?;
    outside.delete(entry).await
}

async fn delete_expired<O: Outside>(outside: &O) -> Result<(), Fault> {
    let now = outside.now();
    for key in outside.keys(LIST_LIMIT).await? {
        let Some((_, id, received_at)) = read_due_key(&key) else { continue };
        if now - received_at >= KEEP_FOR {
            outside
                .complain(&format!("letter {id} is deleted: it could not go to the server in {} days", KEEP_FOR / DAY));
            forget(outside, &key, id).await?;
        }
    }
    Ok(())
}

// The push to the server (docs/relay-protocol.md, section 11).

struct Letter<'a> {
    id: &'a str,
    to: &'a str,
    received_at: i64,
    raw: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pushed {
    /// The server has the letter.
    Stored,
    /// The server refuses it for good.
    Refused,
    /// An answer that decides nothing, such as "try later".
    Unsettled,
    /// No answer: the server is down or out of reach.
    Unanswered,
}

async fn push<O: Outside>(outside: &O, server: &Server, letter: &Letter<'_>, limit: Duration) -> Pushed {
    let body = serde_json::json!({
        "delivery_id": letter.id,
        "envelope_to": letter.to,
        "received_at": letter.received_at,
        "raw": STANDARD.encode(letter.raw),
    })
    .to_string();
    // Signed now: a letter handed over days later carries its own time.
    let timestamp = outside.now().to_string();
    let signature = sign(&server.secret, &timestamp, &body);
    let request = Request {
        method: "POST",
        url: server.url.clone(),
        headers: vec![
            ("Content-Type", "application/json".to_owned()),
            ("Buwiz-Timestamp", timestamp),
            ("Buwiz-Signature", format!("sha256={signature}")),
        ],
        body,
    };
    let id = letter.id;
    let Some(Ok(response)) = within(outside, limit, outside.send(request)).await else {
        outside.complain(&format!("letter {id}: the server does not answer"));
        return Pushed::Unanswered;
    };
    let status = response.status;
    let (pushed, code) = read_answer(status, &response.body);
    let code = code.unwrap_or_default();
    match pushed {
        Pushed::Stored => outside.note(&format!("letter {id}: the server has it, {status}")),
        // A TIN without a mail box is an everyday answer. Every other refusal
        // means that the two sides disagree about a letter taken here.
        Pushed::Refused if status == 404 => {
            outside.note(&format!("letter {id}: not wanted by the server, {status} {code}"));
        }
        _ => outside.complain(&format!("letter {id}: not taken by the server, {status} {code}")),
    }
    pushed
}

/// Only the contract's own answers decide. A success must carry the letter's
/// id there, and a refusal one of the listed codes: any other answer, such as
/// a proxy's page, must not cost a letter. Neither does `not_bir`. The letter
/// passed the same rule here, so the two sides differ, and that can be repaired
/// while it waits.
fn read_answer(status: u16, body: &[u8]) -> (Pushed, Option<String>) {
    let body = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
    let code = body["error"]["code"]
        .as_str()
        .filter(|code| {
            (1..=40).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        })
        .map(str::to_owned);
    let pushed = match (status, code.as_deref()) {
        (200 | 201, _) if body["confirmation"]["id"].is_string() => Pushed::Stored,
        (404, Some("no_address" | "no_owner"))
        | (413, Some("file_too_big"))
        | (422, Some("delivery_conflict" | "not_confirmation" | "file_tin_mismatch")) => Pushed::Refused,
        _ => Pushed::Unsettled,
    };
    (pushed, code)
}

fn sign(secret: &str, timestamp: &str, body: &str) -> String {
    // HMAC takes a key of any length, so this cannot fail.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else { return String::new() };
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body.as_bytes());
    hex(&mac.finalize().into_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The result of future, or None when it takes longer than limit.
async fn within<O: Outside, F: Future>(outside: &O, limit: Duration, future: F) -> Option<F::Output> {
    match select(Box::pin(future), Box::pin(outside.sleep(limit))).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exactly_nine_digits_is_a_tins_address() {
        for address in ["123456789@buwiz.com", " 123456789@BUWIZ.com ", "\"123456789\"@buwiz.com"] {
            assert_eq!(tin_root(address), Some("123456789"), "{address}");
        }
        for address in [
            "12345678@buwiz.com",
            "1234567890@buwiz.com",
            "00000000000000@buwiz.com",
            "12345678a@buwiz.com",
            "123456789+x@buwiz.com",
            "123-456-789@buwiz.com",
            "１２３@buwiz.com",
            "support@buwiz.com",
            "123456789",
            "ana@123456789",
            "",
        ] {
            assert_eq!(tin_root(address), None, "{address}");
        }
    }

    #[test]
    fn only_the_contracts_answers_decide() {
        let error = |code: &str| format!(r#"{{"error":{{"code":"{code}"}}}}"#);
        let stored = r#"{"confirmation":{"id":"c1"}}"#.to_owned();
        for (status, body, pushed) in [
            (200, stored.clone(), Pushed::Stored),
            (201, stored.clone(), Pushed::Stored),
            (404, error("no_address"), Pushed::Refused),
            (404, error("no_owner"), Pushed::Refused),
            (413, error("file_too_big"), Pushed::Refused),
            (422, error("not_confirmation"), Pushed::Refused),
            (422, error("file_tin_mismatch"), Pushed::Refused),
            (422, error("delivery_conflict"), Pushed::Refused),
            (200, "<html>welcome</html>".to_owned(), Pushed::Unsettled),
            (202, stored.clone(), Pushed::Unsettled),
            (302, String::new(), Pushed::Unsettled),
            (400, error("bad_request"), Pushed::Unsettled),
            (401, error("bad_signature"), Pushed::Unsettled),
            (404, String::new(), Pushed::Unsettled),
            (404, error("not_found"), Pushed::Unsettled),
            (413, "too large".to_owned(), Pushed::Unsettled),
            (422, error("not_bir"), Pushed::Unsettled),
            (422, error("something_new"), Pushed::Unsettled),
            (500, error("no_address"), Pushed::Unsettled),
            (503, error("not_ready"), Pushed::Unsettled),
            (503, error("try_later"), Pushed::Unsettled),
        ] {
            assert_eq!(read_answer(status, body.as_bytes()).0, pushed, "{status} {body}");
        }
    }

    #[test]
    fn an_answer_that_is_not_a_plain_code_never_reaches_a_log() {
        for code in ["123456789@buwiz.com", "No_Address", ""] {
            let body = serde_json::json!({"error": {"code": code}}).to_string();
            assert_eq!(read_answer(422, body.as_bytes()).1, None, "{code}");
        }
    }

    #[test]
    fn the_tries_get_rarer_and_end_in_time() {
        let came = 1_796_947_200;
        let (mut now, mut gap, mut tries) = (came, 0, 0);
        while let Some(next) = next_try(came, now) {
            assert!(next > now && next <= came + KEEP_FOR);
            assert!(next - now >= gap, "try {tries} comes sooner than the one before");
            (gap, now, tries) = (next - now, next, tries + 1);
        }
        assert_eq!(now, came + KEEP_FOR);
        assert_eq!(tries, 35);
        // A run that comes late goes on from there and repeats nothing.
        assert_eq!(next_try(came, came + 2 * DAY + 5), Some(came + 3 * DAY));
        assert_eq!(next_try(came, came + 3_600), Some(came + 3 * 3_600));
        // A clock that went back does no harm.
        assert_eq!(next_try(came, came - 10), Some(came + 60));
    }

    #[test]
    fn the_first_keys_are_the_ones_due_first_and_the_letters_come_last() {
        let mut keys = [
            letter_key("999999000-c"),
            due_key(1_796_950_000, "1796947200-b"),
            due_key(999_999_999, "999999000-c"),
            due_key(1_796_947_260, "1796947200-a"),
        ];
        keys.sort();
        assert_eq!(
            keys.map(|key| read_due_key(&key).map(|(due, ..)| due)),
            [Some(999_999_999), Some(1_796_947_260), Some(1_796_950_000), None]
        );
        assert_eq!(read_due_key("001796947260/1796947200-ab"), Some((1_796_947_260, "1796947200-ab", 1_796_947_200)));
        for other in ["", "notes.txt", "001796947260/", "x/1796947200-ab", "001796947260/x-ab", "letter/1796947200-ab"]
        {
            assert_eq!(read_due_key(other), None, "{other}");
        }
    }

    #[test]
    fn the_push_is_signed_as_the_server_checks_it() {
        // The worked example in docs/relay-protocol.md is not repeated here:
        // this value comes from another program (openssl dgst -sha256 -hmac).
        assert_eq!(
            sign("made-up-push-secret-for-the-tests-only", "1796947200", "{}"),
            "c896ff42c7b61b1acbb0fdb4441f5ec9b11b2bc0ede15ab14b13d00cb566c02d"
        );
    }

    #[test]
    fn only_an_https_address_can_be_the_servers() {
        for url in ["https://api.example.test/hooks/bir-confirmations", "https://api.example.test"] {
            assert!(is_https(url), "{url}");
        }
        for url in ["", "https://", "https:///x", "http://api.example.test/x", "https://a@b.test/", "https://a b.test/"]
        {
            assert!(!is_https(url), "{url}");
        }
    }
}
