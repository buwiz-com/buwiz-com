//! What stands between the sign-in form and a mailed code: Turnstile, the
//! limit per network, and the limit on unused codes, past which an address
//! without an account gets none ([`buwiz_cloud::account::guard`],
//! `accounts::issue_code`).
//! Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::PgPool;

use common::*;

/// The token the fake Turnstile accepts from the sign-in form's widget.
const GOOD_TOKEN: &str = "a-person";
/// One it accepts from the app-check page's widget, which the form refuses.
const APP_TOKEN: &str = "an-app";
/// One it accepts from a sign-in widget on another host.
const OTHER_HOST_TOKEN: &str = "elsewhere";

/// A fake Turnstile: `success` only for [`GOOD_TOKEN`] with the site's
/// secret. Its URL.
async fn turnstile() -> String {
    // Each token as the widget it came from and that widget's host.
    let verify = |Json(asked): Json<Value>| async move {
        let (action, hostname) = match asked["response"].as_str() {
            Some(GOOD_TOKEN) => ("sign-in", "localhost"),
            Some(APP_TOKEN) => ("app-check", "localhost"),
            Some(OTHER_HOST_TOKEN) => ("sign-in", "evil.example.test"),
            _ => return Json(json!({ "success": false })),
        };
        let success = asked["secret"] == TURNSTILE_SECRET_KEY;
        Json(json!({ "success": success, "action": action, "hostname": hostname }))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().route("/siteverify", post(verify))).await.unwrap() });
    url
}

/// Asks for a code with `form`, from `address` when there is one.
async fn ask(site: &Site, form: &str, address: Option<&str>) -> Response {
    let mut request = Request::post("/auth/email/start")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(address) = address {
        request = request.header("cf-connecting-ip", address);
    }
    site.send(request.body(Body::from(form.to_owned())).unwrap()).await
}

async fn codes(site: &Site) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM email_codes").fetch_one(&site.db).await.unwrap()
}

/// Whether `response` sends the browser back to the sign-in page with
/// `notice`.
fn refused_with(response: &Response, notice: &str) -> bool {
    let to = location(response);
    response.status() == StatusCode::SEE_OTHER && to.starts_with("/login?") && to.ends_with(&format!("notice={notice}"))
}

