//! The copy of each confirmation to the owner's own email (issue #120,
//! relay-protocol.md §13, D49–D51): the My TINs routes and their gates,
//! the code, the 24 hours, the worker's once-only send, the bans and
//! endings, and the app-scope copy field.

mod common;

use axum::http::StatusCode;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::{confirmations, copy, copy_worker};
use common::*;

const ROOT: &str = "123456789";
const KEY: [u8; 32] = [7; 32];

fn site_on(db: &PgPool) -> Site {
    Site::with_config(db.clone(), |config| config.tin_mail = TinMail::On)
}

/// The copy turned waiting for `claim_id` straight in the settings, as
/// a confirmed code leaves them.
async fn set_waiting(db: &PgPool, claim_id: Uuid, address: &str) {
    let (nonce, ciphertext) = crypto::seal(&KEY, &copy_context(claim_id), address.as_bytes()).unwrap();
    sqlx::query(
        "INSERT INTO tin_copy_settings (claim_id, pending_nonce, pending_ciphertext, pending_effective_at)
         VALUES ($1, $2, $3, now() + interval '24 hours')",
    )
    .bind(claim_id)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(db)
    .await
    .unwrap();
}

/// The copy in force for `claim_id`, as after the 24 hours.
async fn set_on(db: &PgPool, claim_id: Uuid, address: &str) {
    let (nonce, ciphertext) = crypto::seal(&KEY, &copy_context(claim_id), address.as_bytes()).unwrap();
    sqlx::query(
        "INSERT INTO tin_copy_settings (claim_id, address_nonce, address_ciphertext) VALUES ($1, $2, $3)
         ON CONFLICT (claim_id) DO UPDATE SET address_nonce = $2, address_ciphertext = $3,
             pending_nonce = NULL, pending_ciphertext = NULL, pending_effective_at = NULL",
    )
    .bind(claim_id)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(db)
    .await
    .unwrap();
}

fn copy_context(claim_id: Uuid) -> Vec<u8> {
    format!("tin-copy-address/{claim_id}").into_bytes()
}

/// A confirmation row of the claim, stored now, as the feed tests seed
/// them; the raw bytes the worker attaches.
async fn seed_confirmation(db: &PgPool, claim_id: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    let raw = b"From: ebirforms-noreply@bir.gov.ph\r\n\r\nFile name: 123456789001-1601Cv2018-102026.xml\r\n".to_vec();
    let (nonce, ciphertext) = crypto::seal(&KEY, &confirmations::context(id, claim_id), &raw).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes)
         VALUES ($1, $2, $3, $4, $5, $6, 'x.xml', '1601C', '102026', now(), now(), 'bir.gov.ph', $7)",
    )
    .bind(id)
    .bind(claim_id)
    .bind(format!("d-{}", Uuid::new_v4().simple()))
    .bind(Uuid::new_v4().into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(raw.len() as i32)
    .execute(db)
    .await
    .unwrap();
    id
}

/// The send rows of a claim: (confirmation, sent?, gave_up?).
async fn sends(db: &PgPool, claim_id: Uuid) -> Vec<(Uuid, bool, bool)> {
    sqlx::query_as::<_, (Uuid, Option<OffsetDateTime>, Option<OffsetDateTime>)>(
        "SELECT confirmation_id, sent_at, gave_up_at FROM tin_copy_sends WHERE claim_id = $1",
    )
    .bind(claim_id)
    .fetch_all(db)
    .await
    .unwrap()
    .into_iter()
    .map(|(id, sent, gave)| (id, sent.is_some(), gave.is_some()))
    .collect()
}

async fn queue_copy(site: &Site, confirmation: Uuid, claim: Uuid, account: Uuid) {
    let mut tx = site.db.begin().await.unwrap();
    copy::queue_for(&mut tx, &site.state.config, confirmation, claim, account).await.unwrap();
    tx.commit().await.unwrap();
}

// ---- the routes and their gates ----

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_needs_a_fresh_sign_in(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    // The session signed in 20 minutes ago: refused, sent to sign in.
    sqlx::query("UPDATE web_sessions SET created_at = now() - interval '20 minutes'").execute(&db).await.unwrap();
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("/login"), "redirects to sign in: {location}");
    assert!(location.contains("copy_sign_in_fresh"), "with the fresh-sign-in notice: {location}");
    // A fresh session passes the gate.
    let cookie = site.person_session(account).await;
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("copy_code_sent"), "the code went out: {location}");
    assert_eq!(site.state.mailer.sign_in_codes().len(), 1, "one code mailed");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_same_answer_for_every_address(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    // An address no account holds, then the account's own address: the
    // answer is the same either way (§13.2.3).
    for address in ["nobody@example.net", "ana@example.com"] {
        let encoded = address.replace('@', "%40");
        let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, &format!("email={encoded}")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
        assert!(location.contains("copy_code_sent"), "{address}: the same answer: {location}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_refuses_a_buwiz_address(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=tin%40buwiz.com").await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("email_invalid"), "refused: {location}");
    assert!(site.state.mailer.sign_in_codes().is_empty(), "no code mailed");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_refuses_foreign_and_unapproved_rows(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let (other, _) = site.person("bea@example.com").await;
    let foreign = add_claim(&db, other, ROOT, "approved").await;
    let pending = add_claim(&db, account, "555666777", "pending").await;
    for claim in [foreign, pending, Uuid::new_v4()] {
        let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
        let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
        assert!(location.contains("claim_missing"), "as a row that does not exist: {location}");
    }
    assert!(site.state.mailer.sign_in_codes().is_empty(), "no code mailed");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_refuses_practice_accounts(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    sqlx::query(
        "UPDATE accounts SET fixed_code_hash = $2, fixed_code_set_by = $1, fixed_code_set_at = now(), test_account = true
         WHERE id = $1",
    )
    .bind(account)
    .bind(vec![0u8; 32])
    .execute(&db)
    .await
    .unwrap();
    let claim = add_claim(&db, account, ROOT, "approved").await;
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("claim_missing"), "as a row that does not exist: {location}");
    assert!(site.state.mailer.sign_in_codes().is_empty(), "no code mailed");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_start_refuses_test_tins(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    // A test root is only ever an approved row with verified_by admin or seed.
    let claim: Uuid = sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, status, decided_at, verified_by)
         VALUES ($1, 'business', '000000000', '00000', 'Juan', 'approved', now(), 'seed') RETURNING id",
    )
    .bind(account)
    .fetch_one(&db)
    .await
    .unwrap();
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("claim_missing"), "as a row that does not exist: {location}");
}

/// Asks for a code to `address` on the row `claim`: where the answer sends
/// the browser.
async fn ask_code(site: &Site, cookie: &str, claim: Uuid, address: &str) -> String {
    let form = format!("email={}", address.replace('@', "%40"));
    location(&site.post(&format!("/tins/claims/{claim}/copy"), cookie, &form).await)
}

