//! One letter from its arrival to the server, as a sending mail server and the
//! Buwiz server see it. Every letter is made up and signed with keys made for
//! the run, and no test reaches a network.

#![expect(clippy::expect_used, reason = "a broken fixture must say what broke")]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::future::pending;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use buwiz_bir_mail::{Answer, Arrival, Fault, MAX_BYTES, Outside, Request, Response, Settings};
use chrono::DateTime;
use hmac::{Hmac, Mac};
use mail_auth::crypto::{Ed25519Key, RsaKey, Sha256};
use mail_auth::dkim::generate::DkimKeyPair;
use mail_auth::dkim::{Canonicalization, DkimSigner};
use mail_auth::headers::HeaderWriter;
use rustls_pki_types::PrivateKeyDer;
use serde_json::{Value, json};

const NOW: i64 = 1_796_947_200;
const DAY: i64 = 86_400;
const TO: &str = "123456789@buwiz.example";
const TEST_TIN: &str = "000000000@buwiz.example";
const BIR: &str = "ebirforms-noreply@bir.gov.ph";
const TESTER: &str = "ana.tester@mail.example";
const SUBJECT: &str = "Made-up confirmation";
const TEXT: &str = "File name: 123456789000-1601Cv2018-102026.xml";
const PUSH_URL: &str = "https://api.buwiz.example/hooks/bir-confirmations";
const SECRET: &str = "made-up-push-secret-for-the-tests-only";
const SIGNED: [&str; 5] = ["From", "To", "Date", "Content-Type", "Content-Transfer-Encoding"];

// The world around the program

struct Keys {
    strong: DkimKeyPair,
    weak: DkimKeyPair,
    ed25519: DkimKeyPair,
}

fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| Keys {
        strong: DkimKeyPair::generate_rsa(2048).expect("RSA key"),
        weak: DkimKeyPair::generate_rsa(1024).expect("weak RSA key"),
        ed25519: DkimKeyPair::generate_ed25519().expect("Ed25519 key"),
    })
}

/// What the server does with the next push.
#[derive(Clone)]
enum Server {
    Answers(u16, String),
    Refuses,
    Hangs,
}

/// How the name service behaves.
#[derive(Clone, Copy, PartialEq)]
enum Names {
    Answer,
    Fail,
    Hang,
}

/// Stands in for the name service, the Buwiz server, the store and the clock.
struct World {
    now: Cell<i64>,
    /// TXT answers by name; a name that is not here does not exist.
    dns: HashMap<String, String>,
    names: Cell<Names>,
    /// The server's next answers, first come first. After the last of them it
    /// cannot be reached.
    server: RefCell<Vec<Server>>,
    kept: RefCell<BTreeMap<String, (String, Vec<u8>)>>,
    /// Which use of the store fails: "put" (a letter), "mark" (the entry that
    /// says when it is due), "get", "delete" or "keys".
    broken: Cell<Option<&'static str>>,
    no_random: Cell<bool>,
    randoms: Cell<u32>,
    lookups: RefCell<Vec<String>>,
    pushes: RefCell<Vec<Request>>,
    log: RefCell<Vec<String>>,
    complaints: Cell<u32>,
}

