//! When are two sends the same return? The form without its version and the
//! period in one spelling, read from the texts a ticket or a file name
//! holds ([`ReturnKey::of`]). The TIN and branch belong to it too, and
//! whether the return is an original or an amended one, which the names do
//! not reliably say; those are the caller's.

use super::super::super::submissions;
use super::forms::{self, Form, Part, Tail};

/// One return of a TIN, whichever device or account names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnKey {
    /// The form without its version: `1701Q` of `1701Qv2018`.
    pub family: &'static str,
    /// The period without the clock (0605, 2200S) and without the version of
    /// an amended return. A tax type (0619F) and a title number (1606,
    /// 1706) stay: they tell two returns apart.
    pub period: String,
    /// The number after `V`, on an amended return that was named with one.
    /// None does not mean an original.
    pub version: Option<u8>,
    /// Two originals of this form and period may both be right: it is filed
    /// for a payment, a sale or a removal, not once for the period.
    pub several: bool,
    /// The forms that replace one another for a year, and the year: whoever
    /// filed one of them does not file another.
    pub instead: Option<(&'static str, String)>,
}

/// Forms filed for one payment, sale, gift, estate, removal, week or day of
/// trading, so more than one may be right for a day or a month.
const SEVERAL: [&str; 18] = [
    "0605", "1600WP", "1606", "1706", "1707", "1707A", "1800", "1801", "2000", "2000OT", "2200A", "2200AN", "2200C",
    "2200M", "2200P", "2200S", "2200T", "2552",
];

/// The yearly income tax returns of a person, and of a company: one of
/// each group is filed for a year.
const PERSONS_YEAR: [&str; 4] = ["1700", "1701", "1701A", "1701MS"];
const COMPANYS_YEAR: [&str; 3] = ["1702RT", "1702EX", "1702MX"];

impl ReturnKey {
    /// Whether `code` is a form's code without its version, as [`Self::of`]
    /// writes it.
    pub fn is_family(code: &str) -> bool {
        forms::families().any(|family| family == code)
    }

    /// The forms, without their version, of which two originals for one period may both be
    /// right.
    pub fn several() -> &'static [&'static str] {
        &SEVERAL
    }

    /// Every form's code without its version, in order.
    pub fn families() -> Vec<&'static str> {
        let mut families: Vec<_> = forms::families().collect();
        families.sort_unstable();
        families.dedup();
        families
    }

    /// The form without its version, also of a form that is not filed here:
    /// for a known one the `family` of its keys, whatever the period.
    pub fn family_of(form_type: &str) -> &str {
        forms::unversioned(form_type)
    }

    /// The key of a return of `form_type` for `period`, as a ticket and a
    /// file name write them. None for a form that is not filed here, or a
    /// period its form does not write: nothing is guessed.
    pub fn of(form_type: &str, period: &str) -> Option<ReturnKey> {
        let form = forms::find(form_type)?;
        let family = forms::unversioned(form.form_type);
        let (year, end) = read(form, period)?;
        let (head, rest) = period.split_at(end);
        let (kept, rest) = match form.tail {
            Tail::None => ("", rest),
            Tail::Clock => {
                let clock = rest.get(..6).filter(|clock| clock.bytes().all(|byte| byte.is_ascii_digit()))?;
                ("", &rest[clock.len()..])
            }
            Tail::TaxType => {
                let kind = rest.get(..2).filter(|kind| matches!(*kind, "WB" | "WF"))?;
                (kind, &rest[2..])
            }
        };
        let version = match rest {
            "" => None,
            _ if submissions::version_part(rest) => rest[1..].parse().ok(),
            _ => return None,
        };
        let instead = [("person", &PERSONS_YEAR[..]), ("company", &COMPANYS_YEAR[..])]
            .into_iter()
            .find(|(_, forms)| forms.contains(&family))
            .map(|(group, _)| (group, year));
        Some(ReturnKey {
            family,
            period: format!("{head}{kept}"),
            version,
            several: SEVERAL.contains(&family),
            instead,
        })
    }
}

