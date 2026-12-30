//! The person behind a personal TIN (docs/accounts.md, "Personal details"):
//! the boxes on the site's forms, the `person` of the app's calls, how the
//! details are kept and when they go.

mod common;

use axum::body::Body;
use axum::http::{Method, Request, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::Part::{File, Text};
use common::*;

const PERSONAL: [(&str, Part); 5] = [
    ("kind", Text("personal")),
    ("tin", Text("123456789")),
    ("registered_name", Text("SANTOS, ANA MARIE")),
    ("tin_id", File("id.png", PNG)),
    ("selfie", File("me.png", PNG)),
];

/// [`PERSON`] with `field` left out, or changed.
fn person_but(field: &str, value: Option<&'static str>) -> Vec<(&'static str, Part)> {
    PERSON
        .iter()
        .filter_map(|(name, usual)| {
            let kept = if *name == field { value } else { Some(*usual) };
            kept.map(|kept| (*name, Text(kept)))
        })
        .collect()
}

fn with(base: &[(&'static str, Part)], more: Vec<(&'static str, Part)>) -> Vec<(&'static str, Part)> {
    base.iter().copied().chain(more).collect()
}

async fn api(site: &Site, method: Method, path: &str, token: &str, body: Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = site.send(request).await;
    let status = response.status().as_u16();
    let text = text(response).await;
    (status, serde_json::from_str(&text).unwrap_or(json!({ "raw": text })))
}

async fn put_paper(site: &Site, token: &str, claim: Uuid, kind: &str) {
    let request = Request::put(format!("/api/tax-profiles/{claim}/documents/{kind}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(PNG))
        .unwrap();
    assert_eq!(site.send(request).await.status(), 200);
}

/// The details as the app reads them on the claim.
async fn person(site: &Site, token: &str, claim: Uuid) -> Value {
    let (status, answer) = api(site, Method::GET, &format!("/api/tax-profiles/{claim}"), token, json!({})).await;
    assert_eq!(status, 200, "{answer}");
    answer["profile"]["verification"]["person"].clone()
}

async fn kept(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM claim_people").fetch_one(db).await.unwrap()
}

fn ana() -> Value {
    json!({
        "first_name": "Ana Marie", "middle_name": "Reyes", "no_middle_name": false, "last_name": "Santos",
        "name_suffix": "none", "gender": "female", "birth_date": "1990-01-15"
    })
}

/// The site asks for every detail of a personal TIN, keeps them sealed, and
/// drops them once the claim is decided.
#[sqlx::test(migrations = "./migrations")]
async fn a_personal_claim_needs_every_detail_and_drops_them_when_decided(db: PgPool) {
    let site = Site::new(db.clone());
    let (owner, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let page = text(site.get("/tins/new", &cookie).await).await;
    for (name, _) in PERSON {
        assert!(page.contains(&format!("name=\"{name}\"")), "{name} has no box");
    }
    assert!(page.contains("name=\"no_middle_name\""));

    let refused = site.upload_as_is("/tins/claims", &cookie, &PERSONAL).await;
    assert_eq!(location(&refused), "/tins/new?notice=person_details_missing");
    for (name, _) in PERSON {
        let parts = with(&PERSONAL, person_but(name, None));
        let refused = site.upload_as_is("/tins/claims", &cookie, &parts).await;
        assert_eq!(location(&refused), "/tins/new?notice=person_details_missing", "{name}");
    }
    let future = with(&PERSONAL, person_but("birth_date", Some("2999-01-01")));
    let refused = site.upload_as_is("/tins/claims", &cookie, &future).await;
    assert_eq!(location(&refused), "/tins/new?notice=person_details_missing");
    assert_eq!(kept(&db).await, 0);

    // The ticked box wins over a name left in the other.
    let mut parts = with(&PERSONAL, person_but("name_suffix", Some("jr")));
    parts.push(("no_middle_name", Text("1")));
    assert_eq!(location(&site.upload_as_is("/tins/claims", &cookie, &parts).await), "/tins?notice=claim_submitted");
    let claim = site.newest_claim(owner).await;
    let token = app_token(&db, owner).await;
    let read = person(&site, &token, claim).await;
    assert_eq!((&read["middle_name"], &read["no_middle_name"]), (&Value::Null, &json!(true)));
    assert_eq!(read["name_suffix"], "jr");
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM claim_people").fetch_one(&db).await.unwrap();
    assert!(!sealed.windows(6).any(|bytes| bytes == b"Santos"), "the details are sealed");

    site.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=approve").await;
    assert_eq!(site.claim_status(claim).await, "approved");
    assert_eq!(kept(&db).await, 0);
    assert_eq!(person(&site, &token, claim).await, Value::Null);
}

/// A business TIN has no such details, and "Skip for now" keeps them only
/// when they are whole; the verify page asks for them with the papers.
#[sqlx::test(migrations = "./migrations")]
async fn a_business_tin_has_none_and_a_skipped_one_is_asked_later(db: PgPool) {
    let site = Site::new(db.clone());
    let (owner, cookie) = site.person("ana@example.test").await;
    let business = [
        ("kind", Text("business")),
        ("tin", Text("987654321")),
        ("registered_name", Text("CORA TRADING INC.")),
        ("form_2303", File("2303.pdf", PDF)),
        ("government_id", File("id.png", PNG)),
    ];
    assert_eq!(location(&site.upload("/tins/claims", &cookie, &business).await), "/tins?notice=claim_submitted");
    assert_eq!(kept(&db).await, 0);

    let half = with(&PERSONAL, person_but("gender", None));
    assert_eq!(location(&site.upload_as_is("/tins/claims?skip=1", &cookie, &half).await), "/tins?notice=tin_saved");
    let claim: Uuid = sqlx::query_scalar("SELECT id FROM tin_claims WHERE account_id = $1 AND status = 'unverified'")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kept(&db).await, 0);

    let papers = format!("/tins/claims/{claim}/papers");
    let refused = site.upload_as_is(&papers, &cookie, &PERSONAL[2..]).await;
    assert_eq!(location(&refused), format!("/tins/claims/{claim}/verify?notice=person_details_missing"));
    let whole = with(&PERSONAL[2..], person_but("", None));
    assert_eq!(location(&site.upload_as_is(&papers, &cookie, &whole).await), "/tins?notice=claim_submitted");
    let token = app_token(&db, owner).await;
    assert_eq!(person(&site, &token, claim).await, ana());
}

/// The app may leave `person` out. Staff can send such a claim back for the
/// details, and it comes back only with them, from the app or the site.
#[sqlx::test(migrations = "./migrations")]
async fn staff_can_ask_an_apps_claim_for_the_details(db: PgPool) {
    let site = Site::new(db.clone());
    let (owner, cookie) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let token = app_token(&db, owner).await;
    let add = json!({"kind": "personal", "tin": "123456789", "registered_name": "SANTOS, ANA MARIE"});
    let (status, answer) = api(&site, Method::POST, "/api/tax-profiles", &token, add).await;
    assert_eq!(status, 201, "{answer}");
    let claim: Uuid = answer["profile"]["id"].as_str().unwrap().parse().unwrap();
    put_paper(&site, &token, claim, "tin_id").await;
    put_paper(&site, &token, claim, "selfie").await;
    let send = format!("/api/tax-profiles/{claim}/send-for-review");
    assert_eq!(api(&site, Method::POST, &send, &token, json!({})).await.0, 200);
    assert_eq!(person(&site, &token, claim).await, Value::Null);

    let decide = format!("/staff/claims/{claim}/decision");
    site.post(&decide, &staff, "decision=fix&reasons=person_details_missing").await;
    let (_, answer) = api(&site, Method::GET, &format!("/api/tax-profiles/{claim}"), &token, json!({})).await;
    let reason = &answer["profile"]["verification"]["fix"]["reasons"][0];
    assert_eq!(reason["code"], "person_details_missing");
    assert!(reason["message"].as_str().unwrap().contains("Buwiz website or in the newest Buwiz Forms app"));

    // Another change does not stand in for them.
    let renamed = json!({"registered_name": "SANTOS, ANA"});
    let (status, answer) = api(&site, Method::POST, &send, &token, renamed).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("person_details_missing")));
    let resend = format!("/tins/claims/{claim}/resend");
    let name = [("registered_name", Text("SANTOS, ANA"))];
    let back = format!("/tins/claims/{claim}/fix?notice=person_details_missing");
    assert_eq!(location(&site.upload_as_is(&resend, &cookie, &name).await), back);

    let mut bad = ana();
    bad["gender"] = json!("x");
    let (status, answer) = api(&site, Method::POST, &send, &token, json!({ "person": bad })).await;
    assert_eq!((status, &answer["error"]["code"], &answer["field"]), (400, &json!("bad_field"), &json!("gender")));
    let (status, answer) = api(&site, Method::POST, &send, &token, json!({ "person": ana() })).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(person(&site, &token, claim).await, ana());

    // Sent back once more: the same details are no change, new ones are, on
    // the site too, and its form shows what the claim has.
    site.post(&decide, &staff, "decision=fix&reasons=person_details_missing").await;
    let (status, answer) = api(&site, Method::POST, &send, &token, json!({ "person": ana() })).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("fix_needs_change")));
    let page = text(site.get(&format!("/tins/claims/{claim}/fix"), &cookie).await).await;
    assert!(page.contains("value=\"Ana Marie\""), "{page}");
    let same_name = [("registered_name", Text("SANTOS, ANA MARIE"))];
    let changed = with(&same_name, person_but("last_name", Some("Santos-Cruz")));
    assert_eq!(location(&site.upload_as_is(&resend, &cookie, &changed).await), "/tins?notice=claim_resent");
    assert_eq!(person(&site, &token, claim).await["last_name"], "Santos-Cruz");
}

