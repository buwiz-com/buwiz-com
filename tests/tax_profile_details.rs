//! `GET` and `PUT /api/tax-profiles/{id}/details`: the encrypted,
//! versioned profile details store, and `include=all,details` on the TIN
//! list. Each test gets its own database from `#[sqlx::test]`.

mod common;

use axum::body::Body;
use axum::http::{Request, header};
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use common::*;

async fn account(db: &PgPool, email: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id").bind(email).fetch_one(db).await.unwrap()
}

async fn claim(db: &PgPool, account: Uuid, root: &str, branch: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, trade_name, status, decided_at, verified_by)
         VALUES ($1, 'personal', $2, $3, 'Dela Cruz Juan', NULL, $4,
                 CASE WHEN $4 IN ('approved', 'rejected', 'withdrawn', 'removed', 'revoked') THEN now() END,
                 CASE WHEN $4 IN ('approved', 'removed', 'revoked') THEN 'staff' END)
         RETURNING id",
    )
    .bind(account)
    .bind(root)
    .bind(branch)
    .bind(status)
    .fetch_one(db)
    .await
    .unwrap()
}

fn details_path(row_id: Uuid) -> String {
    format!("/api/tax-profiles/{row_id}/details")
}

async fn get_details(site: &Site, token: Option<&str>, path: &str) -> Response {
    let mut request = Request::get(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    site.send(request.body(Body::empty()).unwrap()).await
}

async fn put_details(site: &Site, token: Option<&str>, path: &str, body: &Value) -> Response {
    let mut request = Request::put(path).header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    site.send(request.body(Body::from(body.to_string())).unwrap()).await
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&text(response).await).unwrap()
}

fn valid_details() -> Value {
    json!({
        "taxpayer_type": "individual",
        "registered_address": "1 Example Street, Pasig",
        "zip_code": "1600",
        "rdo_code": "040",
        "phone": "09170000000",
        "email": "juan@example.test",
        "line_of_business": "Consulting",
        "birth_date": "1990-01-15"
    })
}

fn put_body(version: i64, details: Value) -> Value {
    json!({ "version": version, "details": details })
}

