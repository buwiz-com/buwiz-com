//! The BIR forms the Buwiz Forms app has, as the public pages describe them
//! (`src/account/pages/bir_forms.rs`): what each is for and when it is due.
//! The names are those printed on the forms. The due dates are those of the
//! app's calendar and of the BIR's guides to each form, for returns that are not
//! filed through eFPS.

use std::sync::LazyLock;

/// What the app does with a finished form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ends {
    Filed,
    /// Prepared, checked and printed, and filed another way.
    Printed,
    /// Given to somebody, not to the BIR.
    Certificate,
}

#[derive(Debug)]
pub struct Form {
    pub code: &'static str,
    pub name: &'static str,
    pub purpose: &'static str,
    /// Empty for a form that is not filed.
    pub due: &'static str,
    pub ends: Ends,
}

/// Forms of one kind, under its heading.
#[derive(Debug)]
pub struct Group {
    pub name: &'static str,
    pub forms: &'static [Form],
}

pub const LIST: &str = "/bir-forms";
pub const DEADLINES: &str = "/bir-deadlines";
pub const EBIRFORMS: &str = "/ebirforms-mac-iphone-android";

/// When these pages last changed, for the sitemap.
pub const CHANGED: &str = "2026-12-31";

const APRIL_15: &str = "On or before April 15 of the following year.";
const FOURTH_MONTH: &str =
    "On or before the 15th day of the fourth month after the taxable year closes: April 15 for a calendar year.";
const QUARTER_25: &str = "Within 25 days after the close of the quarter.";
const MONTH_10: &str = "On or before the 10th day of the following month.";
const FIRST_MONTHS_10: &str =
    "For each of the first two months of a quarter, on or before the 10th day of the following month.";
const QUARTER_END: &str = "On or before the last day of the month after the quarter closes.";
const MONTH_5: &str = "Within five days after the close of the month of the taxable document.";

