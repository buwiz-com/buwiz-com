//! Deleting one's own account (`/delete`, docs/accounts.md, "Deleting an
//! account"); the eBIRForms app's Settings > Account > Delete account opens
//! it. It says what goes and what stays, then mails a code; the posts are
//! [`crate::account::deletion`]'s. A banned account gets here too, so the
//! session is read banned or not ([`deletion_account`]), and is told to
//! write to support.

use super::*;
use crate::account::deletion;
use crate::account::web::{DELETE_PAGE, deletion_account};

pub(super) const TITLE: &str = "Delete your account · Buwiz";

#[page("/delete")]
pub async fn delete_page(cx: &Cx) -> Result<impl View> {
    let state = state(cx);
    let Some(account) = deletion_account(state, headers(cx)).await.map_err(fail)? else {
        return Err(redirect(link("/login", Some(Notice::SignInFirst), &[("next", DELETE_PAGE)])).into());
    };
    let mut db = state.db.acquire().await.map_err(fail)?;
    let refused =
        deletion::refusal(&mut db, &state.config.admin_emails, account.id, &account.email).await.map_err(fail)?;
    let shown = notice(cx).filter(|shown| Some(*shown) != refused);
    // After a code was sent (or a wrong one typed), the page asks for it.
    let asking = matches!(shown, Some(Notice::DeleteCodeSent | Notice::DeleteCodeInvalid));
    Ok(view! {
        <main class="home auth">
            <section class="auth-card consent delete-account">
                auth_brand()
                <h1>"Delete your account"</h1>
                <p class="consent-who">"Signed in as " <strong>(account.email.clone())</strong></p>
                auth_notice(notice: shown)
                <p class="auth-lead">"Deleting your Buwiz account can't be undone. You can make a new account with the same address later, but nothing below comes back."</p>
                <div class="consent-lists delete-lists">
                    <div class="consent-cannot">
                        <p class="consent-head">icon(name: "remove_circle") "Deleted now"</p>
                        <ul>
                            <li>"Your email address and your account."</li>
                            <li>"Every device and sign-in. The Buwiz apps and any AI agent are signed out."</li>
                            <li>"Every TIN on your account, with the files you sent for it and what was read from them. If a file cannot be deleted at that moment, our server tries again every hour until it is gone."</li>
                            <li>"The details kept for each TIN (its address, RDO and ZIP codes, phone, email, line of business, taxpayer type and, for a person, birth date), stored sealed."</li>
                            <li>"The records of every return you sent through Buwiz, with their receipts and the send permissions (tickets) issued for them, and the filing record of your TINs."</li>
                            <li>"Every return kept online, drafts too. What is stored on your devices stays there."</li>
                            <li>"Your certificates of registration, the BIR forms and tax facts of your tax profiles, the suggestions and changes made to them, the drafts other accounts kept in your account, and the name you gave your account."</li>
                            <li>"If you have a firm: your clients with what you gave us of them, and the TINs you looked up."</li>
                            <li>"Every share: the invites you made, the requests to file you made or got, and the access you gave or were given. An account you shared a TIN with loses that access at once."</li>
                            <li>"The BIR confirmations received at your TINs' Buwiz addresses, and the settings for copies to another address."</li>
                            <li>"The records of the codes mailed to you."</li>
                        </ul>
                    </div>
                    <div class="consent-can">
                        <p class="consent-head">icon(name: "lock") "Kept, and why"</p>
                        <ul>
                            <li>"The history of your account and its TINs, so we can show who did what: what was done and when, the reasons our staff wrote, the device of a PIN reset, and a line that the account was deleted. It names a TIN only with its first six digits hidden, and your account only by an id number. If our staff made or changed your login, or added or moved a TIN on it, with their setup tool, the records of that keep your address."</li>
                            <li>"A record of each sharing step (requests, invites, answers, changes, ends, and returns sent under a share) and of each change of a confirmation copy, so we can answer for who could file for a TIN or had copies sent. It holds account and record ids, and for a share by form the BIR forms and what each allowed, never an email. This record and the history have no end date."</li>
                            <li>"Reports you made about another account, with the reason you chose, until their 12 months are over or the reported account is deleted. They no longer say who made them."</li>
                            <li>"What other accounts hold: an invitation someone made to you, with your address in scrambled form and a hint of it; your address, encrypted, where someone has copies of BIR confirmations sent to it: in that setting, and with each confirmation already copied, until that confirmation is deleted; for a TIN you shared, the other account's own entry for it, with the TIN and its registered name, its records of the returns it sent, and the returns for it that the other account keeps online; and the BIR's confirmations and the filing record of returns you sent for a TIN someone shared with you, the record without your account's id, with those of these returns that the app gave to the TIN's owner, and the drafts of returns you kept for that owner, with what you changed in the owner's tax profile, without your email address."</li>
                            <li>"If you have a firm: that you confirmed a client's authorization, with the TIN, the time and your account's id, and the records and returns of a client whose TIN is active with its owner, which are the owner's."</li>
                            <li>"If our staff deleted the account of a firm whose sending they had stopped: for 12 months a scrambled code of its email address with the date, so that a new account from that address sends nothing for clients or for TINs shared with it until our staff have looked at it."</li>
                            <li>"The record of a code mailed to another address for confirmation copies, with that address, for up to about 30 days."</li>
                            <li>"Records of whether the BIR's servers could be reached, most of them for 90 days. They hold the time, the result, the app's name and version, and scrambled codes that change every day, never your account or TIN."</li>
                            <li>"The mails you wrote to support, and our answers."</li>
                            <li>"Our server logs, which carry ids only. They are deleted after 30 days."</li>
                            <li>"Our database provider's backups and our email provider's log of the mails we sent you, until they expire."</li>
                        </ul>
                    </div>
                </div>
                <p class="auth-hint">icon(name: "receipt_long") "Returns the BIR already received stay with the BIR. Deleting your account does not withdraw them."</p>
                <p class="auth-hint">icon(name: "desktop_windows") "Nothing stored in the app on your devices is touched. To remove it, delete the app on a phone or tablet; on a computer, open the app once so that it signs out, then delete its data folder."</p>
                if let Some(refused) = refused {
                    <p class="auth-notice error" role="status">icon(name: "error") <span>(refused.message())</span></p>
                    <a class="btn btn-ghost auth-submit" href="/tins">"Back to My TINs"</a>
                } else if asking {
                    <form
                        class="auth-form"
                        method="post"
                        action="/delete/confirm"
                        data-confirm="Delete your account for good?"
                        data-confirm-detail="Your TINs, their documents, our records of your returns and your sign-ins are deleted now. This can't be undone."
                        data-confirm-label="Delete my account"
                        data-confirm-tone="danger"
                    >
                        <label class="auth-label" for="code">"Code from the email"</label>
                        <input
                            id="code"
                            class="auth-code"
                            type="text"
                            name="code"
                            inputmode="numeric"
                            autocomplete="one-time-code"
                            maxlength="7"
                            placeholder="000000"
                            required=(true)
                            autofocus=(true)
                        >
                        <p class="auth-hint">icon(name: "timer") "The code works for ten minutes, once. Only the newest one works."</p>
                        <button class="btn btn-danger auth-submit" type="submit">"Delete my account"</button>
                    </form>
                    <form class="auth-resend" method="post" action="/delete/code">
                        <span>"No code? Check spam, or"</span>
                        <button class="auth-link" type="submit">"send a new one"</button>
                    </form>
                } else {
                    <form class="auth-form" method="post" action="/delete/code">
                        <p class="auth-hint">icon(name: "mail") "To be sure it is you, we email a 6-digit code to " (account.email) ". A code you got to sign in does not work here."</p>
                        <button class="btn btn-danger auth-submit" type="submit">"Email me a code"</button>
                    </form>
                }
                <p class="auth-switch"><a href="/tins">"Keep my account"</a></p>
            </section>
            <p class="auth-foot"><a href="/">"Buwiz"</a> " · Philippine tax filing, made modern"</p>
        </main>
    })
}
