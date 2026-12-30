//! `/rules` on the filing site: what people may not do with what they share and
//! give each other through Buwiz, and how to report an account. The app has the
//! same rules and links here. It exists while `SHARING_FORMS` or `HAND_OVER` is on
//! for anybody, and is a 404 before.
//! Styles are the privacy page's (`.policy`, `src/sites/home.css`).

use super::home::footer;
use super::support::forms_only;
use super::*;
use crate::base::config::{Config, HandOver, SharingForms};

pub(super) const TITLE: &str = "Rules for sharing in Buwiz Forms · Buwiz";
pub(super) const DESCRIPTION: &str =
    "What is not allowed when people share TINs, returns and words in Buwiz Forms, and how to report an account.";

/// Whether people can give each other anything the rules are about.
pub(super) fn shown(config: &Config) -> bool {
    config.sharing_forms != SharingForms::Off || config.hand_over != HandOver::Off
}

#[page("/rules")]
pub async fn rules_page(cx: &Cx) -> Result<impl View> {
    forms_only(cx)?;
    if !shown(&state(cx).config) {
        return Err(topcoat::router::error::not_found().into());
    }
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"Rules for sharing in Buwiz Forms"</h1>
                    <p>
                        "In Buwiz Forms people work on a TIN together: an owner and an accountant share returns, send requests and invitations, and suggest changes. These rules are for everything one account sends or gives to another."
                    </p>

                    <h2>"What is not allowed"</h2>
                    <ul>
                        <li>"Asking for a TIN you have no business with, or asking again and again after a no."</li>
                        <li>"Pretending to be somebody else: another person, a firm you do not work for, the BIR or Buwiz."</li>
                        <li>"Preparing or filing a return for somebody who did not agree to it."</li>
                        <li>"Entering what you know to be false in a return, a tax profile or a suggestion."</li>
                        <li>"Threats, insults, hate, sexual content, advertising, and links or files that are meant to harm."</li>
                        <li>"Passing on what you see of another person's taxes without their permission."</li>
                    </ul>

                    <h2>"How to report an account"</h2>
                    <p>
                        "In the app, choose Report this account beside what it sent or shared, and say why. You can also write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        " from the email address of your Buwiz account. Say then:"
                    </p>
                    <ul>
                        <li>"the email address or the name the other account shows you;"</li>
                        <li>"what happened, and when. A screenshot helps."</li>
                    </ul>
                    <p>
                        "Never send a password, a sign-in code or a recovery key. We do not tell the other account who reported it."
                    </p>

                    <h2>"What you can do yourself, at once"</h2>
                    <ul>
                        <li>"Decline a request or an invitation."</li>
                        <li>"Block the account in the app. That ends the shares, requests and invitations between the two of you, and it can ask you for nothing new. It is not told."</li>
                        <li>"End a share of your TIN. The other account then sees nothing new of it and files nothing more for it."</li>
                    </ul>

                    <h2>"What we do"</h2>
                    <p>
                        "Our staff look at what was reported. Who breaks these rules can lose the right to file for others, or the whole account. What the law asks us to pass on, we pass on."
                    </p>
                    <p>
                        "What we keep about sharing, and for how long, is in the "
                        <a href="/privacy">"privacy policy"</a>
                        "."
                    </p>
                </article>
            </section>
            footer()
        </main>
    })
}