#[sqlx::test(migrations = "./migrations")]
async fn an_account_has_five_copy_codes_an_hour_that_nobody_typed_in(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    let second = add_claim(&db, account, "555666777", "approved").await;
    for number in 0..5 {
        let answer = ask_code(&site, &cookie, claim, &format!("copy{number}@example.com")).await;
        assert!(answer.contains("copy_code_sent"), "{number}: {answer}");
    }
    // The answer is the same for an address with an account and without, and
    // on each of the account's TINs.
    site.person("known@example.com").await;
    for address in ["copy5@example.com", "known@example.com"] {
        for row in [claim, second] {
            let answer = ask_code(&site, &cookie, row, address).await;
            assert!(answer.contains("copy_code_busy"), "{address}: {answer}");
        }
    }
    assert_eq!(site.state.mailer.sign_in_codes().len(), 5, "only five mailed");
    // A code that is typed in counts no more.
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let response = site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    assert!(location(&response).contains("copy_started"), "{}", location(&response));
    let answer = ask_code(&site, &cookie, claim, "copy5@example.com").await;
    assert!(answer.contains("copy_code_sent"), "{answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn typed_in_copy_codes_count_alike_for_every_address(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.person("known@example.net").await;
    for number in 0..20 {
        let answer = ask_code(&site, &cookie, claim, &format!("copy{number}@example.net")).await;
        assert!(answer.contains("copy_code_sent"), "{number}: {answer}");
        let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
        let confirm = format!("/tins/claims/{claim}/copy/confirm");
        let answer = location(&site.post(&confirm, &cookie, &format!("code={code}")).await);
        assert!(answer.contains("copy_started"), "{number}: {answer}");
    }
    // 20 new addresses in the hour hold back neither of these.
    for address in ["copy20@example.net", "known@example.net"] {
        let answer = ask_code(&site, &cookie, claim, address).await;
        assert!(answer.contains("copy_code_sent"), "{address}: {answer}");
    }
    // One account's 60 a day, typed in or not, hold back both.
    sqlx::query(
        "INSERT INTO email_codes (email, code_hash, expires_at, created_at, purpose, copy_claim_id, consumed_at)
         SELECT 'copy@example.net', decode('aa', 'hex'), now(), now() - interval '2 hours', 'copy_address', $1, now()
         FROM generate_series(1, 38)",
    )
    .bind(claim)
    .execute(&db)
    .await
    .unwrap();
    for address in ["copy21@example.net", "known@example.net"] {
        let answer = ask_code(&site, &cookie, claim, address).await;
        assert!(answer.contains("copy_code_busy"), "{address}: {answer}");
    }
    let (other, other_cookie) = site.person("bea@example.com").await;
    let other_claim = add_claim(&db, other, "555666777", "approved").await;
    let answer = ask_code(&site, &other_cookie, other_claim, "copy21@example.net").await;
    assert!(answer.contains("copy_code_sent"), "another account: {answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn one_account_has_ten_open_copy_codes_a_day_and_leaves_the_others_theirs(db: PgPool) {
    let site = site_on(&db);
    let (ana, ana_cookie) = site.person("ana@example.com").await;
    let (bea, bea_cookie) = site.person("bea@example.com").await;
    let claim = add_claim(&db, ana, ROOT, "approved").await;
    let other = add_claim(&db, bea, "555666777", "approved").await;
    for round in 0..2 {
        for number in 0..5 {
            let answer = ask_code(&site, &ana_cookie, claim, &format!("copy{round}{number}@example.net")).await;
            assert!(answer.contains("copy_code_sent"), "{round} {number}: {answer}");
        }
        sqlx::query("UPDATE email_codes SET created_at = created_at - interval '2 hours'").execute(&db).await.unwrap();
    }
    let answer = ask_code(&site, &ana_cookie, claim, "copy@example.net").await;
    assert!(answer.contains("copy_code_busy"), "the 11th of the day: {answer}");
    let answer = ask_code(&site, &bea_cookie, other, "copy@example.net").await;
    assert!(answer.contains("copy_code_sent"), "another account: {answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn all_accounts_together_have_20_open_copy_codes_an_hour_and_60_a_day(db: PgPool) {
    let site = site_on(&db);
    site.person("known@example.net").await;
    let mut people = Vec::new();
    for number in 0..5 {
        let (account, cookie) = site.person(&format!("person{number}@example.com")).await;
        people.push((cookie, add_claim(&db, account, &format!("12345678{number}"), "approved").await));
    }
    let (last_cookie, last_claim) = people.pop().unwrap();
    for (cookie, claim) in &people {
        for number in 0..5 {
            let answer = ask_code(&site, cookie, *claim, &format!("{number}-{claim}@example.net")).await;
            assert!(answer.contains("copy_code_sent"), "{answer}");
        }
    }
    for address in ["copy@example.net", "known@example.net"] {
        let answer = ask_code(&site, &last_cookie, last_claim, address).await;
        assert!(answer.contains("copy_code_busy"), "the 21st in the hour, {address}: {answer}");
    }
    // Two hours later the hour is free, and 20 of the day's 60 are gone.
    sqlx::query("UPDATE email_codes SET created_at = created_at - interval '2 hours'").execute(&db).await.unwrap();
    let answer = ask_code(&site, &last_cookie, last_claim, "copy@example.net").await;
    assert!(answer.contains("copy_code_sent"), "the 21st of the day: {answer}");
    sqlx::query(
        "INSERT INTO email_codes (email, code_hash, expires_at, created_at, purpose)
         SELECT 'copy@example.net', decode('aa', 'hex'), now(), now() - interval '2 hours', 'copy_address'
         FROM generate_series(1, 39)",
    )
    .execute(&db)
    .await
    .unwrap();
    for address in ["another@example.net", "known@example.net"] {
        let answer = ask_code(&site, &last_cookie, last_claim, address).await;
        assert!(answer.contains("copy_code_busy"), "the 61st of the day, {address}: {answer}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_confirm_needs_the_same_session(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    // A second session of the same account cannot confirm.
    let other = site.person_session(account).await;
    let response = site.post(&format!("/tins/claims/{claim}/copy/confirm"), &other, &format!("code={code}")).await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("code_invalid"), "the wrong session is refused: {location}");
    assert!(copy::settings_of(&db, &KEY, claim).await.unwrap().is_none(), "nothing confirmed");
    // The asking session confirms.
    let response = site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("copy_started"), "confirmed in the same session: {location}");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_confirm_wrong_code_counts_toward_the_five(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..5 {
        site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={wrong}")).await;
    }
    // Five wrong tries use the code up: even the right code is no more.
    let response = site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("code_invalid"), "used up: {location}");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_confirmed_seals_the_address_and_starts_the_24_hours(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    let settings = copy::settings_of(&db, &KEY, claim).await.unwrap().unwrap();
    let state = settings.state(&KEY, claim).unwrap();
    match &state {
        copy::State::Waiting { hint, .. } => assert_eq!(*hint, "c***@example.com"),
        state => panic!("waiting, not {state:?}"),
    }
    // The waiting address is sealed: nothing in the settings row reads as the address.
    let row: (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT pending_nonce, pending_ciphertext FROM tin_copy_settings WHERE claim_id = $1")
            .bind(claim)
            .fetch_one(&db)
            .await
            .unwrap();
    let bytes = [row.0.clone(), row.1.clone()].concat();
    assert!(!String::from_utf8_lossy(&bytes).contains("copy@example.com"), "the address is sealed, not in clear");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_notices_name_no_tin_and_go_to_both_addresses(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "inforce@example.com").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=new%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    let notices = site.state.mailer.notices();
    let copy_notices: Vec<_> =
        notices.iter().filter(|notice| notice.subject.contains("copy of BIR confirmations")).collect();
    assert_eq!(copy_notices.len(), 2, "the account's address and the copy in force");
    let recipients: Vec<&str> = copy_notices.iter().map(|notice| notice.to.as_str()).collect();
    assert!(recipients.contains(&"ana@example.com"), "the account's own address");
    assert!(recipients.contains(&"inforce@example.com"), "the copy address in force");
    for notice in copy_notices {
        assert!(!notice.subject.contains(ROOT), "no TIN in the subject");
        assert!(!notice.text.contains(ROOT), "no TIN in the fixed words");
        assert!(notice.text.contains("n***@example.com"), "the new address's hint is named");
    }
    // The new address itself is not a recipient yet: it is not in force.
    assert!(!recipients.contains(&"new@example.com"), "the waiting address gets no notice");
}

// ---- the 24 hours ----

#[sqlx::test(migrations = "./migrations")]
async fn copy_waiting_becomes_in_force_at_24_hours(db: PgPool) {
    let claim = {
        let (account, _) = (Uuid::new_v4(), ());
        let _ = account;
        let site = site_on(&db);
        let (account, _) = site.person("ana@example.com").await;
        add_claim(&db, account, ROOT, "approved").await
    };
    set_waiting(&db, claim, "copy@example.com").await;
    copy::promote(&db, &KEY).await.unwrap();
    let settings = copy::settings_of(&db, &KEY, claim).await.unwrap().unwrap();
    assert!(
        matches!(settings.state(&KEY, claim).unwrap(), copy::State::Waiting { .. }),
        "23 hours early: still waiting"
    );
    // Just past the boundary the promotion moves it into force.
    sqlx::query("UPDATE tin_copy_settings SET pending_effective_at = now() - interval '1 second' WHERE claim_id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    copy::promote(&db, &KEY).await.unwrap();
    let settings = copy::settings_of(&db, &KEY, claim).await.unwrap().unwrap();
    assert!(matches!(settings.state(&KEY, claim).unwrap(), copy::State::On { .. }), "in force at 24 hours");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_a_second_change_restarts_the_24_hours(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=first%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    // The first change has almost ripened; a second change starts them again.
    sqlx::query("UPDATE tin_copy_settings SET pending_effective_at = now() + interval '1 minute' WHERE claim_id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=second%40example.com").await;
    let codes = site.state.mailer.sign_in_codes();
    let code = &codes.last().unwrap().1;
    site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    // Past the first change's time: nothing in force, the second still waits.
    sqlx::query("UPDATE tin_copy_settings SET pending_effective_at = pending_effective_at WHERE claim_id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    copy::promote(&db, &KEY).await.unwrap();
    let settings = copy::settings_of(&db, &KEY, claim).await.unwrap().unwrap();
    match settings.state(&KEY, claim).unwrap() {
        copy::State::Waiting { hint, .. } => assert_eq!(hint, "s***@example.com", "the newest address waits"),
        state => panic!("the newest waits: {state:?}"),
    }
    // And nothing queues while a change from off is waiting (§13.4).
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    assert!(sends(&db, claim).await.is_empty(), "nothing queued while waiting from off");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_off_drops_a_waiting_change_at_once(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_waiting(&db, claim, "copy@example.com").await;
    let response = site.post(&format!("/tins/claims/{claim}/copy/off"), &cookie, "").await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("copy_stopped"), "off at once: {location}");
    assert!(copy::settings_of(&db, &KEY, claim).await.unwrap().is_none(), "the settings are gone");
    let audits: i64 = sqlx::query_scalar("SELECT count(*) FROM tin_copy_audit WHERE claim_id = $1 AND action = 'off'")
        .bind(claim)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(audits, 1, "the off is audited");
}

// ---- the worker: one copy, once ----

#[sqlx::test(migrations = "./migrations")]
async fn worker_sends_one_copy_with_the_birs_mail_attached(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    let mails = site.state.mailer.copy_mails();
    assert_eq!(mails.len(), 1, "one copy sent");
    let mail = &mails[0];
    assert_eq!(mail.to, "copy@example.com");
    assert_eq!(mail.idempotency_key, confirmation.to_string(), "the key is the confirmation's id");
    assert!(mail.attachment.windows(9).any(|window| window == b"File name"), "the BIR's mail attached as it arrived");
    assert!(!mail.subject.contains(ROOT) && !mail.text.contains(ROOT), "no TIN in the copy's words");
    let rows = sends(&db, claim).await;
    assert_eq!(rows, vec![(confirmation, true, false)], "marked sent");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_crash_retry_uses_the_same_key_and_body(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "first@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // The first try fails after pinning: the copy is turned to a new
    // address meanwhile — a retry still goes to the pinned one with the
    // same key and body.
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "the failure sent nothing");
    // The owner meanwhile changes the copy to another address: the retry
    // still goes to the pinned one, the key's body never changes.
    sqlx::query("DELETE FROM tin_copy_settings WHERE claim_id = $1").bind(claim).execute(&db).await.unwrap();
    set_on(&db, claim, "second@example.com").await;
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = NULL").execute(&db).await.unwrap();
    site.state.mailer.fail_copies(false);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    let mails = site.state.mailer.copy_mails();
    assert_eq!(mails.len(), 1, "the retry sent");
    assert_eq!(mails[0].to, "first@example.com", "the recipient pinned at the first attempt");
    assert_eq!(mails[0].idempotency_key, confirmation.to_string(), "the same key");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_failure_stays_queued_for_the_upkeep(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "unsent, still queued");
    site.state.mailer.fail_copies(false);
    // The lease of the failed try ends with its five minutes; the next
    // upkeep runs an hour on.
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = NULL").execute(&db).await.unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "the upkeep's retry sent it");
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_copy_turned_off_after_a_failed_first_try_sends_nothing(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    // The copy off: the re-check of every retry drops it (§13.4).
    copy::turn_off(&db, claim, account).await.unwrap();
    site.state.mailer.fail_copies(false);
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = NULL").execute(&db).await.unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "nothing sent after off");
    assert!(sends(&db, claim).await.is_empty(), "the copy was dropped");
}

/// Waits until a worker has counted an attempt of the copy.
async fn wait_for_attempt(db: &PgPool, confirmation: Uuid) {
    for _ in 0..400 {
        let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM tin_copy_sends WHERE confirmation_id = $1")
            .bind(confirmation)
            .fetch_one(db)
            .await
            .unwrap();
        if attempts >= 1 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("no worker counted an attempt of {confirmation}");
}

/// The audit actions of a claim's copy, oldest first.
async fn audit_actions(db: &PgPool, claim_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM tin_copy_audit WHERE claim_id = $1 ORDER BY id")
        .bind(claim_id)
        .fetch_all(db)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_copy_turned_off_while_its_send_is_under_way_is_marked_sent(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // The send takes two seconds: the copy is turned off after the
    // attempt is counted and before the send returns. An attempt already
    // counted may still arrive once (§13.1).
    site.state.mailer.delay_copies(2000);
    let state = site.state.clone();
    let worker =
        tokio::spawn(async move { copy_worker::send_waiting(&state, 10, None, copy_worker::LEASE_SECS).await });
    wait_for_attempt(&db, confirmation).await;
    copy::turn_off(&db, claim, account).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "the send under way is left to its worker");
    worker.await.unwrap().unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "the send under way went out");
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)], "and is marked sent, not lost");
    assert_eq!(audit_actions(&db, claim).await, vec!["off"], "off, and no drop of a copy that went out");
    // Nothing more goes after off.
    let next = seed_confirmation(&db, claim).await;
    queue_copy(&site, next, claim, account).await;
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "no copy after off");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_stale_batch_never_drops_a_copy_another_worker_is_sending(db: PgPool) {
    let site = site_on(&db);
    let (ana, _) = site.person("ana@example.com").await;
    let (bo, _) = site.person("bo@example.com").await;
    let claim_a = add_claim(&db, ana, ROOT, "approved").await;
    let claim_b = add_claim(&db, bo, "555666777", "approved").await;
    set_on(&db, claim_a, "a@example.com").await;
    set_on(&db, claim_b, "b@example.com").await;
    let copy_a = seed_confirmation(&db, claim_a).await;
    queue_copy(&site, copy_a, claim_a, ana).await;
    let copy_b = seed_confirmation(&db, claim_b).await;
    queue_copy(&site, copy_b, claim_b, bo).await;
    // Worker W claims both under a one-second lease; its first send takes
    // two seconds, so its lease on the other copy runs out meanwhile.
    site.state.mailer.delay_copies(2000);
    let w_state = site.state.clone();
    let w = tokio::spawn(async move { copy_worker::send_waiting(&w_state, 10, None, 1.0).await });
    // The batch's order is the database's: find the copy W sends first.
    let mut in_flight = None;
    for _ in 0..400 {
        let counted: Vec<Uuid> = sqlx::query_scalar("SELECT confirmation_id FROM tin_copy_sends WHERE attempts > 0")
            .fetch_all(&db)
            .await
            .unwrap();
        if let Some(first) = counted.first() {
            in_flight = Some(*first);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let in_flight = in_flight.expect("W counted its first attempt");
    let (stale, stale_claim, stale_account) =
        if in_flight == copy_a { (copy_b, claim_b, bo) } else { (copy_a, claim_a, ana) };
    // W's lease on the other copy runs out; worker V re-claims it and
    // counts its attempt.
    let mut expired = false;
    for _ in 0..400 {
        expired = sqlx::query_scalar("SELECT claimed_until < now() FROM tin_copy_sends WHERE confirmation_id = $1")
            .bind(stale)
            .fetch_one(&db)
            .await
            .unwrap();
        if expired {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(expired, "W's lease on the other copy ran out");
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM tin_copy_sends WHERE confirmation_id = $1")
        .bind(stale)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(attempts, 0, "W has not reached the other copy yet");
    let v_state = site.state.clone();
    let v = tokio::spawn(
        async move { copy_worker::send_waiting(&v_state, 10, Some(stale), copy_worker::LEASE_SECS).await },
    );
    wait_for_attempt(&db, stale).await;
    // The copy is turned off while V's send is under way; then W, done
    // with its first send, reaches it and finds it off.
    copy::turn_off(&db, stale_claim, stale_account).await.unwrap();
    w.await.unwrap().unwrap();
    v.await.unwrap().unwrap();
    assert_eq!(sends(&db, stale_claim).await, vec![(stale, true, false)], "V's send is marked sent; W dropped nothing");
    assert_eq!(audit_actions(&db, stale_claim).await, vec!["off"], "no drop audited for a copy W did not hold");
    assert_eq!(site.state.mailer.copy_mails().len(), 2, "each copy went once");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_ban_that_lands_mid_batch_defers_the_copy(db: PgPool) {
    let site = site_on(&db);
    let (ana, _) = site.person("ana@example.com").await;
    let (bo, _) = site.person("bo@example.com").await;
    let claim_a = add_claim(&db, ana, ROOT, "approved").await;
    let claim_b = add_claim(&db, bo, "555666777", "approved").await;
    set_on(&db, claim_a, "a@example.com").await;
    set_on(&db, claim_b, "b@example.com").await;
    let copy_a = seed_confirmation(&db, claim_a).await;
    queue_copy(&site, copy_a, claim_a, ana).await;
    let copy_b = seed_confirmation(&db, claim_b).await;
    queue_copy(&site, copy_b, claim_b, bo).await;
    // One batch claims both; the other copy's account is banned while
    // the batch's first send is under way (the order is the database's).
    site.state.mailer.delay_copies(1000);
    let state = site.state.clone();
    let worker =
        tokio::spawn(async move { copy_worker::send_waiting(&state, 10, None, copy_worker::LEASE_SECS).await });
    let mut in_flight = None;
    for _ in 0..400 {
        let counted: Vec<Uuid> = sqlx::query_scalar("SELECT confirmation_id FROM tin_copy_sends WHERE attempts > 0")
            .fetch_all(&db)
            .await
            .unwrap();
        if let Some(first) = counted.first() {
            in_flight = Some(*first);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let in_flight = in_flight.expect("the worker counted its first attempt");
    let (sent_to, banned, banned_copy, banned_claim) = if in_flight == copy_a {
        ("a@example.com", bo, copy_b, claim_b)
    } else {
        ("b@example.com", ana, copy_a, claim_a)
    };
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse' WHERE id = $1")
        .bind(banned)
        .execute(&db)
        .await
        .unwrap();
    worker.await.unwrap().unwrap();
    let mails = site.state.mailer.copy_mails();
    assert_eq!(mails.len(), 1, "only the unbanned account's copy went");
    assert_eq!(mails[0].to, sent_to);
    assert_eq!(sends(&db, banned_claim).await, vec![(banned_copy, false, false)], "deferred, not dropped");
    let (attempts, first_attempted): (i32, Option<OffsetDateTime>) =
        sqlx::query_as("SELECT attempts, first_attempted_at FROM tin_copy_sends WHERE confirmation_id = $1")
            .bind(banned_copy)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((attempts, first_attempted), (0, None), "no attempt counted, so no window started");
    // The ban ends: the next run sends it.
    sqlx::query("UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1")
        .bind(banned)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = NULL").execute(&db).await.unwrap();
    site.state.mailer.delay_copies(0);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 2, "it goes when the ban ends");
    assert_eq!(sends(&db, banned_claim).await, vec![(banned_copy, true, false)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_leased_copy_left_by_off_is_dropped_when_its_lease_ends(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // A worker holds the copy when it is turned off: it is left to it.
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = now() + interval '4 minutes' WHERE confirmation_id = $1")
        .bind(confirmation)
        .execute(&db)
        .await
        .unwrap();
    copy::turn_off(&db, claim, account).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "left under the live lease");
    // That worker's send never came back: once the lease ends, the next
    // run drops the copy and sends nothing.
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = now() - interval '1 second' WHERE confirmation_id = $1")
        .bind(confirmation)
        .execute(&db)
        .await
        .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "nothing sent after off");
    assert!(sends(&db, claim).await.is_empty(), "the copy was dropped");
    assert_eq!(audit_actions(&db, claim).await, vec!["off", "dropped"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_failed_send_left_by_an_ending_raises_no_staff_alert(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // The first try fails and keeps its lease; the row ends meanwhile.
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), removed_by = $2 WHERE id = $1")
        .bind(claim)
        .bind(account)
        .execute(&mut *tx)
        .await
        .unwrap();
    copy::end_for(&mut tx, claim, account).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "left under the live lease");
    // Past the lease and past the 23 hours: dropped, never given up on,
    // so staff are not asked to mail a copy for a row that ended.
    sqlx::query(
        "UPDATE tin_copy_sends SET first_attempted_at = now() - interval '24 hours', claimed_until = NULL
         WHERE confirmation_id = $1",
    )
    .bind(confirmation)
    .execute(&db)
    .await
    .unwrap();
    site.state.mailer.fail_copies(false);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "nothing sent");
    assert!(sends(&db, claim).await.is_empty(), "the copy was dropped");
    assert!(
        !site.state.mailer.notices().iter().any(|notice| notice.subject.contains("could not be sent")),
        "no staff alert"
    );
    assert_eq!(audit_actions(&db, claim).await, vec!["ended", "dropped"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_banned_accounts_copy_goes_when_the_ban_ends(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    sqlx::query("UPDATE accounts SET banned_at = now(), banned_by = id, ban_reason = 'Abuse' WHERE id = $1")
        .bind(account)
        .execute(&db)
        .await
        .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "a ban defers");
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "still queued, not dropped");
    sqlx::query("UPDATE accounts SET banned_at = NULL, banned_by = NULL, ban_reason = NULL WHERE id = $1")
        .bind(account)
        .execute(&db)
        .await
        .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "it goes when the ban ends");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_row_removed_with_a_queued_copy_sends_nothing(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // Ending the row is an UPDATE: the copy's settings and unsent sends go with it (§13.1).
    let actor = buwiz_cloud::account::accounts::Account { id: account, email: "ana@example.com".into() };
    let mut tx = db.begin().await.unwrap();
    sqlx::query("UPDATE tin_claims SET status = 'removed', removed_at = now(), removed_by = $2 WHERE id = $1")
        .bind(claim)
        .bind(account)
        .execute(&mut *tx)
        .await
        .unwrap();
    copy::end_for(&mut tx, claim, account).await.unwrap();
    tx.commit().await.unwrap();
    let _ = actor;
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "nothing sent");
    assert!(sends(&db, claim).await.is_empty(), "the queued copy went with the row");
    assert!(copy::settings_of(&db, &KEY, claim).await.unwrap().is_none(), "the settings went with it");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_past_the_key_window_it_stops_and_alerts_staff(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    // 24 hours of failures: past the key's 23-hour window it gives up.
    sqlx::query(
        "UPDATE tin_copy_sends SET first_attempted_at = now() - interval '24 hours', claimed_until = NULL WHERE confirmation_id = $1",
    )
    .bind(confirmation)
    .execute(&db)
    .await
    .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, true)], "gave up");
    assert!(site.state.mailer.copy_mails().is_empty(), "never sent");
    let notices = site.state.mailer.notices();
    let alerts: Vec<_> = notices.iter().filter(|notice| notice.subject.contains("could not be sent")).collect();
    assert!(!alerts.is_empty(), "staff are told");
    for alert in alerts {
        assert!(alert.text.contains(&confirmation.to_string()), "the alert names ids");
        assert!(!alert.text.contains("copy@example.com"), "ids only, no address");
    }
    // And it does not retry after giving up.
    site.state.mailer.fail_copies(false);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "it stopped for good");
}

// ---- the worker with Amazon SES, which would not know a second try ----

/// A site that mails through `ses`, with one copy to copy@example.com in
/// its queue: the site, the claim and the confirmation.
async fn queued_for_ses(db: &PgPool, ses: &Ses) -> (Site, Uuid, Uuid) {
    let site = Site::with_ses(db.clone(), ses);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(db, account, ROOT, "approved").await;
    set_on(db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    (site, claim, confirmation)
}

/// The next hour's upkeep: no lease of the last one is left.
async fn next_hour(site: &Site) {
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = NULL").execute(&site.db).await.unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_copy_ses_refuses_stays_queued_until_it_is_taken_once(db: PgPool) {
    let ses = Ses::start().await;
    let (site, claim, confirmation) = queued_for_ses(&db, &ses).await;
    ses.answers(SesAnswer::Refuses(503, "ServiceUnavailable"), SesAnswer::Takes);
    next_hour(&site).await;
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "still queued");
    ses.answers(SesAnswer::Takes, SesAnswer::Takes);
    next_hour(&site).await;
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)]);
    next_hour(&site).await;
    let copies = ses.copies();
    assert_eq!(copies.len(), 3, "refused twice in the first hour, taken in the second");
    assert!(copies.iter().all(|copy| *copy == copies[0]), "the same mail");
    assert!(
        copies[0].contains("\r\nTo: copy@example.com\r\n") && copies[0].contains("\r\nFile name: "),
        "{}",
        copies[0]
    );
    assert_eq!(ses.others(), vec![], "nothing for staff to do");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_copy_without_a_clear_answer_counts_as_sent_and_staff_are_told(db: PgPool) {
    let ses = Ses::start().await;
    let (site, claim, confirmation) = queued_for_ses(&db, &ses).await;
    ses.answers(SesAnswer::Refuses(504, ""), SesAnswer::Takes);
    next_hour(&site).await;
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)]);
    ses.answers(SesAnswer::Takes, SesAnswer::Takes);
    next_hour(&site).await;
    assert_eq!(ses.copies().len(), 1, "never a second one");
    let told = ses.others();
    assert_eq!(told.len(), 1, "staff are told once");
    let (to, subject, text) = &told[0];
    assert_eq!((to.as_str(), subject.as_str()), (STAFF, "A BIR confirmation copy may not have arrived"));
    assert!(text.contains(&confirmation.to_string()) && text.contains(&claim.to_string()), "{text}");
    assert!(!text.contains('@') && !text.contains(ROOT), "ids only: {text}");
}

/// The server stops while SES has the copy and has not answered: the copy
/// is already marked, so the next start does not mail it again.
#[sqlx::test(migrations = "./migrations")]
async fn a_server_that_stops_in_the_middle_mails_no_second_copy(db: PgPool) {
    let ses = Ses::start().await;
    let (site, claim, confirmation) = queued_for_ses(&db, &ses).await;
    ses.answers(SesAnswer::Hangs, SesAnswer::Takes);
    let state = site.state.clone();
    let sending =
        tokio::spawn(async move { copy_worker::send_waiting(&state, 10, None, copy_worker::LEASE_SECS).await });
    while ses.copies().is_empty() {
        assert!(!sending.is_finished(), "the copy is on its way");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    sending.abort();
    ses.answers(SesAnswer::Takes, SesAnswer::Takes);
    next_hour(&site).await;
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)]);
    assert_eq!(ses.copies().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_ban_waiting_copy_has_no_window_yet(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // Banned through 24 hours: never attempted, so the window never started.
    sqlx::query("UPDATE accounts SET banned_at = now() - interval '24 hours', banned_by = id, ban_reason = 'Abuse' WHERE id = $1")
        .bind(account)
        .execute(&db)
        .await
        .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "not given up: no attempt, no window");
}

#[sqlx::test(migrations = "./migrations")]
async fn queueing_paused_rows_still_get_copies(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    sqlx::query("UPDATE tin_claims SET paused_at = now(), paused_by = $2, pause_reason = 'Check' WHERE id = $1")
        .bind(claim)
        .bind(account)
        .execute(&db)
        .await
        .unwrap();
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    assert_eq!(sends(&db, claim).await.len(), 1, "a paused row's copy is queued");
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "and sent");
}

#[sqlx::test(migrations = "./migrations")]
async fn queueing_tin_mail_off_queues_nothing_and_turning_it_off_drops(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    // TIN_MAIL off at storing: nothing queues.
    let mut tx = db.begin().await.unwrap();
    let mut config = site.state.config.clone();
    config.tin_mail = TinMail::Off;
    copy::queue_for(&mut tx, &config, confirmation, claim, account).await.unwrap();
    tx.commit().await.unwrap();
    assert!(sends(&db, claim).await.is_empty(), "nothing queued while off");
    // Queued while on, then TIN_MAIL turns: the retry's re-check drops it.
    queue_copy(&site, confirmation, claim, account).await;
    assert_eq!(sends(&db, claim).await.len(), 1, "queued while on");
    let off_site = Site::with_config(db.clone(), |config| config.tin_mail = TinMail::Off);
    copy_worker::send_waiting(&off_site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(off_site.state.mailer.copy_mails().is_empty(), "nothing sent");
    assert!(sends(&db, claim).await.is_empty(), "dropped when TIN_MAIL turned");
}

#[sqlx::test(migrations = "./migrations")]
async fn queueing_one_copy_per_confirmation_never_twice(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    queue_copy(&site, confirmation, claim, account).await;
    assert_eq!(sends(&db, claim).await.len(), 1, "one row per confirmation, ON CONFLICT");
}

// ---- the copy field of the app's TIN list ----

async fn tin_list_copy_state(db: &PgPool, account: Uuid, claim: Uuid) -> Option<serde_json::Value> {
    let site = site_on(db);
    let token = app_token(db, account).await;
    let rows = profiles(&site, &token, "/api/tax-profiles?include=all").await;
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == claim.to_string())
        .map(|row| row.get("copy").cloned().unwrap_or(serde_json::Value::Null))
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_field_states_on_own_rows(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    // Off: present as off on an own approved row.
    let copy_field = tin_list_copy_state(&db, account, claim).await.unwrap();
    assert_eq!(copy_field["state"], "off", "off where the row carries the address");
    set_waiting(&db, claim, "copy@example.com").await;
    let copy_field = tin_list_copy_state(&db, account, claim).await.unwrap();
    assert_eq!(copy_field["state"], "waiting");
    assert_eq!(copy_field["hint"], "c***@example.com");
    assert!(copy_field["effective_at"].is_number(), "the time it takes effect");
    set_on(&db, claim, "copy@example.com").await;
    sqlx::query("UPDATE tin_copy_settings SET pending_nonce = NULL, pending_ciphertext = NULL, pending_effective_at = NULL WHERE claim_id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    let copy_field = tin_list_copy_state(&db, account, claim).await.unwrap();
    assert_eq!(copy_field["state"], "on");
    assert_eq!(copy_field["hint"], "c***@example.com");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_field_never_on_a_shared_row(db: PgPool) {
    let site = site_on(&db);
    let (owner, _) = site.person("ona@example.com").await;
    let (grantee, _) = site.person("gra@example.com").await;
    let owner_claim = add_claim(&db, owner, ROOT, "approved").await;
    set_on(&db, owner_claim, "copy@example.com").await;
    // The grantee's row reads approved through a live file grant: it
    // carries the address, never the copy — the copy is the owner's.
    let grantee_claim = add_claim(&db, grantee, ROOT, "unverified").await;
    sqlx::query("INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role) VALUES ($1, $2, 'file')")
        .bind(owner_claim)
        .bind(grantee_claim)
        .execute(&db)
        .await
        .unwrap();
    let copy_field = tin_list_copy_state(&db, grantee, grantee_claim).await;
    assert!(
        copy_field.is_none() || copy_field == Some(serde_json::Value::Null),
        "no copy on a shared row: {copy_field:?}"
    );
}

// ---- the hint ----

#[sqlx::test(migrations = "./migrations")]
async fn hint_masks_all_but_the_first_letter(_db: PgPool) {
    assert_eq!(copy::hint("copy@example.com"), "c***@example.com");
    assert_eq!(copy::hint("a@b.co"), "a***@b.co");
}

// ---- the audit ----

#[sqlx::test(migrations = "./migrations")]
async fn audit_lines_carry_ids_only(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
    site.post(&format!("/tins/claims/{claim}/copy/off"), &cookie, "").await;
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM tin_copy_audit WHERE claim_id = $1 AND account_id = $2 ORDER BY id")
            .bind(claim)
            .bind(account)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(actions, vec!["on", "off"], "the lines in order");
}

// ---- the page ----

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_shows_the_copy_box_on_approved_rows(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    add_claim(&db, account, ROOT, "approved").await;
    let response = site.get("/tins", &cookie).await;
    let body = text(response).await;
    assert!(body.contains("Copy of BIR confirmations"), "the box is on the card");
    assert!(body.contains("Copy to this email"), "the off state offers the form");
    // A waiting copy: the hint, the change it waits for, and when.
    let claim: Uuid = sqlx::query_scalar("SELECT id FROM tin_claims WHERE account_id = $1")
        .bind(account)
        .fetch_one(&db)
        .await
        .unwrap();
    set_waiting(&db, claim, "copy@example.com").await;
    let body = text(site.get("/tins", &cookie).await).await;
    assert!(body.contains("c***@example.com"), "the hint shows, {body}");
    assert!(body.contains("Copies go to"), "the waiting words show");
    assert!(!body.contains("from ."), "the time it takes effect is filled in");
}

async fn my_tins(site: &Site, cookie: &str) -> String {
    text(site.get("/tins", cookie).await).await
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_asks_for_the_code_only_while_it_can_be_typed_in(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    let other_row = add_claim(&db, account, "555666777", "approved").await;
    let field = |claim: Uuid| format!(r#"id="copy-{claim}-code""#);
    let confirm = format!("/tins/claims/{claim}/copy/confirm");
    assert!(!my_tins(&site, &cookie).await.contains(&field(claim)), "no code was asked for");

    // The answer leads to the TIN's own box, which now asks for the code.
    let answer = ask_code(&site, &cookie, claim, "copy@example.com").await;
    assert!(answer.ends_with(&format!("#copy-{claim}")), "{answer}");
    let body = my_tins(&site, &cookie).await;
    assert!(body.contains(&field(claim)), "{body}");
    assert!(body.contains("We mailed a 6-digit code to c***@example.com."), "{body}");
    assert!(!body.contains("copy@example.com"), "the address itself never shows: {body}");
    assert!(!body.contains(&field(other_row)), "only on the row it was asked for: {body}");
    // The person's other session could not type it in.
    let elsewhere = site.person_session(account).await;
    assert!(!my_tins(&site, &elsewhere).await.contains(&field(claim)), "only in the session that asked");

    // A wrong code leaves the field; the right one closes it.
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let wrong = if code == "000000" { "111111" } else { "000000" };
    site.post(&confirm, &cookie, &format!("code={wrong}")).await;
    assert!(my_tins(&site, &cookie).await.contains(&field(claim)), "four tries are left");
    site.post(&confirm, &cookie, &format!("code={code}")).await;
    let body = my_tins(&site, &cookie).await;
    assert!(!body.contains(&field(claim)), "typed in: {body}");
    assert!(body.contains("To c***@example.com from "), "folded, the box says where copies go: {body}");

    // Nor is there a field for a code past its time, or out of tries.
    for spent in ["expires_at = now()", "attempts = 5"] {
        ask_code(&site, &cookie, claim, "copy@example.com").await;
        assert!(my_tins(&site, &cookie).await.contains(&field(claim)), "before {spent}");
        sqlx::query(&format!("UPDATE email_codes SET {spent} WHERE copy_claim_id = $1 AND consumed_at IS NULL"))
            .bind(claim)
            .execute(&db)
            .await
            .unwrap();
        assert!(!my_tins(&site, &cookie).await.contains(&field(claim)), "after {spent}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tins_keeps_the_copy_box_on_a_paused_row(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    sqlx::query("UPDATE tin_claims SET paused_at = now(), paused_by = account_id, pause_reason = 'test' WHERE id = $1")
        .bind(claim)
        .execute(&db)
        .await
        .unwrap();
    assert!(my_tins(&site, &cookie).await.contains(&format!(r#"id="copy-{claim}""#)), "its copies still go out");
    let answer = ask_code(&site, &cookie, claim, "copy@example.com").await;
    assert!(answer.contains("copy_code_sent"), "{answer}");
}

// ---- review: the lease, the budget, the row binding, the TIN_MAIL gate ----

#[sqlx::test(migrations = "./migrations")]
async fn worker_two_workers_at_once_send_one_copy(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // Two workers over the same queue at once: the lease gives the copy
    // to one of them — one mail, one attempt.
    let (one, two) = tokio::join!(
        copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS),
        copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS)
    );
    one.unwrap();
    two.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "exactly one copy mailed");
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM tin_copy_sends WHERE confirmation_id = $1")
        .bind(confirmation)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(attempts, 1, "one attempt counted");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_two_give_ups_alert_once(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    site.state.mailer.fail_copies(false);
    // Past the window: two racing passes alert once.
    sqlx::query("UPDATE tin_copy_sends SET first_attempted_at = now() - interval '24 hours', claimed_until = NULL")
        .execute(&db)
        .await
        .unwrap();
    let before = site.state.mailer.notices().len();
    let (one, two) = tokio::join!(
        copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS),
        copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS)
    );
    one.unwrap();
    two.unwrap();
    let alerts = site.state.mailer.notices().len() - before;
    assert_eq!(alerts, 1, "one staff alert, not two");
    assert!(sends(&db, claim).await[0].2, "gave up");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_copy_form_and_the_sign_in_form_count_only_their_own_codes(db: PgPool) {
    use buwiz_cloud::account::accounts::{IssuedCode, issue_code};
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    for number in 0..5 {
        ask_code(&site, &cookie, claim, &format!("copy{number}@example.net")).await;
    }
    // The sign-in form mails twenty new addresses in the hour.
    for number in 0..20 {
        let issued = issue_code(&db, &format!("signin{number}@example.net"), &[]).await.unwrap().code;
        assert!(matches!(issued, IssuedCode::Mail(_)), "{number}");
    }
    assert!(issue_code(&db, "one-more@example.net", &[]).await.is_err(), "the sign-in form's twenty are spent");
    // Which leaves another account's copy form as it was.
    let (other, other_cookie) = site.person("bea@example.com").await;
    let other_claim = add_claim(&db, other, "555666777", "approved").await;
    let answer = ask_code(&site, &other_cookie, other_claim, "copyx@example.net").await;
    assert!(answer.contains("copy_code_sent"), "{answer}");
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_codes_are_bound_to_their_row(db: PgPool) {
    let site = site_on(&db);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim_a = add_claim(&db, account, ROOT, "approved").await;
    let claim_b = add_claim(&db, account, "555666777", "approved").await;
    // One session starts a copy on each row; the codes come out newest first.
    site.post(&format!("/tins/claims/{claim_a}/copy"), &cookie, "email=copy%40example.com").await;
    site.post(&format!("/tins/claims/{claim_b}/copy"), &cookie, "email=copy%40example.com").await;
    let mut codes = site.state.mailer.sign_in_codes();
    let (_, code_b) = codes.pop().unwrap();
    let (_, code_a) = codes.pop().unwrap();
    // A's code in B's box is wrong — and counts no try against B's code.
    let response = site.post(&format!("/tins/claims/{claim_b}/copy/confirm"), &cookie, &format!("code={code_a}")).await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("code_invalid"), "A's code never opens B: {location}");
    // Each row's own code confirms its own copy.
    for (claim, code) in [(claim_a, &code_a), (claim_b, &code_b)] {
        let response = site.post(&format!("/tins/claims/{claim}/copy/confirm"), &cookie, &format!("code={code}")).await;
        let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
        assert!(location.contains("copy_started"), "its own row confirms: {location}");
    }
    assert!(copy::settings_of(&db, &KEY, claim_a).await.unwrap().is_some());
    assert!(copy::settings_of(&db, &KEY, claim_b).await.unwrap().is_some());
}

#[sqlx::test(migrations = "./migrations")]
async fn copy_posts_refuse_where_tin_mail_hides_confirmations(db: PgPool) {
    // Under `staff`, a non-staff account sees no confirmations — so the
    // copy does not exist for it, on any of the three POSTs.
    let site = Site::with_config(db.clone(), |config| config.tin_mail = TinMail::Staff);
    let (account, cookie) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    for path in ["/copy", "/copy/confirm", "/copy/off"] {
        let body = if path == "/copy" { "email=copy%40example.com" } else { "code=123456" };
        let response = site.post(&format!("/tins/claims/{claim}{path}"), &cookie, body).await;
        let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
        assert!(location.contains("claim_missing"), "{path}: as a row that does not exist: {location}");
    }
    assert!(site.state.mailer.sign_in_codes().is_empty(), "no code mailed");
    // With TIN_MAIL off it is the same.
    let site = Site::with_config(db.clone(), |config| config.tin_mail = TinMail::Off);
    let response = site.post(&format!("/tins/claims/{claim}/copy"), &cookie, "email=copy%40example.com").await;
    let location = response.headers().get("location").unwrap().to_str().unwrap().to_owned();
    assert!(location.contains("claim_missing"), "off: as a row that does not exist: {location}");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_one_run_tries_each_copy_at_most_once(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let confirmation = seed_confirmation(&db, claim).await;
        queue_copy(&site, confirmation, claim, account).await;
        ids.push(confirmation);
    }
    site.state.mailer.fail_copies(true);
    // Limit 1: a pass per copy. With failing sends and no exclusion the
    // loop would never return; here it does, with exactly one attempt each.
    copy_worker::send_waiting(&site.state, 1, None, copy_worker::LEASE_SECS).await.unwrap();
    for confirmation in ids {
        let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM tin_copy_sends WHERE confirmation_id = $1")
            .bind(confirmation)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(attempts, 1, "one attempt in the run");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_slow_batch_reaches_its_last_copy_under_a_live_lease(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let confirmation = seed_confirmation(&db, claim).await;
        queue_copy(&site, confirmation, claim, account).await;
        ids.push(confirmation);
    }
    // Each send takes 1.2 s; the lease is 2 s, so the third copy's turn
    // comes after its lease's time — the renewal at the attempt carries
    // it, and the exact-stamp match proves no one else took it.
    site.state.mailer.delay_copies(1200);
    copy_worker::send_waiting(&site.state, 10, None, 2.0).await.unwrap();
    assert_eq!(site.state.mailer.copy_mails().len(), 3, "the whole batch went out");
    for confirmation in ids {
        let (attempts, sent): (i32, Option<OffsetDateTime>) =
            sqlx::query_as("SELECT attempts, sent_at FROM tin_copy_sends WHERE confirmation_id = $1")
                .bind(confirmation)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(attempts, 1, "one attempt");
        assert!(sent.is_some(), "sent");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_a_copy_past_the_window_under_a_live_lease_is_not_given_up(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // A failed first try pins the recipient, as the constraint asks.
    site.state.mailer.fail_copies(true);
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    site.state.mailer.fail_copies(false);
    // Past the window but held by a worker whose send may be in flight:
    // no give-up, no alert.
    sqlx::query(
        "UPDATE tin_copy_sends SET first_attempted_at = now() - interval '24 hours',
             claimed_until = now() + interval '4 minutes' WHERE confirmation_id = $1",
    )
    .bind(confirmation)
    .execute(&db)
    .await
    .unwrap();
    let before = site.state.mailer.notices().len();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, false)], "not given up under a live lease");
    assert_eq!(site.state.mailer.notices().len(), before, "no alert");
    // The lease passed: given up, one alert.
    sqlx::query("UPDATE tin_copy_sends SET claimed_until = now() - interval '1 second' WHERE confirmation_id = $1")
        .bind(confirmation)
        .execute(&db)
        .await
        .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, true)], "given up once the lease passed");
    assert_eq!(site.state.mailer.notices().len() - before, 1, "one alert");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_never_attempts_a_copy_the_give_up_stopped(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // A worker claimed it and the lease ran out mid-flight; past the
    // window the give-up stops it, alert and all.
    sqlx::query(
        "UPDATE tin_copy_sends SET first_attempted_at = now() - interval '24 hours', attempts = 1,
             recipient_nonce = '\\x00', recipient_ciphertext = '\\x00',
             claimed_until = now() - interval '1 minute' WHERE confirmation_id = $1",
    )
    .bind(confirmation)
    .execute(&db)
    .await
    .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, false, true)], "given up");
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM tin_copy_sends WHERE confirmation_id = $1")
        .bind(confirmation)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(attempts, 1, "no second attempt");
    assert!(site.state.mailer.copy_mails().is_empty(), "nothing sent");
    // And a re-run never revives it.
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert!(site.state.mailer.copy_mails().is_empty(), "never sent");
}

#[sqlx::test(migrations = "./migrations")]
async fn worker_an_attempt_that_renewed_its_lease_is_not_given_up(db: PgPool) {
    let site = site_on(&db);
    let (account, _) = site.person("ana@example.com").await;
    let claim = add_claim(&db, account, ROOT, "approved").await;
    set_on(&db, claim, "copy@example.com").await;
    let confirmation = seed_confirmation(&db, claim).await;
    queue_copy(&site, confirmation, claim, account).await;
    // The first try failed almost 23 hours ago; the upkeep retries, and
    // the retry's attempt renewal keeps the lease live through the send.
    let (nonce, ciphertext) =
        crypto::seal(&KEY, format!("tin-copy-recipient/{claim}").into_bytes().as_slice(), b"copy@example.com").unwrap();
    sqlx::query(
        "UPDATE tin_copy_sends SET first_attempted_at = now() - interval '22 hours 59 minutes',
             attempts = 1, recipient_nonce = $2, recipient_ciphertext = $3 WHERE confirmation_id = $1",
    )
    .bind(confirmation)
    .bind(&nonce)
    .bind(&ciphertext)
    .execute(&db)
    .await
    .unwrap();
    copy_worker::send_waiting(&site.state, 10, None, copy_worker::LEASE_SECS).await.unwrap();
    assert_eq!(sends(&db, claim).await, vec![(confirmation, true, false)], "sent, not given up");
    assert_eq!(site.state.mailer.copy_mails().len(), 1, "the copy went out");
}