#[sqlx::test(migrations = "./migrations")]
async fn details_require_auth_the_app_scope_and_a_row_id(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "unverified").await;
    let app = app_token(&db, owner).await;
    let books = token(&db, owner, "buwiz-books", "books").await;
    let path = details_path(row);

    let (status, code, _) = refusal(get_details(&site, None, &path).await).await;
    assert_eq!((status, code.as_str()), (401, "invalid_token"));
    for token in [Some(books.as_str())] {
        let (status, code, _) = refusal(get_details(&site, token, &path).await).await;
        assert_eq!((status, code.as_str()), (403, "insufficient_scope"));
        let (status, code, _) = refusal(put_details(&site, token, &path, &put_body(0, json!({}))).await).await;
        assert_eq!((status, code.as_str()), (403, "insufficient_scope"));
    }

    // A TIN is not the resource id. It is not even parsed as one, so it
    // cannot end up in a log-backed route parameter as a TIN.
    for bad in ["123-456-789-00000".to_owned(), Uuid::new_v4().to_string()] {
        let bad_path = format!("/api/tax-profiles/{bad}/details");
        let (status, code, _) = refusal(get_details(&site, Some(&app), &bad_path).await).await;
        assert_eq!((status, code.as_str()), (404, "not_found"), "{bad}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn other_accounts_and_ended_rows_are_not_found(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let other = account(&db, "other@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let other_token = app_token(&db, other).await;
    let owner_token = app_token(&db, owner).await;
    let path = details_path(row);

    for response in [
        get_details(&site, Some(&other_token), &path).await,
        put_details(&site, Some(&other_token), &path, &put_body(0, valid_details())).await,
    ] {
        let (status, code, _) = refusal(response).await;
        assert_eq!((status, code.as_str()), (404, "not_found"));
    }

    let ended = claim(&db, owner, "123456780", "00000", "rejected").await;
    let ended_path = details_path(ended);
    let (status, code, _) = refusal(get_details(&site, Some(&owner_token), &ended_path).await).await;
    assert_eq!((status, code.as_str()), (404, "not_found"));
}

#[sqlx::test(migrations = "./migrations")]
async fn validation_refuses_unknown_fields_and_each_bad_value(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "unverified").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    for field in ["pin", "totp_secret", "private_key", "app_password", "unknown"] {
        let response = put_details(&site, Some(&app), &path, &put_body(0, json!({ field: "x" }))).await;
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], "unknown_field", "{field}: {body}");
        assert_eq!(body["field"], field, "{field}: {body}");
    }

    let long = |n| "x".repeat(n);
    for (field, value) in [
        ("taxpayer_type", json!("Individual")),
        ("taxpayer_type", json!("alien")),
        ("registered_name", json!("   ")),
        ("registered_name", json!(long(201))),
        ("trade_name", json!(long(201))),
        ("registered_address", json!(long(501))),
        ("zip_code", json!("160")),
        ("rdo_code", json!("999")),
        ("phone", json!("123")),
        ("phone", json!("call 0917 123 4567")),
        ("email", json!("not-an-email")),
        ("email", json!("bad\u{7}@example.test")),
        ("line_of_business", json!(long(201))),
        ("birth_date", json!("1990-02-30")),
        ("birth_date", json!("1899-12-31")),
        ("birth_date", json!("2999-01-01")),
        ("birth_date", json!(15)),
    ] {
        let mut details = valid_details();
        if field == "birth_date" && value == json!("2999-01-01") {
            details["taxpayer_type"] = json!("individual");
        }
        details[field] = value;
        let response = put_details(&site, Some(&app), &path, &put_body(0, details)).await;
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], "bad_field", "{field}: {body}");
        assert_eq!(body["field"], field, "{field}: {body}");
    }

    // A birth date with a non-individual taxpayer type is bad even when
    // the date itself is valid.
    let mut details = valid_details();
    details["taxpayer_type"] = json!("corporation");
    let response = put_details(&site, Some(&app), &path, &put_body(0, details)).await;
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "bad_field");
    assert_eq!(body["field"], "birth_date");

    let response = put_details(&site, Some(&app), &path, &put_body(0, valid_details())).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);
}

