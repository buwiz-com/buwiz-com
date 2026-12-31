//! The filing site's pages about the BIR's forms: the list, a page for each
//! form the app has, the deadlines, and what the app offers a person who looks for
//! eBIRForms on another device than a Windows computer. All public, with no
//! sign-in. What they say about each form is in [`crate::sites::bir_forms`].
//! Styles are the privacy page's (`.policy`, `src/sites/home.css`).

use super::home::footer;
use super::support::forms_only;
use super::*;
use crate::sites::bir_forms::{DEADLINES, EBIRFORMS, Ends, GROUPS, LIST, PAGES, page_at, path_of};

/// What the public pages here say about themselves in `<head>`: title and description.
pub(super) fn head_of(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        LIST => Some((
            "BIR forms: the list, with what each is for · Buwiz Forms",
            "The BIR forms you can fill in, check and print with Buwiz Forms: income tax, VAT, percentage tax, withholding tax and more, with when each is due.",
        )),
        DEADLINES => Some((
            "BIR deadlines: when each BIR form is due · Buwiz Forms",
            "When BIR forms are due: 1701Q, 2550Q, 2551Q, 1601C, 0619E, 1702Q and the others, by month, by quarter, by year and by event.",
        )),
        EBIRFORMS => Some((
            "eBIRForms for Mac, iPhone and Android · Buwiz Forms",
            "Fill in, check, print and file BIR forms on a Mac, an iPhone, an iPad or an Android phone with Buwiz Forms.",
        )),
        _ => page_at(path).map(|page| (page.title.as_str(), page.description.as_str())),
    }
}

#[page("/bir-forms")]
pub async fn list_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"BIR forms"</h1>
                    <p>(format!("These are the {} BIR forms in the Buwiz Forms app. Open one to see what it is for and when it is due.", PAGES.len()))</p>
                    for group in GROUPS {
                        <h2>(group.name)</h2>
                        <ul>
                            for form in group.forms {
                                <li>
                                    <a href=(path_of(form))>(format!("BIR Form {}", form.code))</a>
                                    (format!(": {}", form.name))
                                </li>
                            }
                        </ul>
                    }
                    <h2>"More"</h2>
                    <ul>
                        <li><a href=(DEADLINES)>"When each form is due"</a></li>
                        <li><a href=(EBIRFORMS)>"eBIRForms for Mac, iPhone and Android"</a></li>
                        <li><a href="/download">"Download Buwiz Forms"</a></li>
                    </ul>
                </article>
            </section>
            footer()
        </main>
    })
}

#[page("/bir-forms/{code}")]
pub async fn form_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    let Some(page) = page_at(uri(cx).path()) else {
        return Err(topcoat::router::error::not_found().into());
    };
    let (form, group) = (page.form, page.group);
    let app = match form.ends {
        Ends::Filed => {
            "You fill it in on your own device, and the app checks it as you type and shows the printed form beside it. You can print it or save it as a PDF. It is sent to the BIR only when you press Queue, for a TIN that is approved on your Buwiz account."
        }
        Ends::Printed => {
            "You fill it in on your own device, and the app checks it as you type and shows the printed form beside it. You can print it or save it as a PDF. This form cannot be filed from the app."
        }
        Ends::Certificate => {
            "You fill it in on your own device, and the app shows the printed certificate beside it. You can print it or save it as a PDF to give to the person you paid. It is not a return, so there is nothing to file."
        }
    };
    let others = group.forms.iter().filter(|other| other.code != form.code);
    let others: Vec<_> = others.collect();
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <p><a href=(LIST)>"BIR forms"</a></p>
                    <h1>(format!("BIR Form {}", form.code))</h1>
                    <p><strong>(form.name)</strong></p>

                    <h2>"What it is for"</h2>
                    <p>(form.purpose)</p>

                    if !form.due.is_empty() {
                        <h2>"When it is due"</h2>
                        <p>(form.due)</p>
                        moved_dates()
                    }

                    <h2>"In Buwiz Forms"</h2>
                    <p>(app)</p>
                    <div class="row-actions">
                        <a class="btn btn-ghost" href="/download">"Download Buwiz Forms"</a>
                    </div>

                    if !others.is_empty() {
                        <h2>(group.name)</h2>
                        <ul>
                            for other in others {
                                <li>
                                    <a href=(path_of(other))>(format!("BIR Form {}", other.code))</a>
                                    (format!(": {}", other.name))
                                </li>
                            }
                        </ul>
                    }
                </article>
            </section>
            footer()
        </main>
    })
}

