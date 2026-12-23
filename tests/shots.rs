//! Pictures of Mail: serves the real pages with made-up people until the
//! browser script says that it is done. Runs only with SHOTS set to a folder.

mod common;

use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use buwiz_cloud::base::config::TinMail;
use buwiz_cloud::base::crypto;
use buwiz_cloud::filing::{confirmations, copy, test_letters};
use common::*;

/// A letter in the BIR's own words, all of it made up.
fn mail(root: &str, file_name: &str, at: OffsetDateTime) -> String {
    let manila = at.to_offset(time::UtcOffset::from_hms(8, 0, 0).unwrap());
    let hour = match manila.hour() % 12 {
        0 => 12,
        hour => hour,
    };
    let half = if manila.hour() < 12 { "AM" } else { "PM" };
    format!(
        "From: ebirforms-noreply@bir.gov.ph\r\nTo: {root}@buwiz.com\r\n\
         Subject: Tax Return Receipt Confirmation\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
         This confirms receipt of your submission with the following details subject to validation by BIR:\r\n\r\n\
         File name: {file_name}\r\n\
         Date received by BIR: {} {} {}\r\n\
         Time received by BIR: {hour:02}:{:02} {half}\r\n\r\n\
         Penalties may be imposed for any violation of the provisions of the NIRC and issuances thereof.\r\n",
        manila.day(),
        manila.month(),
        manila.year(),
        manila.minute()
    )
}

struct Seed<'a> {
    form: Option<&'a str>,
    period: Option<&'a str>,
    /// The branch in the file name, when it is not the row's.
    branch: Option<&'a str>,
    ago: Duration,
    read: bool,
}

const fn of<'a>(form: &'a str, period: &'a str, ago: Duration) -> Seed<'a> {
    Seed { form: Some(form), period: Some(period), branch: None, ago, read: false }
}

impl Seed<'_> {
    const fn read(mut self) -> Self {
        self.read = true;
        self
    }
}

async fn letter(db: &PgPool, reader: Uuid, claim: Uuid, seed: Seed<'_>) -> Uuid {
    let id = Uuid::new_v4();
    let at = OffsetDateTime::now_utc() - seed.ago;
    let (root, own_branch): (String, String) =
        sqlx::query_as("SELECT tin_root, branch_code FROM tin_claims WHERE id = $1")
            .bind(claim)
            .fetch_one(db)
            .await
            .unwrap();
    let branch = seed.branch.unwrap_or(&own_branch);
    let file_name = match (seed.form, seed.period) {
        (Some(form), Some(period)) => format!("{root}{branch}-{form}-{period}.xml"),
        _ => format!("{root}-notice.xml"),
    };
    let raw = mail(&root, &file_name, at);
    let (nonce, ciphertext) = crypto::seal(&[7; 32], &confirmations::context(id, claim), raw.as_bytes()).unwrap();
    sqlx::query(
        "INSERT INTO tin_confirmations
           (id, claim_id, delivery_id, signature, raw_nonce, raw_ciphertext, file_name, form_type, period,
            bir_received_at, received_at, signing_domain, size_bytes, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'bir.gov.ph', $12, $11)",
    )
    .bind(id)
    .bind(claim)
    .bind(format!("d-{}", id.simple()))
    .bind(id.into_bytes().to_vec())
    .bind(&nonce)
    .bind(&ciphertext)
    .bind(&file_name)
    .bind(seed.form)
    .bind(seed.period)
    .bind(seed.form.map(|_| at - Duration::minutes(2)))
    .bind(at)
    .bind(raw.len() as i32)
    .execute(db)
    .await
    .unwrap();
    if seed.read {
        sqlx::query("INSERT INTO tin_mail_reads (account_id, confirmation_id) VALUES ($1, $2)")
            .bind(reader)
            .bind(id)
            .execute(db)
            .await
            .unwrap();
    }
    id
}

async fn tin(
    db: &PgPool,
    account: Uuid,
    root: &str,
    code: &str,
    name: &str,
    trade: Option<&str>,
    status: &str,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO tin_claims (account_id, kind, tin_root, branch_code, registered_name, trade_name, status,
             submitted_at, decided_at, verified_by)
         VALUES ($1, 'business', $2, $3, $4, $5, $6, CASE WHEN $6 <> 'unverified' THEN now() - interval '2 days' END,
                 CASE WHEN $6 = 'approved' THEN now() - interval '1 day' END,
                 CASE WHEN $6 = 'approved' THEN 'staff' END)
         RETURNING id",
    )
    .bind(account)
    .bind(root)
    .bind(code)
    .bind(name)
    .bind(trade)
    .bind(status)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Another person's TIN, shared with the reader with its mail: (the owner's
/// row, the reader's row).
async fn lent(site: &Site, reader: Uuid, root: &str, name: &str, number: usize) -> (Uuid, Uuid) {
    let (owner, _) = site.person(&format!("client{number}-{}@example.test", reader.simple())).await;
    let owner_row = tin(&site.db, owner, root, "00000", name, None, "approved").await;
    let reader_row = tin(&site.db, reader, root, "00000", name, None, "unverified").await;
    sqlx::query(
        "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, mail_since)
         VALUES ($1, $2, 'file', now() - interval '390 days')",
    )
    .bind(owner_row)
    .bind(reader_row)
    .execute(&site.db)
    .await
    .unwrap();
    (owner_row, reader_row)
}