#[sqlx::test(migrations = "./migrations")]
async fn writes_are_versioned_and_conflicts_carry_current(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    let first_response = get_details(&site, Some(&app), &path).await;
    assert_eq!(first_response.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    let first = json_body(first_response).await;
    assert_eq!(first["version"], 0);
    assert_eq!(first["updated_at"], Value::Null);
    assert_eq!(first["details"]["registered_name"], "Dela Cruz Juan");
    assert!(first["details"].get("trade_name").is_none());
    assert!(first["details"].get("registered_address").is_none());

    let malformed = json!({ "details": {} });
    let (status, code, _) = refusal(put_details(&site, Some(&app), &path, &malformed).await).await;
    assert_eq!((status, code.as_str()), (400, "bad_request"));
    let negative = json_body(put_details(&site, Some(&app), &path, &put_body(-1, json!({}))).await).await;
    assert_eq!(negative["error"]["code"], "bad_field");
    assert_eq!(negative["field"], "version");

    let written = json_body(put_details(&site, Some(&app), &path, &put_body(0, valid_details())).await).await;
    assert_eq!(written["version"], 1);
    assert!(written["updated_at"].is_number());
    assert_eq!(written["details"]["registered_address"], "1 Example Street, Pasig");

    let stale = put_details(&site, Some(&app), &path, &put_body(0, json!({ "zip_code": "1601" }))).await;
    assert_eq!(stale.status(), 409);
    let stale = json_body(stale).await;
    assert_eq!(stale["error"]["code"], "version_conflict");
    assert_eq!(stale["current"]["version"], 1);
    assert_eq!(stale["current"]["details"]["zip_code"], "1600");
    assert_eq!(stale["current"]["details"]["registered_address"], "1 Example Street, Pasig");

    // A PUT replaces the object: omitting the address removes it.
    let mut replacement = valid_details();
    replacement.as_object_mut().unwrap().remove("registered_address");
    let written = json_body(put_details(&site, Some(&app), &path, &put_body(1, replacement)).await).await;
    assert_eq!(written["version"], 2);
    assert!(written["details"].get("registered_address").is_none());
    assert_eq!(written["details"]["registered_name"], "Dela Cruz Juan");
}

#[sqlx::test(migrations = "./migrations")]
async fn names_live_on_the_row_and_lock_after_unverified(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "unverified").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    let mut details = valid_details();
    details["registered_name"] = json!("  Santos Maria  ");
    details["trade_name"] = json!(" Maria's Services ");
    let written = json_body(put_details(&site, Some(&app), &path, &put_body(0, details)).await).await;
    assert_eq!(written["version"], 1);
    assert_eq!(written["details"]["registered_name"], "Santos Maria");
    assert_eq!(written["details"]["trade_name"], "Maria's Services");
    let stored: (String, Option<String>) =
        sqlx::query_as("SELECT registered_name, trade_name FROM tin_claims WHERE id = $1")
            .bind(row)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(stored, ("Santos Maria".into(), Some("Maria's Services".into())));

    sqlx::query("UPDATE tin_claims SET status = 'pending' WHERE id = $1").bind(row).execute(&db).await.unwrap();
    let mut same = valid_details();
    same["registered_name"] = json!("Santos Maria");
    same["trade_name"] = json!("Maria's Services");
    let response = put_details(&site, Some(&app), &path, &put_body(1, same)).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);

    // Comparison happens after the shared name validator trims, so
    // surrounding spaces alone are no change and do not lock.
    let mut spaced = valid_details();
    spaced["registered_name"] = json!("  Santos Maria  ");
    spaced["trade_name"] = json!("  Maria's Services  ");
    let response = put_details(&site, Some(&app), &path, &put_body(2, spaced)).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);

    let mut changed = valid_details();
    changed["registered_name"] = json!("Changed Name");
    let (status, code, _) = refusal(put_details(&site, Some(&app), &path, &put_body(3, changed)).await).await;
    assert_eq!((status, code.as_str()), (409, "name_locked"));
}

#[sqlx::test(migrations = "./migrations")]
async fn trade_null_or_empty_means_none_and_registered_is_never_cleared(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "unverified").await;
    sqlx::query("UPDATE tin_claims SET trade_name = 'Shop' WHERE id = $1").bind(row).execute(&db).await.unwrap();
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    for value in [Value::Null, json!("")] {
        let mut details = valid_details();
        details["trade_name"] = value;
        let response = put_details(&site, Some(&app), &path, &put_body(0, details)).await;
        let written = json_body(response).await;
        assert!(written["details"].get("trade_name").is_none(), "{written}");
        sqlx::query("UPDATE tin_claims SET trade_name = 'Shop' WHERE id = $1").bind(row).execute(&db).await.unwrap();
        sqlx::query("DELETE FROM claim_details WHERE account_id = $1").bind(owner).execute(&db).await.unwrap();
    }

    let mut details = valid_details();
    details["registered_name"] = Value::Null;
    let response = put_details(&site, Some(&app), &path, &put_body(0, details)).await;
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "bad_field");
    assert_eq!(body["field"], "registered_name");
}