pub const GROUPS: &[Group] = &[
    Group {
        name: "Income tax",
        forms: &[
            Form {
                code: "1700",
                name: "Annual Income Tax Return for Individuals Earning Purely Compensation Income",
                purpose: "For a person whose only income is a salary and who has to file a return of their own.",
                due: APRIL_15,
                ends: Ends::Filed,
            },
            Form {
                code: "1701",
                name: "Annual Income Tax Return for Individuals, Estates and Trusts",
                purpose: "For a person with income from a business or a profession, or with that and a salary, and for estates and trusts.",
                due: APRIL_15,
                ends: Ends::Filed,
            },
            Form {
                code: "1701A",
                name: "Annual Income Tax Return for Individuals (8% or Optional Standard Deduction)",
                purpose: "For a person with income only from a business or a profession who uses the 8% rate, or the graduated rates with the optional standard deduction.",
                due: APRIL_15,
                ends: Ends::Filed,
            },
            Form {
                code: "1701MS",
                name: "Annual Income Tax Return for Micro and Small Taxpayers",
                purpose: "For a person classified as a micro or a small taxpayer.",
                due: APRIL_15,
                ends: Ends::Filed,
            },
            Form {
                code: "1701Q",
                name: "Quarterly Income Tax Return for Individuals, Estates and Trusts",
                purpose: "For a person with income from a business or a profession, and for estates and trusts, for each of the first three quarters of the year.",
                due: "May 15 for the first quarter, August 15 for the second and November 15 for the third.",
                ends: Ends::Filed,
            },
            Form {
                code: "1702EX",
                name: "Annual Income Tax Return for Corporations and Partnerships (Exempt)",
                purpose: "For a corporation, a partnership or another non-individual taxpayer that is exempt from income tax.",
                due: FOURTH_MONTH,
                ends: Ends::Filed,
            },
            Form {
                code: "1702MX",
                name: "Annual Income Tax Return for Corporations and Partnerships (Mixed Income)",
                purpose: "For a corporation, a partnership or another non-individual taxpayer with income under more than one income tax rate.",
                due: FOURTH_MONTH,
                ends: Ends::Filed,
            },
            Form {
                code: "1702Q",
                name: "Quarterly Income Tax Return for Corporations and Partnerships",
                purpose: "For a corporation, a partnership or another non-individual taxpayer, for each of the first three quarters of its taxable year.",
                due: "Within 60 days after the close of each of the first three quarters of the taxable year.",
                ends: Ends::Filed,
            },
            Form {
                code: "1702RT",
                name: "Annual Income Tax Return for Corporations and Partnerships (Regular Rate)",
                purpose: "For a corporation, a partnership or another non-individual taxpayer whose income is all under the regular income tax rate.",
                due: FOURTH_MONTH,
                ends: Ends::Filed,
            },
        ],
    },
    Group {
        name: "VAT and percentage tax",
        forms: &[
            Form {
                code: "2550M",
                name: "Monthly Value-Added Tax Declaration",
                purpose: "The monthly declaration of value-added tax used for months before 2023. VAT is now filed for each quarter on BIR Form 2550Q.",
                due: "No longer required for months from January 2023 on.",
                ends: Ends::Filed,
            },
            Form {
                code: "2550Q",
                name: "Quarterly Value-Added Tax Return",
                purpose: "For a VAT-registered taxpayer, for each quarter.",
                due: QUARTER_25,
                ends: Ends::Filed,
            },
            Form {
                code: "2551Q",
                name: "Quarterly Percentage Tax Return",
                purpose: "For a taxpayer who is not VAT-registered and pays percentage tax, for each quarter.",
                due: QUARTER_25,
                ends: Ends::Filed,
            },
            Form {
                code: "2552",
                name: "Percentage Tax Return on Transactions Involving Shares of Stock",
                purpose: "For the percentage tax on shares of stock sold through the local stock exchange or in a public offering.",
                due: "For sales through the local stock exchange and secondary offerings, within five banking days from the date the tax was collected.",
                ends: Ends::Filed,
            },
            Form {
                code: "2553",
                name: "Return of Percentage Tax Payable Under Special Laws",
                purpose: "For percentage tax that a special law sets for a taxpayer.",
                due: "On or before the due date that the special law sets.",
                ends: Ends::Filed,
            },
        ],
    },
    Group {
        name: "Withholding tax",
        forms: &[
            Form {
                code: "0619E",
                name: "Monthly Remittance Form of Creditable Income Taxes Withheld (Expanded)",
                purpose: "For a withholding agent, to remit the expanded withholding tax of the first two months of a quarter. The quarter itself is on BIR Form 1601EQ.",
                due: FIRST_MONTHS_10,
                ends: Ends::Filed,
            },
            Form {
                code: "0619F",
                name: "Monthly Remittance Form of Final Income Taxes Withheld",
                purpose: "For a withholding agent, to remit the final withholding tax of the first two months of a quarter. The quarter itself is on BIR Form 1601FQ.",
                due: FIRST_MONTHS_10,
                ends: Ends::Filed,
            },
            Form {
                code: "1600PT",
                name: "Monthly Remittance Return of Other Percentage Taxes Withheld",
                purpose: "For a withholding agent that withheld percentage tax from its payments in a month.",
                due: MONTH_10,
                ends: Ends::Filed,
            },
            Form {
                code: "1600VT",
                name: "Monthly Remittance Return of Value-Added Tax Withheld",
                purpose: "For a withholding agent that withheld value-added tax from its payments in a month.",
                due: MONTH_10,
                ends: Ends::Filed,
            },
            Form {
                code: "1600WP",
                name: "Remittance Return of Percentage Tax on Winnings and Prizes Withheld by Race Track Operators",
                purpose: "For a race track operator that withheld the tax on winnings and prizes.",
                due: "Within 20 days from the date the tax was deducted and withheld.",
                ends: Ends::Filed,
            },
            Form {
                code: "1601C",
                name: "Monthly Remittance Return of Income Taxes Withheld on Compensation",
                purpose: "For an employer that withheld tax from the pay of its employees in a month.",
                due: "On or before the 10th day of the following month. For December, on or before January 15.",
                ends: Ends::Filed,
            },
            Form {
                code: "1601EQ",
                name: "Quarterly Remittance Return of Creditable Income Taxes Withheld (Expanded)",
                purpose: "For a withholding agent, for the expanded withholding tax of a quarter.",
                due: QUARTER_END,
                ends: Ends::Filed,
            },
            Form {
                code: "1601FQ",
                name: "Quarterly Remittance Return of Final Income Taxes Withheld",
                purpose: "For a withholding agent, for the final withholding tax of a quarter.",
                due: QUARTER_END,
                ends: Ends::Filed,
            },
            Form {
                code: "1602Q",
                name: "Quarterly Remittance Return of Final Taxes Withheld on Interest Paid on Deposits and Yield on Deposit Substitutes, Trusts, Etc.",
                purpose: "For a bank or another payor that withheld final tax on interest and yields in a quarter.",
                due: QUARTER_END,
                ends: Ends::Filed,
            },
            Form {
                code: "1603Q",
                name: "Quarterly Remittance Return of Final Income Taxes Withheld on Fringe Benefits Paid to Employees Other Than Rank and File",
                purpose: "For an employer that gave fringe benefits to managers and supervisors in a quarter.",
                due: QUARTER_END,
                ends: Ends::Filed,
            },
            Form {
                code: "1604C",
                name: "Annual Information Return of Income Taxes Withheld on Compensation",
                purpose: "For an employer, a yearly report of the pay of its employees and the tax withheld from it.",
                due: "On or before January 31 of the following year.",
                ends: Ends::Filed,
            },
            Form {
                code: "1604E",
                name: "Annual Information Return of Creditable Income Taxes Withheld (Expanded)",
                purpose: "For a withholding agent, a yearly report of the income payments under expanded withholding tax and of those exempt from withholding.",
                due: "On or before March 1 of the following year.",
                ends: Ends::Filed,
            },
            Form {
                code: "1604F",
                name: "Annual Information Return of Income Payments Subjected to Final Withholding Taxes",
                purpose: "For a withholding agent, a yearly report of the income payments under final withholding tax.",
                due: "On or before January 31 of the following year.",
                ends: Ends::Filed,
            },
            Form {
                code: "1606",
                name: "Withholding Tax Remittance Return for Onerous Transfer of Real Property Other Than Capital Asset",
                purpose: "For a buyer that withheld tax on the purchase of real property that is not a capital asset of the seller.",
                due: "On or before the 10th day of the month after the month of the sale.",
                ends: Ends::Filed,
            },
            Form {
                code: "2307",
                name: "Certificate of Creditable Tax Withheld at Source",
                purpose: "A certificate that a withholding agent gives to the person it paid, showing the income and the tax withheld from it. The person who gets it uses it as proof of a tax credit.",
                due: "",
                ends: Ends::Certificate,
            },
        ],
    },
    Group {
        name: "Payment",
        forms: &[Form {
            code: "0605",
            name: "Payment Form",
            purpose: "For paying a tax or a fee that has no return of its own, such as a penalty or a deficiency tax.",
            due: "The due date of the tax or the fee that is paid.",
            ends: Ends::Filed,
        }],
    },
    Group {
        name: "Capital gains, donor's and estate tax",
        forms: &[
            Form {
                code: "1706",
                name: "Capital Gains Tax Return for Real Property",
                purpose: "For the sale, exchange or other disposition of real property that is a capital asset.",
                due: "Within 30 days after each sale, exchange or disposition.",
                ends: Ends::Filed,
            },
            Form {
                code: "1707",
                name: "Capital Gains Tax Return for Shares of Stock Not Traded Through the Local Stock Exchange",
                purpose: "For the sale of shares of stock that was not made through the local stock exchange.",
                due: "Within 30 days after each sale, barter, exchange or disposition.",
                ends: Ends::Filed,
            },
            Form {
                code: "1707A",
                name: "Annual Capital Gains Tax Return for Shares of Stock Not Traded Through the Local Stock Exchange",
                purpose: "The yearly return of the sales of shares of stock that were not made through the local stock exchange.",
                due: "For a person, on or before April 15 of the following year. For a corporation, on or before the 15th day of the fourth month after its taxable year closes.",
                ends: Ends::Filed,
            },
            Form {
                code: "1800",
                name: "Donor's Tax Return",
                purpose: "For a person or a company that gives a donation.",
                due: "Within 30 days after the date of the gift.",
                ends: Ends::Filed,
            },
            Form {
                code: "1801",
                name: "Estate Tax Return",
                purpose: "For the estate of a person who died.",
                due: "Within one year from the death.",
                ends: Ends::Filed,
            },
        ],
    },
    Group {
        name: "Documentary stamp tax",
        forms: &[
            Form {
                code: "2000",
                name: "Monthly Documentary Stamp Tax Declaration/Return",
                purpose: "For documentary stamp tax on the taxable documents of a month.",
                due: MONTH_5,
                ends: Ends::Filed,
            },
            Form {
                code: "2000OT",
                name: "Documentary Stamp Tax Declaration/Return (One-Time Transactions)",
                purpose: "For documentary stamp tax on a one-time transaction, such as a sale of real property or of shares of stock.",
                due: MONTH_5,
                ends: Ends::Filed,
            },
        ],
    },
    Group {
        name: "Excise tax",
        forms: &[
            Form {
                code: "2200A",
                name: "Excise Tax Return for Alcohol Products",
                purpose: "For excise tax on alcohol products.",
                due: "Before the products are removed from the place of production.",
                ends: Ends::Printed,
            },
            Form {
                code: "2200AN",
                name: "Excise Tax Return for Automobiles and Non-Essential Goods",
                purpose: "For excise tax on automobiles and non-essential goods.",
                due: "Before the products are removed from the place of production.",
                ends: Ends::Printed,
            },
            Form {
                code: "2200C",
                name: "Excise Tax Return for Cosmetic Procedures",
                purpose: "For excise tax on cosmetic procedures.",
                due: MONTH_10,
                ends: Ends::Filed,
            },
            Form {
                code: "2200M",
                name: "Excise Tax Return for Mineral Products",
                purpose: "For excise tax on mineral products.",
                due: "When the products are removed from the place of production.",
                ends: Ends::Printed,
            },
            Form {
                code: "2200P",
                name: "Excise Tax Return for Petroleum Products",
                purpose: "For excise tax on petroleum products.",
                due: "Before the products are removed from the place of production.",
                ends: Ends::Printed,
            },
            Form {
                code: "2200S",
                name: "Excise Tax Return for Sweetened Beverages",
                purpose: "For excise tax on sweetened beverages.",
                due: "Before the products are removed from the place of production.",
                ends: Ends::Filed,
            },
            Form {
                code: "2200T",
                name: "Excise Tax Return for Tobacco, Heated Tobacco and Vapor Products",
                purpose: "For excise tax on tobacco, heated tobacco and vapor products.",
                due: "Before the products are removed from the place of production.",
                ends: Ends::Filed,
            },
        ],
    },
];

