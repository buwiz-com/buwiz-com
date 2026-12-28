//! Does a plaintext eBIRForms return name the TIN, form and period its
//! ticket (v2) or its file name (v1) names?
//!
//! The XML is a list of `<div>{form}:{field}={value}{form}:{field}=</div>`
//! lines. Where each form keeps them is a table of exact field names
//! ([`forms`]); a form that is not in it is refused. The checks:
//! - every field prefix is the form's (`frm1701q` for `1701Qv2018`; some
//!   forms keep the version, `frm2550qv2024`);
//! - page 1's TIN and branch-code fields spell the ticket's TIN. The TIN of
//!   another person in the return (a spouse, a buyer, a seller) and the
//!   copies on later pages have other names and are not read;
//! - the period the return's own fields spell (month, day, year, ticked
//!   quarter, title number, as the form's file name writes them) is the
//!   ticket's. What follows it may only be what the form's name adds: the
//!   clock (0605, 2200S), the tax type (0619F), and `V` with a number when
//!   the return is marked amended;
//! - none of those fields comes twice with different values, and nothing
//!   in the markup reads otherwise to an XML reader than to the split on
//!   `<div>` (comments, CDATA, processing instructions after the prolog,
//!   `<div` with attributes or in other case).

mod forms;
mod key;

pub use key::ReturnKey;

use forms::{Form, Part, Tail};

use super::super::submissions::{self, IafName};
use super::super::tickets::TicketClaims;

struct Field<'a> {
    prefix: &'a str,
    name: &'a str,
    value: &'a str,
}

fn fields(xml: &str) -> Vec<Field<'_>> {
    let mut out = Vec::new();
    for chunk in xml.split("<div>").skip(1) {
        let Some(line) = chunk.split("</div>").next() else { continue };
        let Some((key, rest)) = line.split_once('=') else { continue };
        let Some((prefix, name)) = key.split_once(':') else { continue };
        // The value runs up to the repeated `{key}=` that closes the line.
        let value = rest.strip_suffix(&format!("{key}=")).unwrap_or(rest);
        out.push(Field { prefix, name, value });
    }
    out
}

/// The value of the field `name`, or empty where the return has none.
fn value<'a>(fields: &[Field<'a>], name: &str) -> &'a str {
    fields.iter().find(|field| field.name.eq_ignore_ascii_case(name)).map_or("", |field| field.value.trim())
}

/// `text` as a number of `width` digits: `6` and `06` are both `06`.
fn padded(text: &str, width: usize) -> Option<String> {
    let digits = (1..=width).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| format!("{text:0>width$}"))
}

/// Four digits, or two of this century.
fn full_year(text: &str) -> Option<String> {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    match text.len() {
        4 if digits => Some(text.to_owned()),
        2 if digits => Some(format!("20{text}")),
        _ => None,
    }
}

/// The period a return's own fields spell.
struct Period {
    /// As the form's file name writes it.
    text: String,
    year: Option<String>,
    quarter: Option<usize>,
}