async fn sent(db: &PgPool, account: Uuid, claim: Uuid, root: &str, form: &str, period: &str, ago: Duration) {
    let at = OffsetDateTime::now_utc() - ago;
    sqlx::query(
        "INSERT INTO submissions (account_id, claim_id, form_type, period, filename, xml_sha256, status,
             sending_since, sent_at)
         VALUES ($1, $2, $3, $4, $5, sha256(convert_to($5, 'UTF8')), 'sent', $6, $6)",
    )
    .bind(account)
    .bind(claim)
    .bind(form)
    .bind(period)
    .bind(format!("{root}00000-{form}-{period}#{root}@buwiz.com#.xml"))
    .bind(at)
    .execute(db)
    .await
    .unwrap();
}

const CLIENTS: [&str; 24] = [
    "Aguila Auto Supply",
    "Bagong Silang Rice Mill",
    "Bayani Printing Press",
    "Cruz Pharmacy",
    "Dela Rosa Tailoring",
    "Esguerra Dental Clinic",
    "Fernandez Hardware and Construction Supply",
    "Garcia Veterinary Clinic",
    "Hidalgo Bookstore",
    "Ilagan Water Station",
    "Jacinto Motor Parts",
    "Katipunan Coffee",
    "Lopez Laundry",
    "Mabini Trading",
    "Navarro Optical",
    "Ocampo Bakery",
    "Padilla Law Office",
    "Quizon Catering",
    "Reyes Hardware",
    "Salonga Piano School",
    "Tolentino Farms",
    "Umali Fresh Eggs",
    "Valdez Travel and Tours",
    "Yulo Fishing Supply",
];

