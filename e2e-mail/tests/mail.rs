//! Mail as the app reads it (relay-protocol.md §12, §14): the real client of
//! Buwiz Forms against this server, over HTTP. The app is on people's
//! devices before the server has Mail, so whatever the two do not agree on
//! has to show here.
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in.

#[path = "../../tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use axum::http::StatusCode;
use base64::Engine as _;
use bir_submit::secrets::MemoryStore;
use bir_submit::{
    AccountTin, BirConfirmation, ClientError, MailAccess, MailBoxes, SubmitConfig, Submitter, TinCopy, TokenSource,
};
use mail_auth::crypto::{RsaKey, Sha256};
use mail_auth::dkim::generate::DkimKeyPair;
use mail_auth::dkim::{Canonicalization, DkimSigner};
use mail_auth::headers::HeaderWriter;
use rustls_pki_types::PrivateKeyDer;
use serde_json::Value;
use sqlx::PgPool;
use time::format_description::well_known::Rfc2822;
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::bir_mail::KeyAnswer;
use buwiz_cloud::filing::{confirmations, test_letters};
use common::*;

const ROOT: &str = "000123453";
const TEST_ROOT: &str = "000000000";
const LETTER: &[u8] = b"From: ebirforms-noreply@bir.gov.ph\r\nSubject: Tax Return Receipt Confirmation\r\n\r\n\
                        This confirms receipt of your submission.\r\n";

/// This server, listening on this machine.
struct Server {
    site: Site,
    url: String,
}

/// An account, its website session and the app signed in to it.
struct Person {
    id: Uuid,
    cookie: String,
    token: String,
    app: Submitter,
}

/// The app's one sign-in, as the client asks its host for it.
struct SignedIn {
    account: Uuid,
    token: String,
}

impl TokenSource for SignedIn {
    fn access_token(
        &self,
        _force_refresh: bool,
    ) -> Pin<Box<dyn Future<Output = Result<String, ClientError>> + Send + '_>> {
        Box::pin(async { Ok(self.token.clone()) })
    }

    fn login(&self) -> Option<String> {
        Some(self.account.to_string())
    }

    fn session_ended(&self) {}
}

impl Server {
    async fn start(db: &PgPool, setting: TinMail) -> Self {
        Self::listening(Site::with_config(db.clone(), move |config| config.tin_mail = setting)).await
    }

    /// This server as the receiver finds it: with the shared secret, the
    /// tester's address and the made-up key of the letters.
    async fn with_receiver(db: &PgPool, setting: TinMail) -> Self {
        let keys = SIGNERS.map(|domain| {
            (format!("{SELECTOR}._domainkey.{domain}."), KeyAnswer::Found(vec![key_record().into_bytes()]))
        });
        let site = Site::with_bir_mail_config(db.clone(), HashMap::from(keys), move |config| {
            config.tin_mail = setting;
            config.tin_test_sender = Some(TESTER.into());
        });
        Self::listening(site).await
    }

    async fn listening(site: Site) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = site.router.clone();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { site, url }
    }

    async fn person(&self, email: &str) -> Person {
        let (id, cookie) = self.site.person(email).await;
        self.signed_in(id, cookie).await
    }

    /// The app of an account that is there already.
    async fn signed_in(&self, id: Uuid, cookie: String) -> Person {
        let token = app_token(&self.site.db, id).await;
        let config = SubmitConfig::new(&self.url).expect("http to this machine");
        let tokens = Arc::new(SignedIn { account: id, token: token.clone() });
        let app = Submitter::new(config, Box::new(MemoryStore::default()), tokens);
        Person { id, cookie, token, app }
    }

    /// The owner's switch "Can read mail", on the website.
    async fn can_read_mail(&self, owner: &Person, owner_row: Uuid, grant: Uuid, read: &str) {
        let path = format!("/tins/claims/{owner_row}/grants/{grant}/mail");
        let response = self.site.post(&path, &owner.cookie, &format!("read={read}")).await;
        assert_eq!(location(&response), format!("/tins?notice=share_mail_{read}"));
    }
}

impl Person {
    async fn mail(&self) -> MailBoxes {
        self.app.mail_boxes().await.unwrap().expect("Mail is on")
    }

