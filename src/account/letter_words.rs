//! The words Mail uses for a letter: its form, the time its return is for,
//! its heading, and its day in Philippine time. A file name spells the time
//! in its form's own way; one that does not read here is never shown as it
//! stands.

use time::{Date, Month, OffsetDateTime};

use crate::uptime::keys::{MANILA, manila_day};

/// The time a return is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Month(i32, Month),
    Quarter(i32, u8),
    Year(i32),
    Day(Date),
}

impl Period {
    /// `Nov 2026`, `Q3 2026`, `2025`, `Jun 15, 2026`.
    pub fn short(self) -> String {
        match self {
            Self::Month(year, month) => format!("{} {year}", short_month(month)),
            Self::Quarter(year, quarter) => format!("Q{quarter} {year}"),
            Self::Year(year) => year.to_string(),
            Self::Day(day) => short_date(day),
        }
    }

    /// `November 2026`, `3rd quarter 2026`, `2025`, `June 15, 2026`.
    pub fn long(self) -> String {
        match self {
            Self::Month(year, month) => format!("{month} {year}"),
            Self::Quarter(year, quarter) => {
                let nth = ["1st", "2nd", "3rd", "4th"][usize::from(quarter) - 1];
                format!("{nth} quarter {year}")
            }
            Self::Year(year) => year.to_string(),
            Self::Day(day) => format!("{} {}, {}", day.month(), day.day(), day.year()),
        }
    }
}

/// The form as people call it: `1601C` of `1601Cv2018`. A type without a
/// `v` and four digits is the form itself.
pub fn form(form_type: &str) -> &str {
    let version = |at: &usize| {
        form_type.as_bytes().get(at + 1..at + 5).is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
    };
    match form_type.match_indices('v').map(|(at, _)| at).find(version) {
        Some(at) => &form_type[..at],
        None => form_type,
    }
}

/// The time in a file name, and whether the return was an amended one.
pub fn period(form_type: &str, raw: &str) -> (Option<Period>, bool) {
    if !raw.is_ascii() {
        return (None, false);
    }
    let form = form(form_type);
    // Their period ends in a land title number, which may look like an
    // amendment's ending. It is never shown.
    if matches!(form, "1606" | "1706") {
        return (raw.split_once('_').and_then(|(date, _)| day(date)).map(Period::Day), false);
    }
    let (raw, amended) = match raw.rsplit_once('V') {
        Some((rest, count)) if number(count).is_some_and(|count| (1..=99).contains(&count)) => (rest, true),
        _ => (raw, false),
    };
    let period = match form {
        "1701" | "1701A" | "1701MS" | "1702EX" | "1702RT" => month(raw).map(|(year, _)| Period::Year(year)),
        "1702MX" => short_year(raw).map(Period::Year),
        "1707A" => day(raw).map(|day| Period::Year(day.year())),
        "0619F" => month(raw.trim_end_matches(|letter: char| letter.is_ascii_uppercase()))
            .map(|(year, month)| Period::Month(year, month)),
        _ => by_shape(raw),
    };
    (period, amended)
}

fn by_shape(raw: &str) -> Option<Period> {
    if let Some((year, quarter)) = raw.split_once('Q') {
        // Before the year may stand the last month of the tax year.
        let year = if year.len() == 6 { month(year)?.0 } else { full_year(year)? };
        let quarter = number(quarter).filter(|quarter| (1..=4).contains(quarter))?;
        return Some(Period::Quarter(year, quarter as u8));
    }
    match raw.len() {
        4 => full_year(raw).map(Period::Year),
        6 => month(raw).map(|(year, month)| Period::Month(year, month)),
        8 => day(raw).map(Period::Day),
        // The clock time after the day says when the return was made.
        14 => number(&raw[8..]).and(day(&raw[..8])).map(Period::Day),
        _ => None,
    }
}

fn number(raw: &str) -> Option<u32> {
    raw.bytes().all(|byte| byte.is_ascii_digit()).then(|| raw.parse().ok()).flatten()
}