impl World {
    fn new() -> Self {
        let record = |kind: &str, pair: &DkimKeyPair| {
            // As a real answer has it: strings of at most 255 bytes.
            format!("v=DKIM1; k={kind}; p={}", pair.encoded_public_key())
                .as_bytes()
                .chunks(255)
                .map(|part| format!("\"{}\"", String::from_utf8_lossy(part)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let bir = |selector: &str| format!("{selector}._domainkey.bir.gov.ph");
        Self {
            now: Cell::new(NOW),
            dns: HashMap::from([
                (bir("strong"), record("rsa", &keys().strong)),
                (bir("weak"), record("rsa", &keys().weak)),
                (bir("ed"), record("ed25519", &keys().ed25519)),
                ("strong._domainkey.mail.example".to_owned(), record("rsa", &keys().strong)),
            ]),
            names: Cell::new(Names::Answer),
            server: RefCell::default(),
            kept: RefCell::default(),
            broken: Cell::new(None),
            no_random: Cell::new(false),
            randoms: Cell::new(0),
            lookups: RefCell::default(),
            pushes: RefCell::default(),
            log: RefCell::default(),
            complaints: Cell::new(0),
        }
    }

    /// A world whose server gives these answers, one after the other.
    fn with_server(answers: impl IntoIterator<Item = Server>) -> Self {
        let world = Self::new();
        world.server.replace(answers.into_iter().collect());
        world
    }

    fn works(&self, what: &'static str) -> Result<(), Fault> {
        if self.broken.get() == Some(what) { Err(Fault("the store is down".to_owned())) } else { Ok(()) }
    }

    /// When each letter is due, and its number: the store without the letters
    /// themselves.
    fn entries(&self) -> Vec<(i64, String)> {
        let kept = self.kept.borrow();
        let entries = kept.keys().filter(|key| !key.starts_with("letter/"));
        entries
            .map(|key| key.split_once('/').expect("a moment and a number"))
            .map(|(due, id)| (due.parse().expect("a moment"), id.to_owned()))
            .collect()
    }

    /// The moments at which the kept letters are due.
    fn due(&self) -> Vec<i64> {
        self.entries().into_iter().map(|(due, _)| due).collect()
    }

    /// The letters that wait. Each has its one entry, and no entry is left
    /// without its letter.
    fn waiting(&self) -> Vec<(String, Vec<u8>)> {
        let kept = self.kept.borrow();
        let mut due = self.entries().into_iter().map(|(_, id)| format!("letter/{id}")).collect::<Vec<_>>();
        due.sort();
        let letters = kept.iter().filter(|(key, _)| key.starts_with("letter/"));
        let (keys, letters): (Vec<_>, Vec<_>) = letters.map(|(key, letter)| (key.clone(), letter.clone())).unzip();
        assert_eq!(keys, due);
        letters
    }

    /// The body of push number, read as JSON.
    fn pushed(&self, number: usize) -> Value {
        serde_json::from_str(&self.pushes.borrow()[number].body).expect("a push has a JSON body")
    }

    fn push_count(&self) -> usize {
        self.pushes.borrow().len()
    }

    fn logged(&self, words: &str) -> bool {
        self.log.borrow().iter().any(|line| line.contains(words))
    }
}

impl Outside for World {
    fn now(&self) -> i64 {
        self.now.get()
    }

    /// Any wait is over as soon as whatever it limits has had its turn.
    async fn sleep(&self, _: Duration) {}

    fn random(&self) -> Result<String, Fault> {
        if self.no_random.get() {
            return Err(Fault("no random bits".to_owned()));
        }
        self.randoms.set(self.randoms.get() + 1);
        Ok(format!("{:f>32x}", self.randoms.get()))
    }

    async fn send(&self, request: Request) -> Result<Response, Fault> {
        let answer = |status, body: String| Ok(Response { status, body: body.into_bytes() });
        if request.url == PUSH_URL {
            self.pushes.borrow_mut().push(request);
            let next = if self.server.borrow().is_empty() { None } else { Some(self.server.borrow_mut().remove(0)) };
            return match next {
                Some(Server::Answers(status, body)) => answer(status, body),
                Some(Server::Hangs) => pending().await,
                Some(Server::Refuses) | None => Err(Fault("connection refused".to_owned())),
            };
        }
        let name = request
            .url
            .strip_prefix("https://cloudflare-dns.com/dns-query?name=")
            .and_then(|rest| rest.strip_suffix("&type=16"))
            .expect("a key lookup")
            .to_owned();
        self.lookups.borrow_mut().push(name.clone());
        match self.names.get() {
            Names::Hang => return pending().await,
            Names::Fail => return answer(200, json!({"Status": 2}).to_string()),
            Names::Answer => {}
        }
        let body = match self.dns.get(&name) {
            Some(record) => json!({"Status": 0, "Answer": [{"name": name, "type": 16, "TTL": 60, "data": record}]}),
            None => json!({"Status": 3}),
        };
        answer(200, body.to_string())
    }

    async fn put(&self, key: &str, to: &str, raw: &[u8]) -> Result<(), Fault> {
        self.works(if raw.is_empty() { "mark" } else { "put" })?;
        self.kept.borrow_mut().insert(key.to_owned(), (to.to_owned(), raw.to_vec()));
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<(String, Vec<u8>)>, Fault> {
        self.works("get")?;
        Ok(self.kept.borrow().get(key).cloned())
    }

    async fn delete(&self, key: &str) -> Result<(), Fault> {
        self.works("delete")?;
        self.kept.borrow_mut().remove(key);
        Ok(())
    }

    async fn keys(&self, limit: u32) -> Result<Vec<String>, Fault> {
        self.works("keys")?;
        Ok(self.kept.borrow().keys().take(limit as usize).cloned().collect())
    }

    fn note(&self, line: &str) {
        self.log.borrow_mut().push(line.to_owned());
    }

    fn complain(&self, line: &str) {
        self.complaints.set(self.complaints.get() + 1);
        self.note(line);
    }
}

fn stored() -> Server {
    Server::Answers(201, json!({"confirmation": {"id": "c-1"}}).to_string())
}

fn says(status: u16, code: &str) -> Server {
    Server::Answers(status, json!({"error": {"code": code, "message": "made up"}}).to_string())
}

// The letters

fn settings() -> Settings {
    Settings::from_values(Some("buwiz.example"), Some(PUSH_URL), Some(SECRET), None)
}

fn settings_with_tester(tester: &str) -> Settings {
    Settings::from_values(Some("buwiz.example"), Some(PUSH_URL), Some(SECRET), Some(tester))
}

fn date(at: i64) -> String {
    DateTime::from_timestamp(at, 0).expect("a time").to_rfc2822()
}

fn headers() -> Vec<(&'static str, String)> {
    vec![
        ("From", BIR.to_owned()),
        ("To", TO.to_owned()),
        ("Date", date(NOW)),
        ("Content-Type", "text/plain; charset=utf-8".to_owned()),
        ("Content-Transfer-Encoding", "7bit".to_owned()),
        ("Subject", SUBJECT.to_owned()),
    ]
}

/// headers() with one of them set to another value.
fn with(name: &str, value: &str) -> Vec<(&'static str, String)> {
    let mut all = headers();
    for header in all.iter_mut().filter(|header| header.0 == name) {
        header.1 = value.to_owned();
    }
    all
}

/// headers() with one more.
fn plus(name: &'static str, value: &str) -> Vec<(&'static str, String)> {
    let mut all = headers();
    all.push((name, value.to_owned()));
    all
}

fn letter(headers: &[(&str, String)]) -> Vec<u8> {
    let headers = headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect::<String>();
    format!("{headers}\r\n{TEXT}\r\n").into_bytes()
}

fn rsa_key(selector: &str) -> RsaKey<Sha256> {
    let pair = if selector == "weak" { &keys().weak } else { &keys().strong };
    RsaKey::from_key_der(PrivateKeyDer::Pkcs1(pair.private_key().to_vec().into())).expect("a signing key")
}

fn sign_with(raw: &[u8], selector: &str, domain: &str, signed: &[&str], body_length: bool) -> Vec<u8> {
    let signature = DkimSigner::from_key(rsa_key(selector))
        .domain(domain)
        .selector(selector)
        .headers(signed.iter().copied())
        .body_length(body_length)
        .sign(raw)
        .expect("a signature")
        .to_header();
    [signature.as_bytes(), raw].concat()
}

fn sign_as(selector: &str, domain: &str, signed: &[&str]) -> Vec<u8> {
    sign_with(&letter(&headers()), selector, domain, signed, false)
}

fn sign(raw: &[u8]) -> Vec<u8> {
    sign_with(raw, "strong", "bir.gov.ph", &SIGNED, false)
}

fn good_letter() -> Vec<u8> {
    sign(&letter(&headers()))
}

/// A letter laid out as the BIR's mail service sends them: one part in HTML,
/// a tab between a name and its value, and beside the BIR's signature the mail
/// service's own. It is sent nine days after the return came in. The TIN, the
/// file and the times are made up.
fn letter_in_the_birs_layout() -> Vec<u8> {
    let body = "<b>This confirms receipt of your submission with the following details subj=\r\n\
        ect to validation by BIR:</b><br><br>File name:\t12345678900000-1601Cv2018-=\r\n\
        102026.xml<br>Date received by BIR:\t02 December 2026<br>Time received by B=\r\n\
        IR:\t02:34 PM<br><br><strong>This is a system-generated email. Please do no=\r\n\
        t reply.</strong>\r\n";
    let signed = [
        ("MIME-Version", "1.0".to_owned()),
        ("From", BIR.to_owned()),
        ("To", TO.to_owned()),
        ("Date", date(NOW)),
        ("Subject", "Tax Return Receipt Confirmation".to_owned()),
        ("Content-Type", "text/html; charset=us-ascii".to_owned()),
        ("Content-Transfer-Encoding", "quoted-printable".to_owned()),
        ("Message-ID", "<made-up-1@mail.example>".to_owned()),
    ];
    let headers = signed.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect::<String>();
    let raw = format!("{headers}\r\n{body}");
    let seal = |selector, domain: &str| {
        DkimSigner::from_key(rsa_key(selector))
            .domain(domain)
            .selector(selector)
            .headers(signed.iter().map(|(name, _)| *name))
            .body_canonicalization(Canonicalization::Simple)
            .sign(raw.as_bytes())
            .expect("a signature")
            .to_header()
    };
    [seal("strong", "bir.gov.ph"), seal("weak", "mail.example"), raw.clone()].concat().into_bytes()
}

/// The tester's letter to an address, signed as an everyday mail service does:
/// without the headers that say how the text is to be read.
fn testers_letter(to: &str) -> Vec<u8> {
    let mut all = with("From", &format!("Ana Tester <{TESTER}>"));
    all[1].1 = to.to_owned();
    sign_with(&letter(&all), "strong", "mail.example", &["From", "To", "Date", "Subject"], false)
}

/// The letter's From header as Cloudflare hands it over: several stand in one.
fn from_header(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let headers = text.split("\r\n\r\n").next().unwrap_or_default();
    headers.lines().filter_map(|line| line.strip_prefix("From: ")).collect::<Vec<_>>().join(", ")
}

async fn receive_with(world: &World, settings: &Settings, to: &str, raw: &[u8]) -> Answer {
    let arrival = Arrival { to, from: &from_header(raw), size: raw.len() };
    buwiz_bir_mail::receive(world, settings, arrival, async || Ok::<_, Fault>(raw.to_vec())).await
}

/// The answer to a letter that must be turned away unread.
async fn unread(world: &World, to: &str, from: &str, size: usize) -> Answer {
    buwiz_bir_mail::receive(world, &settings(), Arrival { to, from, size }, async || -> Result<Vec<u8>, Fault> {
        unreachable!("the letter for {to} was read")
    })
    .await
}

async fn receive(world: &World, to: &str, raw: &[u8]) -> Answer {
    receive_with(world, &settings(), to, raw).await
}

async fn run_at(world: &World, settings: &Settings, at: i64) {
    world.now.set(at);
    buwiz_bir_mail::push_due(world, settings).await.expect("the scheduled run");
}

/// A world that keeps this many good letters, all due in a minute.
async fn world_with_kept(count: usize) -> World {
    let world = World::new();
    for _ in 0..count {
        assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Taken);
    }
    assert_eq!(world.due(), vec![NOW + 60; count]);
    world.pushes.borrow_mut().clear();
    world
}

// What is taken

#[tokio::test]
async fn the_birs_letter_goes_to_the_server_at_once_and_is_not_kept() {
    let world = World::with_server([stored()]);
    let raw = good_letter();
    assert_eq!(receive(&world, "123456789@BUWIZ.example", &raw).await, Answer::Taken);
    assert!(world.kept.borrow().is_empty());
    assert_eq!((world.push_count(), world.complaints.get()), (1, 0));

    let body = world.pushed(0);
    assert_eq!(body["envelope_to"], TO);
    assert_eq!(body["received_at"], NOW);
    assert_eq!(STANDARD.decode(body["raw"].as_str().expect("raw")).expect("standard base64"), raw);
    let id = body["delivery_id"].as_str().expect("the letter's number");
    assert!(id.len() >= 32 && !id.contains("123456789"), "{id}");

    let push = world.pushes.borrow()[0].clone();
    let header = |name: &str| {
        push.headers.iter().find(|(key, _)| *key == name).map(|(_, value)| value.as_str()).expect("a push header")
    };
    assert_eq!(push.method, "POST");
    assert_eq!(header("Content-Type"), "application/json");
    assert_eq!(header("Buwiz-Timestamp"), NOW.to_string());
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(SECRET.as_bytes()).expect("a key of any length");
    mac.update(format!("{NOW}.{}", push.body).as_bytes());
    let expected = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(header("Buwiz-Signature"), format!("sha256={expected}"));
}

#[tokio::test]
async fn a_letter_in_the_birs_layout_counts() {
    let world = World::with_server([stored()]);
    let raw = letter_in_the_birs_layout();
    assert_eq!(receive(&world, TO, &raw).await, Answer::Taken);
    assert_eq!(
        *world.lookups.borrow(),
        ["strong._domainkey.bir.gov.ph"],
        "the mail service's signature counts for nothing"
    );
    assert_eq!(STANDARD.decode(world.pushed(0)["raw"].as_str().expect("raw")).expect("base64"), raw);
}

#[tokio::test]
async fn an_ed25519_signature_counts_too() {
    let raw = letter(&headers());
    let key = Ed25519Key::from_pkcs8_der(keys().ed25519.private_key()).expect("a signing key");
    let signature = DkimSigner::from_key(key)
        .domain("bir.gov.ph")
        .selector("ed")
        .headers(SIGNED)
        .sign(&raw)
        .expect("a signature")
        .to_header();
    let world = World::with_server([stored()]);
    assert_eq!(receive(&world, TO, &[signature.as_bytes(), &raw].concat()).await, Answer::Taken);
}

#[tokio::test]
async fn the_date_limits_are_inclusive() {
    for at in [NOW - 7 * DAY, NOW + 3_600] {
        let world = World::with_server([stored()]);
        assert_eq!(receive(&world, TO, &sign(&letter(&with("Date", &date(at))))).await, Answer::Taken, "{at}");
    }
}

// What is turned away

#[tokio::test]
async fn a_letter_in_the_birs_name_that_does_not_count_must_come_again_later() {
    let plain = letter(&headers());
    let bir = "bir.gov.ph";
    let changed = [good_letter().as_slice(), b"One more line.\r\n"].concat();
    let reported =
        [b"Authentication-Results: mx.example; dkim=pass header.d=bir.gov.ph\r\n".as_slice(), &plain].concat();
    let no_to = ["From", "Date", "Content-Type", "Content-Transfer-Encoding"];
    let no_type = ["From", "To", "Date", "Content-Transfer-Encoding"];
    let two = format!("{TO}, ana@mail.example");
    let (unsigned, broken) = ("no signature that could count", "no signature holds");
    let (twice, date_off) = ("a header is missing or there twice", "the date is too old or lies ahead");
    let cases = [
        ("no signature", plain.clone(), unsigned),
        ("only somebody's report of a check", reported, unsigned),
        ("a changed body", changed, broken),
        ("a body length tag", sign_with(&plain, "strong", bir, &SIGNED, true), unsigned),
        ("another domain", sign_as("strong", "evil.example", &SIGNED), unsigned),
        ("a subdomain", sign_as("strong", "mail.bir.gov.ph", &SIGNED), unsigned),
        ("a 1024-bit key", sign_as("weak", bir, &SIGNED), broken),
        ("a key that does not exist", sign_as("gone", bir, &SIGNED), broken),
        ("To not signed", sign_as("strong", bir, &no_to), unsigned),
        ("Content-Type not signed", sign_as("strong", bir, &no_type), unsigned),
        ("another address of the BIR", sign(&letter(&with("From", "noreply@bir.gov.ph"))), "another sender"),
        ("another TIN in To", sign(&letter(&with("To", "987654321@buwiz.example"))), "another address in To"),
        ("two addresses in To", sign(&letter(&with("To", &two))), "another address in To"),
        ("a second From", sign(&letter(&plus("From", "ana@mail.example"))), twice),
        ("a second To", sign(&letter(&plus("To", TO))), twice),
        ("a second Date", sign(&letter(&plus("Date", &date(NOW)))), twice),
        ("a second Content-Type", sign(&letter(&plus("Content-Type", "text/html"))), twice),
        ("too old", sign(&letter(&with("Date", &date(NOW - 7 * DAY - 1)))), date_off),
        ("too new", sign(&letter(&with("Date", &date(NOW + 3_601)))), date_off),
    ];
    for (case, raw, reason) in cases {
        let world = World::with_server([stored()]);
        assert_eq!(receive(&world, TO, &raw).await, Answer::Later, "{case}");
        // It is not let in, and not kept to be tried again from here.
        assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0), "{case}");
        let told = format!("a letter in the BIR's name must come again later: {reason}");
        assert_eq!((world.log.borrow().as_slice(), world.complaints.get()), ([told].as_slice(), 1), "{case}");
    }
}

#[tokio::test]
async fn anybody_elses_mail_is_refused_at_once() {
    let from = |sender: &str| letter(&with("From", sender));
    let theirs = |sender: &str| sign_with(&from(sender), "strong", "mail.example", &SIGNED, false);
    let cases = [
        ("a letter with its own service's signature", theirs("Ana <ana@mail.example>")),
        ("no signature", from("ana@mail.example")),
        ("the BIR only by the name shown", theirs("Bureau of Internal Revenue <bir.gov.ph@mail.example>")),
        ("a domain that begins like the BIR's", theirs("ebirforms-noreply@bir.gov.ph.mail.example")),
        ("a domain that ends like the BIR's", theirs("ebirforms-noreply@not-bir.gov.ph")),
        ("not a letter", b"\0\0\0".to_vec()),
        ("empty", Vec::new()),
    ];
    for (case, raw) in cases {
        let world = World::with_server([stored()]);
        assert_eq!(receive(&world, TO, &raw).await, Answer::Refused, "{case}");
        assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0), "{case}");
        assert_eq!(world.complaints.get(), 0, "{case}: this happens every day");
    }
}