    /// Every letter, page after page, of all rows or of the row `profile_id`.
    /// Also how many each page held.
    async fn letters(&self, profile_id: Option<Uuid>) -> (Vec<BirConfirmation>, Vec<usize>) {
        let profile_id = profile_id.map(|id| id.to_string());
        let (mut letters, mut pages, mut cursor) = (Vec::new(), Vec::new(), None::<String>);
        loop {
            let page = self.app.bir_confirmations(cursor.as_deref(), profile_id.as_deref()).await.unwrap();
            assert_eq!(page.skipped, 0, "a letter the app cannot read");
            pages.push(page.confirmations.len());
            letters.extend(page.confirmations);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return (letters, pages);
            }
        }
    }

    /// The one TIN of the account, as the app lists it.
    async fn only_tin(&self) -> AccountTin {
        let tins = self.app.refresh_account_tins().await.unwrap();
        let [tin] = tins.rows.as_slice() else { panic!("{} TINs", tins.rows.len()) };
        tin.clone()
    }
}

/// An approved row of the account: branch `code` of [`ROOT`].
async fn add_branch(db: &PgPool, account: Uuid, code: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at,
             verified_by)
         VALUES ($1, 'business', $2, $3, 'Santos Bakery', 'approved', now() - interval '1 day', 'staff')
         RETURNING id",
    )
    .bind(account)
    .bind(ROOT)
    .bind(code)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Shares `owner_row` with `reader`: the reader's own row, and the grant.
async fn share(db: &PgPool, owner_row: Uuid, reader: Uuid) -> (Uuid, Uuid) {
    let reader_row: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status)
         SELECT $2, kind, tin_root, branch_code, registered_name, 'unverified' FROM tin_claims WHERE id = $1
         RETURNING id",
    )
    .bind(owner_row)
    .bind(reader)
    .fetch_one(db)
    .await
    .unwrap();
    let grant = sqlx::query_scalar(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'view') RETURNING id",
    )
    .bind(owner_row)
    .bind(reader_row)
    .fetch_one(db)
    .await
    .unwrap();
    (reader_row, grant)
}

/// A letter of the BIR's at the row `claim`, stored `minutes` ago.
async fn letter(db: &PgPool, claim: Uuid, minutes: i32) -> Uuid {
    let id = Uuid::new_v4();
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim), LETTER).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, created_at)
         SELECT $1, c.id, $3, $4, $5, $6, c.tin_root || c.branch_code || '-1601Cv2018-112026.xml', '1601Cv2018',
                '112026', at, at, 'bir.gov.ph', $7, at
         FROM tin_claims c, (SELECT now() - make_interval(mins => $8)) AS stored (at) WHERE c.id = $2",
    )
    .bind(id)
    .bind(claim)
    .bind(format!("d-{}", id.simple()))
    .bind(id.into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(LETTER.len() as i32)
    .bind(minutes)
    .execute(db)
    .await
    .unwrap();
    id
}

fn ids(letters: &[BirConfirmation]) -> Vec<String> {
    letters.iter().map(|letter| letter.id.clone()).collect()
}

/// How the app hears that something is not there for it.
fn not_found<T>(answer: Result<T, ClientError>) -> bool {
    matches!(answer, Err(ClientError::Server { status: 404, .. }))
}

#[sqlx::test(migrations = "../migrations")]
async fn while_mail_is_off_the_app_has_none(db: PgPool) {
    let server = Server::start(&db, TinMail::Off).await;
    let ana = server.person("ana@example.test").await;
    let row = add_branch(&db, ana.id, "00000").await;
    let id = letter(&db, row, 1).await;
    assert_eq!(ana.app.mail_boxes().await.unwrap(), None);
    // An answer, and not a page that is missing.
    assert_eq!(app_get(&server.site, &ana.token, "/api/mail/boxes").await.status(), StatusCode::OK);
    assert_eq!(ana.letters(None).await, (Vec::new(), vec![0]));
    assert!(not_found(ana.app.bir_confirmation(&id.to_string()).await));
    assert!(not_found(ana.app.bir_confirmation_raw(&id.to_string()).await));
    // A mark the app still had to send ends here, and is no failure.
    ana.app.mark_mail_read(&[id.to_string()]).await.unwrap();
    let tin = ana.only_tin().await;
    assert_eq!((tin.confirmation_email, tin.copy), (None, None));
}