#[sqlx::test(migrations = "./migrations")]
async fn two_first_writes_at_the_same_version_cannot_both_win(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    let first_body = put_body(0, valid_details());
    let second_body = put_body(0, valid_details());
    let first = put_details(&site, Some(&app), &path, &first_body);
    let second = put_details(&site, Some(&app), &path, &second_body);
    let (first, second) = tokio::join!(first, second);
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    let (version,): (i32,) = sqlx::query_as("SELECT version FROM claim_details WHERE account_id = $1")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(version, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn include_all_details_syncs_rows_in_one_call(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let first = claim(&db, owner, "123456789", "00000", "approved").await;
    let second = claim(&db, owner, "123456789", "00001", "unverified").await;
    sqlx::query("UPDATE tin_claims SET trade_name = 'Branch Shop' WHERE id = $1")
        .bind(second)
        .execute(&db)
        .await
        .unwrap();
    let app = app_token(&db, owner).await;
    let books = token(&db, owner, "buwiz-books", "books").await;

    let response = put_details(&site, Some(&app), &details_path(first), &put_body(0, valid_details())).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);

    let rows = profiles(&site, &app, "/api/tax-profiles?include=all,details").await;
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let first_json = rows.as_array().unwrap().iter().find(|row| row["id"] == json!(first)).unwrap();
    assert_eq!(first_json["details_version"], 1);
    assert!(first_json["details_updated_at"].is_number());
    assert_eq!(first_json["details"]["zip_code"], "1600");
    assert_eq!(first_json["details"]["registered_name"], "Dela Cruz Juan");
    let second_json = rows.as_array().unwrap().iter().find(|row| row["id"] == json!(second)).unwrap();
    assert_eq!(second_json["details_version"], 0);
    assert_eq!(second_json["details_updated_at"], Value::Null);
    assert_eq!(second_json["details"]["trade_name"], "Branch Shop");

    // Books and agents read the list as before, without the 1.0.1 fields.
    let limited = profiles(&site, &books, "/api/tax-profiles?include=all,details").await;
    assert!(limited.as_array().unwrap().iter().all(|row| row.get("details").is_none()));
    for path in ["/api/tax-profiles", "/api/tax-profiles?include=details", "/api/tax-profiles?include=pending,details"]
    {
        let rows = profiles(&site, &app, path).await;
        assert!(rows.as_array().unwrap().iter().all(|row| row.get("details").is_none()), "{path}: {rows}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn one_corrupt_details_row_does_not_fail_the_whole_list(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let corrupt = claim(&db, owner, "123456789", "00000", "approved").await;
    let good = claim(&db, owner, "123456780", "00000", "approved").await;
    let app = app_token(&db, owner).await;

    for row in [corrupt, good] {
        let response = put_details(&site, Some(&app), &details_path(row), &put_body(0, valid_details())).await;
        assert_eq!(response.status(), 200, "{}", text(response).await);
    }
    sqlx::query(
        "UPDATE claim_details SET ciphertext = decode('00', 'hex')
         WHERE account_id = $1 AND tin_root = '123456789' AND branch_code = '00000'",
    )
    .bind(owner)
    .execute(&db)
    .await
    .unwrap();

    let rows = profiles(&site, &app, "/api/tax-profiles?include=all,details").await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let corrupt_json = rows.iter().find(|row| row["id"] == json!(corrupt)).unwrap();
    assert!(corrupt_json.get("details").is_none(), "{corrupt_json}");
    assert!(corrupt_json.get("details_version").is_none(), "{corrupt_json}");
    assert!(corrupt_json.get("details_updated_at").is_none(), "{corrupt_json}");
    let good_json = rows.iter().find(|row| row["id"] == json!(good)).unwrap();
    assert_eq!(good_json["details_version"], 1);
    assert_eq!(good_json["details"]["zip_code"], "1600");

    // The damaged row is never overwritten as if it were empty: a write
    // still reads and decrypts it first, so it is refused and its version
    // stays where the last good write left it.
    let response = put_details(&site, Some(&app), &details_path(corrupt), &put_body(1, valid_details())).await;
    assert_ne!(response.status(), 200);
    let version: i32 = sqlx::query_scalar(
        "SELECT version FROM claim_details
         WHERE account_id = $1 AND tin_root = '123456789' AND branch_code = '00000'",
    )
    .bind(owner)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(version, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn details_are_sealed_deleted_with_account_and_cleaned_after_rows_end(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let app = app_token(&db, owner).await;
    let response = put_details(&site, Some(&app), &details_path(row), &put_body(0, valid_details())).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);

    let stored: (Vec<u8>, Vec<u8>, Uuid) = sqlx::query_as(
        "SELECT nonce, ciphertext, written_by FROM claim_details WHERE account_id = $1 AND tin_root = '123456789'",
    )
    .bind(owner)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(stored.0.len(), 12);
    let ciphertext = String::from_utf8_lossy(&stored.1);
    for plaintext in ["Pasig", "juan@example.test", "Consulting", "1990-01-15"] {
        assert!(!ciphertext.contains(plaintext), "ciphertext carries {plaintext}");
    }
    let written_grant: Uuid = sqlx::query_scalar("SELECT grant_id FROM oauth_access_tokens WHERE token_hash = $1")
        .bind(buwiz_cloud::base::crypto::hash(&app))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored.2, written_grant);

    // Deleting the claim row does not delete the tuple-keyed details at
    // once; the hourly upkeep does once no live row for the branch exists.
    sqlx::query("DELETE FROM tin_claims WHERE id = $1").bind(row).execute(&db).await.unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_details WHERE account_id = $1")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(before, 1);
    let cleaned = buwiz_cloud::account::profile_details::upkeep(&db).await.unwrap();
    assert_eq!(cleaned, 1);

    // A fresh write is deleted with the account itself by cascade.
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let response = put_details(&site, Some(&app), &details_path(row), &put_body(0, valid_details())).await;
    assert_eq!(response.status(), 200, "{}", text(response).await);
    sqlx::query("DELETE FROM accounts WHERE id = $1").bind(owner).execute(&db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM claim_details WHERE account_id = $1")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

fn cache_control(response: &Response) -> String {
    response.headers().get(header::CACHE_CONTROL).map(|value| value.to_str().unwrap().to_owned()).unwrap_or_default()
}

/// Every /api JSON answer carries `Cache-Control: no-store` unless the
/// endpoint set its own: the TIN list (TINs and names), the details both
/// ways, and an error answer; the public BIR status keeps its own short
/// public caching.
#[sqlx::test(migrations = "./migrations")]
async fn api_answers_are_no_store_unless_they_say_otherwise(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);

    // The TIN list.
    let request = Request::get("/api/tax-profiles")
        .header(header::AUTHORIZATION, format!("Bearer {app}"))
        .body(Body::empty())
        .unwrap();
    let response = site.send(request).await;
    assert_eq!(cache_control(&response), "no-store", "the TIN list");

    // PUT and GET /details.
    let response = put_details(&site, Some(&app), &path, &put_body(0, valid_details())).await;
    assert_eq!(response.status(), 200, "the put lands");
    assert_eq!(cache_control(&response), "no-store", "PUT /details");
    let response = get_details(&site, Some(&app), &path).await;
    assert_eq!(cache_control(&response), "no-store", "GET /details");

    // An error answer.
    let response = get_details(&site, None, &path).await;
    assert_eq!(response.status(), 401);
    assert_eq!(cache_control(&response), "no-store", "an error answer");

    // An answer with its own Cache-Control keeps it: the public BIR status
    // is meant to be cached, briefly.
    let uptime = buwiz_cloud::uptime::Uptime::new(
        buwiz_cloud::uptime::Level::Public,
        vec![22],
        false,
        time::OffsetDateTime::now_utc(),
    );
    let site =
        Site::with_sender(db.clone(), "http://127.0.0.1:9", "a made-up Sender secret, 32 characters or more", uptime);
    buwiz_cloud::uptime::start(&site.state).await;
    let request = Request::get("/api/bir/status").body(Body::empty()).unwrap();
    let response = site.send(request).await;
    assert_eq!(cache_control(&response), "public, max-age=15, stale-while-revalidate=30", "its own header wins");

    // The token and account answers outside /api carry it too.
    let token = Request::post("/oauth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("grant_type=authorization_code&code=nope"))
        .unwrap();
    let response = site.send(token).await;
    assert!(response.status().is_client_error(), "a bad grant is refused");
    assert_eq!(cache_control(&response), "no-store", "/oauth/token's error answer");

    // A successful token answer: OAuthError sets no-store on its own, so
    // only a 200 proves the layer. A refresh grant, redeemed.
    let grant: Uuid = sqlx::query_scalar(
        "INSERT INTO oauth_grants (account_id, client_id, scope) VALUES ($1, 'buwiz-desktop', 'app') RETURNING id",
    )
    .bind(owner)
    .fetch_one(&site.db)
    .await
    .unwrap();
    let refresh_token = format!("bwr_{}", "a".repeat(43));
    sqlx::query("INSERT INTO oauth_refresh_tokens (grant_id, token_hash, expires_at) VALUES ($1, $2, now() + interval '30 days')")
        .bind(grant)
        .bind(buwiz_cloud::base::crypto::hash(&refresh_token))
        .execute(&site.db)
        .await
        .unwrap();
    let token = Request::post("/oauth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("grant_type=refresh_token&client_id=buwiz-desktop&refresh_token={refresh_token}")))
        .unwrap();
    let response = site.send(token).await;
    assert_eq!(response.status(), 200, "the refresh grant is redeemed");
    assert_eq!(cache_control(&response), "no-store", "a successful token answer");

    let request =
        Request::get("/me").header(header::AUTHORIZATION, format!("Bearer {app}")).body(Body::empty()).unwrap();
    let response = site.send(request).await;
    assert_eq!(cache_control(&response), "no-store", "/me");

    // /.well-known is unchanged: meant to be cached, no no-store appears.
    let request = Request::get("/.well-known/oauth-protected-resource/mcp").body(Body::empty()).unwrap();
    let response = site.send(request).await;
    assert_eq!(response.status(), 200);
    assert_ne!(cache_control(&response), "no-store", "/.well-known is left as it is");
    assert!(cache_control(&response).is_empty(), "no Cache-Control appears on it at all");
}

/// The facts a branch can take from its head office.
const BRANCH_FACTS: [&str; 5] = ["registered_address", "zip_code", "rdo_code", "phone", "email"];

fn blank_details() -> Value {
    json!({
        "registered_address": "",
        "zip_code": "  ",
        "rdo_code": "",
        "phone": "",
        "email": " ",
        "line_of_business": ""
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branch_keeps_deliberate_blanks_and_the_head_office_does_not(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let head = claim(&db, owner, "123456789", "00000", "approved").await;
    let branch = claim(&db, owner, "123456789", "00001", "approved").await;
    let app = app_token(&db, owner).await;

    let response = put_details(&site, Some(&app), &details_path(branch), &put_body(0, blank_details())).await;
    assert_eq!(response.status(), 200);
    let written = json_body(response).await;
    let read = json_body(get_details(&site, Some(&app), &details_path(branch)).await).await;
    let rows = profiles(&site, &app, "/api/tax-profiles?include=all,details").await;
    let listed = rows.as_array().unwrap().iter().find(|row| row["id"] == json!(branch)).unwrap().clone();
    for (what, details) in
        [("PUT", &written["details"]), ("GET", &read["details"]), ("include=all", &listed["details"])]
    {
        for key in BRANCH_FACTS {
            assert_eq!(details[key], "", "{what}: {key} is a deliberate blank: {details}");
        }
        assert!(details.get("line_of_business").is_none(), "{what}: not a branch fact, so absent: {details}");
    }

    let response = put_details(&site, Some(&app), &details_path(head), &put_body(0, blank_details())).await;
    assert_eq!(response.status(), 200);
    let read = json_body(get_details(&site, Some(&app), &details_path(head)).await).await;
    for key in BRANCH_FACTS {
        assert!(read["details"].get(key).is_none(), "the head office stores {key} as absent: {read}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_branch_blank_is_distinct_from_null_and_omitted(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let branch = claim(&db, owner, "123456789", "00001", "approved").await;
    let app = app_token(&db, owner).await;
    let path = details_path(branch);

    // A blank email, a null phone, the rest omitted.
    let response = put_details(&site, Some(&app), &path, &put_body(0, json!({ "email": "", "phone": null }))).await;
    assert_eq!(response.status(), 200);
    let read = json_body(get_details(&site, Some(&app), &path).await).await;
    assert_eq!(read["details"]["email"], "", "{read}");
    for key in ["phone", "registered_address", "zip_code", "rdo_code"] {
        assert!(read["details"].get(key).is_none(), "{key} absent: {read}");
    }

    // A blank skips the format check; a bad value is still refused.
    let response = put_details(&site, Some(&app), &path, &put_body(1, json!({ "zip_code": "12" }))).await;
    assert_eq!(response.status(), 400);
    assert_eq!(json_body(response).await["error"]["code"], "bad_field");

    // The write replaces the object: omitting the blank removes it.
    let response = put_details(&site, Some(&app), &path, &put_body(1, json!({}))).await;
    assert_eq!(response.status(), 200);
    let read = json_body(get_details(&site, Some(&app), &path).await).await;
    assert!(read["details"].get("email").is_none(), "{read}");
}

/// The person's fields: an app from before them replaces the details
/// without wiping them; null clears; a company has none.
#[sqlx::test(migrations = "./migrations")]
async fn the_persons_fields_outlive_a_put_that_does_not_name_them(db: PgPool) {
    let site = Site::new(db.clone());
    let owner = account(&db, "owner@example.test").await;
    let row = claim(&db, owner, "123456789", "00000", "approved").await;
    let app = app_token(&db, owner).await;
    let path = details_path(row);
    let put = async |version: i64, details: Value| {
        json_body(put_details(&site, Some(&app), &path, &put_body(version, details)).await).await
    };
    let mut full = valid_details();
    for (key, value) in [
        ("first_name", json!(" Juan ")),
        ("no_middle_name", json!(true)),
        ("last_name", json!("Dela Cruz")),
        ("name_suffix", json!("jr")),
        ("gender", json!("male")),
    ] {
        full[key] = value;
    }
    let written = put(0, full).await;
    assert_eq!(written["details"]["first_name"], "Juan", "{written}");
    assert_eq!(written["details"]["no_middle_name"], true);

    let written = put(1, valid_details()).await;
    assert_eq!(written["version"], 2, "{written}");
    for (key, value) in [("first_name", "Juan"), ("last_name", "Dela Cruz"), ("name_suffix", "jr"), ("gender", "male")]
    {
        assert_eq!(written["details"][key], value);
    }
    assert_eq!(written["details"]["no_middle_name"], true);

    // A middle name ends "no middle name"; null clears.
    let mut changed = valid_details();
    changed["middle_name"] = json!("Reyes");
    changed["gender"] = Value::Null;
    let written = put(2, changed).await;
    assert_eq!(written["details"]["middle_name"], "Reyes", "{written}");
    assert!(written["details"].get("no_middle_name").is_none() && written["details"].get("gender").is_none());

    for (key, value) in [("gender", json!("x")), ("name_suffix", json!("Jr.")), ("no_middle_name", json!("yes"))] {
        let mut bad = valid_details();
        bad[key] = value;
        let refused = put(3, bad).await;
        assert_eq!((&refused["error"]["code"], &refused["field"]), (&json!("bad_field"), &json!(key)));
    }
    let refused = put(3, json!({ "taxpayer_type": "corporation", "gender": "male" })).await;
    assert_eq!(refused["field"], "gender", "{refused}");
    let written = put(3, json!({ "taxpayer_type": "corporation" })).await;
    assert_eq!(written["details"], json!({ "taxpayer_type": "corporation", "registered_name": "Dela Cruz Juan" }));
}
