//! The letters the server writes itself (D53): three in the test TIN's box
//! of each practice account, so whoever opens such an account, a store's
//! reviewer among them, finds a box with letters in it. They read as the
//! BIR's do, and say first that the BIR did not send them.

use sqlx::PgPool;
use time::{Date, Duration, OffsetDateTime, Time};
use uuid::Uuid;

use crate::account::tin::{self, Tin};
use crate::base::config::{Config, TinMail};
use crate::base::crypto;
use crate::filing::confirmations::{self, NewLetter, plain_mail};
use crate::filing::gate;
use crate::uptime::keys::{MANILA, manila_day};

/// How these letters' delivery ids begin; the mail server's never do.
const MADE: &str = "buwiz-test:";

/// Which time a return is for, seen from the day the BIR got it.
#[derive(Clone, Copy)]
enum Span {
    Month,
    /// 0619-E is for the first two months of a quarter; the third goes on
    /// the quarter's own form.
    MonthBeforeQuarterEnd,
    Quarter,
}

impl Span {
    /// The last one that was over on `day`, as the file names write it.
    fn before(self, day: Date) -> String {
        let month_before = |day: Date| day.replace_day(1).ok().and_then(Date::previous_day).expect("no year 1 here");
        let ends_quarter = |day: Date| u8::from(day.month()) % 3 == 0;
        let mut end = month_before(day);
        match self {
            Self::Month => {}
            Self::MonthBeforeQuarterEnd if ends_quarter(end) => end = month_before(end),
            Self::MonthBeforeQuarterEnd => {}
            Self::Quarter => {
                while !ends_quarter(end) {
                    end = month_before(end);
                }
                // The tax year's last month, its year, the quarter.
                return format!("12{}Q{}", end.year(), u8::from(end.month()) / 3);
            }
        }
        format!("{:02}{}", u8::from(end.month()), end.year())
    }
}

/// The three: a form, the time it is for, how many days ago the BIR got it
/// and at what time of the day.
const LETTERS: [(&str, Span, i64, (u8, u8)); 3] = [
    ("1601Cv2018", Span::Month, 1, (10, 43)),
    ("0619Ev2018", Span::MonthBeforeQuarterEnd, 3, (14, 5)),
    ("2550Qv2024", Span::Quarter, 20, (9, 12)),
];

/// One of them, written.
struct Written {
    form_type: &'static str,
    period: String,
    file_name: String,
    at: OffsetDateTime,
    raw: Vec<u8>,
}

fn write(tin: &Tin, today: Date) -> [Written; 3] {
    LETTERS.map(|(form_type, span, days_ago, (hour, minute))| {
        let day = today - Duration::days(days_ago);
        let at = day.with_time(Time::from_hms(hour, minute, 0).expect("a time of day")).assume_offset(MANILA);
        let period = span.before(day);
        let file_name = format!("{}{}-{form_type}-{period}.xml", tin.root(), tin.branch());
        let (hour, half) = if hour < 12 { (hour, "AM") } else { (hour - 12, "PM") };
        let text = format!(
            "This is a test letter that Buwiz made. The BIR did not send it.\n\n\
             This confirms receipt of your submission with the following details subject to validation by BIR:\n\n\
             File name: {file_name}\n\
             Date received by BIR: {} {} {}\n\
             Time received by BIR: {hour:02}:{minute:02} {half}\n\n\
             Penalties may be imposed for any violation of the provisions of the NIRC and issuances thereof.\n",
            day.day(),
            day.month(),
            day.year(),
        );
        let raw = plain_mail(tin.root(), at, "Test letter: Tax Return Receipt Confirmation", &text);
        Written { form_type, period, file_name, at, raw }
    })
}

/// Writes them where one of the three is missing, at start and in the hourly
/// upkeep. They end after 400 days like any letter: when the first of them
/// has, the other two go with it. A device keeps its own copies for the 400
/// days, so it may show those two for up to 19 days beside the new ones.
/// Nothing while `TIN_MAIL` is `off`.
pub async fn upkeep(db: &PgPool, config: &Config, now: OffsetDateTime) -> anyhow::Result<()> {
    if config.tin_mail == TinMail::Off {
        return Ok(());
    }
    // One row a test TIN: the head office's, or the lowest branch's.
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (c.account_id, c.tin_root) c.id, c.tin_root, c.branch_code
         FROM tin_claims c JOIN accounts a ON a.id = c.account_id
         WHERE c.status = 'approved' AND c.tin_root IN ({}) AND {} AND a.banned_at IS NULL
         ORDER BY c.account_id, c.tin_root, c.branch_code",
        tin::test_roots_sql(),
        gate::PRACTICE_SQL
    ))
    .fetch_all(db)
    .await?;
    for (claim_id, root, branch) in rows {
        let tin = Tin::parse_any(&root, &branch).expect("stored TINs have the shape of one");
        renew(db, &config.document_key, claim_id, &tin, now).await?;
    }
    Ok(())
}