#[sqlx::test(migrations = "../migrations")]
async fn a_box_with_an_own_and_a_lent_branch_until_the_permission_is_taken_back(db: PgPool) {
    let server = Server::start(&db, TinMail::On).await;
    let (ana, bea) = (server.person("ana@example.test").await, server.person("bea@example.test").await);
    let head_office = add_branch(&db, ana.id, "00000").await;
    let beas_row = add_branch(&db, bea.id, "00003").await;
    let (cebu, grant) = share(&db, beas_row, ana.id).await;

    // One letter from before Bea lends the mail, 60 of Ana's own, one after.
    let before = letter(&db, beas_row, 90).await;
    let mut all = vec![before.to_string()];
    for minutes in (1..=60).rev() {
        all.push(letter(&db, head_office, minutes).await.to_string());
    }
    server.can_read_mail(&bea, beas_row, grant, "on").await;
    let after = letter(&db, beas_row, 0).await;
    all.push(after.to_string());
    all.reverse();

    // The box. The letter from before is there to read, and not new.
    let mail = ana.mail().await;
    let [santos] = mail.boxes.as_slice() else { panic!("{mail:?}") };
    assert_eq!((santos.tin.as_str(), santos.name.as_str()), ("000-123-453", "Santos Bakery"));
    assert_eq!((santos.address.as_str(), santos.test), ("000123453@buwiz.com", false));
    let branches: Vec<_> = santos
        .branches
        .iter()
        .map(|branch| (branch.profile_id.as_str(), branch.code.as_str(), branch.label.as_str(), branch.access))
        .collect();
    let (own_id, lent_id) = (head_office.to_string(), cebu.to_string());
    let own_branch = (own_id.as_str(), "00000", "Head office", MailAccess::Own);
    assert_eq!(branches, [own_branch, (lent_id.as_str(), "00003", "Branch 00003", MailAccess::Lent)]);
    assert_eq!(mail.unread.as_deref(), Some(&all[..61]));

    // The letters: all of them over two pages, then of one row.
    let (letters, pages) = ana.letters(None).await;
    assert_eq!((ids(&letters), pages), (all.clone(), vec![50, 12]));
    assert_eq!(mail.newest_stored_at, Some(letters[0].stored_at));
    for (number, letter) in letters.iter().enumerate() {
        let (row, tin, access) = match number {
            0 | 61 => (&lent_id, "000-123-453-00003", MailAccess::Lent),
            _ => (&own_id, "000-123-453-00000", MailAccess::Own),
        };
        assert_eq!((&letter.profile_id, letter.tin.as_str(), letter.access), (row, tin, access), "{number}");
        assert_eq!((letter.is_new, letter.test, letter.sent_through_share), (number < 61, false, false), "{number}");
        assert_eq!((letter.form_type.as_deref(), letter.period.as_deref()), (Some("1601Cv2018"), Some("112026")));
        assert_eq!(letter.size_bytes, LETTER.len() as u64);
        assert!(letter.file_name.is_some() && letter.bir_received_at.is_some(), "{letter:?}");
    }
    let (own, pages) = ana.letters(Some(head_office)).await;
    assert_eq!((ids(&own), pages), (all[1..61].to_vec(), vec![50, 10]));
    assert_eq!(ids(&ana.letters(Some(cebu)).await.0), [all[0].clone(), all[61].clone()]);

    // One letter, and its original byte for byte.
    assert_eq!(ana.app.bir_confirmation(&all[0]).await.unwrap(), letters[0]);
    assert_eq!(ana.app.bir_confirmation_raw(&all[0]).await.unwrap(), LETTER);

    // Read marks: Ana's own, one letter she has not among them.
    ana.app.mark_mail_read(&[all[0].clone(), all[1].clone(), Uuid::new_v4().to_string()]).await.unwrap();
    assert_eq!(ana.mail().await.unread.as_deref(), Some(&all[2..61]));
    assert!(!ana.app.bir_confirmation(&all[0]).await.unwrap().is_new);
    assert!(bea.app.bir_confirmation(&all[0]).await.unwrap().is_new);

    // Bea takes the permission back.
    server.can_read_mail(&bea, beas_row, grant, "off").await;
    let mail = ana.mail().await;
    let branches: Vec<_> = mail.boxes[0].branches.iter().map(|branch| branch.profile_id.as_str()).collect();
    assert_eq!((mail.boxes.len(), branches), (1, vec![own_id.as_str()]));
    assert_eq!(mail.unread.as_deref(), Some(&all[2..61]));
    assert_eq!(ids(&ana.letters(None).await.0), all[1..61]);
    assert_eq!(ana.letters(Some(cebu)).await, (Vec::new(), vec![0]));
    for id in [&all[0], &all[61]] {
        assert!(not_found(ana.app.bir_confirmation(id).await));
        assert!(not_found(ana.app.bir_confirmation_raw(id).await));
    }
}