#[tokio::test]
async fn at_a_domain_that_is_not_the_settings_the_birs_letters_must_come_again_later() {
    let mistyped = |domain| Settings::from_values(Some(domain), Some(PUSH_URL), Some(SECRET), None);
    for domain in ["@buwiz.example", "buwiz.example.", "buwiz.exampel", "mail.buwiz.example"] {
        let world = World::with_server([stored()]);
        assert_eq!(receive_with(&world, &mistyped(domain), TO, &good_letter()).await, Answer::Later, "{domain}");
        assert_eq!(world.complaints.get(), 1, "{domain}");
        let theirs = letter(&with("From", "ana@mail.example"));
        assert_eq!(receive_with(&world, &mistyped(domain), TO, &theirs).await, Answer::Refused, "{domain}");
        assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0), "{domain}");
    }
}

#[tokio::test]
async fn an_address_that_is_no_tins_is_refused_before_the_letter_is_read() {
    for to in [
        "support@buwiz.example",
        "12345678@buwiz.example",
        "1234567890@buwiz.example",
        "00000000000000@buwiz.example",
        "123456789+x@buwiz.example",
        "123456789",
        "",
    ] {
        let world = World::with_server([stored()]);
        for from in [BIR, "ana@mail.example"] {
            assert_eq!(unread(&world, to, from, 1).await, Answer::Refused, "{to} {from}");
        }
        assert_eq!(world.push_count(), 0, "{to}");
    }
}