fn period_of(form: &Form, fields: &[Field<'_>]) -> Result<Period, String> {
    let mut period = Period { text: String::new(), year: None, quarter: None };
    for part in form.period {
        let piece = match part {
            Part::Always(text) => (*text).to_owned(),
            Part::Month(name) => padded(value(fields, name), 2).ok_or("the return has no month")?,
            Part::Day(name) => padded(value(fields, name), 2).ok_or("the return has no day")?,
            Part::Year(name) => {
                let year = full_year(value(fields, name)).ok_or("the return has no year")?;
                period.year.insert(year).clone()
            }
            Part::ShortYear(name) => {
                let year = full_year(value(fields, name)).ok_or("the return has no year")?;
                period.year.insert(year[2..].to_owned()).clone()
            }
            Part::Date(name) => {
                let mut date = value(fields, name).split('/');
                let (Some(month), Some(day), Some(year), None) = (date.next(), date.next(), date.next(), date.next())
                else {
                    return Err("the return has no date".into());
                };
                let (Some(month), Some(day), Some(year)) = (padded(month, 2), padded(day, 2), full_year(year)) else {
                    return Err("the return has no date".into());
                };
                let date = format!("{month}{day}{year}");
                period.year = Some(year);
                date
            }
            Part::Quarter(boxes) => {
                let mut ticked = (1..).zip(*boxes).filter(|(_, name)| value(fields, name) == "true");
                let (Some((quarter, _)), None) = (ticked.next(), ticked.next()) else {
                    return Err("the return does not tick one quarter".into());
                };
                period.quarter = Some(quarter);
                format!("Q{quarter}")
            }
            Part::Title(name) => {
                let title = value(fields, name).replace('-', "").to_ascii_uppercase();
                if !submissions::title_part(&title) {
                    return Err("the return has no title number a file name can hold".into());
                }
                format!("_{title}")
            }
        };
        period.text += &piece;
    }
    Ok(period)
}

/// The end of the `named` period after the one the return spells, without
/// what the form's file name adds.
fn after_tail(rest: &str, tail: Tail) -> Option<&str> {
    match tail {
        Tail::None => Some(rest),
        Tail::Clock => {
            let clock = rest.get(..6)?;
            clock.bytes().all(|byte| byte.is_ascii_digit()).then(|| &rest[6..])
        }
        Tail::TaxType => rest.strip_prefix("WB").or_else(|| rest.strip_prefix("WF")),
    }
}

/// The return's period is `expected`'s.
fn same_period(form: &Form, fields: &[Field<'_>], expected: &Expected<'_>) -> Result<(), String> {
    let (by, named) = (expected.named_by, expected.period);
    let period = period_of(form, fields)?;
    if let Some(rest) = named.strip_prefix(&period.text).and_then(|rest| after_tail(rest, form.tail)) {
        if rest.is_empty() {
            return Ok(());
        }
        if submissions::version_part(rest) {
            let amended = form.amended.is_some_and(|name| value(fields, name) == "true");
            return if amended {
                Ok(())
            } else {
                Err(format!("the {by}'s period {named} is an amended return's, and the return is not marked amended"))
            };
        }
    }
    if let Some(year) = period.year.filter(|year| !named.contains(year.as_str())) {
        return Err(format!("the return is for {year}, not the {by}'s period {named}"));
    }
    if let Some(quarter) = period.quarter
        && !named.contains(&format!("Q{quarter}"))
    {
        return Err(format!("the return is for quarter {quarter}, not the {by}'s period {named}"));
    }
    Err(format!("the return is for {}, not the {by}'s period {named}", period.text))
}

/// At most 40 characters of something taken from the return, for a
/// refusal's words (they go into the answer and into `submissions.error`).
fn quoted(text: &str) -> String {
    let mut shown: String = text.chars().take(40).map(|c| if c.is_control() { '?' } else { c }).collect();
    if text.chars().count() > 40 {
        shown.push('…');
    }
    shown
}

/// Refuses markup that an XML reader and this check's split on `<div>`
/// would read differently: a comment or CDATA section (one of them sees
/// what it hides, the other does not), a processing instruction other
/// than the leading prolog, and a `<div`/`</div` tag that is not exactly
/// `<div>`/`</div>` (attributes, spaces or other case: the split does not
/// see it, a reader does). Other markup, and `&`, are left alone.
fn plain_markup(xml: &str) -> Result<(), String> {
    let lower = xml.to_ascii_lowercase();
    if lower.contains("<!--") {
        return Err("the return has an XML comment".into());
    }
    if lower.contains("<![cdata[") {
        return Err("the return has a CDATA section".into());
    }
    let body = xml.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    let prolog = if body.starts_with("<?xml") { body.find("?>").map(|end| end + 2).unwrap_or(0) } else { 0 };
    if body[prolog..].contains("<?") {
        return Err("the return has a processing instruction after its prolog".into());
    }
    for (at, _) in lower.match_indices('<') {
        let tag = &lower[at + 1..];
        let name = tag.strip_prefix('/').unwrap_or(tag);
        let Some(after) = name.strip_prefix("div") else { continue };
        // `<divider>` and the like are other elements, not a div.
        if after.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')) {
            continue;
        }
        let exact = if tag.starts_with('/') { "</div>" } else { "<div>" };
        if !xml[at..].starts_with(exact) {
            return Err(
                "the return has a div tag with attributes or in other case, which this check does not read".into()
            );
        }
    }
    Ok(())
}

/// Refuses a field that names the return given twice with different
/// values: a reader that keeps the last copy, or matches names in another
/// case, would read another TIN, branch or period than this check's first.
fn one_value_each(form: &Form, fields: &[Field<'_>]) -> Result<(), String> {
    let mut seen: Vec<(String, &str)> = Vec::new();
    for field in fields {
        if !form.reads(field.name) {
            continue;
        }
        let name = field.name.to_ascii_lowercase();
        let value = field.value.trim();
        match seen.iter().find(|(known, _)| *known == name) {
            Some((_, first)) if *first != value => {
                return Err(format!("the return names {} twice, with different values", quoted(field.name)));
            }
            Some(_) => {}
            None => seen.push((name, value)),
        }
    }
    Ok(())
}

/// What a return must name: the 14-digit TIN (root and branch), the form
/// and the period, and what named them, for the refusal's words.
pub struct Expected<'a> {
    pub tin: &'a str,
    pub form: &'a str,
    pub period: &'a str,
    /// `ticket`, `file name` (the Gatekeeper's v1 check) or `job` (the
    /// Sender's v1 check, against the job's TIN, form and period).
    pub named_by: &'a str,
}

/// A sealed return against its ticket.
pub fn check(xml: &[u8], ticket: &TicketClaims) -> Result<(), String> {
    check_against(xml, &Expected { tin: &ticket.tin, form: &ticket.form, period: &ticket.period, named_by: "ticket" })
}

/// A v1 return against its file name (`{TIN}-{form}-{period}#…#.xml`).
pub fn check_named(xml: &[u8], name: &IafName) -> Result<(), String> {
    let tin = format!("{}{}", name.tin.root(), name.tin.branch());
    check_against(xml, &Expected { tin: &tin, form: &name.form_type, period: &name.period, named_by: "file name" })
}

/// Whether the return's own "Amended Return" box says yes. None when its
/// form has no such box (0605), or the return leaves it out. For a return
/// that passed [`check_against`], which refuses a box given twice with
/// different values.
pub fn marked_amended(xml: &[u8], form_type: &str) -> Option<bool> {
    let name = forms::find(form_type)?.amended?;
    let fields = fields(std::str::from_utf8(xml).ok()?);
    let marked = fields.iter().find(|field| field.name.eq_ignore_ascii_case(name))?;
    Some(marked.value.trim() == "true")
}

/// The return names `expected`'s TIN, form and period. Errors say which
/// does not, in words for the person sending.
pub fn check_against(xml: &[u8], expected: &Expected<'_>) -> Result<(), String> {
    let by = expected.named_by;
    let xml = std::str::from_utf8(xml).map_err(|_| "the return is not UTF-8 text".to_owned())?;
    plain_markup(xml)?;
    let fields = fields(xml);
    if fields.is_empty() {
        return Err("the return has no form fields".into());
    }
    let Some(form) = forms::find(expected.form) else {
        return Err(format!("this server does not know the {by}'s form {}", quoted(expected.form)));
    };
    if let Some(field) = fields.iter().find(|field| !form.holds(field.prefix)) {
        return Err(match fields.iter().any(|field| form.owns(field.prefix)) {
            true => "the return mixes fields of several forms".into(),
            false => {
                let prefix = field.prefix.to_ascii_lowercase();
                format!("the return is a {} form, not the {by}'s {}", quoted(&prefix), expected.form)
            }
        });
    }
    if !fields.iter().any(|field| form.owns(field.prefix)) {
        return Err(format!("the return has no field of the {by}'s form {}", expected.form));
    }
    one_value_each(form, &fields)?;

    let [root1, root2, root3, branch] = form.tin.map(|name| value(&fields, name));
    let zeros = if branch.len() == 3 { "00" } else { "" };
    if format!("{root1}{root2}{root3}{zeros}{branch}") != expected.tin {
        return Err(format!("the TIN in the return is not the {by}'s TIN"));
    }
    same_period(form, &fields, expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn ticket(tin: &str, form: &str, period: &str) -> TicketClaims {
        TicketClaims {
            iss: String::new(),
            aud: String::new(),
            sub: Uuid::nil(),
            account_id: Uuid::nil(),
            device_id: Uuid::nil(),
            tin: tin.into(),
            form: form.into(),
            period: period.into(),
            payload_sha256: String::new(),
            email: String::new(),
            jti: Uuid::nil(),
            iat: 0,
            exp: 0,
        }
    }

    fn line(key: &str, value: &str) -> String {
        format!("<div>{key}={value}{key}=</div>\t\r\n            ")
    }

    fn xml_1701q(tin: [&str; 4], year: &str, quarter: u8) -> Vec<u8> {
        let mut xml = String::from("<?xml version='1.0'?>\t\r\n            ");
        xml += &line("frm1701q:txtYear", year);
        for q in 1..=3 {
            xml += &line(&format!("frm1701q:DateQuarter_{q}"), if q == quarter { "true" } else { "false" });
        }
        xml += &line("frm1701q:txtTIN1", tin[0]);
        xml += &line("frm1701q:txtTIN2", tin[1]);
        xml += &line("frm1701q:txtTIN3", tin[2]);
        xml += &line("frm1701q:txtBranchCode", tin[3]);
        xml += &line("frm1701q:txtBirthYear", "1990");
        xml += &line("frm1701q:txtPg2TIN1", "999");
        xml.into_bytes()
    }

    #[test]
    fn a_return_matches_its_ticket() {
        let xml = xml_1701q(["000", "123", "453", "00000"], "2026", 1);
        assert_eq!(check(&xml, &ticket("00012345300000", "1701Qv2018", "2026Q1")), Ok(()));
    }

    #[test]
    fn a_different_tin_form_or_period_is_refused() {
        let xml = xml_1701q(["000", "123", "453", "00000"], "2026", 1);
        assert!(check(&xml, &ticket("00012345400000", "1701Qv2018", "2026Q1")).unwrap_err().contains("TIN"));
        assert!(check(&xml, &ticket("00012345300000", "1601Cv2018", "012026")).unwrap_err().contains("form"));
        assert!(check(&xml, &ticket("00012345300000", "1701Qv2018", "2025Q1")).unwrap_err().contains("2026"));
        assert!(check(&xml, &ticket("00012345300000", "1701Qv2018", "2026Q2")).unwrap_err().contains("quarter"));
        assert!(check(b"not xml", &ticket("00012345300000", "1701Qv2018", "2026Q1")).is_err());
    }

    #[test]
    fn the_ticket_refusals_read_as_before() {
        let xml = xml_1701q(["000", "123", "453", "00000"], "2026", 1);
        assert_eq!(
            check(&xml, &ticket("00012345400000", "1701Qv2018", "2026Q1")).unwrap_err(),
            "the TIN in the return is not the ticket's TIN"
        );
        assert_eq!(
            check(&xml, &ticket("00012345300000", "1601Cv2018", "012026")).unwrap_err(),
            "the return is a frm1701q form, not the ticket's 1601Cv2018"
        );
    }

    #[test]
    fn a_v1_return_matches_its_file_name() {
        let name = |filename: &str| crate::filing::submissions::parse_filename(filename).unwrap();
        let xml = xml_1701q(["000", "123", "453", "00000"], "2026", 1);
        assert_eq!(check_named(&xml, &name("00012345300000-1701Qv2018-2026Q1#a@example.test#.xml")), Ok(()));
        // A 12-digit name with a 3-digit branch is the same head office.
        assert_eq!(check_named(&xml, &name("000123453000-1701Qv2018-2026Q1#a@example.test#.xml")), Ok(()));
        for (filename, words) in [
            (
                "00012345400000-1701Qv2018-2026Q1#a@example.test#.xml",
                "the TIN in the return is not the file name's TIN",
            ),
            (
                "00012345300001-1701Qv2018-2026Q1#a@example.test#.xml",
                "the TIN in the return is not the file name's TIN",
            ),
            ("00012345300000-1601Cv2018-012026#a@example.test#.xml", "not the file name's 1601Cv2018"),
            ("00012345300000-1701Qv2018-2025Q1#a@example.test#.xml", "not the file name's period 2025Q1"),
            ("00012345300000-1701Qv2018-2026Q2#a@example.test#.xml", "quarter 1, not the file name's period 2026Q2"),
        ] {
            let refused = check_named(&xml, &name(filename)).unwrap_err();
            assert!(refused.contains(words), "{filename}: {refused}");
        }
        assert!(check_named(b"<return/>", &name("00012345300000-1701Qv2018-2026Q1#a@example.test#.xml")).is_err());
    }

    /// `xml_1701q` for the head office of 000-123-453 in 2026 Q1, with
    /// `extra` put in right after the prolog.
    fn with(extra: &str) -> Vec<u8> {
        let xml = String::from_utf8(xml_1701q(["000", "123", "453", "00000"], "2026", 1)).unwrap();
        xml.replacen("?>", &format!("?>{extra}"), 1).into_bytes()
    }

    fn refused(xml: &[u8]) -> String {
        check(xml, &ticket("00012345300000", "1701Qv2018", "2026Q1")).unwrap_err()
    }

    /// The same identity field twice with different values: a reader that
    /// keeps the last one would read another TIN, branch or period than
    /// this check's first. Equal copies, and repeated other fields, are
    /// fine.
    #[test]
    fn an_identity_field_given_twice_with_different_values_is_refused() {
        for (field, value) in [
            ("txtTIN1", "999"),
            ("txtTIN3", "454"),
            ("TXTTIN1", "999"),
            ("txtBranchCode", "00001"),
            ("txtYear", "2025"),
            ("DateQuarter_2", "true"),
        ] {
            let xml = format!("{}{}", String::from_utf8(with("")).unwrap(), line(&format!("frm1701q:{field}"), value));
            let refused = refused(xml.as_bytes());
            assert!(refused.contains("twice") && refused.contains("different values"), "{field}: {refused}");
        }
        let same = format!("{}{}", String::from_utf8(with("")).unwrap(), line("frm1701q:txtTIN1", "000"));
        assert_eq!(check(same.as_bytes(), &ticket("00012345300000", "1701Qv2018", "2026Q1")), Ok(()));
        let other = format!("{0}{1}{1}", String::from_utf8(with("")).unwrap(), line("frm1701q:txtRemarks", "x"));
        assert_eq!(check(other.as_bytes(), &ticket("00012345300000", "1701Qv2018", "2026Q1")), Ok(()));
    }

    /// Markup an XML reader treats otherwise than this check's split: a
    /// comment or CDATA hiding a field from one of them, a processing
    /// instruction after the prolog, a `<div` with attributes or in other
    /// case that the split does not see.
    #[test]
    fn markup_the_split_reads_otherwise_is_refused() {
        let decoy = "<div>frm1701q:txtTIN1=999frm1701q:txtTIN1=</div>";
        for extra in [
            format!("<!-- {decoy} -->"),
            format!("<![CDATA[{decoy}]]>"),
            format!("<![cdata[{decoy}]]>"),
            "<?php echo 1; ?>".to_owned(),
            "<div class=\"x\">frm1701q:txtTIN1=999frm1701q:txtTIN1=</div>".to_owned(),
            "<DIV>frm1701q:txtTIN1=999frm1701q:txtTIN1=</DIV>".to_owned(),
            "<div >frm1701q:txtTIN1=999frm1701q:txtTIN1=</div>".to_owned(),
            "<div>frm1701q:txtRemarks=xfrm1701q:txtRemarks=</div >".to_owned(),
        ] {
            let refused = refused(&with(&extra));
            assert!(refused.contains("the return has"), "{extra}: {refused}");
        }
        // The prolog itself, after a byte-order mark or whitespace, is fine.
        let plain = String::from_utf8(with("")).unwrap();
        for xml in [format!("\u{feff}{plain}"), format!("  \r\n{plain}")] {
            assert_eq!(check(xml.as_bytes(), &ticket("00012345300000", "1701Qv2018", "2026Q1")), Ok(()), "{xml:?}");
        }
    }

    /// What a refusal repeats from the return is cut short.
    #[test]
    fn a_refusal_repeats_little_of_the_return() {
        let long = "x".repeat(5000);
        let xml = format!("<div>frm{long}:txtYear=2026frm{long}:txtYear=</div>");
        let refused = refused(xml.as_bytes());
        assert!(refused.chars().count() < 200, "{refused}");
        // Every field that names the return, on every form.
        for case in first_of_each_form() {
            for (name, _) in case.read().iter().filter(|(_, value)| value != "false") {
                let refused = case.check(&case.with(name, &long)).unwrap_err();
                assert!(refused.chars().count() < 200, "{} {name}: {refused}", case.form);
            }
        }
    }

    /// A file name and the return in it, as the app made them
    /// (`tests/fixtures/app_returns.md`).
    #[derive(serde::Deserialize)]
    struct Case {
        form: String,
        name: String,
        case: String,
        xml: String,
    }

    impl Case {
        fn all(text: &str) -> Vec<Case> {
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        }

        fn named(&self) -> IafName {
            submissions::parse_filename(&self.name).unwrap_or_else(|error| panic!("{}: {error}", self.name))
        }

        fn ticket(&self) -> TicketClaims {
            let name = self.named();
            ticket(&format!("{}{}", name.tin.root(), name.tin.branch()), &name.form_type, &name.period)
        }

        fn check(&self, xml: &str) -> Result<(), String> {
            check(xml.as_bytes(), &self.ticket())
        }

        /// The fields the check reads in this return, with their values.
        fn read(&self) -> Vec<(String, String)> {
            let form = forms::find(&self.form).unwrap();
            fields(&self.xml)
                .iter()
                .filter(|field| form.reads(field.name) && !form.amended.is_some_and(|name| name == field.name))
                .map(|field| (field.name.to_owned(), field.value.to_owned()))
                .collect()
        }

        /// The return with every field `name` holding `value`.
        fn with(&self, name: &str, value: &str) -> String {
            self.rebuilt(|field| Some(if field.name == name { value.to_owned() } else { field.value.to_owned() }))
        }

        fn without(&self, name: &str) -> String {
            self.rebuilt(|field| (field.name != name).then(|| field.value.to_owned()))
        }

        fn rebuilt(&self, value: impl Fn(&Field<'_>) -> Option<String>) -> String {
            fields(&self.xml)
                .iter()
                .filter_map(|field| Some(line(&format!("{}:{}", field.prefix, field.name), &value(field)?)))
                .collect()
        }
    }

    fn app_returns() -> Vec<Case> {
        Case::all(include_str!("../../tests/fixtures/app_returns.jsonl"))
    }

    fn first_of_each_form() -> Vec<Case> {
        let mut seen = std::collections::HashSet::new();
        app_returns().into_iter().filter(|case| seen.insert(case.form.clone())).collect()
    }

    /// The app's name and return of every form, by ticket and by file name,
    /// and the name as the BIR's confirmation mail repeats it.
    fn all_match(cases: &[Case]) {
        for case in cases {
            let at = format!("{} ({})", case.name, case.case);
            assert_eq!(case.check(&case.xml), Ok(()), "{at}");
            let name = case.named();
            assert_eq!(check_named(case.xml.as_bytes(), &name), Ok(()), "{at}");
            let mailed = crate::filing::bir_mail::read_file_name(&case.name).unwrap_or_else(|| panic!("{at}"));
            assert_eq!((mailed.form_type, mailed.period), (name.form_type, name.period), "{at}");
        }
    }

    #[test]
    fn the_apps_return_of_every_form_matches_its_name() {
        assert_eq!(first_of_each_form().len(), 43);
        all_match(&app_returns());
    }

    /// Every name the app made has a key, and the period in it is the one the
    /// return's own fields spell.
    #[test]
    fn the_key_of_every_form_is_the_period_its_return_spells() {
        for case in app_returns() {
            let name = case.named();
            let key = ReturnKey::of(&name.form_type, &name.period).unwrap_or_else(|| panic!("{}", case.name));
            let form = forms::find(&case.form).unwrap();
            let spelled = period_of(form, &fields(&case.xml)).unwrap();
            // A title of one's own that ends like a version reads as one: the
            // name alone does not tell them apart.
            let versioned = key.version.map(|version| format!("{}V{version}", key.period));
            let kind = key.period.strip_prefix(&spelled.text);
            let same = matches!(kind, Some("" | "WB" | "WF")) || versioned.as_ref() == Some(&spelled.text);
            assert!(same, "{}: {key:?}", case.name);
        }
    }

    /// The box of every form that has one, as the app writes it, ticked,
    /// not ticked and left out.
    #[test]
    fn the_amended_box_of_every_form_is_read() {
        for case in first_of_each_form() {
            let read = |xml: &str| marked_amended(xml.as_bytes(), &case.form);
            let Some(name) = forms::find(&case.form).unwrap().amended else {
                assert_eq!((case.form.as_str(), read(&case.xml)), ("0605", None));
                continue;
            };
            assert!(read(&case.xml).is_some(), "{}: the app's return has the box", case.form);
            assert_eq!(read(&case.with(name, "true")), Some(true), "{}", case.form);
            assert_eq!(read(&case.with(name, "false")), Some(false), "{}", case.form);
            assert_eq!(read(&case.without(name)), None, "{}", case.form);
        }
        assert_eq!(marked_amended(b"<div>", "1701Qv2018"), None);
        assert_eq!(marked_amended(b"<div>", "9999"), None);
    }

    /// The same over whole returns, from the file the app's export wrote
    /// (`tests/fixtures/app_returns.md`).
    #[test]
    #[ignore = "needs APP_RETURNS, the app's export"]
    fn the_apps_whole_returns_match_their_names() {
        let cases = Case::all(&std::fs::read_to_string(std::env::var("APP_RETURNS").unwrap()).unwrap());
        assert!(cases.len() > 600, "{}", cases.len());
        all_match(&cases);
    }

    /// One digit, tick or letter changed in any field that names the
    /// return, or the field left out: refused, on every form.
    #[test]
    fn another_tin_branch_date_quarter_or_title_is_refused_on_every_form() {
        for case in app_returns() {
            let form = forms::find(&case.form).unwrap();
            for (name, value) in case.read() {
                let other = match value.as_str() {
                    "true" => "false".to_owned(),
                    "false" => "true".to_owned(),
                    _ => {
                        let last = if value.ends_with('1') { '2' } else { '1' };
                        format!("{}{last}", &value[..value.len() - 1])
                    }
                };
                let at = format!("{} {name}: {value} to {other}", case.name);
                let refused = case.check(&case.with(&name, &other)).expect_err(&at);
                assert_eq!(refused.contains("TIN"), form.tin.contains(&name.as_str()), "{at}: {refused}");
                let tick = value == "false";
                assert_eq!(case.check(&case.without(&name)).is_ok(), tick, "{at}: left out");
            }
        }
    }

    /// Another quarter ticked instead of the named one.
    #[test]
    fn another_quarter_is_refused_on_every_quarterly_form() {
        let mut quarterly = 0;
        for case in first_of_each_form() {
            let ticks: Vec<_> =
                case.read().into_iter().filter(|(_, value)| matches!(value.as_str(), "true" | "false")).collect();
            quarterly += usize::from(!ticks.is_empty());
            for (other, _) in ticks.iter().filter(|(_, value)| value == "false") {
                let xml = case.rebuilt(|field| {
                    let tick = ticks.iter().any(|(name, _)| name == field.name);
                    Some(if tick { (field.name == other).to_string() } else { field.value.to_owned() })
                });
                let refused = case.check(&xml).expect_err(other);
                assert!(refused.contains("for quarter"), "{} {other}: {refused}", case.name);
            }
        }
        assert_eq!(quarterly, 9);
    }

    /// A return is never taken for another form's or another version's, and
    /// a form the server does not know is refused, whatever the return holds.
    #[test]
    fn a_return_is_refused_under_every_other_forms_name() {
        let cases = first_of_each_form();
        for case in &cases {
            for other in cases.iter().filter(|other| other.form != case.form) {
                let mut claims = case.ticket();
                claims.form = other.form.clone();
                assert!(check(case.xml.as_bytes(), &claims).is_err(), "{} as {}", case.name, other.form);
            }
            // Another version of the form, or none where the app sends one.
            for version in ["v2017", "v2027", "v2018A", ""] {
                let bare = case.form.split('v').next().unwrap();
                let mut claims = case.ticket();
                claims.form = format!("{bare}{version}");
                if claims.form != case.form {
                    assert!(check(case.xml.as_bytes(), &claims).is_err(), "{} as {}", case.name, claims.form);
                }
            }
            let mut claims = case.ticket();
            claims.form = "9999v2018".into();
            let refused = check(case.xml.as_bytes(), &claims).unwrap_err();
            assert!(refused.contains("does not know"), "{refused}");
        }
    }

    /// Eight forms write their version in the field prefix: it is the
    /// ticket's.
    #[test]
    fn a_prefix_of_another_version_is_refused() {
        let mut versioned = 0;
        for case in first_of_each_form() {
            let Some((_, version)) = case.form.split_once('v') else { continue };
            let other = case.xml.replace(&format!("v{version}:"), "v2017:");
            if other != case.xml {
                versioned += 1;
                assert!(case.check(&other).is_err(), "{}", case.name);
            }
        }
        assert_eq!(versioned, 8);
    }

    /// The TIN of another person in the return, and a later page's copy,
    /// never stand in for the filer's.
    #[test]
    fn another_persons_tin_in_the_return_is_not_the_filers() {
        for (code, tin) in [("1606", "98765432100000"), ("1706", "11122233300000"), ("1801", "11122233300000")] {
            let case = first_of_each_form().into_iter().find(|case| case.form.starts_with(code)).unwrap();
            assert!(case.xml.contains(&format!("={}", &tin[..3])), "{code}");
            let mut claims = case.ticket();
            claims.tin = tin.into();
            assert!(check(case.xml.as_bytes(), &claims).unwrap_err().contains("TIN"), "{code}");
        }
        let case = first_of_each_form().into_iter().find(|case| case.form == "1604F").unwrap();
        assert!(case.xml.contains("txtPg2TIN1=123"));
        assert!(case.check(&case.with("tinA", "124")).unwrap_err().contains("TIN"));
    }

    /// `V1` after the period of a return marked amended, on every form
    /// that can be amended; on any other return it is refused.
    #[test]
    fn a_version_is_taken_only_on_an_amended_return() {
        for case in app_returns() {
            let form = forms::find(&case.form).unwrap();
            let period = case.named().period;
            for (version, right) in
                [("V1", true), ("V12", true), ("V0", false), ("V", false), ("V100", false), ("X1", false)]
            {
                let mut claims = case.ticket();
                claims.period = format!("{period}{version}");
                for amended in ["true", "false"] {
                    let xml = form.amended.map_or(case.xml.clone(), |name| case.with(name, amended));
                    let taken = right && amended == "true" && form.amended.is_some();
                    assert_eq!(check(xml.as_bytes(), &claims).is_ok(), taken, "{}{version} {amended}", case.name);
                }
            }
        }
    }

    /// The fixtures (`tests/fixtures/iaf/`) belong to the BIR relay files.
    #[cfg(feature = "bir")]
    #[test]
    fn the_fixture_returns_match() {
        let fixture = include_bytes!("../../tests/fixtures/iaf/1601C-062025.plain.xml");
        assert_eq!(check(fixture, &ticket("12345678800000", "1601Cv2018", "062025")), Ok(()));
        let fixture = include_bytes!("../../tests/fixtures/iaf/2550Q-122025Q1.plain.xml");
        let tin = fields(std::str::from_utf8(fixture).unwrap())
            .iter()
            .filter(|field| field.name.starts_with("txtTIN") || field.name == "branchCode")
            .map(|field| field.value)
            .take(4)
            .collect::<String>();
        assert_eq!(check(fixture, &ticket(&tin, "2550Qv2024", "122025Q1")), Ok(()));
    }
}
