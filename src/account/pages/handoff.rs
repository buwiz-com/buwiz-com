//! `/handoff`: the phone page of a desktop app's hand-off link
//! (docs/relay-protocol.md, "The phone hand-off"). No sign-in: the binder
//! cookie the first open of the link set is the admission, live for ten
//! minutes and one use. The page lists the kinds the link was made for —
//! never a name, never a stored paper — with a camera input for each,
//! posts them to `/handoff/documents` and finishes with Done. Every dead
//! case — unknown, used, expired, another browser — reads exactly alike.
//! `/handoff-done` is the fixed page the Done post lands on, since the
//! link itself is dead from then on.

use super::*;

/// The binder secret of the phone's cookie, set when the first open of
/// the link bound it to this browser.
fn binder(cx: &Cx) -> Option<String> {
    headers(cx)
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == super::super::handoff::BINDER_COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// The live handoff of the phone's binder cookie, with what the page
/// shows: the masked TIN and the kinds the link was made for.
struct Live {
    masked: String,
    kinds: Vec<String>,
}

async fn live(cx: &Cx) -> Result<Option<Live>> {
    let Some(binder) = binder(cx) else { return Ok(None) };
    let Some(handoff) = claims::handoff_by_binder(&state(cx).db, &binder).await.map_err(fail)? else {
        return Ok(None);
    };
    let row: Option<(String, String)> = sqlx::query_as("SELECT tin_root, branch_code FROM tin_claims WHERE id = $1")
        .bind(handoff.claim_id)
        .fetch_optional(&state(cx).db)
        .await
        .map_err(fail)?;
    let Some((tin_root, branch_code)) = row else { return Ok(None) };
    let tin = Tin::parse_any(&tin_root, &branch_code).expect("stored TINs have the shape of one");
    Ok(Some(Live { masked: tin.masked(), kinds: handoff.kinds }))
}

fn hint(kind: &str) -> &'static str {
    match kind {
        "tin_id" => "The TIN ID card or the ORUS digital copy",
        "selfie" => "You, holding no paper: face well lit",
        "national_id" => "The National ID card",
        "government_id" => "A passport, driver's licence or UMID",
        "form_2303" => "Form 2303, the Certificate of Registration",
        "authority" => "The proof you may act for the company",
        _ => "The paper",
    }
}

fn icon_name(kind: &str) -> &'static str {
    match kind {
        "tin_id" => "badge",
        "selfie" => "face",
        "national_id" => "id_card",
        "government_id" => "badge",
        "form_2303" => "description",
        "authority" => "gavel",
        _ => "attach_file",
    }
}

fn label(kind: &str) -> &'static str {
    match kind {
        "tin_id" => "TIN ID",
        "selfie" => "Selfie",
        "national_id" => "National ID",
        "government_id" => "Government ID",
        "form_2303" => "Form 2303",
        "authority" => "Proof of authority",
        _ => "Document",
    }
}

/// `GET /handoff/{token}` — the link's page shows only the "Continue on
/// this phone" button while the link is live and unopened: no TIN, no
/// kinds, so a chat app's previewer or a scanner neither uses the link up
/// nor learns anything (the server design, D22/D35). The button posts the
/// token — the one phone-page post that carries it, with no cookie — and
/// that same-origin post binds the link. Every dead case reads as the one
/// dead page, in place.
#[page("/handoff/{token}")]
pub async fn handoff_link_page(cx: &Cx) -> Result<impl View> {
    let token = uri(cx).path().rsplit('/').next().unwrap_or_default().to_owned();
    let live = match claims::handoff_by_token(&state(cx).db, &token).await {
        Ok(Some(handoff)) => !handoff.opened,
        Ok(None) => false,
        Err(error) => return Err(fail(error)),
    };
    if !live {
        return Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"This link no longer works"</h1>
                    <p class="lead">"This link no longer works. Make a new one on your computer."</p>
                    <p class="fine">"Phone links live for ten minutes and one use, for one TIN only."</p>
                </section>
            </main>
        }
        .boxed());
    }
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                <h1>"Photograph your papers"</h1>
                <p class="lead">
                    "Your computer made this one-time link so the phone can photograph the papers it asks for."
                </p>
                <p class="fine">"The link lives for ten minutes and one use. Nothing shows here until you continue."</p>
                <form method="post" action="/handoff/bind">
                    <input type="hidden" name="token" value=(token)>
                    <p><button type="submit" class="btn btn-solid">"Continue on this phone"</button></p>
                </form>
            </section>
        </main>
    }
    .boxed())
}