/// "Personal details missing" is a reason for a personal TIN only.
#[sqlx::test(migrations = "./migrations")]
async fn staff_ask_only_a_personal_claim_for_the_details(db: PgPool) {
    const REASON: &str = "value=\"person_details_missing\"";
    let site = Site::new(db);
    let (ana, _) = site.person("ana@example.test").await;
    let (_, staff) = site.person(STAFF).await;
    let claim = add_claim(&site.db, ana, "223456789", "pending").await;
    let page = format!("/staff/claims/{claim}");
    let decide = format!("{page}/decision");
    let shown = text(site.get(&page, &staff).await).await;
    assert!(shown.contains("value=\"authority_missing\"") && !shown.contains(REASON), "{shown}");
    let refused = site.post(&decide, &staff, "decision=fix&reasons=person_details_missing").await;
    assert!(location(&refused).ends_with("notice=person_not_asked"), "{}", location(&refused));
    assert_eq!(site.claim_status(claim).await, "pending");

    sqlx::query("UPDATE tin_claims SET kind = 'personal' WHERE id = $1").bind(claim).execute(&site.db).await.unwrap();
    assert!(text(site.get(&page, &staff).await).await.contains(REASON));
    site.post(&decide, &staff, "decision=fix&reasons=person_details_missing").await;
    assert_eq!(site.claim_status(claim).await, "needs_fix");
}