/// A form's own page: its address and what its `<head>` says.
#[derive(Debug)]
pub struct FormPage {
    pub path: String,
    pub title: String,
    pub description: String,
    pub form: &'static Form,
    pub group: &'static Group,
}

pub static PAGES: LazyLock<Vec<FormPage>> = LazyLock::new(|| {
    let forms = GROUPS.iter().flat_map(|group| group.forms.iter().map(move |form| (group, form)));
    forms
        .map(|(group, form)| FormPage {
            path: path_of(form),
            title: format!("BIR Form {}: {} · Buwiz Forms", form.code, form.name),
            description: match form.ends {
                Ends::Filed => format!(
                    "What BIR Form {} is for and when it is due, and how to fill it in, check it and file it with Buwiz Forms.",
                    form.code
                ),
                Ends::Printed => format!(
                    "What BIR Form {} is for and when it is due, and how to fill it in, check it and print it with Buwiz Forms.",
                    form.code
                ),
                Ends::Certificate => {
                    format!("What BIR Form {} is for, and how to fill it in and print it with Buwiz Forms.", form.code)
                }
            },
            form,
            group,
        })
        .collect()
});

pub fn path_of(form: &Form) -> String {
    format!("{LIST}/{}", form.code.to_ascii_lowercase())
}

/// The form whose page is at `path`.
pub fn page_at(path: &str) -> Option<&'static FormPage> {
    PAGES.iter().find(|page| page.path == path)
}

