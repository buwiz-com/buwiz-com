//! Mail on the website (`/mail`): whose boxes and letters it shows, what marks
//! a letter as read, and how a letter's text reaches the page. Whose
//! letters an account reads is tests/mail_switch.rs's ground, the words
//! src/account/letter_words.rs's.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use sqlx::PgPool;
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::{confirmations, test_letters};
use common::*;

const ROOT: &str = "000123453";
const LENT_ROOT: &str = "000222111";
const TEXT: &str = "File name: 00012345300000-1601Cv2018-112026.xml";

fn site_with(db: &PgPool, setting: TinMail) -> Site {
    Site::with_config(db.clone(), move |config| config.tin_mail = setting)
}

/// An approved row of the account: branch `code` of `root`.
async fn add_branch(db: &PgPool, account: Uuid, root: &str, code: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, 'Juan', 'approved', now(), 'staff') RETURNING id",
    )
    .bind(account)
    .bind(root)
    .bind(code)
    .fetch_one(db)
    .await
    .unwrap()
}

/// A return for 1601C of November 2026, sent for the row `claim` two hours
/// ago with its TIN's own address in it.
async fn add_return(db: &PgPool, claim: Uuid) {
    sqlx::query(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status,
             sending_since, sent_at)
         SELECT c.account_id, c.id, '1601Cv2018', '112026',
                c.tin_root || c.branch_code || '-1601Cv2018-112026#' || c.tin_root || '@buwiz.com#.xml',
                decode('aa', 'hex'), 'sent', now() - interval '2 hours', now() - interval '2 hours'
         FROM tin_claims c WHERE c.id = $1",
    )
    .bind(claim)
    .execute(db)
    .await
    .unwrap();
}

/// A BIR letter for 1601C of November 2026 with the text `text`, which came
/// `hours` ago.
async fn letter(db: &PgPool, claim_id: Uuid, hours: i32, text: &str) -> Uuid {
    let id = Uuid::new_v4();
    let raw = format!("From: no-reply@example.test\r\nContent-Type: text/plain\r\n\r\n{text}\r\n");
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim_id), raw.as_bytes()).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, created_at)
         SELECT $1, c.id, $3, $4, $5, $6, c.tin_root || c.branch_code || '-1601Cv2018-112026.xml', '1601Cv2018',
                '112026', t.at, t.at, 'bir.gov.ph', $7, t.at
         FROM tin_claims c, (SELECT now() - make_interval(hours => $8) AS at) t WHERE c.id = $2",
    )
    .bind(id)
    .bind(claim_id)
    .bind(format!("d-{}", id.simple()))
    .bind(id.into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(raw.len() as i32)
    .bind(hours)
    .execute(db)
    .await
    .unwrap();
    id
}

/// Shares the TIN `root` of a new account with `reader`, its mail lent or not:
/// the owner's row and the reader's.
async fn share(site: &Site, reader: Uuid, root: &str, mail: bool) -> (Uuid, Uuid) {
    let (owner, _) = site.person(&format!("owner-{root}@example.test")).await;
    let owner_row = add_claim(&site.db, owner, root, "approved").await;
    let reader_row = add_claim(&site.db, reader, root, "unverified").await;
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, mail_since)
         VALUES ($1, $2, 'view', CASE WHEN $3 THEN now() - interval '30 days' END)",
    )
    .bind(owner_row)
    .bind(reader_row)
    .bind(mail)
    .execute(&site.db)
    .await
    .unwrap();
    (owner_row, reader_row)
}

async fn page(site: &Site, path: &str, cookie: &str) -> String {
    let response = site.get(path, cookie).await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    text(response).await
}