#[tokio::test]
async fn while_the_receiver_is_off_it_takes_nothing() {
    // The tester's address alone sets nothing going.
    for (blank, unset) in [(None, None), (Some(""), Some("")), (Some("  "), None)] {
        let off = Settings::from_values(blank, blank, unset, Some(TESTER));
        let world = World::with_server([stored()]);
        for (to, birs) in [(TO, Answer::Later), (TEST_TIN, Answer::Later), ("support@buwiz.example", Answer::Refused)] {
            assert_eq!(receive_with(&world, &off, to, &good_letter()).await, birs, "{blank:?} {to}");
            assert_eq!(receive_with(&world, &off, to, &testers_letter(to)).await, Answer::Refused, "{blank:?} {to}");
        }
        assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0));
    }
}

#[tokio::test]
async fn the_size_limit_is_exact() {
    let of_size = |size: usize| {
        let bare = sign(&letter(&headers())).len();
        // The filler stands in a header that is not signed.
        let filler = "X-Filler: \r\n".len();
        let raw = [format!("X-Filler: {}\r\n", "a".repeat(size - bare - filler)).as_bytes(), &good_letter()].concat();
        assert_eq!(raw.len(), size);
        raw
    };
    let world = World::with_server([stored(), stored()]);
    assert_eq!(receive(&world, TO, &of_size(MAX_BYTES)).await, Answer::Taken);
    // The size that is announced decides first, the real one last.
    for (from, answer) in [(BIR, Answer::Later), (TESTER, Answer::Refused)] {
        assert_eq!(unread(&world, TO, from, MAX_BYTES + 1).await, answer, "{from}");
        let arrival = Arrival { to: TO, from, size: 10 };
        let big = of_size(MAX_BYTES + 1);
        let real = buwiz_bir_mail::receive(&world, &settings(), arrival, async || Ok::<_, Fault>(big)).await;
        assert_eq!(real, answer, "{from}");
    }
    assert_eq!((world.push_count(), world.kept.borrow().len()), (1, 0));
}

