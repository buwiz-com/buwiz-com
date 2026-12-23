//! Mail as the app reads it (relay-protocol.md §12, §14): the real client of
//! Buwiz Forms against this server, over HTTP. The app is on people's
//! devices before the server has Mail, so whatever the two do not agree on
//! has to show here.
//! Each test gets its own database from `#[sqlx::test]`, so DATABASE_URL
//! must point at a Postgres the tests may create databases in.

#[path = "../../tests/common/mod.rs"]
mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::http::StatusCode;
use bir_submit::secrets::MemoryStore;
use bir_submit::{
    AccountTin, BirConfirmation, ClientError, MailAccess, MailBoxes, SubmitConfig, Submitter, TinCopy, TokenSource,
};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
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
        let site = Site::with_config(db.clone(), move |config| config.tin_mail = setting);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = site.router.clone();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { site, url }
    }

    async fn person(&self, email: &str) -> Person {
        let (id, cookie) = self.site.person(email).await;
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
async fn add_branch(db: &PgPool, account: Uuid, code: &str, trade_name: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, trade_name, status,
             decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, 'Santos Bakery', $4, 'approved', now() - interval '1 day', 'staff')
         RETURNING id",
    )
    .bind(account)
    .bind(ROOT)
    .bind(code)
    .bind(trade_name)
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
    let row = add_branch(&db, ana.id, "00000", None).await;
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
    let head_office = add_branch(&db, ana.id, "00000", None).await;
    let beas_row = add_branch(&db, bea.id, "00003", Some("Santos Bakery Cebu")).await;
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
    assert_eq!(branches, [own_branch, (lent_id.as_str(), "00003", "Santos Bakery Cebu", MailAccess::Lent)]);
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
    add_branch(&db, ana.id, "00000", None).await;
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
    add_branch(&db, ana.id, "00000", None).await;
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
        assert!(original.contains("This is a test letter that Buwiz made."), "{original}");
    }
    assert_eq!(pia.only_tin().await.confirmation_email, None);
}
