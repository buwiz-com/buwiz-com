//! `/not-my-accountant/{token}`: where the mail to a firm's client leads
//! ([`crate::account::client_letter`]). Opening it changes nothing, so a mail
//! scanner that follows links stops nobody.

use super::*;
use crate::account::client_letter::{self, Said};

#[page("/not-my-accountant/{token}")]
pub async fn not_my_accountant_page(cx: &Cx) -> Result<impl View> {
    let token = uri(cx).path().rsplit('/').next().unwrap_or_default().to_owned();
    let letter = client_letter::by_token(&state(cx).db, &token).await.map_err(fail)?;
    let Some(letter) = letter else {
        return Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"This link no longer works"</h1>
                    <p class="lead">"Open it from our mail again, whole. If it still does not work, write to us."</p>
                    <p class="fine">"Questions? Write to " <a href="mailto:support@buwiz.com">"support@buwiz.com"</a> "."</p>
                </section>
            </main>
        }
        .boxed());
    };
    if letter.said() == Said::Shared {
        return Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"This link stops nothing now"</h1>
                    <p class="lead">(format!("The TIN ending in {} was shared with {} by its owner, or is active on the firm's own account.", letter.ending(), letter.firm))</p>
                    <p>"The owner decides on My TINs what the firm may do, and can end it there."</p>
                    <p><a class="btn btn-solid" href="/tins">"Open My TINs"</a></p>
                    <p class="fine">"Is something wrong? Write to " <a href="mailto:support@buwiz.com">"support@buwiz.com"</a> "."</p>
                </section>
            </main>
        }
        .boxed());
    }
    if letter.said() == Said::Lifted {
        return Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"We looked at it"</h1>
                    <p class="lead">(format!("You told us that {} is not your accountant.", letter.firm))</p>
                    <p>"A person at Buwiz looked at it, and the firm can send returns for your TIN again."</p>
                    <p class="fine">"Is that wrong? Write to " <a href="mailto:support@buwiz.com">"support@buwiz.com"</a> "."</p>
                </section>
            </main>
        }
        .boxed());
    }
    if letter.said() == Said::Held {
        return Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"Thank you, we have it"</h1>
                    <p class="lead">(format!("You told us that {} is not your accountant.", letter.firm))</p>
                    <p>"We stopped its sending for your TIN when you told us. A person at Buwiz looks at it."</p>
                    <p class="fine">"Want to add something? Write to " <a href="mailto:support@buwiz.com">"support@buwiz.com"</a> "."</p>
                </section>
            </main>
        }
        .boxed());
    }
    let ending = letter.ending().to_owned();
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                <h1>"Not your accountant?"</h1>
                <p class="lead">(format!("{} added the TIN ending in {ending} as its client in Buwiz, to file BIR returns for it.", letter.firm))</p>
                <p>"If you did not authorize this firm, tell us. It can then send nothing more for this TIN until a person at Buwiz looked at it."</p>
                <form method="post" action=(client_letter::PAGE)>
                    <input type="hidden" name="token" value=(token)>
                    <p><button type="submit" class="btn btn-solid">"This is not my accountant"</button></p>
                </form>
                <p class="fine">"Is it your accountant? Close this page. Nothing is needed from you."</p>
            </section>
        </main>
    }
    .boxed())
}
