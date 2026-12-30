//! The filing site's help pages for the app stores: `/support` (the
//! listings' support address) and `/delete-account` (their account
//! deletion address). Both are public and need no sign-in; the deletion
//! itself is on the account site, signed in (`account.buwiz.com/delete`).
//! What `/delete-account` says is what that page does
//! (docs/accounts.md, "Deleting an account"): change them together.
//! Styles are the privacy page's (`.policy`, `src/sites/home.css`).

use http::header;

use super::home::footer;
use super::*;
use crate::sites::canonical::Site;

pub(super) const SUPPORT_TITLE: &str = "Support for Buwiz Forms · Buwiz";
pub(super) const SUPPORT_DESCRIPTION: &str =
    "How to reach Buwiz support for the Buwiz Forms app, and where to check the BIR's status.";
pub(super) const DELETE_TITLE: &str = "Delete your Buwiz account · Buwiz";
pub(super) const DELETE_DESCRIPTION: &str =
    "How to delete the Buwiz account you use with Buwiz Forms, and what is removed and what is kept.";

/// The address the app and the listings send people to, to delete their
/// account: the account site's signed-in page.
const DELETE_PAGE: &str = "https://account.buwiz.com/delete";

/// `Err(404)` unless the request is for the filing site: buwiz.com is the
/// Bot site's, and the account and API hosts have no public pages.
pub(super) fn forms_only(cx: &Cx) -> Result<()> {
    let host = headers(cx).get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if Site::for_host(host) != Site::Forms {
        return Err(topcoat::router::error::not_found().into());
    }
    Ok(())
}

#[page("/support")]
pub async fn support_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    let bir_status = state(cx).uptime.level.is_public();
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"Support for Buwiz Forms"</h1>
                    <p>
                        "Write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        "."
                    </p>

                    <h2>"What to put in your message"</h2>
                    <ul>
                        <li>"Write from the email address of your Buwiz account, so we can find it."</li>
                        <li>"Your device's system (macOS, Windows, Linux, Android, iPhone or iPad) and the app's version, if you know it."</li>
                        <li>"What you did, what you expected, and what happened instead. A screenshot helps."</li>
                        <li>"Never send a password, a sign-in code or a recovery key. We never ask for one."</li>
                    </ul>
                    <p>
                        "A TIN, the form and the period are fine to include when the question is about one return."
                    </p>

                    <h2>"Before you write"</h2>
                    <ul>
                        if bir_status {
                            <li>
                                "Returns not going through? The "
                                <a href="/bir-status">"BIR status page"</a>
                                " says whether the BIR's servers are up right now."
                            </li>
                        }
                        <li>
                            "A TIN waiting for review: papers are usually checked within one business day. "
                            <a href="https://account.buwiz.com/tins">"My TINs"</a>
                            " shows where each one stands."
                        </li>
                        <li>
                            "To delete your account, see "
                            <a href="/delete-account">"Delete your Buwiz account"</a>
                            "."
                        </li>
                        <li>
                            "What the app stores and sends: the "
                            <a href="/privacy">"privacy policy"</a>
                            "."
                        </li>
                    </ul>

                    <h2>"Who we are"</h2>
                    <p>
                        "Buwiz Forms is published by Goldcoders Corp. The app's website is "
                        <a href="https://forms.buwiz.com">"https://forms.buwiz.com"</a>
                        "."
                    </p>
                </article>
            </section>
            footer()
        </main>
    })
}