fn full_year(raw: &str) -> Option<i32> {
    number(raw).filter(|year| raw.len() == 4 && (1990..=2099).contains(year)).map(|year| year as i32)
}

fn month_number(raw: &str) -> Option<Month> {
    Month::try_from(u8::try_from(number(raw)?).ok()?).ok()
}

/// `MMYYYY`.
fn month(raw: &str) -> Option<(i32, Month)> {
    let (month, year) = raw.split_at_checked(2)?;
    Some((full_year(year)?, month_number(month)?))
}

/// `MMYY`, of this century.
fn short_year(raw: &str) -> Option<i32> {
    let (month, year) = raw.split_at_checked(2)?;
    month_number(month)?;
    number(year).filter(|_| year.len() == 2).map(|year| 2000 + year as i32)
}

/// `MMDDYYYY`.
fn day(raw: &str) -> Option<Date> {
    let (month, rest) = raw.split_at_checked(2)?;
    let (day, year) = rest.split_at_checked(2)?;
    Date::from_calendar_date(full_year(year)?, month_number(month)?, u8::try_from(number(day)?).ok()?).ok()
}

/// What a letter is about, as far as its file name says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    /// The form and the time, or none when one of them does not read.
    pub about: Option<(String, Period)>,
    pub amended: bool,
}

impl Words {
    pub fn read(form_type: Option<&str>, raw_period: Option<&str>) -> Self {
        let Some((form_type, raw)) = form_type.zip(raw_period) else {
            return Self { about: None, amended: false };
        };
        let (period, amended) = period(form_type, raw);
        let about = period.map(|period| (form(form_type).to_owned(), period));
        Self { amended: amended && about.is_some(), about }
    }

    /// The line in the list, without its marks.
    pub fn line(&self, test: bool) -> String {
        match &self.about {
            Some((form, period)) => format!("{form} {}", period.short()),
            None => nameless(test).to_owned(),
        }
    }

    /// The heading of the letter. `receipt` says that the letter carries the
    /// time the BIR got the return: only then may it say that the BIR has it.
    pub fn heading(&self, test: bool, receipt: bool) -> String {
        match &self.about {
            Some((form, period)) if test => format!("A test letter for {form}, {}", period.short()),
            Some((form, period)) if receipt => format!("The BIR has your {form} for {}", period.short()),
            _ => nameless(test).to_owned(),
        }
    }
}

fn nameless(test: bool) -> &'static str {
    if test { "A test letter" } else { "A letter from the BIR" }
}

fn short_month(month: Month) -> String {
    month.to_string()[..3].to_owned()
}

fn short_date(day: Date) -> String {
    format!("{} {}, {}", short_month(day.month()), day.day(), day.year())
}

/// `Today`, `Yesterday`, `December 10`, or `December 10, 2025` in another
/// year.
pub fn day_heading(at: OffsetDateTime, now: OffsetDateTime) -> String {
    let (day, today) = (manila_day(at), manila_day(now));
    if day == today {
        "Today".to_owned()
    } else if Some(day) == today.previous_day() {
        "Yesterday".to_owned()
    } else if day.year() == today.year() {
        format!("{} {}", day.month(), day.day())
    } else {
        Period::Day(day).long()
    }
}

/// `Dec 10`, or `Dec 10, 2025` in another year.
pub fn day_in_list(at: OffsetDateTime, now: OffsetDateTime) -> String {
    let day = manila_day(at);
    if day.year() == manila_day(now).year() {
        format!("{} {}", short_month(day.month()), day.day())
    } else {
        short_date(day)
    }
}

/// `2:14 PM`.
pub fn clock(at: OffsetDateTime) -> String {
    let at = at.to_offset(MANILA);
    let (hour, half) = match at.hour() {
        0 => (12, "AM"),
        hour @ 1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        hour => (hour - 12, "PM"),
    };
    format!("{hour}:{:02} {half}", at.minute())
}