#[tokio::test]
async fn no_key_is_fetched_for_a_letter_that_cannot_count() {
    let world = World::new();
    let injected = sign_as("x&name=evil.example", "bir.gov.ph", &SIGNED);
    let wrong_to = sign(&letter(&with("To", "987654321@buwiz.example")));
    for raw in [injected, wrong_to] {
        assert_eq!(receive(&world, TO, &raw).await, Answer::Later);
    }
    assert!(world.lookups.borrow().is_empty());
}

/// A signature that can count by its tags, over these fields, with no real
/// hash.
fn crafted_signature(fields: &str) -> String {
    format!(
        "DKIM-Signature: v=1; a=rsa-sha256; s=strong; d=bir.gov.ph; c=relaxed/relaxed; \
         h={fields}; bh=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=; b=AAAA\r\n"
    )
}

#[tokio::test]
async fn a_letter_made_to_be_slow_is_turned_away_before_any_lookup() {
    let plain = String::from_utf8(letter(&headers())).expect("a letter of plain text");
    let fields = SIGNED.join(":");
    let one = crafted_signature(&fields);
    let many_fields = |count: usize| format!("{fields}{}", ":a".repeat(count));
    let filler = |count: usize| "a:\r\n".repeat(count);
    // The control: such a signature is looked at, so the limits do the rest.
    for (what, raw, looked_up) in [
        ("one signature", format!("{one}{plain}"), true),
        ("16 signatures", format!("{}{plain}", one.repeat(16)), true),
        ("17 signatures", format!("{}{plain}", one.repeat(17)), false),
        ("300 signed fields", format!("{}{plain}", crafted_signature(&many_fields(300))), false),
        ("60,000 signed fields", format!("{}{plain}", crafted_signature(&many_fields(60_000))), false),
        ("30,000 headers", format!("{one}{}{plain}", filler(30_000)), false),
        (
            "all of it at once",
            format!("{}{}{plain}", crafted_signature(&many_fields(250)).repeat(16), filler(25_000)),
            false,
        ),
    ] {
        assert!(raw.len() <= MAX_BYTES, "{what}: {} bytes", raw.len());
        let world = World::new();
        #[expect(clippy::disallowed_methods, reason = "tests run natively, where this clock works")]
        let started = std::time::Instant::now();
        assert_eq!(receive(&world, TO, raw.as_bytes()).await, Answer::Later, "{what}");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(2), "{what} took {took:?}");
        assert_eq!(!world.lookups.borrow().is_empty(), looked_up, "{what}");
    }
}