/// `person` on adding a TIN: kept for a personal one, refused for a
/// business one or when a part is wrong, and a draft goes after 30 days.
#[sqlx::test(migrations = "./migrations")]
async fn the_app_can_add_a_tin_with_its_person(db: PgPool) {
    let site = Site::new(db.clone());
    let (owner, _) = site.person("ana@example.test").await;
    let token = app_token(&db, owner).await;
    let add = |kind: &str, person: Value| json!({"kind": kind, "tin": "123456789", "registered_name": "SANTOS, ANA MARIE", "person": person});
    let (status, answer) = api(&site, Method::POST, "/api/tax-profiles", &token, add("business", ana())).await;
    assert_eq!((status, &answer["error"]["code"]), (400, &json!("person_not_asked")));
    let mut both = ana();
    both["no_middle_name"] = json!(true);
    let (status, answer) = api(&site, Method::POST, "/api/tax-profiles", &token, add("personal", both)).await;
    assert_eq!((status, &answer["field"]), (400, &json!("no_middle_name")));
    let (status, answer) = api(&site, Method::POST, "/api/tax-profiles", &token, add("personal", ana())).await;
    assert_eq!(status, 201, "{answer}");
    let claim: Uuid = answer["profile"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(person(&site, &token, claim).await, ana());

    buwiz_cloud::account::person::upkeep(&db).await.unwrap();
    assert_eq!(kept(&db).await, 1);
    sqlx::query("UPDATE claim_people SET typed_at = now() - interval '31 days'").execute(&db).await.unwrap();
    buwiz_cloud::account::person::upkeep(&db).await.unwrap();
    assert_eq!(kept(&db).await, 0);
}

/// (action, who) of the checks with the BIR in an account's history.
async fn bir_lines(db: &PgPool, account: Uuid) -> Vec<(String, String)> {
    let lines = claim_audit_lines(db, account).await;
    lines.into_iter().filter(|line| line.0.starts_with("bir_")).map(|line| (line.0, line.2)).collect()
}

/// A name with a quote, an ampersand and a less-than sign is shown whole, and
/// its Copy button holds it as typed.
#[sqlx::test(migrations = "./migrations")]
async fn staff_copy_a_name_with_marks_as_it_was_typed(db: PgPool) {
    const NAME: &str = "Ana \"Nena\" & Lia <Marie";
    let site = Site::new(db);
    let (_, support) = site.staff_with_role("support@example.test", "support").await;
    let (ana, cookie) = site.person("ana@example.test").await;
    let named = PERSON.map(|(name, value)| (name, Part::Text(if name == "first_name" { NAME } else { value })));
    let parts: Vec<(&str, Part)> = PERSONAL.iter().copied().chain(named).collect();
    site.upload("/tins/claims", &cookie, &parts).await;
    let claim = site.newest_claim(ana).await;
    let shown = text(site.get(&format!("/staff/claims/{claim}"), &support).await).await;

    // The value as a browser reads it: up to the closing quote, unescaped.
    let read = |escaped: &str| {
        [("&quot;", "\""), ("&#34;", "\""), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")]
            .iter()
            .fold(escaped.to_owned(), |text, (mark, plain)| text.replace(mark, plain))
    };
    let copied: Vec<String> =
        shown.split("data-copy=\"").skip(1).map(|rest| read(rest.split('"').next().unwrap())).collect();
    assert!(copied.iter().any(|value| value == NAME), "{copied:?}");
    let shown_as: Vec<String> =
        shown.split("<span>").skip(1).map(|rest| read(rest.split('<').next().unwrap())).collect();
    assert!(shown_as.iter().any(|value| value == NAME), "{shown_as:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_copy_the_details_and_record_the_birs_answer(db: PgPool) {
    let site = Site::new(db);
    let (_, support) = site.staff_with_role("support@example.test", "support").await;
    let (ana, cookie) = site.person("ana@example.test").await;
    site.upload("/tins/claims", &cookie, &PERSONAL).await;
    let claim = site.newest_claim(ana).await;
    let page = format!("/staff/claims/{claim}");
    let shown = text(site.get(&page, &support).await).await;
    for copied in ["123456789", "Ana Marie", "Reyes", "Santos", "1990-01-15"] {
        assert!(shown.contains(&format!("data-copy=\"{copied}\"")), "{copied}: {shown}");
    }
    assert!(shown.contains("Female") && shown.contains("N/A"), "{shown}");
    assert!(!shown.contains("has not typed their personal details") && !shown.contains("Not asked"), "{shown}");

    // Nobody but staff, and only one of the two answers.
    let check = format!("{page}/bir-check");
    assert_eq!(site.post(&check, &cookie, "result=match").await.status(), 404);
    assert_eq!(site.post(&check, &support, "result=maybe").await.status(), 400);
    assert_eq!(bir_lines(&site.db, ana).await, []);

    let saved = format!("{page}?notice=bir_check_saved");
    assert_eq!(location(&site.post(&check, &support, "result=differs").await), saved);
    assert_eq!(location(&site.post(&check, &support, "result=match").await), saved);
    let by = "support@example.test".to_owned();
    assert_eq!(
        bir_lines(&site.db, ana).await,
        [("bir_differs".to_owned(), by.clone()), ("bir_matched".to_owned(), by)]
    );
    assert_eq!(site.claim_status(claim).await, "pending", "the answer decides nothing");
    let shown = text(site.get(&page, &support).await).await;
    assert!(shown.contains("Does not match at the BIR") && shown.contains("Matches at the BIR"), "{shown}");
    assert!(!shown.contains("check again"), "{shown}");

    // The person's own change comes after both.
    sqlx::query("UPDATE claim_people SET typed_at = now() + interval '1 minute' WHERE claim_id = $1")
        .bind(claim)
        .execute(&site.db)
        .await
        .unwrap();
    let shown = text(site.get(&page, &support).await).await;
    assert_eq!(shown.matches("check again").count(), 2, "{shown}");

    // Decided: no more checks, and the details are gone from the page.
    site.post(&format!("{page}/decision"), &support, "decision=approve").await;
    assert_eq!(location(&site.post(&check, &support, "result=match").await), format!("{page}?notice=already_decided"));
    let shown = text(site.get(&page, &support).await).await;
    assert!(!shown.contains("Check with the BIR") && !shown.contains("Ana Marie\""), "{shown}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_claim_without_details_says_so_and_support_leave_their_own(db: PgPool) {
    let site = Site::new(db);
    let (support_id, support) = site.staff_with_role("support@example.test", "support").await;
    let (ana, _) = site.person("ana@example.test").await;
    let business = add_claim(&site.db, ana, "223456789", "pending").await;
    let shown = text(site.get(&format!("/staff/claims/{business}"), &support).await).await;
    assert!(shown.contains("Check with the BIR") && shown.contains("Registered name"), "{shown}");
    assert!(!shown.contains("has not typed their personal details"), "{shown}");

    sqlx::query("UPDATE tin_claims SET kind = 'personal' WHERE id = $1")
        .bind(business)
        .execute(&site.db)
        .await
        .unwrap();
    let shown = text(site.get(&format!("/staff/claims/{business}"), &support).await).await;
    assert!(shown.contains("has not typed their personal details"), "{shown}");

    let own = add_claim(&site.db, support_id, "323456789", "pending").await;
    let page = format!("/staff/claims/{own}");
    assert!(!text(site.get(&page, &support).await).await.contains("The BIR says it matches"));
    let response = site.post(&format!("{page}/bir-check"), &support, "result=match").await;
    assert_eq!(location(&response), format!("{page}?notice=own_claim"));
    assert_eq!(bir_lines(&site.db, support_id).await, []);
}

/// Without `CLAIM_PERSON` nobody is asked, what is sent all the same is not kept, and
/// staff record no check with the BIR: nothing holds the release before off.
#[sqlx::test(migrations = "./migrations")]
async fn off_no_detail_is_asked_or_kept(db: PgPool) {
    let site = Site::with_config(db.clone(), |config| config.claim_person = false);
    let (owner, cookie) = site.person("ana@example.test").await;
    let (staff_id, staff) = site.person(STAFF).await;
    let token = app_token(&db, owner).await;
    assert!(!text(site.get("/tins/new", &cookie).await).await.contains("name=\"birth_date\""));

    // The app reads whether to ask.
    let list = "/api/tax-profiles?include=all";
    assert_eq!(api(&site, Method::GET, list, &token, json!({})).await.1.get("takes_person"), None);
    let on = Site::new(db.clone());
    assert_eq!(api(&on, Method::GET, list, &token, json!({})).await.1["takes_person"], true);

    // Added on the site, with and without the details.
    let details = || PERSON.iter().map(|&(name, value)| (name, Text(value))).collect::<Vec<_>>();
    assert_eq!(location(&site.upload_as_is("/tins/claims", &cookie, &PERSONAL).await), "/tins?notice=claim_submitted");
    let claim = site.newest_claim(owner).await;
    let mut other = with(&PERSONAL, details());
    other[1] = ("tin", Text("123456780"));
    assert_eq!(location(&site.upload_as_is("/tins/claims", &cookie, &other).await), "/tins?notice=claim_submitted");

    // Saved without papers, by the app with its person, and verified on the site.
    let add = json!({"kind": "personal", "tin": "123456781", "registered_name": "SANTOS, ANA MARIE", "person": ana()});
    let (status, answer) = api(&site, Method::POST, "/api/tax-profiles", &token, add).await;
    assert_eq!(status, 201, "{answer}");
    let later: Uuid = answer["profile"]["id"].as_str().unwrap().parse().unwrap();
    assert!(!text(site.get(&format!("/tins/claims/{later}/verify"), &cookie).await).await.contains("birth_date"));
    let papers = with(&PERSONAL[2..], details());
    let sent = site.upload_as_is(&format!("/tins/claims/{later}/papers"), &cookie, &papers).await;
    assert_eq!(location(&sent), "/tins?notice=claim_submitted");

    // Staff cannot ask for them, and the BIR check and its helper wait.
    let page = text(site.get(&format!("/staff/claims/{claim}"), &staff).await).await;
    assert!(!page.contains("Check with the BIR") && !page.contains("person_details_missing"));
    let check = site.post(&format!("/staff/claims/{claim}/bir-check"), &staff, "result=match").await;
    assert_eq!(check.status(), 404);
    let decide = format!("/staff/claims/{claim}/decision");
    site.post(&decide, &staff, "decision=fix&reasons=person_details_missing").await;
    assert_eq!(site.claim_status(claim).await, "pending");
    let helper = app_token(&db, staff_id).await;
    sqlx::query("UPDATE oauth_grants SET scope = 'tin_check' WHERE account_id = $1")
        .bind(staff_id)
        .execute(&db)
        .await
        .unwrap();
    let waiting = api(&site, Method::GET, "/api/staff/claims/waiting", &helper, json!({})).await;
    assert_eq!((waiting.0, &waiting.1["error"]["code"]), (403, &json!("tin_check_off")), "{}", waiting.1);

    // Sent back for something else, the details that come along are left out too.
    site.post(&decide, &staff, "decision=fix&reasons=name_mismatch").await;
    assert!(!text(site.get(&format!("/tins/claims/{claim}/fix"), &cookie).await).await.contains("birth_date"));
    let send = format!("/api/tax-profiles/{claim}/send-for-review");
    let fixed = json!({ "registered_name": "SANTOS, ANA", "person": ana() });
    assert_eq!(api(&site, Method::POST, &send, &token, fixed).await.0, 200);
    assert_eq!(kept(&db).await, 0);
    let lines: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM claim_audit WHERE action IN ('tin_check_read', 'bir_matched', 'bir_differs')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(lines, 0);
}

/// Who was asked for them while it was on can still send them once it is off.
#[sqlx::test(migrations = "./migrations")]
async fn a_claim_asked_for_them_takes_them_with_the_switch_off(db: PgPool) {
    let on = Site::new(db.clone());
    let off = Site::with_config(db.clone(), |config| config.claim_person = false);
    let (owner, cookie) = on.person("ana@example.test").await;
    let (_, staff) = on.person(STAFF).await;
    off.upload_as_is("/tins/claims", &cookie, &PERSONAL).await;
    let claim = on.newest_claim(owner).await;
    on.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=person_details_missing").await;
    let fix = format!("/tins/claims/{claim}/fix");
    assert!(text(off.get(&fix, &cookie).await).await.contains("name=\"birth_date\""));
    let details = PERSON.iter().map(|&(name, value)| (name, Text(value))).collect();
    let parts = with(&[("registered_name", Text("SANTOS, ANA MARIE"))], details);
    let sent = off.upload_as_is(&format!("/tins/claims/{claim}/resend"), &cookie, &parts).await;
    assert_eq!(location(&sent), "/tins?notice=claim_resent");
    assert_eq!(kept(&db).await, 1);

    // A TIN saved with them while it was on takes them with its papers too.
    let token = app_token(&db, owner).await;
    let add = json!({"kind": "personal", "tin": "123456781", "registered_name": "SANTOS, ANA MARIE", "person": ana()});
    let (_, answer) = api(&on, Method::POST, "/api/tax-profiles", &token, add).await;
    let later: Uuid = answer["profile"]["id"].as_str().unwrap().parse().unwrap();
    assert!(
        text(off.get(&format!("/tins/claims/{later}/verify"), &cookie).await).await.contains("value=\"1990-01-15\"")
    );
    let papers = with(&PERSONAL[2..], person_but("last_name", Some("Santos-Cruz")));
    let sent = off.upload_as_is(&format!("/tins/claims/{later}/papers"), &cookie, &papers).await;
    assert_eq!(location(&sent), "/tins?notice=claim_submitted");
    assert_eq!(person(&off, &token, later).await["last_name"], "Santos-Cruz");

    // A check staff recorded stays on the page.
    on.post(&format!("/staff/claims/{claim}/bir-check"), &staff, "result=differs&note=Other+name").await;
    let page = text(off.get(&format!("/staff/claims/{claim}"), &staff).await).await;
    assert!(page.contains("Does not match at the BIR"), "{page}");

    // Staff read them without a check to record, and the person can correct them.
    let page = text(off.get(&format!("/staff/claims/{claim}"), &staff).await).await;
    assert!(page.contains("Reyes") && !page.contains("/bir-check"));
    off.post(&format!("/staff/claims/{claim}/decision"), &staff, "decision=fix&reasons=name_mismatch").await;
    assert!(text(off.get(&fix, &cookie).await).await.contains("value=\"1990-01-15\""));
    let mut right = ana();
    right["birth_date"] = json!("1990-01-16");
    let send = format!("/api/tax-profiles/{claim}/send-for-review");
    assert_eq!(api(&off, Method::POST, &send, &token, json!({ "person": right })).await.0, 200);
    assert_eq!(person(&off, &token, claim).await["birth_date"], "1990-01-16");
}