#[sqlx::test(migrations = "../migrations")]
async fn the_address_comes_to_an_app_that_has_mail(db: PgPool) {
    let server = Server::start(&db, TinMail::On).await;
    let ana = server.person("ana@example.test").await;
    add_branch(&db, ana.id, "00000").await;
    let tin = ana.only_tin().await;
    assert_eq!((tin.confirmation_email.as_deref(), tin.copy), (Some("000123453@buwiz.com"), Some(TinCopy::Off)));
    // The same list, asked for by an app from before Mail and by others.
    for agent in [Some("buwiz-forms/1.0.2 (linux)"), Some("curl/8.17.0"), None] {
        let response = app_get_as(&server.site, &ana.token, "/api/tax-profiles?include=all,details", agent).await;
        assert_eq!(response.status(), StatusCode::OK);
        let list = text(response).await;
        assert!(list.contains("000-123-453") && !list.contains("@buwiz.com"), "{agent:?}: {list}");
    }
}

#[sqlx::test(migrations = "../migrations")]
async fn a_practice_account_reads_its_test_letters_and_nobody_else_has_mail_yet(db: PgPool) {
    let server = Server::start(&db, TinMail::Test).await;
    let (ana, pia) = (server.person("ana@example.test").await, server.person("pia@example.test").await);
    add_branch(&db, ana.id, "00000").await;
    make_practice(&db, pia.id).await;
    let row = add_test_tin(&db, pia.id, TEST_ROOT, "00000").await;
    test_letters::upkeep(&db, &server.site.state.config, OffsetDateTime::now_utc()).await.unwrap();

    assert_eq!(ana.app.mail_boxes().await.unwrap(), None);
    let mail = pia.mail().await;
    let [test_box] = mail.boxes.as_slice() else { panic!("{mail:?}") };
    assert_eq!((test_box.address.as_str(), test_box.test), ("000000000@buwiz.com", true));
    let (letters, _) = pia.letters(None).await;
    assert_eq!((letters.len(), mail.unread), (3, Some(ids(&letters))));
    for letter in &letters {
        assert_eq!((letter.test, letter.is_new, letter.ticket.as_deref()), (true, true, None));
        assert_eq!(letter.profile_id, row.to_string());
        let original = String::from_utf8(pia.app.bir_confirmation_raw(&letter.id).await.unwrap()).unwrap();
        assert!(original.contains("\r\nSubject: Test letter: "), "{original}");
    }
    assert_eq!(pia.only_tin().await.confirmation_email, None);
}

// One letter, the whole way: the built receiver (bir-mail/) takes it in
// Cloudflare's own simulator, its push goes over HTTP to this server, the app's
// client reads it and the website shows it. bir-mail/tests/worker/door.mjs
// runs the receiver; it needs `worker-build --release` in bir-mail/ and
// `npm ci` in bir-mail/tests/worker/.

const BIR: &str = "ebirforms-noreply@bir.gov.ph";
const TESTER: &str = "tess.santos@example.test";
const TO: &str = "000123453@buwiz.com";
const FILE: &str = "00012345300000-1601Cv2018-102026.xml";
const SELECTOR: &str = "made-up";
/// Whose name service holds the key of these letters.
const SIGNERS: [&str; 2] = ["bir.gov.ph", "example.test"];

/// The key of every letter here, made for the run.
fn key() -> &'static DkimKeyPair {
    static KEY: OnceLock<DkimKeyPair> = OnceLock::new();
    KEY.get_or_init(|| DkimKeyPair::generate_rsa(2048).unwrap())
}