// What nobody can decide now

#[tokio::test]
async fn a_letter_that_cannot_be_decided_now_must_come_again_later() {
    let world = World::with_server([stored()]);
    for names in [Names::Fail, Names::Hang] {
        world.names.set(names);
        assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Later);
    }
    world.names.set(Names::Answer);
    world.no_random.set(true);
    assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Later);
    // Whoever sent it: nobody has seen yet what it is.
    let arrival = Arrival { to: TO, from: TESTER, size: 1 };
    let torn = buwiz_bir_mail::receive(&world, &settings(), arrival, async || {
        Err::<Vec<u8>, _>(Fault("connection lost".to_owned()))
    })
    .await;
    assert_eq!(torn, Answer::Later);
    assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0));
    assert_eq!(world.complaints.get(), 4, "each of them is told");
}

#[tokio::test]
async fn a_letter_that_can_be_neither_handed_over_nor_kept_must_come_again_later() {
    for fault in ["put", "mark"] {
        let world = World::new();
        world.broken.set(Some(fault));
        assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Later, "{fault}");
        // When it comes again, the server has it after all: it counts it once.
        world.broken.set(None);
        world.server.replace(vec![stored()]);
        assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Taken, "{fault}");
        // No letter is left behind, and what led to one goes with a later run.
        assert!(world.kept.borrow().keys().all(|key| !key.starts_with("letter/")), "{fault}");
        run_at(&world, &settings(), NOW + DAY).await;
        assert_eq!((world.push_count(), world.kept.borrow().len()), (2, 0), "{fault}");
    }
}

#[tokio::test]
async fn while_letters_cannot_go_to_the_server_they_wait_here() {
    for (url, secret) in [
        (None, Some(SECRET)),
        (Some(""), Some(SECRET)),
        (Some("http://api.buwiz.example/hooks/bir-confirmations"), Some(SECRET)),
        (Some(PUSH_URL), None),
        (Some(PUSH_URL), Some("")),
        (Some(PUSH_URL), Some("too short")),
        (None, None),
    ] {
        let case = format!("{url:?} {secret:?}");
        let broken = Settings::from_values(Some("buwiz.example"), url, secret, Some(TESTER));
        let world = World::new();
        let raw = good_letter();
        assert_eq!(receive_with(&world, &broken, TO, &raw).await, Answer::Taken, "{case}");
        // The rules are the same as ever: nothing else is taken.
        for (to, other, answer) in [
            (TO, letter(&headers()), Answer::Later),
            ("987654321@buwiz.example", good_letter(), Answer::Later),
            (TO, testers_letter(TO), Answer::Refused),
            ("123456789@mail.example", good_letter(), Answer::Refused),
            ("support@buwiz.example", good_letter(), Answer::Refused),
        ] {
            assert_eq!(receive_with(&world, &broken, to, &other).await, answer, "{case}: {to}");
        }

        run_at(&world, &broken, NOW + 60).await;
        assert!(world.logged("BIR_MAIL_PUSH_URL") || world.logged("TIN_PUSH_SECRET"), "{case}: the log names it");
        assert!(!world.logged("too short"), "{case}: and not its value");
        assert_eq!(world.push_count(), 0, "{case}");
        assert_eq!(world.waiting(), [(TO.to_owned(), raw)], "{case}");

        // Put right ten days later: the letter goes out, with the time it came.
        world.server.replace(vec![stored()]);
        run_at(&world, &settings(), NOW + 10 * DAY).await;
        assert_eq!((world.push_count(), world.kept.borrow().len()), (1, 0), "{case}");
        assert_eq!(world.pushed(0)["received_at"], NOW, "{case}");
    }
}

#[tokio::test]
async fn without_the_domain_every_nine_digit_address_waits() {
    for (url, secret) in [(Some(PUSH_URL), Some(SECRET)), (Some(PUSH_URL), None), (None, Some(SECRET))] {
        let world = World::new();
        let broken = Settings::from_values(Some(" "), url, secret, None);
        for to in [TO, "123456789@mail.example"] {
            assert_eq!(receive_with(&world, &broken, to, &good_letter()).await, Answer::Later, "{to}");
        }
        assert_eq!(receive_with(&world, &broken, "support@buwiz.example", &good_letter()).await, Answer::Refused);
        run_at(&world, &broken, NOW).await;
        assert!(world.logged("BIR_MAIL_DOMAIN"), "the log names what is missing");
    }
}

// What the server says

#[tokio::test]
async fn a_letter_the_server_does_not_want_goes_nowhere_else() {
    for (status, code) in [
        (404, "no_address"),
        (404, "no_owner"),
        (413, "file_too_big"),
        (422, "not_confirmation"),
        (422, "file_tin_mismatch"),
        (422, "delivery_conflict"),
    ] {
        let world = World::with_server([says(status, code)]);
        // The same answer as for a TIN with a mail box.
        assert_eq!(receive(&world, TO, &good_letter()).await, Answer::Taken, "{code}");
        assert!(world.kept.borrow().is_empty(), "{code}");
        assert!(world.logged(code), "{code}");
        // A TIN without a mail box is no fault of anybody's.
        assert_eq!(world.complaints.get(), u32::from(status != 404), "{code}");
    }
}