#[page("/handoff")]
pub async fn handoff_page(cx: &Cx) -> Result<impl View> {
    let notice = notice(cx);
    match live(cx).await? {
        None => Ok(view! {
            <main class="home auth">
                <section class="auth-card">
                    <h1>"This link no longer works"</h1>
                    <p class="lead">"This link no longer works. Make a new one on your computer."</p>
                    <p class="fine">"Phone links live for ten minutes and one use, for one TIN only."</p>
                </section>
            </main>
        }
        .boxed()),
        Some(live) => {
            let masked = live.masked.clone();
            let kinds = live.kinds.clone();
            let asks_selfie = kinds.iter().any(|kind| kind == "selfie");
            Ok(view! {
                <main class="home auth">
                    <section class="auth-card">
                        <h1>"Photograph your papers"</h1>
                        <p class="lead">
                            "For TIN " (masked) ". Each photo lands on your computer at once.
                            The link dies in ten minutes; it never shows a stored paper or a name."
                        </p>
                        page_notice(notice: notice)
                        <form method="post" action="/handoff/documents" enctype="multipart/form-data">
                            <div class="zones">
                                for kind in kinds {
                                    <div class="doc">
                                        <div class="zone">
                                            <label class="zone-drop" for=(format!("phone-{kind}"))>
                                                <span class="zone-icon">icon(name: icon_name(&kind))</span>
                                                <span class="zone-text">
                                                    <span class="zone-title">(label(&kind))</span>
                                                    <span class="zone-hint">
                                                        <span>(hint(&kind))</span>
                                                        <span class="zone-formats">
                                                            if kind == "selfie" {
                                                                "JPG or PNG, up to 10 MB"
                                                            } else {
                                                                "JPG, PNG or PDF, up to 10 MB"
                                                            }
                                                        </span>
                                                    </span>
                                                </span>
                                                if kind == "selfie" {
                                                    <input
                                                        id=(format!("phone-{kind}"))
                                                        class="zone-input"
                                                        type="file"
                                                        name=(kind.clone())
                                                        accept="image/*"
                                                        capture="user"
                                                    />
                                                } else {
                                                    <input
                                                        id=(format!("phone-{kind}"))
                                                        class="zone-input"
                                                        type="file"
                                                        name=(kind.clone())
                                                        accept="image/*,application/pdf"
                                                    />
                                                }
                                            </label>
                                        </div>
                                    </div>
                                }
                            </div>
                            if asks_selfie {
                                <p class="fine"><span>(super::tins::SELFIE_NOTE) " " <a href=(super::tins::POLICY_URL)>"How we keep and delete it"</a></span></p>
                            }
                            <p><button type="submit" class="btn btn-solid">"Upload the photos"</button></p>
                        </form>
                        <form method="post" action="/handoff/done">
                            <p><button type="submit" class="btn btn-ghost">"Done — back to my computer"</button></p>
                        </form>
                    </section>
                </main>
            }
            .boxed())
        }
    }
}

#[page("/handoff-done")]
pub async fn handoff_done_page(cx: &Cx) -> Result<impl View> {
    let _ = cx;
    Ok(view! {
        <main class="home auth">
            <section class="auth-card">
                <h1>"Done"</h1>
                <p class="lead">"Done, you can go back to your computer."</p>
                <p class="fine">"This link is used up now; it never works again."</p>
            </section>
        </main>
    })
}