async fn renew(db: &PgPool, key: &[u8; 32], claim_id: Uuid, tin: &Tin, now: OffsetDateTime) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    confirmations::lock_row(&mut tx, claim_id).await?;
    let there: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM tin_confirmations c
         WHERE c.claim_id = $1 AND starts_with(c.delivery_id, $2) AND {}",
        confirmations::RETENTION_SQL
    ))
    .bind(claim_id)
    .bind(MADE)
    .fetch_one(&mut *tx)
    .await?;
    if there as usize >= LETTERS.len() {
        return Ok(());
    }
    sqlx::query("DELETE FROM tin_confirmations WHERE claim_id = $1 AND starts_with(delivery_id, $2)")
        .bind(claim_id)
        .bind(MADE)
        .execute(&mut *tx)
        .await?;
    for (number, letter) in write(tin, manila_day(now)).iter().enumerate() {
        let delivery_id = format!("{MADE}{claim_id}:{}:{number}", now.unix_timestamp());
        // Nobody signed it: a hash of its own name stands where the BIR's
        // signature would.
        let signature = crypto::hash(&delivery_id);
        let stored = confirmations::insert(
            &mut tx,
            key,
            &NewLetter {
                claim_id,
                delivery_id: &delivery_id,
                signature: &signature,
                signatures: std::slice::from_ref(&signature),
                raw: &letter.raw,
                file_name: &letter.file_name,
                form: Some((letter.form_type, &letter.period)),
                bir_received_at: Some(letter.at),
                received_at: letter.at + Duration::minutes(1),
                signing_domain: "test",
                ticket_jti: None,
                test: true,
            },
        )
        .await?;
        anyhow::ensure!(stored.is_some(), "a test letter of claim {claim_id} is stored already");
    }
    tx.commit().await?;
    tracing::info!(%claim_id, "test letters written");
    Ok(())
}

#[cfg(test)]
mod tests {
    use time::Month;

    use super::*;
    use crate::filing::bir_mail;

    fn day(year: i32, month: Month, day: u8) -> Date {
        Date::from_calendar_date(year, month, day).unwrap()
    }

    #[test]
    fn a_return_is_for_the_last_month_or_quarter_that_was_over() {
        let december = day(2026, Month::December, 23);
        assert_eq!(Span::Month.before(december), "112026");
        assert_eq!(Span::MonthBeforeQuarterEnd.before(december), "112026");
        assert_eq!(Span::Quarter.before(december), "122026Q3");
        let january = day(2027, Month::January, 1);
        assert_eq!(Span::Month.before(january), "122026");
        assert_eq!(Span::MonthBeforeQuarterEnd.before(january), "112026");
        assert_eq!(Span::Quarter.before(january), "122026Q4");
        let april = day(2027, Month::April, 30);
        assert_eq!(Span::MonthBeforeQuarterEnd.before(april), "022027");
        assert_eq!(Span::Quarter.before(april), "122027Q1");
    }

    #[test]
    fn each_reads_as_the_birs_letters_do_and_says_it_is_none() {
        let tin = Tin::parse_any("000000000", "00000").unwrap();
        let today = day(2026, Month::December, 24);
        let written = write(&tin, today);
        assert_eq!(written[0].file_name, "00000000000000-1601Cv2018-112026.xml");
        for letter in written {
            let mail = mail_parser::MessageParser::default().parse(&letter.raw).unwrap();
            assert!(mail.from().is_none(), "nobody sent it");
            let text = bir_mail::body_text(&mail).unwrap();
            assert!(text.starts_with("This is a test letter that Buwiz made. The BIR did not send it."), "{text}");
            let lines = bir_mail::read_lines(&mail);
            assert_eq!(lines.file_name.as_deref(), Some(letter.file_name.as_str()));
            assert_eq!(lines.bir_received_at, Some(letter.at), "{text}");
            let name = lines.name.unwrap();
            assert_eq!((name.form_type.as_str(), name.period.as_str()), (letter.form_type, letter.period.as_str()));
            assert_eq!(name.tin, tin);
            assert!(letter.at < today.midnight().assume_offset(MANILA));
        }
    }
}