#[tokio::test]
async fn an_answer_that_decides_nothing_costs_no_letter() {
    for server in [
        Server::Refuses,
        Server::Hangs,
        says(503, "try_later"),
        says(503, "not_ready"),
        says(401, "bad_signature"),
        says(404, "not_found"),
        // The server doubts what was checked here: one of the two is wrong,
        // and the letter waits until that is put right.
        says(422, "not_bir"),
        says(422, "something_new"),
        Server::Answers(200, "<html>welcome</html>".to_owned()),
        Server::Answers(302, String::new()),
        Server::Answers(413, "too large".to_owned()),
        Server::Answers(500, String::new()),
    ] {
        let world = World::with_server([server]);
        let raw = good_letter();
        assert_eq!(receive(&world, TO, &raw).await, Answer::Taken);
        assert_eq!(world.waiting(), [(TO.to_owned(), raw)]);
        assert_eq!(world.due(), [NOW + 60]);
    }
}

#[tokio::test]
async fn a_kept_letter_goes_out_when_the_server_is_back() {
    let world = World::with_server([Server::Refuses, says(503, "try_later"), stored()]);
    let raw = good_letter();
    assert_eq!(receive(&world, TO, &raw).await, Answer::Taken);
    run_at(&world, &settings(), NOW + 59).await;
    assert_eq!(world.push_count(), 1, "it is not due yet");
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!((world.push_count(), world.due()), (2, vec![NOW + 300]));
    assert_eq!(world.waiting(), [(TO.to_owned(), raw.clone())]);
    run_at(&world, &settings(), NOW + 310).await;
    assert_eq!((world.push_count(), world.kept.borrow().len()), (3, 0));

    // It is the same letter each time, with the time it came in, signed anew.
    let first = world.pushed(0);
    assert_eq!(STANDARD.decode(first["raw"].as_str().expect("raw")).expect("base64"), raw);
    for number in [1, 2] {
        assert_eq!(world.pushed(number), first);
    }
    let times = world.pushes.borrow().iter().map(|push| push.headers[1].1.clone()).collect::<Vec<_>>();
    assert_eq!(times, [NOW, NOW + 60, NOW + 310].map(|at| at.to_string()));
}

#[tokio::test]
async fn a_kept_letter_that_the_server_refuses_is_deleted() {
    let world = world_with_kept(1).await;
    world.server.replace(vec![says(404, "no_address")]);
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!((world.push_count(), world.kept.borrow().len()), (1, 0));
}

#[tokio::test]
async fn a_lasting_fault_ends_after_28_days() {
    let world = world_with_kept(1).await;
    let mut last = NOW;
    while let Some(due) = world.due().first().copied() {
        assert!(due > last && due <= NOW + 28 * DAY);
        assert!(!world.logged("is deleted"));
        world.server.replace(vec![says(401, "bad_signature")]);
        run_at(&world, &settings(), due).await;
        last = due;
    }
    assert_eq!((last, world.push_count()), (NOW + 28 * DAY, 35));
    assert!(world.logged("is deleted: the server did not take it in 28 days"));
}

#[tokio::test]
async fn while_the_receiver_is_off_nothing_goes_out_and_nothing_outlives_its_days() {
    let world = world_with_kept(2).await;
    let off = Settings::from_values(None, None, None, None);
    run_at(&world, &off, NOW + 28 * DAY - 1).await;
    assert_eq!((world.push_count(), world.waiting().len()), (0, 2));
    run_at(&world, &off, NOW + 28 * DAY).await;
    assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0));
}

// The scheduled run

#[tokio::test]
async fn one_letters_fault_does_not_hold_back_the_others() {
    let world = world_with_kept(2).await;
    // The first key of the store, and not one of ours.
    let stray = "0 notes.txt".to_owned();
    world.kept.borrow_mut().insert(stray.clone(), (String::new(), Vec::new()));
    world.server.replace(vec![says(503, "try_later"), stored()]);
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!(world.push_count(), 2);
    assert!(world.logged("is not a letter") && world.kept.borrow_mut().remove(&stray).is_some());
    assert_eq!((world.waiting().len(), world.due()), (1, vec![NOW + 300]));
}

#[tokio::test]
async fn a_run_ends_when_the_server_does_not_answer() {
    let world = world_with_kept(5).await;
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!(world.push_count(), 3);
    assert_eq!(world.due(), [NOW + 60, NOW + 60, NOW + 300, NOW + 300, NOW + 300]);
    // An answer in between, whatever it says, shows that the server is there.
    world.pushes.borrow_mut().clear();
    world.server.replace(vec![Server::Refuses, Server::Hangs, says(503, "try_later"), stored()]);
    run_at(&world, &settings(), NOW + 300).await;
    assert_eq!((world.push_count(), world.waiting().len()), (5, 4));
}