/// The year `period` names, in four digits, and where the part the form's
/// own fields spell ends in it.
fn read(form: &Form, period: &str) -> Option<(String, usize)> {
    let (mut year, mut at) = (String::new(), 0);
    // The next `width` characters, when they are digits.
    let digits = |at: &mut usize, width: usize| {
        let piece = period.get(*at..*at + width)?;
        *at += width;
        piece.bytes().all(|byte| byte.is_ascii_digit()).then_some(piece)
    };
    let within = |piece: &str, most: u32| piece.parse().is_ok_and(|number: u32| (1..=most).contains(&number));
    for part in form.period {
        match part {
            Part::Always(text) => {
                period.get(at..)?.starts_with(text).then_some(())?;
                at += text.len();
            }
            Part::Month(_) => drop(digits(&mut at, 2).filter(|month| within(month, 12))?),
            Part::Day(_) => drop(digits(&mut at, 2).filter(|day| within(day, 31))?),
            Part::Year(_) => digits(&mut at, 4)?.clone_into(&mut year),
            Part::ShortYear(_) => year = format!("20{}", digits(&mut at, 2)?),
            Part::Date(_) => {
                digits(&mut at, 2).filter(|month| within(month, 12))?;
                digits(&mut at, 2).filter(|day| within(day, 31))?;
                digits(&mut at, 4)?.clone_into(&mut year);
            }
            Part::Quarter(boxes) => {
                period.get(at..)?.starts_with('Q').then_some(())?;
                at += 1;
                digits(&mut at, 1).filter(|quarter| within(quarter, boxes.len() as u32))?;
            }
            // Up to the version, if the name ends in one.
            Part::Title(_) => {
                let title = period.get(at..)?.strip_prefix('_')?;
                let own = match title.rfind('V') {
                    Some(end) if end > 0 && submissions::version_part(&title[end..]) => end,
                    _ => title.len(),
                };
                submissions::title_part(&title[..own]).then_some(())?;
                at += 1 + own;
            }
        }
    }
    Some((year, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(form: &str, period: &str) -> ReturnKey {
        ReturnKey::of(form, period).unwrap_or_else(|| panic!("{form} {period}"))
    }

    #[test]
    fn the_same_return_has_one_key_whatever_its_name_adds() {
        // The clock of 0605 and 2200S, and the version of an amended return.
        for (form, one, other) in [
            ("0605", "12312025090203", "12312025141500"),
            ("2200S", "06302025015404", "06302025015404V2"),
            ("1701Qv2018", "2025Q1", "2025Q1V1"),
            ("0619F", "062025WB", "062025WBV3"),
            ("1606", "06152025_T123456", "06152025_T123456V2"),
        ] {
            let (one, other) = (key(form, one), key(form, other));
            assert_eq!((one.family, &one.period), (other.family, &other.period), "{form}");
        }
        assert_eq!(key("0605", "12312025090203").period, "12312025");
        assert_eq!(key("1701Qv2018", "2025Q1V12").version, Some(12));
        assert_eq!(key("1701Qv2018", "2025Q1").version, None);
        assert_eq!(key("1701Qv2018", "2025Q1").family, "1701Q");
    }

    #[test]
    fn a_forms_family_needs_no_period() {
        for (form, period) in [("1701Qv2018", "2025Q1"), ("1702RTv2018C", "122025"), ("1701A", "122025")] {
            assert_eq!(ReturnKey::family_of(form), key(form, period).family);
        }
        assert_eq!(ReturnKey::family_of("2307"), "2307");
    }

    #[test]
    fn another_period_tax_type_or_title_is_another_return() {
        for (form, one, other) in [
            ("1701Qv2018", "2025Q1", "2025Q2"),
            ("1601Cv2018", "062025", "072025"),
            ("0619F", "062025WB", "062025WF"),
            ("1606", "06152025_T123456", "06152025_T123457"),
            ("2550Qv2024", "122025Q1", "122025Q2"),
        ] {
            assert_ne!(key(form, one).period, key(form, other).period, "{form}");
        }
    }

    #[test]
    fn a_text_its_form_does_not_write_has_no_key() {
        for (form, period) in [
            ("1701Qv2018", "2025Q4"),
            ("1701Qv2018", "2025"),
            ("1701Qv2018", "2025Q1V0"),
            ("1701Qv2018", "2025Q1x"),
            ("1601Cv2018", "132025"),
            ("1601Cv2018", "2025"),
            ("0605", "12312025"),
            ("0619F", "062025"),
            ("1606", "06152025"),
            ("1701v2018", "062025"),
            ("1701Q", "2025Q1"),
            ("9999", "2025"),
            ("1604C", "20é5"),
        ] {
            assert_eq!(ReturnKey::of(form, period), None, "{form} {period}");
        }
    }

    #[test]
    fn the_yearly_income_tax_returns_replace_one_another() {
        let person = Some(("person", "2025".to_owned()));
        let company = Some(("company", "2025".to_owned()));
        for (form, period, instead) in [
            ("1700v2018", "2025", &person),
            ("1701v2018", "122025", &person),
            ("1701A", "122025", &person),
            ("1701MS", "122025", &person),
            ("1702RTv2018C", "122025", &company),
            ("1702EXv2018C", "122025", &company),
            ("1702MXv2018C", "1225", &company),
            ("1701Qv2018", "2025Q1", &None),
            ("1702Qv2018C", "2025Q1", &None),
        ] {
            assert_eq!(&key(form, period).instead, instead, "{form}");
        }
    }

    /// Every form is either filed once for its period or listed as one that
    /// may come more than once; a name in a list is a form.
    #[test]
    fn the_lists_name_forms_that_are_filed() {
        let families: Vec<&str> = forms::families().collect();
        for listed in SEVERAL.iter().chain(&PERSONS_YEAR).chain(&COMPANYS_YEAR) {
            assert!(families.contains(listed), "{listed}");
        }
    }
}