fn key_record() -> String {
    format!("v=DKIM1; k=rsa; p={}", key().encoded_public_key())
}

/// The receiver in Cloudflare's simulator, whose pushes go to a [`Server`]. It
/// ends when this is dropped, for its input ends then.
struct Door {
    url: String,
    web: reqwest::Client,
    _process: Child,
}

impl Door {
    async fn open(server: &Server) -> Self {
        let mut process = Command::new("node")
            .arg("../bir-mail/tests/worker/door.mjs")
            .env("DOOR_SERVER", &server.url)
            .env("DOOR_KEY", key_record())
            .env("DOOR_SECRET", PUSH_SECRET)
            .env("DOOR_TESTER", TESTER)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("node");
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let port = lines.next_line().await.unwrap().expect("the door's port");
        Self { url: format!("http://127.0.0.1:{port}"), web: reqwest::Client::new(), _process: process }
    }

    async fn ask(&self, command: &str, query: &[(&str, &str)], body: Vec<u8>) -> Value {
        let request = self.web.post(format!("{}{command}", self.url)).query(query).body(body);
        let answer = request.send().await.unwrap();
        let status = answer.status();
        let said = answer.text().await.unwrap();
        assert!(status.is_success(), "{command}: {said}");
        serde_json::from_str(&said).unwrap()
    }

    /// Hands over a letter as Cloudflare does: what its sender is told.
    async fn hand(&self, from: &str, to: &str, raw: &[u8]) -> Value {
        self.ask("/letter", &[("from", from), ("to", to)], raw.to_vec()).await
    }

    /// How many letters wait at the receiver.
    async fn kept(&self) -> Value {
        self.ask("/kept", &[], Vec::new()).await
    }
}

/// When the BIR got the return of [`birs_letter`].
fn receipt() -> OffsetDateTime {
    let day = Date::from_calendar_date(2026, Month::November, 3).unwrap();
    day.with_time(Time::from_hms(10, 43, 0).unwrap()).assume_offset(UtcOffset::from_hms(8, 0, 0).unwrap())
}

fn seal(raw: &str, domain: &str, signed: &[&str]) -> String {
    let private = PrivateKeyDer::Pkcs1(key().private_key().to_vec().into());
    DkimSigner::from_key(RsaKey::<Sha256>::from_key_der(private).unwrap())
        .domain(domain)
        .selector(SELECTOR)
        .headers(signed.iter().copied())
        .body_canonicalization(Canonicalization::Simple)
        .sign(raw.as_bytes())
        .unwrap()
        .to_header()
}

/// A letter laid out as the BIR's mail service sends them: one part in HTML,
/// and beside the BIR's signature the mail service's own.
fn birs_letter() -> Vec<u8> {
    let headers = [
        ("MIME-Version", "1.0".to_owned()),
        ("From", BIR.to_owned()),
        ("To", TO.to_owned()),
        ("Date", OffsetDateTime::now_utc().format(&Rfc2822).unwrap()),
        ("Subject", "Tax Return Receipt Confirmation".to_owned()),
        ("Content-Type", "text/html; charset=us-ascii".to_owned()),
        ("Content-Transfer-Encoding", "quoted-printable".to_owned()),
        ("Message-ID", format!("<{}@mail.example>", Uuid::new_v4().simple())),
    ];
    let signed = headers.each_ref().map(|(name, _)| *name);
    let head: String = headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    let body = "<b>This confirms receipt of your submission with the following details subj=\r\n\
        ect to validation by BIR:</b><br><br>File name:\t00012345300000-1601Cv2018-=\r\n\
        102026.xml<br>Date received by BIR:\t03 November 2026<br>Time received by B=\r\n\
        IR:\t10:43 AM<br><br><strong>This is a system-generated email. Please do no=\r\n\
        t reply.</strong>\r\n";
    let raw = format!("{head}\r\n{body}");
    [seal(&raw, "bir.gov.ph", &signed), seal(&raw, "mail.example", &signed), raw].concat().into_bytes()
}

