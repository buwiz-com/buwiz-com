//! Where each form keeps the TIN, branch and period of its return: the exact
//! field names of page 1, as eBIRForms writes them, and how the form's file
//! name spells the period. 43 forms are filed; one that is not here is
//! refused, never guessed.
//!
//! `tests/fixtures/app_returns.jsonl` holds file names and returns the app
//! made for each of them.

use Part::{Always, Date, Day, Month, Quarter, ShortYear, Title, Year};

/// A piece of the period in a file name, and the field it is read from.
pub(super) enum Part {
    /// The same on every return.
    Always(&'static str),
    /// Two digits.
    Month(&'static str),
    Day(&'static str),
    /// Four digits; a field with two (`25`) is of this century.
    Year(&'static str),
    /// The year's last two digits.
    ShortYear(&'static str),
    /// One `MM/DD/YYYY` field.
    Date(&'static str),
    /// `Q` and the number of the ticked box.
    Quarter(&'static [&'static str]),
    /// `_` and the title number, in capitals and without dashes.
    Title(&'static str),
}

/// What a file name adds after the period and no field holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tail {
    None,
    /// `HHMMSS`, when the return was made.
    Clock,
    /// `WB` or `WF`.
    TaxType,
}

pub(super) struct Form {
    /// The form without its version: `1702RT` of `1702RTv2018C`.
    pub code: &'static str,
    /// The TIN's three parts and the branch code.
    pub tin: [&'static str; 4],
    pub period: &'static [Part],
    /// The "Amended Return? Yes" box, on a form that has one.
    pub amended: Option<&'static str>,
    pub tail: Tail,
    /// A second field prefix the form's returns also use.
    pub also: Option<&'static str>,
}

const TIN: [&str; 4] = ["txtTIN1", "txtTIN2", "txtTIN3", "txtBranchCode"];
const PAGE_1_TIN: [&str; 4] = ["txtPg1TIN1", "txtPg1TIN2", "txtPg1TIN3", "txtPg1TIN4"];
const LETTERED_TIN: [&str; 4] = ["tinA", "tinB", "tinC", "branchCode"];

const fn form(code: &'static str, tin: [&'static str; 4], period: &'static [Part], amended: &'static str) -> Form {
    Form { code, tin, period, amended: Some(amended), tail: Tail::None, also: None }
}

static FORMS: [Form; 43] = [
    Form {
        tail: Tail::Clock,
        amended: None,
        ..form(
            "0605",
            TIN,
            &[Month("txtReturnPeriodMonth"), Day("txtReturnPeriodDay"), Year("txtReturnPeriodYear")],
            "",
        )
    },
    form("0619E", TIN, &[Month("txtMonth"), Year("txtYear")], "optAmend:Y"),
    Form { tail: Tail::TaxType, also: None, ..form("0619F", TIN, &[Month("txtMonth"), Year("txtYear")], "optAmend:Y") },
    form("1600PT", PAGE_1_TIN, &[Month("txtPg1I1Month"), Year("txtPg1I1Year")], "rdoPg1I2AmendedYes"),
    form("1600VT", PAGE_1_TIN, &[Month("txtPg1I1Month"), Year("txtPg1I1Year")], "rdoPg1I2AmendedYes"),
    form(
        "1600WP",
        TIN,
        &[Month("DateWithholdingMonth"), Day("DateWithholdingDay"), Year("DateWithholdingYear")],
        "AmendedReturn_1",
    ),
    form("1601C", TIN, &[Month("txtMonth"), Year("txtYear")], "AmendedRtn_1"),
    form(
        "1601EQ",
        TIN,
        &[Year("txtYear"), Quarter(&["optQuarter:1", "optQuarter:2", "optQuarter:3", "optQuarter:4"])],
        "optAmend:Y",
    ),
    form(
        "1601FQ",
        TIN,
        &[Year("txtYear"), Quarter(&["OptQuarter1", "OptQuarter2", "OptQuarter3", "OptQuarter4"])],
        "AmendedRtn_1",
    ),
    form("1602Q", TIN, &[Year("txtYear"), Quarter(&["qtr_1", "qtr_2", "qtr_3", "qtr_4"])], "AmendedRtn1"),
    form(
        "1603Q",
        TIN,
        &[Year("txtYear"), Quarter(&["optQuarter1", "optQuarter2", "optQuarter3", "optQuarter4"])],
        "AmendedRtn_1",
    ),
    form("1604C", LETTERED_TIN, &[Year("txtYear")], "amendedRtn_1"),
    form("1604E", TIN, &[Year("txtYear")], "AmendedRtn_1"),
    form("1604F", LETTERED_TIN, &[Year("txtYear")], "amendedRtn_1"),
    form("1606", TIN, &[Month("txtDateMonth"), Day("txtDateDay"), Year("txtDateYear"), Title("txtTCT")], "j_id217:_1"),
    form(
        "1700",
        ["txtPg1I4TIN1", "txtPg1I4TIN2", "txtPg1I4TIN3", "txtPg1I4BranchCode"],
        &[Year("txtPg1I1Year")],
        "rdoPg1I2AmendedYes",
    ),
    form(
        "1701",
        ["txtPg1I4TIN1", "txtPg1I4TIN2", "txtPg1I4TIN3", "txtPg1I4BranchCode"],
        &[Always("12"), Year("txtPg1I1Year")],
        "rdoPg1I2AmendedYes",
    ),
    form("1701A", TIN, &[Month("txtMonth"), Year("txtYear")], "optAmendedReturn_1"),
    form(
        "1701MS",
        ["txtPg1TIN1", "txtPg1TIN2", "txtPg1TIN3", "txtPg1BranchCode"],
        &[Month("txtMonthNo1"), Year("txtYearNo1")],
        "txtAmendedYesNo2",
    ),
    form(
        "1701Q",
        TIN,
        &[Year("txtYear"), Quarter(&["DateQuarter_1", "DateQuarter_2", "DateQuarter_3"])],
        "AmendedRtn_1",
    ),
    form(
        "1702EX",
        ["txtPg1Pt1I6TINC1", "txtPg1Pt1I6TINC2", "txtPg1Pt1I6TINC3", "txtPg1Pt1I6TINC4"],
        &[Month("ddlPg1I2Date"), Year("txtPg1I2YearEnd")],
        "rdoPg1I3AmendedYes",
    ),
    form(
        "1702MX",
        ["txtPg1Pt1I6TINC1", "txtPg1Pt1I6TINC2", "txtPg1Pt1I6TINC3", "txtPg1Pt1I6TINC4"],
        &[Month("ddlPg1I2Date"), ShortYear("txtPg1I2YearEnd")],
        "rdoPg1I3AmendedYes",
    ),
    form(
        "1702Q",
        TIN,
        &[Year("txtYrEndYear"), Quarter(&["rbQuarter_1", "rbQuarter_2", "rbQuarter_3"])],
        "rbAmendedRtn_1",
    ),
    form(
        "1702RT",
        ["txtPg1Pt1I6TIN1", "txtPg1Pt1I6TIN2", "txtPg1Pt1I6TIN3", "txtPg1Pt1I6TIN4"],
        &[Month("ddlPg1I2Month"), Year("txtPg1I2Year")],
        "rdoPg1I3AmmendYes",
    ),
    form("1706", TIN, &[Month("txtDateMonth"), Day("txtDateDay"), Year("txtDateYear"), Title("txtTCT")], "j_id217:_1"),
    form("1707", PAGE_1_TIN, &[Month("txtPg1I1Month"), Day("txtPg1I1Day"), Year("txtPg1I1Year")], "rdoPg1I2AmendedYes"),
    Form {
        tail: Tail::None,
        also: Some("frm1707"),
        ..form(
            "1707A",
            ["txtI5TIN1", "txtI5TIN2", "txtI5TIN3", "txtI5BranchMask"],
            &[Month("txtI1YearEndMonth"), Day("txtI1YearEndDay"), Year("txtI1YearEndYear")],
            "rdoI2AmemdedYes",
        )
    },
    form("1800", TIN, &[Month("txtMonth"), Day("txtDate"), Year("txtYear")], "AmendedRtn_1"),
    form(
        "1801",
        ["tinA_1", "tinB_1", "tinC_1", "branchCode_1"],
        &[Month("txtDateMonth"), Day("txtDateDay"), Year("txtDateYear")],
        "amendedRtn_1",
    ),
    form("2000", TIN, &[Month("txtMonth"), Year("txtYear")], "AmendedRtn_1"),
    form("2000OT", TIN, &[Date("txtTransactionDate")], "AmendedRtn_1"),
    form("2200A", LETTERED_TIN, &[Month("txtDateMonth"), Day("txtDateDay"), Year("txtDateYear")], "amendedRtn_1"),
    form("2200AN", TIN, &[Month("txtMonth"), Day("txtDate"), Year("txtYear")], "AmendedRtn1"),
    form(
        "2200C",
        PAGE_1_TIN,
        &[Month("txtPg1I1Month"), Day("txtPg1I1Day"), Year("txtPg1I1Year")],
        "rdoPg1I2AmendedYes",
    ),
    form(
        "2200M",
        PAGE_1_TIN,
        &[Month("txtPg1I1Month"), Day("txtPg1I1Day"), Year("txtPg1I1Year")],
        "rdoPg1I2AmendedYes",
    ),
    form(
        "2200P",
        PAGE_1_TIN,
        &[Month("txtPg1I1Month"), Day("txtPg1I1Day"), Year("txtPg1I1Year")],
        "rdoPg1I2AmendedYes",
    ),
    Form {
        tail: Tail::Clock,
        also: None,
        ..form("2200S", TIN, &[Month("txtMonth1"), Day("txtDate"), Year("txtForYr")], "amendedRtn_1")
    },
    form("2200T", LETTERED_TIN, &[Month("txtDateMonth"), Day("txtDateDay"), Year("txtDateYear")], "amendedRtn_1"),
    form("2550M", TIN, &[Month("RtnYear"), Year("txtYear")], "OptAmendedYN1"),
    form(
        "2550Q",
        ["txtTIN1", "txtTIN2", "txtTIN3", "branchCode"],
        &[
            Month("selectedMonthNo2"),
            Year("txtYearNo2"),
            Quarter(&["OptQuarter1", "OptQuarter2", "OptQuarter3", "OptQuarter4"]),
        ],
        "amendedReturnYesNo5",
    ),
    form(
        "2551Q",
        TIN,
        &[Month("rtnMonth"), Year("txtYear"), Quarter(&["qtr_1", "qtr_2", "qtr_3", "qtr_4"])],
        "amendedRtn_1",
    ),
    form("2552", PAGE_1_TIN, &[Month("txtPg1I1Month"), Day("txtPg1I1Day"), Year("txtPg1I1Year")], "rdoPg1I2AmendedYes"),
    form(
        "2553",
        TIN,
        &[
            Month("itemYearEndMonth"),
            Year("txtYearEnded"),
            Quarter(&["optQtr:_1", "optQtr:_2", "optQtr:_3", "optQtr:_4"]),
        ],
        "optAmended_1",
    ),
];

/// `1702RT` of `1702RTv2018C`: a form type without its version, a `v`, four
/// digits and at most one letter.
pub(super) fn code(form_type: &str) -> &str {
    let Some(at) = form_type.rfind(['v', 'V']) else { return form_type };
    let version = &form_type.as_bytes()[at + 1..];
    let versioned = matches!(version.len(), 4 | 5)
        && version[..4].iter().all(u8::is_ascii_digit)
        && version[4..].iter().all(u8::is_ascii_alphabetic);
    if versioned { &form_type[..at] } else { form_type }
}

pub(super) fn find(form_type: &str) -> Option<&'static Form> {
    let code = code(form_type);
    FORMS.iter().find(|form| form.code.eq_ignore_ascii_case(code))
}

impl Form {
    /// Whether `prefix` (`frm1702RT`, `frm2550qv2024`) is this form's own.
    pub fn owns(&self, prefix: &str) -> bool {
        prefix.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("frm"))
            && code(&prefix[3..]).eq_ignore_ascii_case(self.code)
    }

    /// Whether one of its returns may hold a field with this prefix.
    pub fn holds(&self, prefix: &str) -> bool {
        self.owns(prefix) || self.also.is_some_and(|also| also.eq_ignore_ascii_case(prefix))
    }

    /// Whether the check reads the field `name`.
    pub fn reads(&self, name: &str) -> bool {
        self.tin.iter().chain(&self.amended).any(|field| field.eq_ignore_ascii_case(name))
            || self.period.iter().any(|part| match part {
                Always(_) => false,
                Month(field) | Day(field) | Year(field) | ShortYear(field) | Date(field) | Title(field) => {
                    field.eq_ignore_ascii_case(name)
                }
                Quarter(boxes) => boxes.iter().any(|field| field.eq_ignore_ascii_case(name)),
            })
    }
}
