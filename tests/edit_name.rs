//! Staff correct the name on a claim: Admins, and the Support members an
//! Admin allowed. It decides nothing, and the history keeps both names.

mod common;

use axum::http::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

const FORM: &str = "registered_name=Juan+Santos+Dela+Cruz&trade_name=&reason=ID+shows+the+person";

async fn names(db: &PgPool, claim: Uuid) -> (String, Option<String>, String) {
    sqlx::query_as("SELECT registered_name, trade_name, status FROM tin_claims WHERE id = $1")
        .bind(claim)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn named(db: &PgPool, account: Uuid, root: &str, status: &str) -> Uuid {
    let claim = add_claim(db, account, root, status).await;
    sqlx::query("UPDATE tin_claims SET registered_name = 'Sampaguita Travel' WHERE id = $1")
        .bind(claim)
        .execute(db)
        .await
        .unwrap();
    claim
}

#[sqlx::test(migrations = "./migrations")]
async fn an_admin_corrects_the_name_and_the_app_reads_it(db: PgPool) {
    let site = Site::new(db);
    let (juan, own_cookie) = site.person("juan@example.test").await;
    let (_, boss) = site.staff_with_role("boss@example.test", "admin").await;
    let token = app_token(&site.db, juan).await;

    for (root, status) in [("000123453", "pending"), ("000123454", "needs_fix"), ("000123455", "approved")] {
        let claim = named(&site.db, juan, root, status).await;
        let page = format!("/staff/claims/{claim}");
        let shown = text(site.get(&page, &boss).await).await;
        assert!(shown.contains(&format!("action=\"{page}/name\"")), "{status}: {shown}");
        assert!(shown.contains("value=\"Sampaguita Travel\""), "{status}: {shown}");
        let response = site.post(&format!("{page}/name"), &boss, FORM).await;
        assert_eq!(location(&response), format!("{page}?notice=name_edited"), "{status}");
        // The claim stands where it stood.
        let now = names(&site.db, claim).await;
        assert_eq!(now, ("Juan Santos Dela Cruz".to_owned(), None, status.to_owned()));
        let list = profiles(&site, &token, "/api/tax-profiles?include=all").await;
        let row = list["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tin"].as_str().unwrap().replace('-', "").starts_with(root))
            .unwrap_or_else(|| panic!("{status}: {list}"));
        assert_eq!(row["registered_name"], "Juan Santos Dela Cruz", "{status}");
    }

    let lines = account_audit_lines(&site.db, juan).await;
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0],
        (
            "name_edited".to_owned(),
            Some("Sampaguita Travel".to_owned()),
            Some("Juan Santos Dela Cruz".to_owned()),
            "boss@example.test".to_owned(),
            "web".to_owned(),
            Some("ID shows the person".to_owned())
        )
    );
    let history = text(site.get(&format!("/staff/users/{juan}"), &boss).await).await;
    assert!(
        history.contains(
            "Staff boss@example.test changed the name on ***-***-453-00000 from “Sampaguita Travel” to \
             “Juan Santos Dela Cruz”: ID shows the person"
        ),
        "{history}"
    );
    let overview = text(site.get("/staff", &boss).await).await;
    assert!(overview.contains("corrected the name on"), "{overview}");
    // The reason is for staff.
    assert!(!text(site.get("/tins", &own_cookie).await).await.contains("ID shows the person"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_trade_name_stays_changes_or_goes_as_the_form_says(db: PgPool) {
    let site = Site::new(db);
    let (juan, _) = site.person("juan@example.test").await;
    let (_, boss) = site.staff_with_role("boss@example.test", "admin").await;
    let claim = named(&site.db, juan, "000123453", "pending").await;
    let path = format!("/staff/claims/{claim}/name");
    site.post(&path, &boss, "registered_name=Juan&trade_name=Sampaguita&reason=Moved").await;
    assert_eq!(names(&site.db, claim).await.1.as_deref(), Some("Sampaguita"));
    let page = text(site.get(&format!("/staff/claims/{claim}"), &boss).await).await;
    assert!(page.contains("name=\"trade_name\"") && page.contains("value=\"Sampaguita\""), "{page}");
    site.post(&path, &boss, "registered_name=Juan&trade_name=&reason=None").await;
    assert_eq!(names(&site.db, claim).await.1, None);
    let lines = account_audit_lines(&site.db, juan).await;
    assert_eq!(lines[1].1.as_deref(), Some("Juan (trade name Sampaguita)"));
    assert_eq!(lines[1].2.as_deref(), Some("Juan"));
}

#[sqlx::test(migrations = "./migrations")]
async fn support_needs_an_admins_leave(db: PgPool) {
    let site = Site::new(db);
    let (juan, plain) = site.person("juan@example.test").await;
    let (_, boss) = site.staff_with_role("boss@example.test", "admin").await;
    let (helper, support) = site.staff_with_role("helper@example.test", "support").await;
    let claim = named(&site.db, juan, "000123453", "pending").await;
    let page = format!("/staff/claims/{claim}");
    let path = format!("{page}/name");
    let refused = format!("{page}?notice=admin_only");

    assert!(!text(site.get(&page, &support).await).await.contains("Edit name"));
    assert_eq!(location(&site.post(&path, &support, FORM).await), refused);
    assert_eq!(names(&site.db, claim).await.0, "Sampaguita Travel");

    // Support cannot allow themselves, nor anyone; a plain account needs none.
    let helper_page = format!("/staff/users/{helper}");
    let leave = format!("{helper_page}/edit-names");
    let response = site.post(&leave, &support, "allowed=on&reason=Me").await;
    assert_eq!(location(&response), format!("{helper_page}?notice=admin_only"));
    let response = site.post(&format!("/staff/users/{juan}/edit-names"), &boss, "allowed=on&reason=X").await;
    assert_eq!(location(&response), format!("/staff/users/{juan}?notice=edit_names_support_only"));

    let response = site.post(&leave, &boss, "allowed=on&reason=Trained").await;
    assert_eq!(location(&response), format!("{helper_page}?notice=edit_names_on"));
    // Once more changes nothing and writes no second line.
    site.post(&leave, &boss, "allowed=on&reason=Trained").await;
    let lines = account_audit_lines(&site.db, helper).await;
    assert_eq!(lines.iter().map(|line| line.0.as_str()).collect::<Vec<_>>(), ["edit_names_on"]);
    assert!(text(site.get(&page, &support).await).await.contains("Edit name"));
    assert_eq!(location(&site.post(&path, &support, FORM).await), format!("{page}?notice=name_edited"));
    assert_eq!(names(&site.db, claim).await.0, "Juan Santos Dela Cruz");
    // It gives no other power of an Admin's.
    let response = site.post(&format!("{page}/activate"), &support, "reason=Known").await;
    assert_eq!(location(&response), refused);

    // Not on their own claim, where an Admin may.
    let own = named(&site.db, helper, "000123454", "pending").await;
    let own_page = format!("/staff/claims/{own}");
    assert!(!text(site.get(&own_page, &support).await).await.contains("Edit name"));
    let response = site.post(&format!("{own_page}/name"), &support, FORM).await;
    assert_eq!(location(&response), format!("{own_page}?notice=own_claim"));

    // Taken away, by itself or with the role; a role given again starts without it.
    let again = "registered_name=Another&reason=Typo";
    site.post(&leave, &boss, "allowed=off&reason=Moved").await;
    assert_eq!(location(&site.post(&path, &support, again).await), refused);
    site.post(&leave, &boss, "allowed=on&reason=Back").await;
    for role in ["none", "support"] {
        let form = format!("role={role}&reason=Leave");
        let response = site.post(&format!("{helper_page}/role"), &boss, &form).await;
        assert_eq!(location(&response), format!("{helper_page}?notice=role_changed"));
    }
    assert_eq!(location(&site.post(&path, &support, again).await), refused);
    // Everyone else finds no such page.
    assert_eq!(site.post(&path, &plain, again).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(names(&site.db, claim).await.0, "Juan Santos Dela Cruz");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_name_that_cannot_be_saved_changes_nothing(db: PgPool) {
    let site = Site::new(db);
    let (juan, _) = site.person("juan@example.test").await;
    let (_, boss) = site.staff_with_role("boss@example.test", "admin").await;
    let claim = named(&site.db, juan, "000123453", "pending").await;
    let long = format!("registered_name={}&reason=X", "a".repeat(201));
    for (form, notice) in [
        ("registered_name=Juan&reason=+", "reason_missing"),
        ("registered_name=+&reason=X", "name_missing"),
        (long.as_str(), "name_too_long"),
        ("registered_name=+Sampaguita+Travel+&reason=X", "name_unchanged"),
    ] {
        let response = site.post(&format!("/staff/claims/{claim}/name"), &boss, form).await;
        assert_eq!(location(&response), format!("/staff/claims/{claim}?notice={notice}"));
    }
    for (n, status) in ["unverified", "rejected", "withdrawn", "removed", "revoked"].into_iter().enumerate() {
        let ended = named(&site.db, juan, &format!("00055500{n}"), status).await;
        let page = format!("/staff/claims/{ended}");
        assert!(!text(site.get(&page, &boss).await).await.contains("Edit name"), "{status}");
        let response = site.post(&format!("{page}/name"), &boss, FORM).await;
        assert_eq!(location(&response), format!("{page}?notice=name_not_editable"), "{status}");
        assert_eq!(names(&site.db, ended).await.0, "Sampaguita Travel", "{status}");
    }
    assert_eq!(names(&site.db, claim).await.0, "Sampaguita Travel");
    assert!(account_audit_lines(&site.db, juan).await.is_empty());
}