/// A mail that `from` typed to the test TIN's address.
fn typed_mail(from: &str) -> Vec<u8> {
    let date = OffsetDateTime::now_utc().format(&Rfc2822).unwrap();
    let id = Uuid::new_v4().simple();
    let raw = format!(
        "From: Tess Santos <{from}>\r\nTo: {TEST_ROOT}@buwiz.com\r\nDate: {date}\r\nSubject: Hello box\r\n\
         Message-ID: <{id}@example.test>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
         Does this letter arrive?\r\n"
    );
    [seal(&raw, "example.test", &["From", "To", "Date", "Subject"]), raw].concat().into_bytes()
}

/// The return of [`birs_letter`], sent by `person` in the minute that the BIR
/// got it: its ticket.
async fn sent_return(db: &PgPool, person: Uuid, row: Uuid) -> Uuid {
    let device = TestDevice::new(db, person).await.device_id;
    let ticket = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO submissions (id, account_id, claim_id, form_type, period, filename, xml_sha256, status,
             sending_since, sent_at, ticket_jti, device_id)
         VALUES ($1, $2, $3, '1601Cv2018', '102026', 'f#you@example.com#.xml', decode('aa', 'hex'), 'sent',
             $4::timestamptz - interval '1 minute', $4::timestamptz + interval '1 minute', $1, $5)",
    )
    .bind(ticket)
    .bind(person)
    .bind(row)
    .bind(receipt())
    .bind(device)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tickets (jti, account_id, device_id, claim_id, form_type, period, payload_sha256, email,
             idempotency_key, jws, expires_at, submission_id, used_at)
         VALUES ($1, $2, $3, $4, '1601Cv2018', '102026', decode('aa', 'hex'), 'you@example.com', $5, 'h.c.s',
             now() + interval '5 minutes', $1, now())",
    )
    .bind(ticket)
    .bind(person)
    .bind(device)
    .bind(row)
    .bind(format!("k-{ticket}"))
    .execute(db)
    .await
    .unwrap();
    ticket
}

#[sqlx::test(migrations = "../migrations")]
async fn a_letter_goes_the_whole_way_from_the_receiver_to_the_app_and_the_website(db: PgPool) {
    let server = Server::with_receiver(&db, TinMail::On).await;
    let (ana, bea) = (server.person("ana@example.test").await, server.person("bea@example.test").await);
    let row = add_branch(&db, ana.id, "00000").await;
    let ticket = sent_return(&db, ana.id, row).await;
    // The address that the app puts on a return is the one the letter goes to.
    assert_eq!(ana.only_tin().await.confirmation_email.as_deref(), Some(TO));
    assert_eq!(ana.mail().await.unread, Some(Vec::new()));

    let door = Door::open(&server).await;
    let raw = birs_letter();
    assert_eq!(door.hand(BIR, TO, &raw).await, "taken");
    // The server has it: nothing had to wait at the receiver.
    assert_eq!(door.kept().await, 0);

    // The app.
    let (letters, _) = ana.letters(None).await;
    let [letter] = letters.as_slice() else { panic!("{letters:?}") };
    assert_eq!((letter.tin.as_str(), letter.file_name.as_deref()), ("000-123-453-00000", Some(FILE)));
    assert_eq!((letter.form_type.as_deref(), letter.period.as_deref()), (Some("1601Cv2018"), Some("102026")));
    assert_eq!(letter.bir_received_at, Some(receipt().unix_timestamp()));
    assert_eq!(letter.ticket, Some(ticket.to_string()), "the return that it confirms");
    assert_eq!((letter.is_new, letter.test, letter.access), (true, false, MailAccess::Own));
    assert_eq!(ana.app.bir_confirmation_raw(&letter.id).await.unwrap(), raw);

    // The website.
    let list = text(server.site.get("/mail", &ana.cookie).await).await;
    for words in [TO, "The BIR has your 1601C for Oct 2026", "From the BIR, checked", " 1 new"] {
        assert!(list.contains(words), "{words}");
    }
    let opened = text(server.site.get(&format!("/mail?letter={}", letter.id), &ana.cookie).await).await;
    assert!(opened.contains(FILE));
    // Read there is read in the app.
    assert_eq!(ana.mail().await.unread, Some(Vec::new()));

    // The BIR's mail service sends the same mail again: still one letter.
    assert_eq!(door.hand(BIR, TO, &raw).await, "taken");
    assert_eq!(door.kept().await, 0);
    assert_eq!(ana.letters(None).await.0.len(), 1);
    // Nobody else has it.
    assert_eq!(bea.letters(None).await.0, []);
    assert!(not_found(bea.app.bir_confirmation_raw(&letter.id).await));
}