#[sqlx::test(migrations = "./migrations")]
async fn pictures(db: PgPool) {
    let Ok(folder) = std::env::var("SHOTS") else { return };
    let site = Site::with_config(db.clone(), |config| {
        config.tin_mail = TinMail::On;
        config.account_origin = "http://account.localhost:3008".into();
    });
    let (hour, day) = (Duration::HOUR, Duration::DAY);

    // Juana: three TINs of their own, one with branches, two lent, three without a box.
    let (juana, juana_cookie) = site.person("juana@example.test").await;
    let bakery = tin(&db, juana, "000123453", "00000", "Santos Bakery", None, "approved").await;
    let cebu = tin(&db, juana, "000123453", "00001", "Santos Bakery", Some("Santos Bakery Cebu"), "approved").await;
    let davao = tin(&db, juana, "000123453", "00003", "Santos Bakery", None, "approved").await;
    let own = tin(&db, juana, "000456784", "00000", "Juana Santos", None, "approved").await;
    let long = "Santos Catering Services and Food Supply Corporation";
    let catering = tin(&db, juana, "000777881", "00000", long, None, "approved").await;
    let unverified = tin(&db, juana, "000654321", "00000", "Santos Water Refilling", None, "unverified").await;
    let pending = tin(&db, juana, "000888999", "00000", "Santos Rentals", None, "pending").await;
    let fix = tin(&db, juana, "000555444", "00000", "Santos Printing", None, "needs_fix").await;
    let (reyes, reyes_row) = lent(&site, juana, "000222111", "Reyes Hardware", 1).await;
    let (cruz, _) = lent(&site, juana, "000333222", "Cruz Pharmacy", 2).await;
    let open = letter(&db, juana, bakery, of("1601Cv2018", "112026", hour * 2)).await;
    letter(&db, juana, cebu, of("0619Ev2018", "112026", hour * 3)).await;
    letter(&db, juana, reyes, of("2550Qv2024", "122026Q3", hour * 5)).await;
    letter(&db, juana, catering, of("1601Cv2018", "112026V1", day)).await;
    letter(&db, juana, own, of("1701Qv2018", "2026Q3", day + hour * 2).read()).await;
    letter(&db, juana, bakery, Seed { branch: Some("00007"), ..of("0619Fv2018", "112026WB", day * 3) }).await;
    letter(&db, juana, davao, of("1601EQ", "2026Q3", day * 4).read()).await;
    letter(&db, juana, cruz, of("1601Cv2018", "102026", day * 20).read()).await;
    letter(&db, juana, bakery, of("1601Cv2018", "102026", day * 34).read()).await;
    letter(&db, juana, bakery, Seed { form: None, period: None, branch: None, ago: day * 40, read: true }).await;
    letter(&db, juana, bakery, of("0605", "06152026143024", day * 190).read()).await;
    letter(&db, juana, own, of("1701v2018", "122025", day * 250).read()).await;
    letter(&db, juana, reyes, of("1702RTv2018C", "122025", day * 252).read()).await;
    sent(&db, juana, bakery, "000123453", "2550Qv2024", "122026Q3", hour * 6).await;
    sent(&db, juana, own, "000456784", "0605", "12212026101500", day * 2).await;
    // Who else reads Juana's mail: one person may, one may not yet.
    for (number, role, mail) in [(1, "file", true), (2, "view", false)] {
        let (firm, _) = site.person(&format!("firm{number}@example.test")).await;
        let row = tin(&db, firm, "000123453", "00000", "Santos Bakery", None, "unverified").await;
        sqlx::query(
            "INSERT INTO claim_grants (owner_claim_id, grantee_claim_id, role, mail_since)
             VALUES ($1, $2, $3, CASE WHEN $4 THEN now() - interval '30 days' END)",
        )
        .bind(bakery)
        .bind(row)
        .bind(role)
        .bind(mail)
        .execute(&db)
        .await
        .unwrap();
    }

    // Ben: one TIN, no letter yet. Cora: no TIN. Eva: one TIN, not verified.
    let (ben, ben_cookie) = site.person("ben@example.test").await;
    tin(&db, ben, "000321654", "00000", "Bautista Bike Shop", None, "approved").await;
    let (_, cora_cookie) = site.person("cora@example.test").await;
    let (eva, eva_cookie) = site.person("eva@example.test").await;
    tin(&db, eva, "000741852", "00000", "Eva Mendoza", None, "unverified").await;
    // Gil: one TIN with many letters.
    let (gil, gil_cookie) = site.person("gil@example.test").await;
    let gil_row = tin(&db, gil, "000963258", "00000", "Gil Navarro", None, "approved").await;
    for number in 0..60 {
        letter(&db, gil, gil_row, of("1601Cv2018", "112026", day * (number * 6) + hour).read()).await;
    }

    // Nora: more new letters than the header has room for.
    let (nora, nora_cookie) = site.person("nora@example.test").await;
    let nora_row = tin(&db, nora, "000852963", "00000", "Nora Ramos", None, "approved").await;
    for number in 0..120 {
        letter(&db, nora, nora_row, of("1601Cv2018", "112026", hour * (number * 3 + 1))).await;
    }

    // Rosa: a copy that is off, one that waits its 24 hours, one that is on. Tess: copies to ask for.
    let (rosa, rosa_cookie) = site.person("rosa@example.test").await;
    let copy_off = tin(&db, rosa, "000147258", "00000", "Rosario Flower Shop", None, "approved").await;
    let copy_waiting = tin(&db, rosa, "000147258", "00001", "Rosario Flower Shop", None, "approved").await;
    let copy_on = tin(&db, rosa, "000369147", "00000", "Rosa Rosario", None, "approved").await;
    let key = &site.state.config.document_key;
    for claim in [copy_waiting, copy_on] {
        copy::confirm(&db, key, claim, rosa, "bookkeeper@example.test").await.unwrap();
    }
    sqlx::query("UPDATE tin_copy_settings SET pending_effective_at = now() - interval '1 minute' WHERE claim_id = $1")
        .bind(copy_on)
        .execute(&db)
        .await
        .unwrap();
    let (tess, tess_cookie) = site.person("tess@example.test").await;
    for number in 0..4 {
        tin(&db, tess, &format!("00074125{number}"), "00000", "Tess Villanueva", None, "approved").await;
    }

    // The firm: 24 clients who lend their mail.
    let (firm, firm_cookie) = site.person("firm@example.test").await;
    for (number, name) in CLIENTS.iter().enumerate() {
        let root = format!("0009{:05}", 10_007 + number * 1_317);
        let (row, _) = lent(&site, firm, &root, name, 100 + number).await;
        for at in 0..number % 4 {
            let ago = day * (at as i32 * 9 + number as i32 % 5) + hour;
            let seed = of("1601Cv2018", "112026", ago);
            letter(&db, firm, row, if at == 0 && number % 3 == 0 { seed } else { seed.read() }).await;
        }
    }

    // The practice account, with the three letters the server writes itself.
    let (pia, pia_cookie) = site.person("pia@example.test").await;
    make_practice(&db, pia).await;
    add_test_tin(&db, pia, "000000000", "00000").await;
    test_letters::upkeep(&db, &site.state.config, OffsetDateTime::now_utc()).await.unwrap();
    let test_letter: Uuid =
        sqlx::query_scalar("SELECT id FROM tin_confirmations WHERE test ORDER BY received_at DESC LIMIT 1")
            .fetch_one(&db)
            .await
            .unwrap();

    let scenes = serde_json::json!({
        "people": {
            "juana": juana_cookie, "ben": ben_cookie, "cora": cora_cookie, "eva": eva_cookie, "gil": gil_cookie,
            "firm": firm_cookie, "pia": pia_cookie, "nora": nora_cookie, "rosa": rosa_cookie, "tess": tess_cookie,
        },
        "ids": {
            "bakery": bakery, "catering": catering, "unverified": unverified, "pending": pending, "fix": fix,
            "reyes": reyes_row, "open": open, "test": test_letter, "copy_off": copy_off, "copy_waiting": copy_waiting,
            "copy_on": copy_on,
        },
    });
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3008").await.unwrap();
    let router = site.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(folder.join("scenes.json"), scenes.to_string()).unwrap();
    for _ in 0..1_500 {
        if folder.join("done").exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("the browser never said that it is done");
}