/// Every address here, for the sitemap.
pub fn paths() -> impl Iterator<Item = &'static str> {
    [LIST, DEADLINES, EBIRFORMS].into_iter().chain(PAGES.iter().map(|page| page.path.as_str()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn the_forms_are_those_the_app_has() {
        let count = |ends| PAGES.iter().filter(|page| page.form.ends == ends).count();
        assert_eq!((PAGES.len(), count(Ends::Filed), count(Ends::Printed), count(Ends::Certificate)), (44, 39, 4, 1));
        let paths: BTreeSet<&str> = paths().collect();
        assert_eq!(paths.len(), PAGES.len() + 3, "each has an address of its own");
    }

    #[test]
    fn only_a_certificate_has_no_due_date() {
        for page in PAGES.iter() {
            assert_eq!(page.form.due.is_empty(), page.form.ends == Ends::Certificate, "{}", page.form.code);
        }
    }

    #[test]
    fn a_form_is_found_by_its_address() {
        assert_eq!(page_at("/bir-forms/1701q").unwrap().form.code, "1701Q");
        for path in ["/bir-forms", "/bir-forms/", "/bir-forms/1701Q", "/bir-forms/9999", "/bir-forms/1701q/x"] {
            assert!(page_at(path).is_none(), "{path}");
        }
    }
}