#[sqlx::test(migrations = "../migrations")]
async fn no_letter_is_lost_while_mail_is_off_the_secret_wrong_or_the_server_down(db: PgPool) {
    let server = Server::with_receiver(&db, TinMail::Off).await;
    let ana = server.person("ana@example.test").await;
    add_branch(&db, ana.id, "00000").await;
    let door = Door::open(&server).await;

    // Mail is off, and all is well otherwise.
    let first = birs_letter();
    assert_eq!((door.hand(BIR, TO, &first).await, door.kept().await), ("taken".into(), 0.into()));
    // The two sides have different secrets.
    door.ask("/secret", &[("is", "a secret that the server does not have")], Vec::new()).await;
    let second = birs_letter();
    assert_eq!((door.hand(BIR, TO, &second).await, door.kept().await), ("taken".into(), 1.into()));
    // The server cannot be reached.
    door.ask("/secret", &[("is", PUSH_SECRET)], Vec::new()).await;
    door.ask("/server", &[("up", "no")], Vec::new()).await;
    let third = birs_letter();
    assert_eq!((door.hand(BIR, TO, &third).await, door.kept().await), ("taken".into(), 2.into()));
    // All is well again, and the next scheduled run hands over both.
    door.ask("/server", &[("up", "yes")], Vec::new()).await;
    door.ask("/run", &[], Vec::new()).await;
    assert_eq!(door.kept().await, 0);

    // The app shows no Mail, and once it is on every letter is there.
    assert_eq!(ana.app.mail_boxes().await.unwrap(), None);
    assert_eq!(server.site.get("/mail", &ana.cookie).await.status(), StatusCode::NOT_FOUND);
    let server = Server::with_receiver(&db, TinMail::On).await;
    let ana = server.signed_in(ana.id, ana.cookie).await;
    let mut there = Vec::new();
    for letter in ana.letters(None).await.0 {
        there.push(ana.app.bir_confirmation_raw(&letter.id).await.unwrap());
    }
    let mut sent = vec![first, second, third];
    sent.sort();
    there.sort();
    assert!(there == sent, "{} letters", there.len());
}

#[sqlx::test(migrations = "../migrations")]
async fn the_testers_mail_to_the_test_address_is_in_the_practice_accounts_box_and_nobody_elses_is(db: PgPool) {
    let server = Server::with_receiver(&db, TinMail::Test).await;
    let pia = server.person("pia@example.test").await;
    make_practice(&db, pia.id).await;
    add_test_tin(&db, pia.id, TEST_ROOT, "00000").await;
    let door = Door::open(&server).await;
    let to = format!("{TEST_ROOT}@buwiz.com");

    let stranger = "somebody@example.test";
    assert_eq!(door.hand(stranger, &to, &typed_mail(stranger)).await, "refused");
    assert_eq!(pia.letters(None).await.0, []);
    assert_eq!(door.hand(TESTER, &to, &typed_mail(TESTER)).await, "taken");
    assert_eq!(door.kept().await, 0);

    let (letters, _) = pia.letters(None).await;
    let [letter] = letters.as_slice() else { panic!("{letters:?}") };
    assert_eq!((letter.test, letter.is_new, letter.ticket.as_deref()), (true, true, None));
    let original = String::from_utf8(pia.app.bir_confirmation_raw(&letter.id).await.unwrap()).unwrap();
    // The server writes it anew: the tester's words, and no word of who wrote them.
    let (head, body) = original.split_once("\r\n\r\n").unwrap();
    let words = base64::engine::general_purpose::STANDARD.decode(body.replace("\r\n", "")).unwrap();
    assert_eq!(String::from_utf8(words).unwrap(), "Hello box\n\nDoes this letter arrive?");
    assert!(!head.contains(TESTER) && !head.contains("Tess"), "{head}");
    let page = text(server.site.get(&format!("/mail?letter={}", letter.id), &pia.cookie).await).await;
    for words in ["Test letter, not from the BIR", "Does this letter arrive?"] {
        assert!(page.contains(words), "{words}");
    }
    assert!(!page.contains(TESTER));
}