/// What holds for every due date on these pages.
#[component]
async fn moved_dates() -> Result<impl View> {
    Ok(view! {
        <p>
            "A due date on a Saturday, a Sunday or a holiday moves to the next working day. The BIR can extend a date, and returns filed through eFPS have dates of their own: "
            <a href="https://www.bir.gov.ph">"bir.gov.ph"</a>
            " has the BIR's announcements."
        </p>
    })
}

#[page("/bir-deadlines")]
pub async fn deadlines_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"BIR deadlines"</h1>
                    <p>"When each BIR form is due."</p>
                    moved_dates()
                    for group in GROUPS {
                        <h2>(group.name)</h2>
                        <div class="policy-table">
                            <table>
                                <thead>
                                    <tr><th>"Form"</th><th>"Due"</th></tr>
                                </thead>
                                <tbody>
                                    for form in group.forms.iter().filter(|form| !form.due.is_empty()) {
                                        <tr>
                                            <td><a href=(path_of(form))>(form.code)</a></td>
                                            <td>(form.due)</td>
                                        </tr>
                                    }
                                </tbody>
                            </table>
                        </div>
                    }
                    <h2>"In Buwiz Forms"</h2>
                    <p>"The app's calendar shows the returns that are due for each of your taxpayers and branches, overdue ones first."</p>
                    <div class="row-actions">
                        <a class="btn btn-ghost" href="/download">"Download Buwiz Forms"</a>
                    </div>
                </article>
            </section>
            footer()
        </main>
    })
}

#[page("/ebirforms-mac-iphone-android")]
pub async fn ebirforms_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"eBIRForms for Mac, iPhone and Android"</h1>
                    <p>"eBIRForms is the BIR's own program, for Windows computers. Buwiz Forms is a different app for the same BIR forms. It works on a Mac, an iPhone, an iPad and an Android phone or tablet, and on Windows and Linux too."</p>
                    <div class="row-actions">
                        <a class="btn btn-solid" href="/download">icon(name: "download") "Download Buwiz Forms"</a>
                    </div>

                    <h2>"What you can do"</h2>
                    <ul>
                        <li>
                            "Fill in "
                            <a href=(LIST)>(format!("{} BIR forms", PAGES.len()))</a>
                            ", among them 1701Q, 1701A, 2551Q, 2550Q, 1601C and 0619E."
                        </li>
                        <li>"Have each return checked as you type, with rules built from the official eBIRForms package."</li>
                        <li>"See the printed form beside the one you fill in, and print it or save it as a PDF."</li>
                        <li>(format!("File {} of the forms from the app. BIR Forms 2200A, 2200AN, 2200M and 2200P can be prepared and printed but not filed from it, and BIR Form 2307 is a certificate to print.", PAGES.iter().filter(|page| page.form.ends == Ends::Filed).count()))</li>
                        <li>
                            "See which returns are due, and "
                            <a href=(DEADLINES)>"when each form is due"</a>
                            "."
                        </li>
                    </ul>

                    <h2>"What you need"</h2>
                    <ul>
                        <li>"A free Buwiz account. You sign in with a code sent to your email; there is no password."</li>
                        <li>"To file: a TIN that is approved on your account. You can prepare and print returns before that."</li>
                    </ul>

                    <h2>"How filing works"</h2>
                    <p>"A return is sent only when you press Queue on it. The BIR then sends its confirmation by email, as it does for eBIRForms."</p>
                </article>
            </section>
            footer()
        </main>
    })
}