#[tokio::test]
async fn a_fault_of_the_store_loses_no_letter() {
    // The old entry cannot be deleted: two lead to the letter, and it goes
    // out once.
    let world = world_with_kept(1).await;
    world.broken.set(Some("delete"));
    world.server.replace(vec![says(503, "try_later")]);
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!(world.due(), [NOW + 60, NOW + 300]);
    world.broken.set(None);
    world.server.replace(vec![stored()]);
    for at in [NOW + 300, NOW + 900] {
        run_at(&world, &settings(), at).await;
    }
    assert_eq!((world.push_count(), world.kept.borrow().len()), (2, 0));

    // A letter that the server has cannot be deleted: it goes out again, and
    // the server knows it by its number.
    let world = world_with_kept(1).await;
    world.broken.set(Some("delete"));
    world.server.replace(vec![stored(), stored()]);
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!(world.waiting().len(), 1);
    world.broken.set(None);
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!((world.push_count(), world.kept.borrow().len()), (2, 0));
    assert_eq!(world.pushed(0)["delivery_id"], world.pushed(1)["delivery_id"]);

    // The new entry cannot be written: the old one stays.
    let world = world_with_kept(1).await;
    world.broken.set(Some("mark"));
    run_at(&world, &settings(), NOW + 60).await;
    assert_eq!((world.waiting().len(), world.due()), (1, vec![NOW + 60]));

    // A letter that cannot be read stays too.
    world.broken.set(Some("get"));
    world.pushes.borrow_mut().clear();
    run_at(&world, &settings(), NOW + 120).await;
    assert_eq!((world.push_count(), world.due()), (0, vec![NOW + 60]));

    // An entry without its letter waits a while, for the letter is written
    // after it. Then it is cleared away.
    world.broken.set(None);
    world.kept.borrow_mut().retain(|key, _| !key.starts_with("letter/"));
    run_at(&world, &settings(), NOW + 60 + 599).await;
    assert_eq!(world.due(), [NOW + 60]);
    run_at(&world, &settings(), NOW + 60 + 600).await;
    assert_eq!((world.push_count(), world.kept.borrow().len()), (0, 0));

    // The whole store is down: the run says so.
    world.broken.set(Some("keys"));
    assert!(buwiz_bir_mail::push_due(&world, &settings()).await.is_err());
}

// The test TINs

#[tokio::test]
async fn a_test_tin_takes_the_testers_letters_and_nobody_elses() {
    let open = settings_with_tester(" Ana.Tester@Mail.example ");
    let world = World::with_server([stored(), stored()]);
    for to in [TEST_TIN, "111111114@buwiz.example"] {
        assert_eq!(receive_with(&world, &open, to, &testers_letter(to)).await, Answer::Taken, "{to}");
    }
    assert_eq!(world.push_count(), 2);
    assert_eq!(world.pushed(0)["envelope_to"], TEST_TIN);

    let mut birs = with("To", TEST_TIN);
    let unsigned = letter(&with("From", TESTER));
    birs[0].1 = BIR.to_owned();
    let mut someone = with("From", "ben@mail.example");
    someone[1].1 = TEST_TIN.to_owned();
    let someone = sign_with(&letter(&someone), "strong", "mail.example", &SIGNED, false);
    for (case, to, raw, answer) in [
        ("the BIR never writes to a test TIN", TEST_TIN, sign(&letter(&birs)), Answer::Later),
        ("the tester has no way to another TIN", TO, testers_letter(TO), Answer::Refused),
        ("not signed", TEST_TIN, unsigned, Answer::Refused),
        ("somebody else at the tester's mail service", TEST_TIN, someone, Answer::Refused),
        ("one test TIN's letter for the other", "111111114@buwiz.example", testers_letter(TEST_TIN), Answer::Refused),
    ] {
        assert_eq!(receive_with(&world, &open, to, &raw).await, answer, "{case}");
    }
    assert_eq!((world.push_count(), world.kept.borrow().len()), (2, 0));
}

#[tokio::test]
async fn without_a_tester_a_test_tin_takes_nothing() {
    let birs = sign(&letter(&with("To", TEST_TIN)));
    for shut in [settings(), settings_with_tester("  "), settings_with_tester("ana@mail.example, ben@mail.example")] {
        let world = World::with_server([stored()]);
        for (raw, answer) in [(&testers_letter(TEST_TIN), Answer::Refused), (&birs, Answer::Later)] {
            assert_eq!(receive_with(&world, &shut, TEST_TIN, raw).await, answer);
        }
        // Everybody else's mail goes on as before.
        assert_eq!(receive_with(&world, &shut, TO, &good_letter()).await, Answer::Taken);
        assert_eq!(world.push_count(), 1);
    }
    let world = World::new();
    run_at(&world, &settings_with_tester("ana@mail.example, ben@mail.example"), NOW).await;
    assert!(world.logged("TIN_TEST_SENDER") && !world.logged("ana@"), "an address that cannot be used is told");
}

// The log

#[tokio::test]
async fn the_log_names_no_address_and_nothing_of_a_letter() {
    let open = settings_with_tester(TESTER);
    let echo = Server::Answers(422, json!({"error": {"code": TO, "message": SUBJECT}}).to_string());
    let world = World::with_server([stored(), says(404, "no_address"), echo, Server::Refuses]);
    for _ in 0..4 {
        receive_with(&world, &open, TO, &good_letter()).await;
    }
    for (to, raw) in [
        (TEST_TIN, testers_letter(TEST_TIN)),
        (TEST_TIN, good_letter()),
        (TO, testers_letter(TO)),
        (TO, letter(&headers())),
        ("support@buwiz.example", good_letter()),
    ] {
        receive_with(&world, &open, to, &raw).await;
    }
    run_at(&world, &open, NOW + 60).await;
    run_at(&world, &Settings::from_values(None, None, None, None), NOW + 31 * DAY).await;
    let log = world.log.borrow();
    assert!(log.len() > 10, "{log:?}");
    for line in log.iter() {
        for private in ["123456789", "000000000", "@", "ana", "support", "bir.gov.ph", SUBJECT, "1601C", SECRET] {
            assert!(!line.contains(private), "{private} is in: {line}");
        }
    }
}