/// `Dec 10, 2026, 2:14 PM`.
pub fn full_time(at: OffsetDateTime) -> String {
    format!("{}, {}", short_date(manila_day(at)), clock(at))
}

/// `Today, 9:00 AM`, `Dec 10, 2:14 PM`.
pub fn near_time(at: OffsetDateTime, now: OffsetDateTime) -> String {
    let day = match day_heading(at, now) {
        day if day == "Today" || day == "Yesterday" => day,
        _ => day_in_list(at, now),
    };
    format!("{day}, {}", clock(at))
}

/// `Sent yesterday`, `Sent Dec 22`.
pub fn sent(at: OffsetDateTime, now: OffsetDateTime) -> String {
    match day_heading(at, now).as_str() {
        "Today" => "Sent today".to_owned(),
        "Yesterday" => "Sent yesterday".to_owned(),
        _ => format!("Sent {}", day_in_list(at, now)),
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    /// Every shape of a period, its forms, and what a person reads.
    #[test]
    fn every_forms_period_reads() {
        let table: [(&[&str], &str, &str, &str); 11] = [
            (
                &["0619Ev2018", "1600PTv2018", "1600VTv2018", "1601Cv2018", "2000v2018", "2550M"],
                "112026",
                "Nov 2026",
                "November 2026",
            ),
            (&["0619Fv2018"], "112026WB", "Nov 2026", "November 2026"),
            (&["1701v2018", "1701Av2018", "1701MSv2024", "1702EXv2018C", "1702RTv2018C"], "122025", "2025", "2025"),
            (&["1702MXv2018C", "1702MX"], "1225", "2025", "2025"),
            (&["1604C", "1604E", "1604F", "1700v2018"], "2025", "2025", "2025"),
            (
                &["1601EQ", "1601FQ", "1602Qv2018", "1603Qv2018", "1701Qv2018", "1702Qv2018C"],
                "2026Q3",
                "Q3 2026",
                "3rd quarter 2026",
            ),
            (&["2550Qv2024", "2551Qv2018", "2553"], "122026Q3", "Q3 2026", "3rd quarter 2026"),
            (
                &[
                    "1600WP",
                    "1707",
                    "1800v2018",
                    "1801v2018",
                    "2000OTv2018",
                    "2552",
                    "2200A",
                    "2200AN",
                    "2200C",
                    "2200M",
                    "2200P",
                    "2200T",
                ],
                "06152026",
                "Jun 15, 2026",
                "June 15, 2026",
            ),
            (&["1707A"], "12312026", "2026", "2026"),
            (&["0605", "2200Sv2018"], "06152026143024", "Jun 15, 2026", "June 15, 2026"),
            (&["1606", "1706v2018"], "06152026_T12345", "Jun 15, 2026", "June 15, 2026"),
        ];
        for (forms, raw, short, long) in table {
            for form_type in forms {
                let (read, amended) = period(form_type, raw);
                let read = read.unwrap_or_else(|| panic!("{form_type} {raw}"));
                assert_eq!((read.short().as_str(), read.long().as_str()), (short, long), "{form_type} {raw}");
                assert!(!amended, "{form_type} {raw}");
            }
        }
    }

    #[test]
    fn a_form_is_named_without_its_version() {
        for (form_type, name) in [
            ("1601Cv2018", "1601C"),
            ("1600VTv2018", "1600VT"),
            ("1702RTv2018C", "1702RT"),
            ("1601EQ", "1601EQ"),
            ("0605", "0605"),
            ("2550M", "2550M"),
            ("1601Cv18", "1601Cv18"),
        ] {
            assert_eq!(form(form_type), name);
        }
    }

    #[test]
    fn a_v_and_a_number_at_the_end_is_an_amended_return() {
        assert_eq!(period("1601Cv2018", "112026V2"), (Some(Period::Month(2026, Month::November)), true));
        assert_eq!(period("0619Fv2018", "112026WBV1"), (Some(Period::Month(2026, Month::November)), true));
        assert_eq!(period("2550Qv2024", "122026Q3V12"), (Some(Period::Quarter(2026, 3)), true));
        assert!(!period("1601Cv2018", "112026V0").1);
        assert!(!period("1601Cv2018", "112026V100").1);
    }

    #[test]
    fn a_land_title_number_is_no_amendment_and_is_not_shown() {
        for form_type in ["1606", "1706v2018"] {
            for raw in ["06152026_T12345", "06152026_T12345V2", "06152026_V2"] {
                let words = Words::read(Some(form_type), Some(raw));
                assert_eq!(words.line(false), format!("{} Jun 15, 2026", form(form_type)));
                assert!(!words.amended);
            }
        }
    }

    #[test]
    fn a_form_not_in_the_table_reads_by_the_shape() {
        for (raw, short) in [
            ("112026", "Nov 2026"),
            ("2025", "2025"),
            ("2026Q1", "Q1 2026"),
            ("122026Q4", "Q4 2026"),
            ("06152026", "Jun 15, 2026"),
        ] {
            assert_eq!(period("9999v2030", raw).0.map(Period::short).as_deref(), Some(short), "{raw}");
        }
    }

    #[test]
    fn a_period_that_does_not_read_is_never_shown() {
        for raw in
            ["", "132026", "202611", "02302026", "2026Q5", "2026Q", "11-2026", "November", "１１2026", "112026WB"]
        {
            let words = Words::read(Some("1601Cv2018"), Some(raw));
            assert_eq!(words.about, None, "{raw}");
            assert_eq!(words.line(false), "A letter from the BIR");
            assert_eq!(words.heading(false, true), "A letter from the BIR");
        }
    }

    #[test]
    fn a_heading_says_the_bir_has_it_only_with_the_birs_own_time() {
        let words = Words::read(Some("1601Cv2018"), Some("112026"));
        assert_eq!(words.heading(false, true), "The BIR has your 1601C for Nov 2026");
        assert_eq!(words.heading(false, false), "A letter from the BIR");
        assert_eq!(words.heading(true, true), "A test letter for 1601C, Nov 2026");
        assert_eq!(words.line(false), "1601C Nov 2026");
        let nothing = Words::read(None, None);
        assert_eq!(nothing.heading(false, true), "A letter from the BIR");
        assert_eq!(nothing.heading(true, false), "A test letter");
        assert_eq!(nothing.line(true), "A test letter");
    }

    #[test]
    fn days_and_times_are_philippine_ones() {
        // Already December 24 in Manila.
        let now = datetime!(2026-12-23 17:00 UTC);
        assert_eq!(day_heading(datetime!(2026-12-23 16:00 UTC), now), "Today");
        assert_eq!(day_heading(datetime!(2026-12-23 15:59 UTC), now), "Yesterday");
        assert_eq!(day_heading(datetime!(2026-12-10 06:14 UTC), now), "December 10");
        assert_eq!(day_heading(datetime!(2025-12-10 06:14 UTC), now), "December 10, 2025");
        assert_eq!(day_in_list(datetime!(2026-12-10 06:14 UTC), now), "Dec 10");
        assert_eq!(day_in_list(datetime!(2025-12-10 06:14 UTC), now), "Dec 10, 2025");
        assert_eq!(full_time(datetime!(2026-12-10 06:14 UTC)), "Dec 10, 2026, 2:14 PM");
        assert_eq!(near_time(datetime!(2026-12-23 16:05 UTC), now), "Today, 12:05 AM");
        assert_eq!(near_time(datetime!(2026-12-10 04:00 UTC), now), "Dec 10, 12:00 PM");
        assert_eq!(sent(datetime!(2026-12-23 10:00 UTC), now), "Sent yesterday");
        assert_eq!(sent(datetime!(2026-12-22 10:00 UTC), now), "Sent Dec 22");
    }
}