#[sqlx::test(migrations = "./migrations")]
async fn with_turnstile_on_only_a_token_it_accepts_gets_a_code(db: PgPool) {
    let site = Site::with_turnstile(db, &turnstile().await);
    for form in [
        "email=ana%40example.test",
        "email=ana%40example.test&cf-turnstile-response=",
        "email=ana%40example.test&cf-turnstile-response=a-script",
        "email=ana%40example.test&cf-turnstile-response=an-app",
        "email=ana%40example.test&cf-turnstile-response=elsewhere",
    ] {
        let response = ask(&site, form, None).await;
        assert!(refused_with(&response, "not_human"), "{form}: {}", location(&response));
    }
    assert_eq!(codes(&site).await, 0);

    let sent = ask(&site, &format!("email=ana%40example.test&cf-turnstile-response={GOOD_TOKEN}"), None).await;
    assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
    assert_eq!(codes(&site).await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_widget_is_in_every_form_that_asks_for_a_code_only_when_turnstile_is_on(db: PgPool) {
    let pages = ["/login", "/signup", "/login/verify?email=ana%40example.test"];
    let widget = format!(r#"<div class="cf-turnstile" data-sitekey="{TURNSTILE_SITE_KEY}""#);
    let on = Site::with_turnstile(db.clone(), "http://127.0.0.1:9");
    for page in pages {
        let html = text(on.get(page, "").await).await;
        // One form on each page asks for a code, and the widget is in it.
        let form = html.split(r#"action="/auth/email/start">"#).nth(1).unwrap_or_else(|| panic!("{page}: {html}"));
        let form = &form[..form.find("</form>").unwrap()];
        assert!(form.contains(&widget), "{page}: {form}");
        assert_eq!(html.matches("challenges.cloudflare.com/turnstile").count(), 1, "{page}");
    }
    let not_human = text(on.get("/login?notice=not_human", "").await).await;
    assert!(not_human.contains("We could not confirm that you are not a robot."), "{not_human}");

    let off = Site::new(db);
    for page in pages {
        let html = text(off.get(page, "").await).await;
        assert!(!html.contains("turnstile"), "{page}: {html}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_network_is_refused_after_ten_codes_in_the_hour(db: PgPool) {
    let site = Site::new(db);
    // Ten addresses of one /24, a new email each time: the limit per
    // address never comes into it.
    for n in 0..10 {
        let sent = ask(&site, &format!("email=person{n}%40example.test"), Some(&format!("203.0.113.{n}"))).await;
        assert!(location(&sent).starts_with("/login/verify"), "{n}: {}", location(&sent));
    }
    let refused = ask(&site, "email=person10%40example.test", Some("203.0.113.77")).await;
    assert!(refused_with(&refused, "code_network_too_many"), "{}", location(&refused));
    assert_eq!(codes(&site).await, 10);
    // Someone on another network still gets a code.
    let sent = ask(&site, "email=person10%40example.test", Some("198.51.100.4")).await;
    assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
}

/// Where a request for a code was sent on to, without the expiry (it is
/// the time of the request).
fn code_page(response: &Response) -> String {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let to = location(response);
    assert!(to.starts_with("/login/verify?"), "{to}");
    to.split('&').filter(|part| !part.starts_with("expires=")).collect::<Vec<_>>().join("&")
}

/// The value of the hidden field `name` in `page`'s first form that has it.
fn hidden<'a>(page: &'a str, name: &str) -> &'a str {
    let field = format!(r#"<input type="hidden" name="{name}" value=""#);
    page.split(&field).nth(1).unwrap_or_else(|| panic!("{name}: {page}")).split('"').next().unwrap()
}

/// `count` codes nobody used, made `age` ago, each for an address of its
/// own.
async fn strangers_codes(site: &Site, count: i32, age: &str) {
    codes_for(site, "sign_in", count, age).await;
}

/// The same, of `purpose`.
async fn codes_for(site: &Site, purpose: &str, count: i32, age: &str) {
    sqlx::query(
        "INSERT INTO email_codes (email, code_hash, expires_at, created_at, purpose)
         SELECT 'stranger' || n || '-' || $2 || '@example.test', '\\x00', now(), now() - $2::interval, $3
         FROM generate_series(1, $1) n",
    )
    .bind(count)
    .bind(age)
    .bind(purpose)
    .execute(&site.db)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn new_addresses_share_an_hourly_limit_that_never_holds_back_an_account(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person("ana@example.test").await;
    strangers_codes(&site, 19, "5 minutes").await;
    let sent = ask(&site, "email=new%40example.test", None).await;
    assert!(code_page(&sent).ends_with("notice=code_sent"), "{}", location(&sent));
    let page = text(site.get(&location(&sent), "").await).await;
    assert!(page.contains("We sent a 6-digit code to "), "{page}");
    // That was the twentieth: the next new address gets no code, and
    // someone with an account signs in as ever.
    let held = ask(&site, "email=newer%40example.test", None).await;
    assert_eq!(codes(&site).await, 20);
    let known = ask(&site, "email=ana%40example.test", None).await;
    assert_eq!(codes(&site).await, 21);
    let mailed: Vec<String> = site.state.mailer.sign_in_codes().into_iter().map(|(to, _)| to).collect();
    assert_eq!(mailed, ["new@example.test", "ana@example.test"]);
    // Both read the same page, which tells nothing about who has an account
    // and promises a mail only to someone who has one.
    assert!(code_page(&held).ends_with("notice=code_for_accounts"), "{}", location(&held));
    assert_eq!(location(&held), location(&known).replace("ana%40", "newer%40"));
    let page = text(site.get(&location(&held), "").await).await;
    for part in [
        " has a Buwiz account, we sent it a 6-digit code.",
        "send codes to new addresses right now",
        "A code works for 10 minutes.",
        "Have an account and no code? Check spam, or",
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    // Nor does a countdown run for a code that may not have been sent.
    for part in ["We sent", "Code expires in", "data-expires-at"] {
        assert!(!page.contains(part), "{part}: {page}");
    }
    // Nor does the page say so, or count down, after a try at a code as its
    // form posts it.
    let expires = hidden(&page, "expires");
    let form = format!("email=newer%40example.test&code=123456&expires={expires}");
    let tried = site.post("/auth/email/verify", "", &form).await;
    assert!(code_page(&tried).ends_with("notice=code_invalid"), "{}", location(&tried));
    let page = text(site.get(&location(&tried), "").await).await;
    for part in
        ["Enter the 6-digit code for ", "A code works for 10 minutes.", "Have an account and no code? Check spam, or"]
    {
        assert!(page.contains(part), "{part}: {page}");
    }
    for part in ["We sent", "we sent", "Code expire", "data-expires-at"] {
        assert!(!page.contains(part), "{part}: {page}");
    }
    // The one who was mailed nothing is counted, and staff are told.
    assert_eq!(site.state.sign_in_guard.refusals_this_hour().web_by_cap, 1);
    let mut notices = site.state.mailer.notices();
    for _ in 0..100 {
        if !notices.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        notices = site.state.mailer.notices();
    }
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].to, STAFF);
    assert_eq!(notices[0].subject, "Web sign-in: the unused codes are at their limit, new addresses get none");
    assert!(notices[0].text.contains("(20 an hour, 60 a day)"), "{}", notices[0].text);
}

/// What the next post reads tells nothing about the last one's address: a
/// code takes its place whether the address has an account or not, until
/// somebody signs in with it.
#[sqlx::test(migrations = "./migrations")]
async fn the_last_place_goes_the_same_with_an_account_and_without(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person("ana@example.test").await;
    for email in ["ana", "new"] {
        sqlx::query("DELETE FROM email_codes").execute(&site.db).await.unwrap();
        strangers_codes(&site, 19, "5 minutes").await;
        let sent = ask(&site, &format!("email={email}%40example.test"), None).await;
        assert!(code_page(&sent).ends_with("notice=code_sent"), "{email}: {}", location(&sent));
        let held = ask(&site, "email=next%40example.test", None).await;
        assert!(code_page(&held).ends_with("notice=code_for_accounts"), "{email}: {}", location(&held));
        // Signed in: the place is free again.
        let (to, code) = site.state.mailer.sign_in_codes().pop().unwrap();
        assert_eq!(to, format!("{email}@example.test"));
        let signed_in = site.post("/auth/email/verify", "", &format!("email={email}%40example.test&code={code}")).await;
        assert!(signed_in.headers().contains_key(header::SET_COOKIE), "{email}: {}", location(&signed_in));
        let sent = ask(&site, "email=next%40example.test", None).await;
        assert!(code_page(&sent).ends_with("notice=code_sent"), "{email}: {}", location(&sent));
    }
}

/// Once somebody signed in, none of the codes their address asked for before
/// takes a place any more, the one a newer one replaced included.
#[sqlx::test(migrations = "./migrations")]
async fn a_sign_in_frees_every_code_its_address_asked_for(db: PgPool) {
    let site = Site::with_mailbox(db);
    strangers_codes(&site, 18, "5 minutes").await;
    for _ in 0..2 {
        let sent = ask(&site, "email=new%40example.test", None).await;
        assert!(code_page(&sent).ends_with("notice=code_sent"), "{}", location(&sent));
    }
    let held = ask(&site, "email=next0%40example.test", None).await;
    assert!(code_page(&held).ends_with("notice=code_for_accounts"), "{}", location(&held));
    let (_, code) = site.state.mailer.sign_in_codes().pop().unwrap();
    let signed_in = site.post("/auth/email/verify", "", &format!("email=new%40example.test&code={code}")).await;
    assert!(signed_in.headers().contains_key(header::SET_COOKIE), "{}", location(&signed_in));
    for (email, notice) in [("next0", "code_sent"), ("next1", "code_sent"), ("next2", "code_for_accounts")] {
        let sent = ask(&site, &format!("email={email}%40example.test"), None).await;
        assert!(code_page(&sent).ends_with(&format!("notice={notice}")), "{email}: {}", location(&sent));
    }
}

/// A code that could not be mailed is taken back, so it takes no place. The
/// page says that it went wrong, the same for every address.
#[sqlx::test(migrations = "./migrations")]
async fn a_code_that_could_not_be_mailed_takes_no_place(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person("ana@example.test").await;
    strangers_codes(&site, 19, "5 minutes").await;
    site.state.mailer.fail_sign_in_codes(true);
    for email in ["ana", "new"] {
        let failed = ask(&site, &format!("email={email}%40example.test"), None).await;
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR, "{email}");
        assert_eq!(codes(&site).await, 19, "{email}");
    }
    site.state.mailer.fail_sign_in_codes(false);
    let sent = ask(&site, "email=new%40example.test", None).await;
    assert!(code_page(&sent).ends_with("notice=code_sent"), "{}", location(&sent));
}

/// At the limit a mail that could not be sent does not show: no mail is
/// tried for an address without an account, and both read the same page.
#[sqlx::test(migrations = "./migrations")]
async fn at_the_limit_a_failing_mail_does_not_show(db: PgPool) {
    let site = Site::with_mailbox(db);
    site.person("ana@example.test").await;
    strangers_codes(&site, 20, "5 minutes").await;
    site.state.mailer.fail_sign_in_codes(true);
    let known = ask(&site, "email=ana%40example.test", None).await;
    let held = ask(&site, "email=new%40example.test", None).await;
    assert!(code_page(&known).ends_with("notice=code_for_accounts"), "{}", location(&known));
    assert_eq!(location(&held), location(&known).replace("ana%40", "new%40"));
    assert_eq!(codes(&site).await, 20, "the code that was not mailed is gone");
}

/// Codes for a PIN reset or for deleting an account are asked for by
/// people who are signed in: they take no place in the form's limit.
#[sqlx::test(migrations = "./migrations")]
async fn codes_that_do_not_sign_in_take_no_place(db: PgPool) {
    let site = Site::with_mailbox(db);
    for purpose in ["pin_reset", "delete", "copy_address"] {
        codes_for(&site, purpose, 20, "5 minutes").await;
    }
    let sent = ask(&site, "email=new%40example.test", None).await;
    assert!(code_page(&sent).ends_with("notice=code_sent"), "{}", location(&sent));
    assert_eq!(site.state.mailer.sign_in_codes().len(), 1);
}

/// At the limit a post counts against its network whoever it is for: so the
/// network's count tells nothing about who has an account either.
#[sqlx::test(migrations = "./migrations")]
async fn at_the_limit_a_post_counts_against_its_network_whoever_it_is_for(db: PgPool) {
    let site = Site::with_mailbox(db);
    for n in 0..10 {
        site.person(&format!("known{n}@example.test")).await;
    }
    strangers_codes(&site, 20, "5 minutes").await;
    for (who, from) in [("known", "203.0.113.5"), ("new", "198.51.100.4")] {
        for n in 0..10 {
            let sent = ask(&site, &format!("email={who}{n}%40example.test"), Some(from)).await;
            assert!(code_page(&sent).ends_with("notice=code_for_accounts"), "{who}{n}: {}", location(&sent));
        }
        let refused = ask(&site, &format!("email={who}0%40example.test"), Some(from)).await;
        assert!(refused_with(&refused, "code_network_too_many"), "{who}: {}", location(&refused));
    }
    assert_eq!(site.state.mailer.sign_in_codes().len(), 10, "the ten with an account");
}

#[sqlx::test(migrations = "./migrations")]
async fn new_addresses_share_a_daily_limit_too(db: PgPool) {
    let site = Site::new(db);
    // Spread over the day, so no hour is full; codes older than a day
    // do not count.
    strangers_codes(&site, 59, "2 hours").await;
    strangers_codes(&site, 30, "25 hours").await;
    let sent = ask(&site, "email=new%40example.test", None).await;
    assert!(location(&sent).starts_with("/login/verify"), "{}", location(&sent));
    assert_eq!(codes(&site).await, 90);
    let held = ask(&site, "email=newer%40example.test", None).await;
    assert!(code_page(&held).ends_with("notice=code_for_accounts"), "{}", location(&held));
    assert_eq!(codes(&site).await, 90);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_post_that_mails_nothing_does_not_use_up_its_networks_hour(db: PgPool) {
    let site = Site::new(db);
    let from = Some("203.0.113.5");
    // Five codes for one address, then that address is at its own limit.
    for n in 0..5 {
        let sent = ask(&site, "email=ana%40example.test", from).await;
        assert!(location(&sent).starts_with("/login/verify"), "{n}: {}", location(&sent));
    }
    for _ in 0..12 {
        let refused = ask(&site, "email=ana%40example.test", from).await;
        assert!(refused_with(&refused, "code_too_many"), "{}", location(&refused));
    }
    // The network still has the other five of its ten.
    for n in 0..5 {
        let sent = ask(&site, &format!("email=person{n}%40example.test"), from).await;
        assert!(location(&sent).starts_with("/login/verify"), "{n}: {}", location(&sent));
    }
    let refused = ask(&site, "email=person5%40example.test", from).await;
    assert!(refused_with(&refused, "code_network_too_many"), "{}", location(&refused));
}