/// Where the search form at `at` leads: `typed` is the form's own fields.
async fn searched(site: &Site, at: &str, typed: &str, cookie: &str) -> String {
    let response = site.post("/mail/search", cookie, &format!("at={at}&{typed}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{typed}");
    header_of(&response, "location").to_owned()
}

/// How a letter's row begins in the list.
fn row(id: Uuid) -> String {
    format!(r#"id="letter-{id}""#)
}

/// The letters a page lists, from the top.
fn listed(html: &str) -> Vec<Uuid> {
    html.split(r#"id="letter-"#).skip(1).map(|rest| rest[..36].parse().unwrap()).collect()
}

async fn reads(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM tin_mail_reads").fetch_one(db).await.unwrap()
}

fn header_of<'r>(response: &'r Response, name: &str) -> &'r str {
    response.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
}

#[sqlx::test(migrations = "./migrations")]
async fn with_mail_off_there_is_no_page_and_no_link(db: PgPool) {
    let site = site_with(&db, TinMail::Off);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    for path in ["/mail".to_owned(), format!("/mail/{claim}")] {
        assert_eq!(site.get(&path, &cookie).await.status(), StatusCode::NOT_FOUND, "{path}");
    }
    assert!(!page(&site, "/tins", &cookie).await.contains(r#"href="/mail""#));
}

#[sqlx::test(migrations = "./migrations")]
async fn signed_out_it_asks_to_sign_in(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let response = site.get("/mail", "").await;
    assert!(response.status().is_redirection());
    assert!(location(&response).starts_with("/login?next=%2Fmail"), "{}", location(&response));
}

#[sqlx::test(migrations = "./migrations")]
async fn one_tin_opens_its_box(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    letter(&db, claim, 1, TEXT).await;
    let html = page(&site, "/mail", &cookie).await;
    for words in [
        "000123453@buwiz.com",
        "The BIR has your 1601C for Nov 2026",
        "From the BIR, checked",
        "Letters stay here for 400 days.",
        r#"href="/mail""#,
    ] {
        assert!(html.contains(words), "{words}");
    }
    assert!(!html.contains("All mail"));
}

#[sqlx::test(migrations = "./migrations")]
async fn all_mail_has_lent_boxes_and_no_tin_without_lent_mail(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (firm, cookie) = site.person("firm@example.test").await;
    add_claim(&db, firm, ROOT, "approved").await;
    let (lent, firm_row) = share(&site, firm, LENT_ROOT, true).await;
    share(&site, firm, "000333222", false).await;
    letter(&db, lent, 1, TEXT).await;
    let html = page(&site, "/mail", &cookie).await;
    for words in ["All mail", "2 mail boxes", "Your TINs", "Shared with you", "000-222-111", " 1 new"] {
        assert!(html.contains(words), "{words}");
    }
    assert!(!html.contains("000-333-222"));
    let html = page(&site, &format!("/mail/{firm_row}"), &cookie).await;
    assert!(html.contains("000222111@buwiz.com"));
}

#[sqlx::test(migrations = "./migrations")]
async fn another_persons_box_and_letter_are_not_there(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, _) = site.person("ana@example.test").await;
    let (ben, cookie) = site.person("ben@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let own = add_claim(&db, ben, LENT_ROOT, "approved").await;
    let hers = letter(&db, claim, 1, TEXT).await;
    let his = letter(&db, own, 1, TEXT).await;
    let said = |here: &str, line: &str| format!(r#"<p class="mail-lost" data-here="{here}">{line}</p>"#);
    let (no_letter, no_box) = ("This letter is no longer here.", "This mail box is no longer here.");
    let own_box = format!("/mail/{own}");
    let search = searched(&site, &own_box, "q=1601c", &cookie).await;
    for (path, line) in [
        (format!("/mail?letter={hers}"), said("/mail", no_letter)),
        (format!("{search}&letter={hers}"), said(&search, no_letter)),
        (format!("/mail/{claim}"), said("/mail", no_box)),
        (format!("/mail/{claim}?letter={hers}"), said("/mail", no_box)),
        ("/mail/nothing".to_owned(), said("/mail", no_box)),
    ] {
        let response = site.get(&path, &cookie).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(header_of(&response, "content-security-policy").contains("default-src 'none'"), "{path}");
        // Ben's own page, with a line, and none of his letters in its place.
        let html = text(response).await;
        for words in [&line, "000222111@buwiz.com", &row(his), "Pick a letter"] {
            assert!(html.contains(words), "{path}: {words}");
        }
        assert!(!html.contains(&row(hers)) && !html.contains("000-123-453"), "{path}");
    }
    assert_eq!(reads(&db).await, 0);
    // A value that says nothing is as if it were not there.
    page(&site, "/mail?letter=x&before=x&branch=x&waiting=x", &cookie).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn a_box_that_is_gone_is_said_where_none_is_left_too(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (_, cookie) = site.person("firm@example.test").await;
    let response = site.get(&format!("/mail/{}", Uuid::new_v4()), &cookie).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let html = text(response).await;
    assert!(html.contains("This mail box is no longer here.") && html.contains("Open My TINs"));
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_leads_to_the_boxes_there_are(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (pia, cookie) = site.person("pia@example.test").await;
    let real = add_claim(&db, pia, ROOT, "approved").await;
    let link = |claim: Uuid| format!(r#"href="/mail/{claim}""#);
    assert!(page(&site, "/tins", &cookie).await.contains(&link(real)));
    // A practice account has the box of its test TIN alone.
    make_practice(&db, pia).await;
    let test = add_test_tin(&db, pia, "000000000", "00000").await;
    let html = page(&site, "/tins", &cookie).await;
    assert!(html.contains(&link(test)) && !html.contains(&link(real)));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_chosen_letter_is_read_and_one_loaded_ahead_is_not(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    letter(&db, claim, 1, TEXT).await;
    let id = letter(&db, claim, 2, TEXT).await;
    // The newest one is in the page, but nobody chose it.
    assert!(page(&site, "/mail", &cookie).await.contains(" 2 new"));
    let path = format!("/mail?letter={id}");
    let ahead = Request::get(&path)
        .header(header::COOKIE, &cookie)
        .header("sec-purpose", "prefetch")
        .body(Body::empty())
        .unwrap();
    assert_eq!(site.send(ahead).await.status(), StatusCode::OK);
    assert_eq!(reads(&db).await, 0);
    assert!(page(&site, &path, &cookie).await.contains(" 1 new"));
    assert_eq!(reads(&db).await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_is_marked_only_from_our_own_page(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, stranger) = site.person("ben@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let form = format!("letter={}", letter(&db, claim, 1, TEXT).await);
    let foreign = Request::post("/mail/read")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://example.test")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.clone()))
        .unwrap();
    assert_eq!(site.send(foreign).await.status(), StatusCode::FORBIDDEN);
    // Somebody else's letter is passed over without a word.
    assert_eq!(site.post("/mail/read", &stranger, &form).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(reads(&db).await, 0);
    assert_eq!(site.post("/mail/read", &cookie, &form).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(reads(&db).await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letters_markup_stays_text(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let id = letter(&db, claim, 1, "<script>alert(1)</script><img src=x>").await;
    let html = page(&site, &format!("/mail?letter={id}&original=1"), &cookie).await;
    assert!(html.contains("&lt;script"));
    assert!(!html.contains("<script>alert") && !html.contains("<img src=x"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_page_is_kept_by_nobody_and_tells_no_address(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    add_claim(&db, ana, ROOT, "approved").await;
    let response = site.get("/mail", &cookie).await;
    assert_eq!(header_of(&response, "cache-control"), "no-store");
    assert_eq!(header_of(&response, "referrer-policy"), "same-origin");
    assert_eq!(header_of(&response, "x-robots-tag"), "noindex");
    let policy = header_of(&response, "content-security-policy");
    for rule in ["default-src 'none'", "script-src 'self'", "style-src 'self'", "connect-src 'self'"] {
        assert!(policy.contains(rule), "{rule}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_practice_accounts_letters_are_marked_as_tests(db: PgPool) {
    let site = site_with(&db, TinMail::Test);
    let (ana, cookie) = site.person("ana@example.test").await;
    make_practice(&db, ana).await;
    let claim = add_test_tin(&db, ana, "000000000", "00000").await;
    test_letters::upkeep(&db, &site.state.config, time::OffsetDateTime::now_utc()).await.unwrap();
    // None of them opens by itself.
    let html = page(&site, "/mail", &cookie).await;
    assert!(html.contains(" · test letter") && html.contains("Pick a letter"));
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM tin_confirmations WHERE claim_id = $1 AND form_type = '1601Cv2018'")
            .bind(claim)
            .fetch_one(&db)
            .await
            .unwrap();
    let html = page(&site, &format!("/mail?letter={id}"), &cookie).await;
    for words in ["A test letter for 1601C, ", "Test letter, not from the BIR", "Came in"] {
        assert!(html.contains(words), "{words}");
    }
    assert!(!html.contains("The BIR has your"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_tin_without_a_box_says_why(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let unverified = add_claim(&db, ana, ROOT, "unverified").await;
    let pending = add_claim(&db, ana, LENT_ROOT, "pending").await;
    let rejected = add_claim(&db, ana, "000333222", "rejected").await;
    let html = page(&site, "/mail", &cookie).await;
    assert!(html.contains("0 mail boxes") && html.contains("All 3 TINs"));
    let verify = format!(r#"href="/tins/claims/{unverified}/verify""#);
    for (row, line) in [
        (unverified, "It opens when this TIN is verified."),
        (unverified, verify.as_str()),
        (pending, "Waiting for review, usually within one business day."),
        (rejected, "this TIN is not active on your account"),
    ] {
        let html = page(&site, &format!("/mail/{row}"), &cookie).await;
        assert!(html.contains("No mail box yet") && html.contains(line), "{line}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn without_a_tin_it_says_where_mail_comes_from(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (_, cookie) = site.person("ana@example.test").await;
    let html = page(&site, "/mail", &cookie).await;
    for words in ["No mail box yet", "Your clients can let you read their mail.", "Open My TINs"] {
        assert!(html.contains(words), "{words}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn fifty_letters_a_page_and_then_the_older_ones(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let mut ids = Vec::new();
    for hours in 1..=51 {
        ids.push(letter(&db, claim, hours, TEXT).await);
    }
    // They got here in the opposite order: the page goes by the BIR's time.
    sqlx::query("UPDATE tin_confirmations SET created_at = now() - interval '52 hours' + (now() - created_at)")
        .execute(&db)
        .await
        .unwrap();
    let first = page(&site, "/mail", &cookie).await;
    assert_eq!(listed(&first), ids[..50]);
    assert!(!first.contains("Letters stay here for 400 days."));
    let (_, link) = first.split_once(r#"class="mail-older" href=""#).expect("a link to the older letters");
    let link = link[..link.find('"').unwrap()].replace("&amp;", "&");
    let second = page(&site, &link, &cookie).await;
    assert_eq!(listed(&second), ids[50..]);
    assert!(second.contains("Letters stay here for 400 days."));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branch_lists_its_own_letters_and_keeps_the_search(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (head, cebu) = (add_branch(&db, ana, ROOT, "00000").await, add_branch(&db, ana, ROOT, "00003").await);
    let (newest, older) = (letter(&db, head, 1, TEXT).await, letter(&db, cebu, 2, TEXT).await);
    for (query, letters) in [("", vec![newest, older]), ("?branch=00000", vec![newest]), ("?branch=00003", vec![older])]
    {
        assert_eq!(listed(&page(&site, &format!("/mail{query}"), &cookie).await), letters, "{query}");
    }
    for typed in ["branch=00003&q=1601c", "q=branch+00003", "q=000-123-453-00003"] {
        let found = searched(&site, "/mail", typed, &cookie).await;
        assert_eq!(listed(&page(&site, &found, &cookie).await), [older], "{typed}");
    }
    let found = searched(&site, "/mail", "q=1601c", &cookie).await;
    let sealed = found.strip_prefix("/mail?q=").unwrap();
    let html = page(&site, &found, &cookie).await;
    // The filter over the letters keeps the search; the list of boxes, where
    // a person starts anew, does not.
    for link in [
        format!(r#"href="/mail?q={sealed}""#),
        format!(r#"href="/mail?branch=00003&amp;q={sealed}""#),
        r#"href="/mail?branch=00003""#.to_owned(),
    ] {
        assert!(html.contains(&link), "{link}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_letter_for_a_branch_on_no_account_says_that_branch(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let id = letter(&db, claim, 1, TEXT).await;
    let other = letter(&db, claim, 2, TEXT).await;
    sqlx::query("UPDATE tin_confirmations SET file_name = $1 WHERE id = $2")
        .bind(format!("{ROOT}00007-1601Cv2018-112026.xml"))
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let html = page(&site, &format!("/mail?letter={id}"), &cookie).await;
    assert!(html.contains("Branch 00007") && html.contains("000-123-453-00007"));
    assert!(!html.contains("000-123-453-00000"));
    for search in ["branch+00007", "000-123-453-00007", "00012345300007"] {
        let found = searched(&site, "/mail", &format!("q={search}"), &cookie).await;
        assert_eq!(listed(&page(&site, &found, &cookie).await), [id], "{search}");
    }
    let found = searched(&site, "/mail", "q=head+office", &cookie).await;
    assert_eq!(listed(&page(&site, &found, &cookie).await), [other]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_return_without_a_letter_is_named_in_its_own_box(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let waits = add_claim(&db, ana, ROOT, "approved").await;
    let other = add_claim(&db, ana, LENT_ROOT, "approved").await;
    let id = letter(&db, waits, 3, TEXT).await;
    add_return(&db, waits).await;
    let strip = "1 return has no letter yet";
    for (path, there) in [
        ("/mail".to_owned(), true),
        (format!("/mail/{waits}"), true),
        (format!("/mail/{other}"), false),
        (searched(&site, "/mail", "q=000-123-453-00000", &cookie).await, true),
        (searched(&site, "/mail", "q=2550q", &cookie).await, false),
    ] {
        assert_eq!(page(&site, &path, &cookie).await.contains(strip), there, "{path}");
    }
    let html = page(&site, &format!("/mail/{waits}?waiting=1"), &cookie).await;
    assert!(html.contains("Back to the letters") && html.contains("1601C Nov 2026"));
    assert!(listed(&html).is_empty());
    assert_eq!(listed(&page(&site, &format!("/mail/{waits}"), &cookie).await), [id]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_search_finds_a_name_a_form_and_a_time(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let row = row(letter(&db, claim, 1, TEXT).await);
    for search in ["juan", "000-123", "000-123-453-00000", "00012345300000", "1601c", "november+2026"] {
        let found = searched(&site, "/mail", &format!("q={search}"), &cookie).await;
        assert!(page(&site, &found, &cookie).await.contains(&row), "{search}");
    }
    let html = page(&site, &searched(&site, "/mail", "q=2550Q", &cookie).await, &cookie).await;
    assert!(html.contains("Nothing found") && !html.contains(&row));
    // A computer has no field for the search: a line says it, and ends it.
    assert!(html.contains("Letters with “2550Q”") && html.contains(r#"<a href="/mail">Show all</a>"#));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_tin_searched_for_without_a_script_is_on_the_screen(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    add_claim(&db, ana, ROOT, "approved").await;
    add_claim(&db, ana, LENT_ROOT, "approved").await;
    // The list of boxes stands behind a button on a small screen.
    let opened = |html: &str| {
        let (_, rest) = html.split_once(r#"<details class="mail-whose""#).unwrap();
        rest[..rest.find('>').unwrap()].contains(" open")
    };
    assert!(!opened(&page(&site, "/mail", &cookie).await));
    let found = searched(&site, "/mail", "find=000-222", &cookie).await;
    assert!(!found.contains("222"), "{found}");
    assert!(opened(&page(&site, &found, &cookie).await));
}

#[sqlx::test(migrations = "./migrations")]
async fn what_is_searched_for_never_stands_in_an_address(db: PgPool) {
    let site = site_with(&db, TinMail::On);
    let (ana, cookie) = site.person("ana@example.test").await;
    let (_, stranger) = site.person("ben@example.test").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    letter(&db, claim, 1, TEXT).await;
    let found = searched(&site, &format!("/mail/{claim}"), "q=000-123-453", &cookie).await;
    assert!(found.starts_with(&format!("/mail/{claim}?q=")), "{found}");
    let html = page(&site, &found, &cookie).await;
    assert!(html.contains(r#"value="000-123-453""#), "the field still says it");
    for address in html.split("href=\"").skip(1).map(|rest| rest.split('"').next().unwrap()) {
        assert!(!address.contains("123-453") && !address.contains(ROOT), "{address}");
    }
    // Typed into an address by hand, or sealed for somebody else, it is no search.
    for (path, cookie) in [("/mail?q=000-123-453", &cookie), (found.as_str(), &stranger)] {
        assert!(!text(site.get(path, cookie).await).await.contains("Letters with"), "{path}");
    }
    // Nothing typed is no search, and a form leads nowhere but to Mail.
    assert_eq!(searched(&site, "/mail", "q=+", &cookie).await, "/mail");
    for at in ["https://example.test/", "/tins", "/mail/../tins"] {
        assert_eq!(searched(&site, at, "q=", &cookie).await, "/mail", "{at}");
    }
    let foreign = Request::post("/mail/search")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://example.test")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("at=/mail&q=1601c"))
        .unwrap();
    assert_eq!(site.send(foreign).await.status(), StatusCode::FORBIDDEN);
}