#[page("/delete-account")]
pub async fn delete_account_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"Delete your Buwiz account"</h1>
                    <p>
                        "You can delete the Buwiz account you use with Buwiz Forms at any time, yourself. It takes a minute and cannot be undone."
                    </p>

                    <h2>"How"</h2>
                    <ol>
                        <li>
                            "In the app (from version 0.2.1), open Settings > Account > Delete account. Or open "
                            <a href=(DELETE_PAGE)>"account.buwiz.com/delete"</a>
                            " in any browser."
                        </li>
                        <li>"Sign in with your email address, if you are not signed in already."</li>
                        <li>"Read what will be removed, then ask for a confirmation code. We email a six-digit code to your address."</li>
                        <li>"Type the code and confirm. The account is deleted at once, and the app is signed out on every device."</li>
                    </ol>

                    <h2>"What is removed"</h2>
                    <ul>
                        <li>"Your account and its email address."</li>
                        <li>"Every device and sign-in connected to it."</li>
                        <li>"Every TIN on the account, with the documents you sent to verify it and what we read from them. If a document cannot be deleted at that moment, our server tries again every hour until it is gone."</li>
                        <li>"The details kept for each TIN, such as its address and RDO code, and your name, birth date and gender."</li>
                        <li>"The records of the returns you sent through Buwiz, with their receipts, and the filing record of your TINs."</li>
                        <li>"Every return kept online, drafts too. What is stored on your devices stays there."</li>
                        <li>"Your certificates of registration, the BIR forms and tax facts of your tax profiles, the suggestions and changes made to them, the drafts other accounts kept in your account, and the name you gave your account."</li>
                        <li>"If you have a firm: your clients with what you gave us of them, and the TINs you looked up."</li>
                        <li>"Every share of a TIN: the invites you made, the requests to file you made or got, and the access you gave or were given."</li>
                        <li>"The accounts you blocked, and your yes to the rules for sharing."</li>
                        <li>"The BIR confirmations received at your TINs' Buwiz addresses, and the settings for copies of them."</li>
                        <li>"Our records of the codes we emailed you."</li>
                    </ul>

                    <h2>"What is kept, and why"</h2>
                    <ul>
                        <li>"The history of your account and its TINs, so we can show who did what: what was done and when, the reasons our staff wrote, the device of a PIN reset, and a line that the account was deleted. It names the account by an id only and a TIN only masked (for example ***-***-789-00000). If our staff made or changed your login, or added or moved a TIN on it, with their setup tool, the records of that keep your address."</li>
                        <li>"A record of each sharing step, returns sent under a share included, and of each change of a confirmation copy, naming accounts by id only, never by email, and for a share by form the BIR forms and what each allowed. This record and the history have no end date."</li>
                        <li>"Reports you made about another account, without saying who made them, until their 12 months are over or the reported account is deleted."</li>
                        <li>"What other accounts hold: an invitation someone made to you, with your address in scrambled form and a hint of it; your address, encrypted, where someone has copies of BIR confirmations sent to it: in that setting, and with each confirmation already copied, until that confirmation is deleted; for a TIN you shared, the other account's own entry for it, with the TIN and its registered name, its records of the returns it sent, and the returns for it that the other account keeps online; and the BIR's confirmations and the filing record of returns you sent for a TIN someone shared with you, the record without your account's id, with those of these returns that the app gave to the TIN's owner, and the drafts of returns you kept for that owner, with what you changed in the owner's tax profile, without your email address."</li>
                        <li>"If you have a firm: that you confirmed a client's authorization, with the TIN, the time and your account's id, and the records and returns of a client whose TIN is active with its owner, which are the owner's."</li>
                        <li>"If our staff deleted the account of a firm whose sending they had stopped: for 12 months a scrambled code of its email address with the date, so that a new account from that address sends nothing for clients or for TINs shared with it until our staff have looked at it."</li>
                        <li>"The record of a code we emailed to another address for confirmation copies, with that address, for up to about 30 days."</li>
                        <li>"Records of whether the BIR's servers could be reached, most of them kept for 90 days. They hold the time, the result, the app's name and version, and scrambled codes that change every day, never your account or TIN."</li>
                        <li>"The mails you wrote to support, and our answers."</li>
                        <li>"Our server's logs, which name accounts by id only, are kept for 30 days."</li>
                        <li>"Our database provider's backups and our email provider's log of the mails we sent you hold a copy for their limited time, then it is gone."</li>
                    </ul>
                    <p>
                        "Deleting your account does not withdraw returns the BIR has already received, and it does not touch what the app stores on your device. On a computer, open the app once afterwards so that it signs out, then delete its folder, as the "
                        <a href="/privacy">"privacy policy"</a>
                        " explains. On a phone or tablet, deleting the app removes the profiles and returns stored there. Files you exported stay."
                    </p>

                    <h2>"When it cannot be done right away"</h2>
                    <ul>
                        <li>"A return is being sent right now: wait a few minutes, then try again."</li>
                        <li>"The account belongs to a member of our staff: ask an Admin to remove the staff role first."</li>
                        <li>
                            "If the page says to write to us, or you cannot sign in, write to "
                            <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                            " from the account's email address. We then delete its data by hand, and tell you if a record has to stay."
                        </li>
                    </ul>
                </article>
            </section>
            footer()
        </main>
    })
}
