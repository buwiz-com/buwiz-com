//! The person's own pages: My TINs, adding a TIN, a claim's files, and
//! fixing a claim staff sent back. The add-a-TIN form is one form in three steps: with
//! JavaScript (`src/account/account.js`) it shows one step at a time; without, the
//! steps stack and the form still posts. Which papers show for a personal
//! or a business TIN follows the chosen radio button in CSS (`:has()`).

use super::*;
use crate::account::access::Access;
use crate::account::clients;
use crate::account::firm_questions::{self, Question};
use crate::account::person::{self, GENDERS, Person, SUFFIXES};
use crate::account::profile_forms;
use crate::account::profile_news;
use crate::account::sharing;

#[page("/tins")]
pub async fn tins_page(cx: &Cx) -> Result<impl View> {
    let account = signed_in(cx).await?;
    let mut claims = claims::for_account(&state(cx).db, account.id).await?;
    let share_requests = sharing::web_requests(&state(cx).db, account.id).await?;
    let share_grants = sharing::web_grants(&state(cx).db, account.id).await?;
    // The firms that file for a TIN here, each until the owner answered, and
    // the rows that are this account's own clients.
    let switch = state(cx).config.managed_tins;
    let rows: Vec<Uuid> = claims.iter().map(|claim| claim.id).collect();
    let asked = firm_questions::open_on(&state(cx).db, &rows, switch).await?;
    let choosing = !asked.is_empty() && crate::account::access::offered(state(cx), account.id).await?;
    let mut firms = Vec::new();
    for claim in claims.iter().filter(|claim| asked.contains_key(&claim.id)) {
        let listed = profile_forms::listed(&state(cx).db, claim.id).await?;
        for question in firm_questions::on_row(&state(cx).db, claim.id, switch).await? {
            let forms = question.choice(listed.as_ref());
            firms.push((claim.id, claim.tin(), question, forms));
        }
    }
    let rules = (!firms.is_empty() || !share_requests.is_empty())
        && crate::account::rules::offered(state(cx), account.id).await?;
    let clients: std::collections::HashMap<Uuid, &'static str> = clients::live_of(&state(cx).db, &rows, switch)
        .await?
        .into_iter()
        .map(|line| (line.claim_id, line.message()))
        .collect();
    let accesses = crate::account::access::of_grants(
        &state(cx).db,
        &share_grants.iter().map(|grant| grant.id).collect::<Vec<_>>(),
    )
    .await?;
    let profile_news::News { suggested, changed } = profile_news::of(state(cx), account.id).await.map_err(fail)?;
    let shown: Vec<Uuid> = changed.iter().map(|line| line.id).collect();
    let mail_on = crate::filing::mail_box::is_on(&state(cx).db, &state(cx).config, account.id).await?;
    let with_a_box = mail::rows_with_a_box(cx).await?;
    let devices = devices::for_account(&state(cx).db, account.id).await?;
    let returns_kept = crate::filing::returns::stored(&state(cx).db, account.id).await?;
    // Apps signed in that have not added this device yet: the same list
    // `GET /api/devices` gives as `pending`.
    let pending = devices::pending_for_account(&state(cx).db, account.id).await?;
    // Newest first. A rejected or revoked claim stays until the TIN is added
    // again; a removed TIN is gone from here.
    let mut seen = Vec::new();
    claims.retain(|claim| {
        let tin = (claim.tin_root.clone(), claim.branch_code.clone());
        let keep = match claim.status.as_str() {
            "withdrawn" | "removed" => false,
            "rejected" | "revoked" => !seen.contains(&tin),
            _ => true,
        };
        seen.push(tin);
        keep
    });
    // The copy's state on each card (§13.5), only where TIN_MAIL lets
    // this account have copies at all.
    let app_state = state(cx);
    let mut copies = std::collections::HashMap::new();
    if crate::filing::tin_mail::visible(&app_state.db, &app_state.config, account.id).await.unwrap_or(false) {
        let key = app_state.config.document_key;
        if let Ok(settings) = crate::filing::copy::settings_of_many(
            &app_state.db,
            &key,
            &claims.iter().map(|claim| claim.id).collect::<Vec<_>>(),
        )
        .await
        {
            for (claim_id, settings) in settings {
                if let Ok(state) = settings.state(&key, claim_id) {
                    copies.insert(claim_id, state);
                }
            }
            for claim in &claims {
                copies.entry(claim.id).or_insert(crate::filing::copy::State::Off);
            }
        }
    }
    // The boxes that ask for a code: this session's own.
    let mut codes = std::collections::HashMap::new();
    if !copies.is_empty()
        && let Some(token) = accounts::cookie(headers(cx), app_state.config.session_cookie())
        && let Some(session) = accounts::session_details(&app_state.db, token).await?
    {
        codes = crate::filing::copy::open_codes(&app_state.db, session.session_id).await?;
    }
    Ok(view! {
        <main class="home page">
            <div class="page-in">
                bir_status::bir_banner()
                <div class="page-head">
                    <div>
                        <h1>"My TINs"</h1>
                        <p class="page-lead">"Prepare returns for any TIN here. Sending them to the BIR opens once a TIN is active."</p>
                    </div>
                    <a class="btn btn-solid" href="/tins/new">icon(name: "add") "Add a TIN"</a>
                </div>
                page_notice(notice: notice(cx))
                <div class="tin-grid">
                    #[key(claim.id.as_u128())]
                    for (claim, copy) in claims.into_iter().map(|claim| { let copy = copies.remove(&claim.id).map(|copy| (copy, codes.remove(&claim.id))); (claim, copy) }).collect::<Vec<_>>() {
                        tin_card(mail: with_a_box.contains(&claim.id), client: clients.get(&claim.id).copied(), claim: claim, copy: copy)
                    }
                    <a class="tin-add" href="/tins/new">
                        <span class="tin-add-icon">icon(name: "add")</span>
                        "Add another TIN"
                    </a>
                </div>
                if !firms.is_empty() {
                    <section class="devices share-firms" aria-labelledby="firms-h">
                        <h2 id="firms-h">"A firm files for you"</h2>
                        <p class="page-lead">"These firms added your TIN as their client before it was active here. Decide what each may do. You can file yourself in the meantime."</p>
                        <ul class="device-list">
                            #[key(question.id.as_u128())]
                            for (claim_id, tin, question, forms) in firms {
                                firm_row(claim_id: claim_id, tin: tin, question: question, forms: forms, choosing: choosing, rules: rules)
                            }
                        </ul>
                        if rules {
                            rules_line()
                        }
                    </section>
                }
                if !share_requests.is_empty() {
                    <section class="devices share-asks" aria-labelledby="share-asks-h">
                        <h2 id="share-asks-h">"Asks to file"</h2>
                        <p class="page-lead">"These accounts asked to file returns for a TIN you own. Allow filing, allow viewing only, or decline; you can change or revoke the access at any time below."</p>
                        <ul class="device-list">
                            #[key(request.id.as_u128())]
                            for request in share_requests {
                                share_request_row(request: request, rules: rules)
                            }
                        </ul>
                        if rules {
                            rules_line()
                        }
                    </section>
                }
                if !suggested.is_empty() {
                    <section class="devices share-suggested" aria-labelledby="suggested-h">
                        <h2 id="suggested-h">"Suggested for your tax profile"</h2>
                        <p class="page-lead">"Nothing changes until you approve it."</p>
                        <ul class="device-list">
                            #[key(line.id.as_u128())]
                            for line in suggested {
                                suggested_row(line: line)
                            }
                        </ul>
                    </section>
                }
                if !changed.is_empty() {
                    <section class="devices share-changed" aria-labelledby="changed-h">
                        <h2 id="changed-h">"Changed in your tax profile"</h2>
                        <p class="page-lead">"By accounts that manage a TIN for you. To put a value back, change it in the Buwiz app. To stop this, revoke the access below."</p>
                        <ul class="device-list">
                            #[key(line.id.as_u128())]
                            for line in changed {
                                changed_row(line: line)
                            }
                        </ul>
                        <form method="post" action="/tins/changes/read">
                            #[key(id.as_u128())]
                            for id in shown {
                                <input type="hidden" name="change" value=(id.to_string()) />
                            }
                            <button class="btn btn-ghost" type="submit">"Mark these as read"</button>
                        </form>
                    </section>
                }
                if !share_grants.is_empty() {
                    <section class="devices share-people" aria-labelledby="share-people-h">
                        <h2 id="share-people-h">"People"</h2>
                        <p class="page-lead">"Accounts you shared a TIN with. Viewing lets them see the TIN and prepare returns; filing lets them also send. Revoking ends the access at once."</p>
                        <ul class="device-list">
                            #[key(grant.id.as_u128())]
                            for grant in share_grants {
                                share_grant_row(access: accesses.get(&grant.id).cloned(), grant: grant, mail_on: mail_on)
                            }
                        </ul>
                    </section>
                }
                if returns_kept > 0 {
                    <section class="devices" aria-labelledby="returns-h">
                        <h2 id="returns-h">"Returns on your account"</h2>
                        <p class="page-lead">(format!("{returns_kept} kept, with the drafts that others prepared for you. They stay until you delete them; open them in the Buwiz app. Those of a TIN that is no longer on your account can't be opened, and are deleted 30 days after it left."))</p>
                        confirm_form(
                            label: "Delete them",
                            action: "/returns/delete".to_owned(),
                            question: "Delete the returns on your account?".to_owned(),
                            detail: "All of them, with the drafts that others prepared for you. The copies on your devices stay, and no new ones are kept here until you turn it on again in the app.".to_owned(),
                            confirm: "Delete them"
                        )
                    </section>
                }
                <section class="devices" aria-labelledby="devices-h">
                    <h2 id="devices-h">"My devices"</h2>
                    <p class="page-lead">"Computers and phones that can send returns for you. Remove one you no longer use or don't recognise; it is signed out and can't send until it signs in again."</p>
                    if devices.is_empty() && pending.is_empty() {
                        <p class="device-empty">"No devices yet. One appears here the first time you send a return from the Buwiz app."</p>
                    } else {
                        <ul class="device-list">
                            #[key(device.id.as_u128())]
                            for device in devices {
                                device_row(device: device)
                            }
                            #[key(sign_in.grant_id.as_u128())]
                            for sign_in in pending {
                                pending_row(sign_in: sign_in)
                            }
                        </ul>
                    }
                </section>
            </div>
        </main>
    })
}

/// The kind of device a stored platform names, if one is stored.
fn platform_label(platform: Option<&str>) -> Option<&'static str> {
    platform.and_then(crate::account::app_sign_in::Platform::from_stored).map(|platform| platform.label())
}

/// A device that can send returns, with a button to remove it: what it
/// is (its model's name, the system and its version, the computer's name),
/// and when it was added, signed in and last used.
#[component]
async fn device_row(device: devices::DeviceView) -> Result<impl View> {
    let revoke = format!("/devices/{}/revoke", device.id);
    let app = oauth::client_name(&device.client_id).unwrap_or("Buwiz");
    let used = device.last_used_at.map(short_date).unwrap_or_else(|| "never".to_owned());
    let title = device.model_name.clone().unwrap_or_else(|| device.name.clone());
    let system = match (platform_label(device.platform.as_deref()), device.os_version.as_deref()) {
        (Some(platform), Some(version)) => Some(format!("{platform} {version}")),
        (Some(platform), None) => Some(platform.to_owned()),
        (None, Some(version)) => Some(version.to_owned()),
        (None, None) => None,
    };
    let what: Vec<String> =
        [Some(app.to_owned()), system, device.computer_name.clone()].into_iter().flatten().collect();
    let when = format!(
        "added {} · signed in {} · last used {used}",
        short_date(device.created_at),
        short_date(device.signed_in_at)
    );
    Ok(view! {
        <li class="device-row">
            <span class="device-icon">icon(name: "devices")</span>
            <span class="device-text">
                <strong>(title)</strong>
                <span>(what.join(" · "))</span>
                <span>(when)</span>
            </span>
            if device.removed_by.is_some() {
                <span class="tagpill status-withdrawn">"Removed"</span>
            } else if device.revoked_at.is_some() {
                <span class="tagpill status-withdrawn">"Signed out"</span>
                <form method="post" action=(revoke.clone())>
                    <button class="btn btn-ghost device-remove" type="submit">"Remove"</button>
                </form>
            } else {
                if device.state == "expired" {
                    <span class="tagpill status-withdrawn">"Signed out (expired)"</span>
                }
                <form method="post" action=(revoke)>
                    <button class="btn btn-ghost device-remove" type="submit">"Remove"</button>
                </form>
            }
        </li>
    })
}

/// An app signed in that has not added this device yet, with a button to
/// log it out.
#[component]
async fn pending_row(sign_in: devices::PendingSignIn) -> Result<impl View> {
    let sign_out = format!("/apps/{}/sign-out", sign_in.grant_id);
    let app = oauth::client_name(&sign_in.client_id).unwrap_or("Buwiz");
    let what: Vec<String> = [Some(app.to_owned()), platform_label(sign_in.platform.as_deref()).map(str::to_owned)]
        .into_iter()
        .flatten()
        .collect();
    Ok(view! {
        <li class="device-row device-pending">
            <span class="device-icon">icon(name: "devices")</span>
            <span class="device-text">
                <strong>"Signed in · not added as a device yet"</strong>
                <span>(what.join(" · "))</span>
                <span>(format!("signed in {}", short_date(sign_in.signed_in_at)))</span>
            </span>
            <form method="post" action=(sign_out)>
                <button class="btn btn-ghost device-remove" type="submit">"Log out"</button>
            </form>
        </li>
    })
}

/// The copy of BIR confirmations on one approved TIN (D49, §13), folded to its
/// state. Open, it has the form that turns the copy on or changes its address,
/// the field for the code while this session has one to type in (mailed to
/// `code_to`, a hint), and the button that turns the copy off. The fixed words
/// name no TIN (D50): the box sits on the TIN's own card.
#[component]
async fn copy_box(claim_id: Uuid, state: crate::filing::copy::State, code_to: Option<String>) -> Result<impl View> {
    use crate::filing::copy::State;
    let id = format!("copy-{claim_id}");
    let (email_id, code_id) = (format!("{id}-email"), format!("{id}-code"));
    let start = format!("/tins/claims/{claim_id}/copy");
    let (confirm, off) = (format!("{start}/confirm"), format!("{start}/off"));
    let is_off = state == State::Off;
    let (short, sentence) = match state {
        State::Off => (
            "Off".to_owned(),
            "No copy goes anywhere. Turn it on and every confirmation the BIR mails for this TIN is \
             copied to an address of yours, with the BIR's mail attached as it arrived."
                .to_owned(),
        ),
        State::On { hint } => {
            (format!("To {hint}"), format!("Copies go to {hint}. The attached mail is the BIR's own, as it arrived."))
        }
        State::Waiting { hint, effective_at, current_hint } => {
            let from = date_time(effective_at);
            let rest = match current_hint {
                None => "A new change before then starts the 24 hours again.".to_owned(),
                Some(current) => format!("Until then they go to {current}."),
            };
            (format!("To {hint} from {from}"), format!("Copies go to {hint} from {from}. {rest}"))
        }
    };
    let address_label = if is_off { "Copy to this email" } else { "Change the copy to this email" };
    let send_label = if code_to.is_some() { "Send a new code" } else { "Send the code" };
    Ok(view! {
        <details class="tin-copy" id=(id) open=(code_to.is_some())>
            <summary>
                <span class="tin-copy-now"><b>"Copy of BIR confirmations"</b> <small>(short)</small></span>
                icon(name: "expand_more")
            </summary>
            <div class="tin-copy-panel">
                if let Some(code_to) = code_to {
                    <p>(format!("We mailed a 6-digit code to {code_to}. It works for 10 minutes."))</p>
                    <form method="post" action=(confirm) class="tin-copy-form">
                        <label for=(code_id.clone())>"Code from the mail"</label>
                        <input id=(code_id) type="text" name="code" inputmode="numeric" pattern="[0-9]{6}" minlength="6" maxlength="6" required=(true) autocomplete="one-time-code" placeholder="6 digits">
                        <button class="btn btn-solid" type="submit">"Confirm"</button>
                    </form>
                } else {
                    <p>(sentence)</p>
                }
                <form method="post" action=(start) class="tin-copy-form">
                    <label for=(email_id.clone())>(address_label)</label>
                    <input id=(email_id) type="email" name="email" required=(true) maxlength="254" autocomplete="email" placeholder="name@example.com">
                    <button class="btn btn-ghost" type="submit">(send_label)</button>
                </form>
                if !is_off {
                    <form method="post" action=(off) class="tin-copy-form" data-confirm="Turn the copy off?" data-confirm-detail="Copies already sent stay sent, and one already on its way may still arrive. A change that is still waiting is dropped." data-confirm-label="Turn off" data-confirm-tone="danger">
                        <button class="btn btn-quiet" type="submit">"Turn the copy off"</button>
                    </form>
                }
            </div>
        </details>
    })
}

/// One claim on My TINs: its kind and status, where it is in the review,
/// and what the person can do next.
#[component]
async fn tin_card(
    claim: ClaimRow,
    copy: Option<(crate::filing::copy::State, Option<String>)>,
    mail: bool,
    client: Option<&'static str>,
) -> Result<impl View> {
    let (label, status_icon, tone) = status_look(claim.shown_status());
    let status = claim.shown_status().to_owned();
    let checked = match status.as_str() {
        "needs_fix" => ("Needs a fix", "warn"),
        "rejected" => ("Not approved", "warn"),
        "approved" | "paused" => ("Checked", "done"),
        _ => ("Checked", ""),
    };
    let verify_with =
        if claim.kind == "personal" { "your TIN ID and a selfie" } else { "your Form 2303 and a government ID" };
    let reasons: Vec<&str> =
        claim.fix_reasons.iter().filter_map(|code| claims::fix_reason(code)).map(|(_, message)| message).collect();
    let withdraw = format!("/tins/claims/{}/withdraw", claim.id);
    let fix = format!("/tins/claims/{}/fix", claim.id);
    let files = format!("/tins/claims/{}/files", claim.id);
    let delete = format!("/tins/claims/{}/delete", claim.id);
    let remove = format!("/tins/claims/{}/remove", claim.id);
    let verify = format!("/tins/claims/{}/verify", claim.id);
    let mail = mail.then(|| format!("/mail/{}", claim.id));
    let tin = claim.tin().to_string();
    let test_tin = claim.tin().is_test();
    // A paused TIN's copies still go out, so it keeps the box.
    let copy = copy.filter(|_| !test_tin && matches!(status.as_str(), "approved" | "paused"));
    Ok(view! {
        <article class="tin-card">
            <div class="tin-card-top">
                kind_pill(kind: claim.kind.clone())
                pill(label: label.to_owned(), icon_name: status_icon, tone: format!("status-{tone}"))
                if client.is_some() {
                    pill(label: "Your client".to_owned(), icon_name: "group", tone: "status-unverified".to_owned())
                }
                if test_tin {
                    pill(label: "Test TIN".to_owned(), icon_name: "science", tone: "status-unverified".to_owned())
                }
            </div>
            <div class="tin-who">
                tin_text(tin: claim.tin().to_string())
                <span class="tin-name">(claim.registered_name.clone())</span>
                if let Some(trade) = claim.trade_name.clone() {
                    <span class="tin-trade">(trade)</span>
                }
            </div>
            if client.is_some() && status == "unverified" {
                ""
            } else if status == "unverified" {
                <ol class="track" aria-label="Review progress">
                    <li class="done">"Saved"</li>
                    <li class="">"Papers"</li>
                    <li class="">"Active"</li>
                </ol>
            } else {
                <ol class="track" aria-label="Review progress">
                    <li class="done">"Sent"</li>
                    <li class=(checked.1)>(checked.0)</li>
                    <li class=(match status.as_str() { "approved" => "done", "revoked" | "paused" => "warn", _ => "" })>"Active"</li>
                </ol>
            }
            match status.as_str() {
                "unverified" if client.is_some() => <p class="tin-note unverified">(client.unwrap_or_default())</p>,
                "unverified" => <p class="tin-note unverified">"Not verified yet. You can prepare and save returns for this TIN in the app. To send them to the BIR, verify it with " (verify_with) "."</p>,
                "approved" if test_tin => <p class="tin-note unverified">"A test TIN, active since " (claim.decided_at.map(date).unwrap_or_default()) ". You can prepare returns for it in the app; Buwiz never sends them to the BIR."</p>,
                "approved" => <p class="tin-note active">"Active since " (claim.decided_at.map(date).unwrap_or_default()) ". File from the Buwiz app."</p>,
                "paused" => {
                    <div class="tin-note paused">
                        <p><strong>"Sending is paused."</strong> " Our staff paused this TIN on " (claim.paused_at.map(date).unwrap_or_default()) ". You can still prepare returns; sending to the BIR waits until it is resumed."</p>
                        if let Some(reason) = claim.pause_reason.clone() {
                            <p>(reason)</p>
                        }
                        <p>"Questions? Write to support@buwiz.com."</p>
                    </div>
                },
                "pending" => <p class="tin-note waiting">"A person is checking " (verify_with) ", usually within one business day. You can already prepare returns in the app."</p>,
                "needs_fix" => {
                    <div class="tin-note fix">
                        <p><strong>"From our reviewer:"</strong></p>
                        <ul>
                            for reason in reasons {
                                <li>(reason)</li>
                            }
                        </ul>
                        if let Some(note) = claim.fix_note.clone() {
                            <p>(note)</p>
                        }
                    </div>
                },
                "revoked" => {
                    <div class="tin-note fix">
                        <p><strong>"No longer active."</strong> " Our staff ended this ownership on " (claim.removed_at.map(date).unwrap_or_default()) "."</p>
                        if let Some(note) = claim.removal_note.clone() {
                            <p>(note)</p>
                        }
                        if test_tin {
                            <p>"It was a test TIN: our staff add one again if you need it."</p>
                        } else {
                            <p>"You can add the TIN again with new papers."</p>
                        }
                    </div>
                },
                _ => {
                    <div class="tin-note fix">
                        <p><strong>"Not approved."</strong> " " (claim.decision_note.clone().unwrap_or_default())</p>
                    </div>
                },
            }
            if let Some((state, code_to)) = copy {
                copy_box(claim_id: claim.id, state: state, code_to: code_to)
            }
            match status.as_str() {
                // The Buwiz app stops working for a client.
                "unverified" if client.is_some() => "",
                "unverified" => {
                    <div class="tin-actions">
                        <a class="btn btn-solid btn-small" href=(verify)>icon(name: "verified_user") "Verify to send"</a>
                        confirm_form(
                            label: "Delete",
                            action: delete,
                            question: "Remove this TIN from My TINs?".to_owned(),
                            detail: "It has no papers yet, so nothing else is kept. Returns you prepared stay in the app.".to_owned(),
                            confirm: "Remove"
                        )
                    </div>
                },
                "pending" | "needs_fix" => {
                    <div class="tin-actions">
                        if status == "needs_fix" {
                            <a class="btn btn-solid btn-small" href=(fix)>icon(name: "upload_file") "Fix and send again"</a>
                        }
                        <a class="btn btn-ghost btn-small" href=(files)>icon(name: "folder_open") "Files"</a>
                        <form method="post" action=(withdraw) data-confirm="Withdraw this claim?" data-confirm-detail="Its uploaded documents are deleted. You can add this TIN again later." data-confirm-label="Withdraw" data-confirm-tone="danger">
                            <button class="btn btn-quiet btn-small" type="submit">"Withdraw"</button>
                        </form>
                        confirm_form(
                            label: "Delete",
                            action: delete,
                            question: "Delete this claim?".to_owned(),
                            detail: "The claim and every file you sent with it are erased for good.".to_owned(),
                            confirm: "Delete"
                        )
                    </div>
                },
                "rejected" => {
                    <div class="tin-actions">
                        confirm_form(
                            label: "Delete",
                            action: delete,
                            question: "Delete this claim?".to_owned(),
                            detail: "The claim and any file still kept with it are erased for good.".to_owned(),
                            confirm: "Delete"
                        )
                    </div>
                },
                "approved" => {
                    <div class="tin-actions">
                        if let Some(mail) = mail {
                            <a class="btn btn-ghost btn-small" href=(mail)>icon(name: "mail") "Mail"</a>
                        }
                        confirm_form(
                            label: "Remove this TIN",
                            action: remove,
                            question: format!("Remove {tin}?"),
                            detail: "It stops being active and the app can't send returns for it. Sent returns stay in your history; add it again any time.".to_owned(),
                            confirm: "Remove"
                        )
                    </div>
                },
                "paused" => {
                    if let Some(mail) = mail {
                        <div class="tin-actions">
                            <a class="btn btn-ghost btn-small" href=(mail)>icon(name: "mail") "Mail"</a>
                        </div>
                    }
                },
                _ => "",
            }
        </article>
    })
}

/// "Step 2 of 3 · Details" and the three-part bar.
#[component]
async fn progress(step: u8, label: &'static str, rest: &'static str) -> Result<impl View> {
    Ok(view! {
        <div class="progress">
            <div class="progress-label">
                <span class="progress-now">"Step " (step.to_string()) " of 3 · " (label)</span>
                <span>(rest)</span>
            </div>
            <div class="progress-bar">
                <span class="on"></span>
                <span class=(if step >= 2 { "on" } else { "" })></span>
                <span class=(if step >= 3 { "on" } else { "" })></span>
            </div>
        </div>
    })
}

/// Beside every selfie the website asks for: what it is for, and where the
/// policy says how it is kept and deleted.
pub(super) const SELFIE_NOTE: &str =
    "We ask for a selfie only so our staff can see that the TIN ID is yours. No face recognition is used.";

/// The policy's address: it is the filing site's page, not the account site's.
pub(super) const POLICY_URL: &str = "https://forms.buwiz.com/privacy";

/// A file field drawn as a drop zone. With JavaScript the native input
/// covers the zone invisibly (so dropping a file works) and the chosen
/// file's name shows. A required slot is `required`, so the browser asks
/// for its file before sending, as Add a TIN's script does.
#[component]
async fn file_slot(
    field: &'static str,
    title: &'static str,
    hint: &'static str,
    icon_name: &'static str,
    #[default] required: bool,
    #[default] selfie: bool,
    #[default] multiple: bool,
) -> Result<impl View> {
    // Only the selfie is always a photograph; scanned IDs and the ORUS
    // digital TIN ID file are PDFs, and the website takes them (D19).
    let accept = if selfie { "image/*" } else { "application/pdf,image/*" };
    Ok(view! {
        <div class=(if required { "slot required" } else { "slot" })>
            <label class="slot-drop" for=(field)>
                <span class="slot-icon">icon(name: icon_name)</span>
                <span class="slot-text">
                    <span class="slot-title">
                        (title)
                        if required {
                            <span class="slot-tag">"Required"</span>
                        } else {
                            <span class="slot-tag optional">"Optional"</span>
                        }
                    </span>
                    <span class="slot-hint">(hint)</span>
                    <span class="slot-file" data-file=""></span>
                </span>
                <span class="slot-action" data-action="">"Choose a file"</span>
                <input
                    id=(field)
                    type="file"
                    name=(field)
                    accept=(accept)
                    multiple=(multiple)
                    if selfie {
                        capture="user"
                    }
                    if required {
                        data-required="true"
                        required=(true)
                    }
                >
            </label>
        </div>
    })
}

/// Add a TIN. `?tin=<9 digits>&branch=<3 or 5 digits>` (the apps' "Add
/// it" link) fills in the TIN; for a TIN already on the account it goes to
/// that TIN's own page instead. Only the person's own rows are looked at,
/// and a value that is not a TIN is ignored, never shown.
#[page("/tins/new")]
pub async fn new_tin_page(cx: &Cx) -> Result<impl View> {
    let account = signed_in(cx).await?;
    let wanted =
        query(cx, "tin").and_then(|tin| Tin::parse_fields(&tin, &query(cx, "branch").unwrap_or_default()).ok());
    if let Some(tin) = &wanted {
        let own: Option<(Uuid, String)> = sqlx::query_as(&format!(
            "SELECT id, CASE WHEN paused_at IS NOT NULL THEN 'paused' ELSE status END FROM tin_claims
             WHERE account_id = $1 AND tin_root = $2 AND branch_code = $3 AND {}",
            crate::filing::gate::LIVE_SQL
        ))
        .bind(account.id)
        .bind(tin.root())
        .bind(tin.branch())
        .fetch_optional(&state(cx).db)
        .await?;
        let elsewhere = match own {
            Some((id, status)) if status == "unverified" => Some(format!("/tins/claims/{id}/verify")),
            Some((id, status)) if status == "needs_fix" => Some(format!("/tins/claims/{id}/fix")),
            Some((_, status)) if status == "pending" => Some(link("/tins", Some(Notice::ClaimAlreadyPending), &[])),
            Some((_, status)) if status == "paused" => Some(link("/tins", Some(Notice::TinIsPaused), &[])),
            Some(_) => Some(link("/tins", Some(Notice::TinAlreadyActive), &[])),
            None => None,
        };
        if let Some(location) = elsewhere {
            return Err(redirect(location).into());
        }
    }
    let (tin_value, branch_value) = match &wanted {
        Some(tin) => {
            let root = tin.root();
            (format!("{}-{}-{}", &root[..3], &root[3..6], &root[6..]), tin.branch().to_owned())
        }
        None => (String::new(), "00000".to_owned()),
    };
    Ok(view! {
        <main class="home page">
            <div class="page-in narrow">
                <a class="back" href="/tins">icon(name: "arrow_back") "My TINs"</a>
                page_notice(notice: notice(cx))
                <form class="addtin" method="post" action="/tins/claims" enctype="multipart/form-data" data-addtin="">
                    <section class="addtin-step" data-step="1">
                        progress(step: 1, label: "Type", rest: "Details · Documents")
                        <div class="step-head">
                            <h1>"Whose TIN is this?"</h1>
                            <p class="page-lead">"We'll only ask for the papers this kind of TIN has."</p>
                        </div>
                        <fieldset class="kinds">
                            <legend class="visually-hidden">"Kind of TIN"</legend>
                            kind_option(
                                value: "personal",
                                title: "Personal",
                                description: "An employee or individual taxpayer. Most employees never get a Form 2303, and that's fine.",
                                icon_name: "person",
                                needs: vec!["TIN ID (digital or card)", "A selfie"],
                                checked: true
                            )
                            kind_option(
                                value: "business",
                                title: "Business",
                                description: "Any TIN with a Form 2303: freelancer, professional, sole proprietor, corporation or partnership.",
                                icon_name: "storefront",
                                needs: vec!["Form 2303", "Government ID"],
                                checked: false
                            )
                        </fieldset>
                        <p class="hint-box for-personal">icon(name: "info") <span>"The TIN ID card and the digital TIN ID from ORUS both work, and either counts as a government ID."</span></p>
                        <p class="hint-box for-business">icon(name: "info") <span>"If the Form 2303 is in a company's name instead of yours, we'll also ask for proof you can act for it."</span></p>
                        <div class="step-actions">
                            <a class="btn btn-ghost" href="/tins">"Cancel"</a>
                            <button class="btn btn-solid" type="button" data-next="" hidden=(true)>"Continue" icon(name: "arrow_forward")</button>
                        </div>
                    </section>

                    <section class="addtin-step" data-step="2">
                        progress(step: 2, label: "Details", rest: "Documents")
                        <div class="details-grid">
                            <div class="panel details-card">
                                <div class="step-head">
                                    <span class="for-personal">kind_pill(kind: "personal".to_owned())</span>
                                    <span class="for-business">kind_pill(kind: "business".to_owned())</span>
                                    <h2 class="step-title">"Your TIN details"</h2>
                                    <p class="page-lead">
                                        "Type them exactly as they appear on your "
                                        <span class="for-personal">"TIN ID."</span>
                                        <span class="for-business">"Form 2303."</span>
                                    </p>
                                </div>
                                <div class="field-row">
                                    <div class="field field-tin">
                                        <label for="tin">"TIN"</label>
                                        <input id="tin" class="mono" type="text" name="tin" value=(tin_value) inputmode="numeric" autocomplete="off" placeholder="000-000-000" maxlength="20" required=(true) aria-describedby="tin-help" data-tin="">
                                        <span id="tin-help" class="field-help" data-tin-help="">"Nine digits. Dashes are added for you."</span>
                                    </div>
                                    <div class="field field-branch">
                                        <label for="branch">"Branch code " <span class="tag">"DEFAULT"</span></label>
                                        <input id="branch" class="mono" type="text" name="branch" inputmode="numeric" autocomplete="off" value=(branch_value) maxlength="5" aria-describedby="branch-help">
                                        <span id="branch-help" class="field-help">"00000 is the head office. Change it only for a branch."</span>
                                    </div>
                                </div>
                                <div class="field">
                                    <label for="registered_name">"Registered name"</label>
                                    <input id="registered_name" type="text" name="registered_name" maxlength="200" autocomplete="name" required=(true) data-echo-source="name">
                                    <span class="field-help for-personal">"Your name as printed on your TIN ID."</span>
                                    <span class="field-help for-business">"The taxpayer name on the 2303, usually last name first."</span>
                                </div>
                                if state(cx).config.claim_person {
                                    <div class="for-personal">person_boxes(stepped: true)</div>
                                }
                                <div class="field for-business">
                                    <label for="trade_name">"Trade name " <span class="optional">"(optional)"</span></label>
                                    <input id="trade_name" type="text" name="trade_name" maxlength="200" autocomplete="organization">
                                </div>
                                <div class="step-actions">
                                    <button class="btn btn-ghost" type="button" data-back="" hidden=(true)>"Back"</button>
                                    <button class="btn btn-solid" type="button" data-next="" hidden=(true)>"Continue" icon(name: "arrow_forward")</button>
                                </div>
                            </div>
                            <aside class="panel where">
                                <h2>"Where to find these"</h2>
                                <div class="paper" aria-hidden="true">
                                    <span class="paper-title for-personal">"TIN ID"</span>
                                    <span class="paper-title for-business">"Form 2303 · Certificate of Registration"</span>
                                    <span class="paper-line marked"><span>"TIN"</span><b class="mono" data-echo="tin">"—"</b></span>
                                    <span class="paper-line marked"><span>"Taxpayer name"</span><b data-echo="name">"—"</b></span>
                                    <span class="paper-line for-business"><span>"Trade name"</span><b>"—"</b></span>
                                    <span class="paper-bar"></span>
                                    <span class="paper-bar short"></span>
                                </div>
                                <p class="where-note">"The highlighted lines are the ones we compare. A different spelling is the most common reason a claim is sent back."</p>
                            </aside>
                        </div>
                    </section>

                    <section class="addtin-step" data-step="3">
                        progress(step: 3, label: "Documents", rest: "Almost done")
                        <div class="docs for-personal">
                            <div class="step-head">
                                kind_pill(kind: "personal".to_owned())
                                <h2 class="step-title">"Upload your TIN ID and a selfie"</h2>
                                <p class="page-lead">"A photo of the TIN ID and one of you, so we can see the TIN is yours. A person checks them, usually within one business day."</p>
                            </div>
                            <div class="zones">
                                doc_zone(field: "tin_id", title: "TIN ID", hint: "Card or the digital TIN ID from ORUS", icon_name: "badge", required: true)
                                doc_zone(field: "selfie", title: "Selfie", hint: "Face the camera in good light", icon_name: "face", selfie: true, required: true)
                            </div>
                            <p class="fine">icon(name: "face") <span>(SELFIE_NOTE) " " <a href=(POLICY_URL)>"How we keep and delete it"</a></span></p>
                            <div class="extras">
                                <div class="extras-head">
                                    <h3 class="extras-title" id="extras-personal">"Make the check faster " <span class="optional">"(optional)"</span></h3>
                                    <p class="extras-lead">"Your National ID helps us confirm the TIN is yours."</p>
                                </div>
                                <div class="extra-chips" role="group" aria-labelledby="extras-personal">
                                    extra_chip(field: "national_id", label: "National ID", icon_name: "id_card")
                                </div>
                                <div class="extra-panels">
                                    <div class="extra" id="extra-national_id" data-extra="">
                                        <div class="extra-in">
                                            doc_zone(field: "national_id", title: "National ID", hint: "PhilSys card or ePhilID, QR code readable", icon_name: "id_card", extra: true)
                                        </div>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="docs for-business">
                            <div class="step-head">
                                kind_pill(kind: "business".to_owned())
                                <h2 class="step-title">"Your business papers"</h2>
                                <p class="page-lead">"Your Form 2303 and a government ID. A person checks them, usually within one business day."</p>
                            </div>
                            <div class="zones">
                                doc_zone(field: "form_2303", title: "Form 2303", hint: "Your BIR Certificate of Registration", icon_name: "description", required: true)
                                doc_zone(field: "government_id", title: "Government ID", hint: "Passport, driver's license, UMID or another photo ID", icon_name: "badge", required: true)
                            </div>
                            <div class="extras">
                                <div class="extras-head">
                                    <h3 class="extras-title" id="extras-business">"Make the check faster " <span class="optional">"(optional)"</span></h3>
                                    <p class="extras-lead">"Proof of authority is needed if the 2303 is in a company's name."</p>
                                </div>
                                <div class="extra-chips" role="group" aria-labelledby="extras-business">
                                    extra_chip(field: "authority", label: "Proof of authority", icon_name: "gavel")
                                    extra_chip(field: "supporting", label: "Other papers", icon_name: "attach_file")
                                </div>
                                <div class="extra-panels">
                                    <div class="extra" id="extra-authority" data-extra="">
                                        <div class="extra-in">
                                            doc_zone(field: "authority", title: "Proof of authority", hint: "Secretary's certificate, board resolution or SPA naming you", icon_name: "gavel", extra: true)
                                        </div>
                                    </div>
                                    <div class="extra" id="extra-supporting" data-extra="">
                                        <div class="extra-in">
                                            doc_zone(field: "supporting", title: "Other papers", hint: "SEC registration, DTI papers or anything else that helps", icon_name: "attach_file", multiple: true, extra: true)
                                        </div>
                                    </div>
                                </div>
                            </div>
                        </div>
                        <div class="send-bar">
                            <span class="send-what">
                                <span class="mono" data-echo="tin">"Your TIN"</span>
                                <span class="send-sub" data-summary="">"Check your files, then send them."</span>
                            </span>
                            <span class="send-buttons">
                                <button class="btn btn-ghost-dark" type="button" data-back="" hidden=(true)>"Back"</button>
                                // Send comes first, so Enter sends; CSS shows Skip before it.
                                <button class="btn btn-send" type="submit" data-send="">
                                    <span data-send-label="">"Send for review"</span>
                                    icon(name: "send")
                                </button>
                                // `?skip=1` tells the server before any file arrives, so it
                                // drops chosen files unread; `skip` in the body is for pages
                                // served before it.
                                <button class="btn btn-ghost-dark" type="submit" name="skip" value="1" formaction="/tins/claims?skip=1" formnovalidate=(true) data-skip="">"Skip for now"</button>
                            </span>
                        </div>
                        <p class="fine">icon(name: "schedule") "No papers at hand? Skip for now: the TIN is saved as Not verified. You can prepare returns for it, and verify it later to send them."</p>
                        <p class="fine">icon(name: "bolt") "You can start preparing returns in the app right away. Sending to the BIR waits for the check."</p>
                    </section>
                    <p class="fine">icon(name: "lock") "Files are encrypted and deleted after review."</p>
                </form>
            </div>
        </main>
    })
}

/// The person behind a personal TIN: the name in parts, the suffix, the
/// gender and the birth date, as the BIR's own TIN verification asks for
/// them. `required` marks each box needed; `stepped` leaves that to
/// `src/account/account.js`, which marks them on the step that shows. The
/// middle name is needed only with JavaScript, which switches it off while
/// "no middle name" is ticked; the server checks either way.
#[component]
async fn person_boxes(
    #[default] person: Option<Person>,
    #[default] required: bool,
    #[default] stepped: bool,
) -> Result<impl View> {
    let given = person.is_some();
    let (first, middle, no_middle, last, suffix, gender, birth) = match person {
        Some(person) => (
            person.first_name,
            person.middle_name.unwrap_or_default(),
            person.no_middle_name,
            person.last_name,
            person.name_suffix,
            person.gender,
            person.birth_date,
        ),
        None => Default::default(),
    };
    let today = OffsetDateTime::now_utc().date().to_string();
    let suffixes: Vec<(&str, &str, bool)> =
        SUFFIXES.iter().map(|(code, label)| (*code, *label, *code == suffix)).collect();
    let genders: Vec<(&str, &str, bool)> =
        GENDERS.iter().map(|(code, label)| (*code, *label, *code == gender)).collect();
    Ok(view! {
        <fieldset class="person" data-person=(if required || stepped { "needed" } else { "optional" })>
            <legend class="person-title">"Personal details"</legend>
            <p class="field-help">"As the BIR has them. We use them only to check that the TIN is yours, and delete them after the review."</p>
            <div class="field-row">
                <div class="field person-half">
                    <label for="first_name">"First name"</label>
                    <input id="first_name" type="text" name="first_name" maxlength="200" autocomplete="given-name" value=(first) required=(required) if stepped { data-required="true" }>
                </div>
                <div class="field person-half">
                    <label for="last_name">"Last name"</label>
                    <input id="last_name" type="text" name="last_name" maxlength="200" autocomplete="family-name" value=(last) required=(required) if stepped { data-required="true" }>
                </div>
            </div>
            <div class="field">
                <label for="middle_name">"Middle name"</label>
                <input id="middle_name" type="text" name="middle_name" maxlength="200" autocomplete="additional-name" value=(middle) if stepped { data-required="true" }>
                <label class="person-tick"><input type="checkbox" name="no_middle_name" value="1" checked=(no_middle)> <span>"I have no middle name"</span></label>
            </div>
            <div class="field-row">
                <div class="field person-third">
                    <label for="name_suffix">"Suffix"</label>
                    <select id="name_suffix" name="name_suffix" autocomplete="honorific-suffix" required=(required) if stepped { data-required="true" }>
                        <option value="" selected=(!given)>"Choose"</option>
                        for (code, label, chosen) in suffixes {
                            <option value=(code) selected=(chosen)>(label)</option>
                        }
                    </select>
                </div>
                <div class="field person-third">
                    <label for="gender">"Gender"</label>
                    <select id="gender" name="gender" autocomplete="sex" required=(required) if stepped { data-required="true" }>
                        <option value="" selected=(!given)>"Choose"</option>
                        for (code, label, chosen) in genders {
                            <option value=(code) selected=(chosen)>(label)</option>
                        }
                    </select>
                </div>
                <div class="field person-third">
                    <label for="birth_date">"Date of birth"</label>
                    <input id="birth_date" type="date" name="birth_date" min="1900-01-01" max=(today) autocomplete="bday" value=(birth) required=(required) if stepped { data-required="true" }>
                </div>
            </div>
        </fieldset>
    })
}

/// A document on step 3 of Add a TIN: a `<label>` drop zone around its
/// file input. Without JavaScript it is a plain labelled file field. With
/// it (`src/account/account.js`) the input is visually hidden, a file can be
/// dropped on the zone, a chosen file shows as a tile with a preview and
/// Replace and Remove, and `data-required` becomes `required` when the
/// zone's kind of TIN is picked. `extra` zones open from a chip and can be
/// closed while empty; the selfie's offers the camera on phones.
#[component]
async fn doc_zone(
    field: &'static str,
    title: &'static str,
    hint: &'static str,
    icon_name: &'static str,
    #[default] required: bool,
    #[default] selfie: bool,
    #[default] multiple: bool,
    #[default] extra: bool,
) -> Result<impl View> {
    let accept = if selfie { "image/*" } else { "image/*,application/pdf" };
    let formats = match (selfie, multiple) {
        (true, _) => "JPG or PNG, up to 10 MB",
        (false, true) => "JPG, PNG or PDF, up to 5 files of 10 MB each",
        (false, false) => "JPG, PNG or PDF, up to 10 MB",
    };
    let hint_id = format!("{field}-hint");
    let error_id = format!("{field}-error");
    let described = format!("{hint_id} {error_id}");
    Ok(view! {
        <div class="doc" data-doc="" data-title=(title) data-multiple=(if multiple { "true" } else { "false" })>
            <div class="zone" data-zone="">
                <label class="zone-drop" for=(field)>
                    <span class="zone-icon">icon(name: icon_name)</span>
                    <span class="zone-text">
                        <span class="zone-title">
                            (title)
                            if required {
                                <span class="slot-tag">"Required"</span>
                            }
                        </span>
                        <span class="zone-hint" id=(hint_id)>
                            <span>(hint)</span>
                            <span class="zone-formats">(formats)</span>
                        </span>
                    </span>
                    if !selfie {
                        <span class="zone-browse" aria-hidden="true">icon(name: "upload") <span>"Browse"</span></span>
                    }
                    <input
                        id=(field)
                        class="zone-input"
                        type="file"
                        name=(field)
                        accept=(accept)
                        multiple=(multiple)
                        aria-describedby=(described)
                        if selfie {
                            capture="user"
                        }
                        if required {
                            data-required="true"
                        }
                    >
                </label>
                if selfie {
                    <div class="zone-ways">
                        <button class="zone-way" type="button" data-capture="user">icon(name: "photo_camera") "Take a selfie"</button>
                        <button class="zone-way" type="button" data-capture="">icon(name: "upload") "Upload a photo"</button>
                    </div>
                }
                if extra {
                    <button class="zone-close" type="button" data-close="" aria-label=(format!("Cancel {title}"))>icon(name: "close")</button>
                }
                <div class="zone-files" data-files=""></div>
            </div>
            <p class="doc-error" id=(error_id) aria-live="polite" data-error=""></p>
        </div>
    })
}

/// An optional paper on step 3, as a small tile that opens its drop zone
/// (`#extra-{field}`). Shown only with JavaScript; without it the zones
/// are always open.
#[component]
async fn extra_chip(field: &'static str, label: &'static str, icon_name: &'static str) -> Result<impl View> {
    Ok(view! {
        <button class="extra-chip" type="button" aria-expanded="false" aria-controls=(format!("extra-{field}")) data-chip=(field)>
            <span class="extra-chip-tile">
                icon(name: icon_name)
                <span class="extra-chip-badge" aria-hidden="true"><span class="icon" data-badge="">"add"</span></span>
            </span>
            <span class="extra-chip-label">(label)</span>
            <span class="visually-hidden" data-chip-state=""></span>
        </button>
    })
}

/// One answer to "Whose TIN is this?", drawn as a card around its radio.
#[component]
async fn kind_option(
    value: &'static str,
    title: &'static str,
    description: &'static str,
    icon_name: &'static str,
    needs: Vec<&'static str>,
    checked: bool,
) -> Result<impl View> {
    let id = format!("kind-{value}");
    Ok(view! {
        <label class="kind" for=(id.clone())>
            <input id=(id) type="radio" name="kind" value=(value) checked=(checked) required=(true)>
            <span class="kind-icon">icon(name: icon_name)</span>
            <span class="kind-text">
                <span class="kind-title">(title)</span>
                <span class="kind-desc">(description)</span>
                <span class="kind-needs">
                    for need in needs {
                        <span>icon(name: "description") (need)</span>
                    }
                </span>
            </span>
            <span class="kind-radio" aria-hidden="true"></span>
        </label>
    })
}

/// One stored file on the claim's files page: replace it, or remove it
/// when the claim can do without it.
#[component]
async fn file_row(claim_id: Uuid, document: DocumentRow, required: bool) -> Result<impl View> {
    let base = format!("/tins/claims/{claim_id}/documents/{}", document.id);
    let accept = if document.kind == "selfie" { "image/*" } else { "application/pdf,image/*" };
    let size = format!("{} KB", (document.size_bytes + 1023) / 1024);
    Ok(view! {
        <li class="file-row">
            <span class="file-icon">icon(name: DocumentKind::icon(&document.kind))</span>
            <span class="file-text">
                <b>
                    (DocumentKind::label(&document.kind))
                    if required {
                        <span class="slot-tag">"Required"</span>
                    }
                </b>
                <span class="file-name">(document.filename.clone())</span>
                <span>(size) " · added " (date_time(document.created_at))</span>
            </span>
            <div class="file-actions">
                <form
                    class="file-replace"
                    method="post"
                    action=(format!("{base}/replace"))
                    enctype="multipart/form-data"
                    data-confirm="Replace this file?"
                    data-confirm-detail="The new file takes its place, and this one is deleted for good."
                    data-confirm-label="Replace"
                    data-confirm-tone="danger"
                >
                    <input type="file" name=(document.kind.clone()) accept=(accept) required=(true) aria-label=(format!("New {}", DocumentKind::label(&document.kind))) >
                    <button class="btn btn-ghost btn-small" type="submit">icon(name: "upload_file") "Replace"</button>
                </form>
                if !required {
                    confirm_form(
                        label: "Remove",
                        action: format!("{base}/remove"),
                        question: "Remove this file?".to_owned(),
                        detail: "It is deleted for good. The claim keeps its other files.".to_owned(),
                        confirm: "Remove"
                    )
                }
            </div>
        </li>
    })
}

pub mod claim_id {
    use super::*;

    /// The files of a claim still open, one at a time: replace any of
    /// them, remove the optional ones.
    #[page("/tins/claims/{claim_id}/files")]
    pub async fn files_page(cx: &Cx) -> Result<impl View> {
        let account = signed_in(cx).await?;
        let claim_id = path_id(cx, 1)?;
        let db = &state(cx).db;
        let claim = match claims::find(db, claim_id).await? {
            Some(claim) if claim.account_id == account.id => claim,
            _ => return Err(topcoat::router::error::not_found().into()),
        };
        if !claim.is_open() {
            return Err(redirect(link("/tins", Some(Notice::FilesLocked), &[])).into());
        }
        let kind = ClaimKind::parse(&claim.kind).unwrap_or(ClaimKind::Business);
        let rows: Vec<(DocumentRow, bool)> = claims::documents(db, claim_id)
            .await?
            .into_iter()
            .filter(|document| document.purged_at.is_none())
            .map(|document| {
                let required = kind.required().iter().any(|required| required.as_str() == document.kind);
                (document, required)
            })
            .collect();
        let fix = format!("/tins/claims/{claim_id}/fix");
        Ok(view! {
            <main class="home page">
                <div class="page-in narrow">
                    <a class="back" href="/tins">icon(name: "arrow_back") "My TINs"</a>
                    page_notice(notice: notice(cx))
                    <div class="step-head">
                        kind_pill(kind: claim.kind.clone())
                        <h1>"Your files"</h1>
                        <p class="page-lead">tin_text(tin: claim.tin().to_string()) " · " (claim.registered_name.clone())</p>
                    </div>
                    if claim.status == "needs_fix" {
                        <p class="hint-box">icon(name: "info") <span>"When your files are right, " <a href=(fix)>"send the claim again"</a> " so the reviewer checks it."</span></p>
                    } else {
                        <p class="hint-box">icon(name: "info") <span>"The reviewer sees your changes, and that you made them after sending the claim."</span></p>
                    }
                    if rows.is_empty() {
                        <p class="panel empty">"No files on this claim."</p>
                    } else {
                        <ul class="panel file-rows">
                            for (document, required) in rows {
                                file_row(claim_id: claim_id, document: document, required: required)
                            }
                        </ul>
                    }
                    <p class="fine">icon(name: "lock") "Files are encrypted. A replaced or removed file is deleted at once."</p>
                </div>
            </main>
        })
    }

    /// A TIN saved without its papers: send them now, and it goes to the
    /// review queue as the same claim.
    #[page("/tins/claims/{claim_id}/verify")]
    pub async fn verify_page(cx: &Cx) -> Result<impl View> {
        let account = signed_in(cx).await?;
        let claim_id = path_id(cx, 1)?;
        let claim = match claims::find(&state(cx).db, claim_id).await? {
            Some(claim) if claim.account_id == account.id => claim,
            _ => return Err(topcoat::router::error::not_found().into()),
        };
        if claim.status != "unverified" {
            return Err(redirect(link("/tins", Some(Notice::NotUnverified), &[])).into());
        }
        let personal = claim.kind == "personal";
        let person = person::of_claim(&state(cx).db, &state(cx).config.document_key, claim_id).await.map_err(fail)?;
        let action = format!("/tins/claims/{claim_id}/papers");
        Ok(view! {
            <main class="home page">
                <div class="page-in narrow">
                    <a class="back" href="/tins">icon(name: "arrow_back") "My TINs"</a>
                    page_notice(notice: notice(cx))
                    <div class="step-head">
                        kind_pill(kind: claim.kind.clone())
                        <h1>"Verify this TIN"</h1>
                        <p class="page-lead">tin_text(tin: claim.tin().to_string()) " · " (claim.registered_name.clone())</p>
                    </div>
                    <p class="hint-box">icon(name: "info") <span>"Send the papers to start sending returns for this TIN. A person checks them, usually within one business day."</span></p>
                    <form class="addtin fix-form" method="post" action=(action) enctype="multipart/form-data">
                        <div class="panel details-card">
                            <h2 class="step-title">"Names"</h2>
                            <div class="field">
                                <label for="registered_name">"Registered name"</label>
                                <input id="registered_name" type="text" name="registered_name" maxlength="200" value=(claim.registered_name.clone()) required=(true)>
                            </div>
                            if personal {
                                if claims::takes_person(state(cx).config.claim_person, person.is_some(), &[]) {
                                    person_boxes(person: person.clone(), required: true)
                                }
                            } else {
                                <div class="field">
                                    <label for="trade_name">"Trade name " <span class="optional">"(optional)"</span></label>
                                    <input id="trade_name" type="text" name="trade_name" maxlength="200" value=(claim.trade_name.clone().unwrap_or_default())>
                                </div>
                            }
                        </div>
                        <div class="panel details-card">
                            <h2 class="step-title">"Papers"</h2>
                            <div class="slots">
                                if personal {
                                    file_slot(field: "tin_id", title: "TIN ID", hint: "The card, or the digital TIN ID file from ORUS.", icon_name: "badge", required: true)
                                    file_slot(field: "selfie", title: "Selfie", hint: "Face the camera in good light.", icon_name: "face", selfie: true, required: true)
                                    file_slot(field: "national_id", title: "National ID photo", hint: "With its QR code readable.", icon_name: "id_card")
                                } else {
                                    file_slot(field: "form_2303", title: "Form 2303", hint: "Your BIR Certificate of Registration.", icon_name: "description", required: true)
                                    file_slot(field: "government_id", title: "Government ID", hint: "An ID with your photo.", icon_name: "badge", required: true)
                                    file_slot(field: "authority", title: "Proof you can act for it", hint: "Secretary's certificate, board resolution or SPA naming you.", icon_name: "gavel")
                                    file_slot(field: "supporting", title: "Other papers", hint: "SEC registration, DTI papers or anything else that helps.", icon_name: "attach_file", multiple: true)
                                }
                            </div>
                            if personal {
                                <p class="fine">icon(name: "face") <span>(SELFIE_NOTE) " " <a href=(POLICY_URL)>"How we keep and delete it"</a></span></p>
                            }
                        </div>
                        <div class="send-bar">
                            <span class="send-what">
                                tin_text(tin: claim.tin().to_string())
                                <span class="send-sub">"It goes to the review queue."</span>
                            </span>
                            <span class="send-buttons">
                                <button class="btn btn-send" type="submit">"Send for review" icon(name: "send")</button>
                            </span>
                        </div>
                        <p class="fine">icon(name: "lock") "Files are encrypted and deleted after review."</p>
                    </form>
                </div>
            </main>
        })
    }

    /// A claim staff sent back: what they asked for, the files on it, and
    /// a form to replace files or correct the name and send it again.
    #[page("/tins/claims/{claim_id}/fix")]
    pub async fn fix_page(cx: &Cx) -> Result<impl View> {
        let account = signed_in(cx).await?;
        let claim_id = path_id(cx, 1)?;
        let db = &state(cx).db;
        let claim = match claims::find(db, claim_id).await? {
            Some(claim) if claim.account_id == account.id => claim,
            _ => return Err(topcoat::router::error::not_found().into()),
        };
        if claim.status != "needs_fix" {
            return Err(redirect(link("/tins", Some(Notice::NotSentBack), &[])).into());
        }
        let documents: Vec<DocumentRow> = claims::documents(db, claim_id)
            .await?
            .into_iter()
            .filter(|document| document.purged_at.is_none())
            .collect();
        let reasons: Vec<&str> =
            claim.fix_reasons.iter().filter_map(|code| claims::fix_reason(code)).map(|(_, message)| message).collect();
        let personal = claim.kind == "personal";
        // A paper the kind needs is required here only when none is on file:
        // a kept one still counts, as the resend's own rule says.
        let missing = |kind: &str| !documents.iter().any(|document| document.kind == kind);
        let (need_tin_id, need_selfie) = (missing("tin_id"), missing("selfie"));
        let (need_2303, need_government_id) = (missing("form_2303"), missing("government_id"));
        let person = person::of_claim(db, &state(cx).config.document_key, claim_id).await.map_err(fail)?;
        // Asked for by the reviewer, or already given: a part of it is no fix.
        let need_person = person.is_some() || claim.fix_reasons.iter().any(|code| code == "person_details_missing");
        let takes_person = claims::takes_person(state(cx).config.claim_person, person.is_some(), &claim.fix_reasons);
        let action = format!("/tins/claims/{claim_id}/resend");
        Ok(view! {
            <main class="home page">
                <div class="page-in narrow">
                    <a class="back" href="/tins">icon(name: "arrow_back") "My TINs"</a>
                    page_notice(notice: notice(cx))
                    <div class="step-head">
                        kind_pill(kind: claim.kind.clone())
                        <h1>"Fix and send again"</h1>
                        <p class="page-lead">tin_text(tin: claim.tin().to_string()) " · " (claim.registered_name.clone())</p>
                    </div>
                    <div class="tin-note fix">
                        <p><strong>"From our reviewer:"</strong></p>
                        <ul>
                            for reason in reasons {
                                <li>(reason)</li>
                            }
                        </ul>
                        if let Some(note) = claim.fix_note.clone() {
                            <p>(note)</p>
                        }
                    </div>
                    <form class="addtin fix-form" method="post" action=(action) enctype="multipart/form-data">
                        <div class="panel details-card">
                            <h2 class="step-title">"Names"</h2>
                            <div class="field">
                                <label for="registered_name">"Registered name"</label>
                                <input id="registered_name" type="text" name="registered_name" maxlength="200" value=(claim.registered_name.clone()) required=(true)>
                            </div>
                            if personal {
                                if takes_person {
                                    person_boxes(person: person.clone(), required: need_person)
                                }
                            } else {
                                <div class="field">
                                    <label for="trade_name">"Trade name " <span class="optional">"(optional)"</span></label>
                                    <input id="trade_name" type="text" name="trade_name" maxlength="200" value=(claim.trade_name.clone().unwrap_or_default())>
                                </div>
                            }
                        </div>
                        <div class="panel details-card">
                            <h2 class="step-title">"Files"</h2>
                            <ul class="file-list">
                                for document in documents {
                                    <li>icon(name: DocumentKind::icon(&document.kind)) <b>(DocumentKind::label(&document.kind))</b> <span>(document.filename.clone())</span></li>
                                }
                            </ul>
                            <p class="field-help">"A new file replaces the one of the same kind. Other papers are added."</p>
                            <div class="slots">
                                if personal {
                                    file_slot(field: "tin_id", title: "New TIN ID", hint: "The card, or the digital TIN ID file from ORUS.", icon_name: "badge", required: need_tin_id)
                                    file_slot(field: "selfie", title: "New selfie", hint: "Face the camera in good light.", icon_name: "face", selfie: true, required: need_selfie)
                                    file_slot(field: "national_id", title: "New National ID photo", hint: "With its QR code readable.", icon_name: "id_card")
                                } else {
                                    file_slot(field: "form_2303", title: "New Form 2303", hint: "PDF or photo, up to 10 MB.", icon_name: "description", required: need_2303)
                                    file_slot(field: "government_id", title: "New government ID", hint: "An ID with your photo.", icon_name: "badge", required: need_government_id)
                                    file_slot(field: "authority", title: "Proof you can act for it", hint: "Secretary's certificate, board resolution or SPA naming you.", icon_name: "gavel")
                                }
                                file_slot(field: "supporting", title: "Other papers", hint: "Added to the claim.", icon_name: "attach_file", multiple: true)
                            </div>
                            if personal {
                                <p class="fine">icon(name: "face") <span>(SELFIE_NOTE) " " <a href=(POLICY_URL)>"How we keep and delete it"</a></span></p>
                            }
                        </div>
                        <div class="send-bar">
                            <span class="send-what">
                                tin_text(tin: claim.tin().to_string())
                                <span class="send-sub">"It goes back to the same reviewer queue."</span>
                            </span>
                            <span class="send-buttons">
                                <button class="btn btn-send" type="submit">"Send again" icon(name: "send")</button>
                            </span>
                        </div>
                        <p class="fine">icon(name: "lock") "Files are encrypted and deleted after review."</p>
                    </form>
                </div>
            </main>
        })
    }
}

/// What a form at any level opens besides, on an ask and on a share by form.
const FORMS_ARE_VIEWED: &str =
    "They can also see your returns of these forms that you keep online, drafts too, and what was filed.";

/// In a form that allows something: the rules that the page named beside it.
#[component]
async fn rules_shown(rules: bool) -> Result<impl View> {
    Ok(view! {
        if rules {
            <input type="hidden" name="rules" value=(crate::account::rules::VERSION.to_string()) />
        }
    })
}

/// Beside the buttons that allow something: pressing one is the yes that
/// `rules::accept` keeps.
#[component]
async fn rules_line() -> Result<impl View> {
    Ok(view! {
        <p class="fine">
            "When you allow something here, you agree to the "
            <a href=(crate::account::rules::URL)>"rules for sharing"</a>
            "."
        </p>
    })
}

/// A firm that files for a TIN of this account, and the owner's answers: all of
/// it, chosen forms, no more, or that the firm is not theirs.
#[component]
async fn firm_row(
    claim_id: Uuid,
    tin: Tin,
    question: Question,
    forms: Vec<(String, bool)>,
    choosing: bool,
    rules: bool,
) -> Result<impl View> {
    let answer = format!("/tins/claims/{claim_id}/firms/{}/answer", question.id);
    let filed: Vec<String> = question.filed.iter().map(|filed| format!("{} ({})", filed.form, filed.count)).collect();
    let filed = if filed.is_empty() { "nothing yet".to_owned() } else { filed.join(", ") };
    let due = match question.state.as_str() {
        "owner_asked" => {
            format!("It can send for you until {}. After that it waits for your answer.", date(question.answer_due_at))
        }
        "answer_late" => "It can send nothing for you until you answer.".to_owned(),
        _ => "It can send nothing for you now.".to_owned(),
    };
    let name = question.registered_name.clone().unwrap_or_else(|| question.email.clone());
    Ok(view! {
        <li class="device-row share-row">
            <span class="device-icon">icon(name: "group")</span>
            <span class="device-text">
                <strong>(name.clone())</strong>
                if question.registered_name.is_some() {
                    <span>(question.email.clone())</span>
                }
                <span>(format!("for {} since {}", tin.masked(), short_date(question.since)))</span>
                <span>(format!("Filed: {filed}"))</span>
                <span>(due)</span>
            </span>
            <span class="share-actions">
                if choosing {
                    <form method="post" action=(answer.clone())>
                        <input type="hidden" name="answer" value="manage" />
                        rules_shown(rules: rules)
                        <button class="btn btn-solid device-remove" type="submit">"Let it do everything"</button>
                    </form>
                }
                <form method="post" action=(answer.clone())>
                    <input type="hidden" name="answer" value="end" />
                    <button class="btn btn-ghost device-remove" type="submit">"It does nothing more"</button>
                </form>
                <form
                    method="post"
                    action=(answer.clone())
                    data-confirm=(format!("You never hired {name}?"))
                    data-confirm-detail="It can send nothing for you, and Buwiz stops its sending for all its clients until a person looked at it."
                    data-confirm-label="I never hired it"
                    data-confirm-tone="danger"
                >
                    <input type="hidden" name="answer" value="not_hired" />
                    <button class="btn btn-quiet device-remove" type="submit">"I never hired it"</button>
                </form>
            </span>
            if choosing {
                <details class="firm-forms">
                    <summary>"Choose form by form"</summary>
                    <form method="post" action=(answer)>
                        <input type="hidden" name="answer" value="forms" />
                        rules_shown(rules: rules)
                        #[key(form.clone())]
                        for (form, filed) in forms {
                            <label>
                                (form.clone())
                                <select name=(format!("form_{form}"))>
                                    <option value="">"Nothing"</option>
                                    <option value="view">"View"</option>
                                    <option value="prepare">"Prepare"</option>
                                    <option value="file" selected=(filed)>"File"</option>
                                </select>
                            </label>
                        }
                        <label><input type="checkbox" name="profile" value="on" /> "Your tax profile too"</label>
                        <p class="fine">(FORMS_ARE_VIEWED)</p>
                        <button class="btn btn-ghost btn-small" type="submit">"Save this choice"</button>
                    </form>
                </details>
            }
        </li>
    })
}

/// The name another account gave itself, which nobody checked.
fn calls_itself(name: &str) -> String {
    format!("Calls itself \"{name}\". Buwiz has not checked this name.")
}

/// One ask to file on My TINs: the asker's email, the TIN, when it was
/// asked, and the three answers (docs/relay-protocol.md section 10).
#[component]
async fn share_request_row(request: sharing::WebRequest, rules: bool) -> Result<impl View> {
    let tin = crate::account::tin::Tin::parse_any(&request.tin_root, &request.branch_code)
        .expect("stored TINs have the shape of one");
    let answer = format!("/tins/claims/{}/requests/{}/answer", request.owner_claim_id, request.id);
    let allowing = answer.clone();
    // An ask by form: one word allows what it names, or the same to view.
    let asked = Access::stored(request.asked.as_ref())?;
    let (allow, view) = match &asked {
        None => (Some("Allow filing"), "Allow view"),
        Some(Access::Managed) => (None, "Allow view of the whole TIN"),
        Some(_) => (Some("Allow what is asked"), "Allow the same to view only"),
    };
    let names_forms = match &asked {
        Some(Access::Forms { forms, .. }) => !forms.is_empty(),
        Some(Access::Managed) => true,
        _ => false,
    };
    let asks = if asked.is_some() { "asks for access to " } else { "asks to file for " };
    let what = asked.as_ref().map(|asked| format!("for {}", asked.words()));
    Ok(view! {
        <li class="device-row share-row">
            <span class="device-icon">icon(name: "person_add")</span>
            <span class="device-text">
                <strong>(request.requester_email.clone())</strong>
                if let Some(name) = request.requester_name.clone() {
                    <span>(calls_itself(&name))</span>
                }
                <span>(asks) (tin.masked()) " · " (request.registered_name.clone())</span>
                if let Some(what) = what {
                    <span>(what)</span>
                }
                if names_forms {
                    <span>(FORMS_ARE_VIEWED)</span>
                }
                <span>(format!("asked {}", short_date(request.asked_at)))</span>
            </span>
            <span class="share-actions">
                if let Some(allow) = allow {
                    <form method="post" action=(allowing)>
                        <input type="hidden" name="answer" value="file" />
                        rules_shown(rules: rules)
                        <button class="btn btn-solid device-remove" type="submit">(allow)</button>
                    </form>
                }
                <form method="post" action=(answer.clone())>
                    <input type="hidden" name="answer" value="view" />
                    rules_shown(rules: rules)
                    <button class="btn btn-ghost device-remove" type="submit">(view)</button>
                </form>
                <form method="post" action=(answer)>
                    <input type="hidden" name="answer" value="decline" />
                    <button class="btn btn-ghost device-remove" type="submit">"Decline"</button>
                </form>
            </span>
        </li>
    })
}

/// One suggestion for a tax profile, with the owner's two answers.
#[component]
async fn suggested_row(line: profile_news::Line) -> Result<impl View> {
    let answer = format!("/tins/claims/{}/suggestions/{}/answer", line.claim_id, line.id);
    let declining = answer.clone();
    Ok(view! {
        <li class="device-row share-row">
            <span class="device-icon">icon(name: "person_add")</span>
            <span class="device-text">
                <strong>(line.what.clone())</strong>
                if let Some(hint) = line.hint.clone() {
                    <span>(hint)</span>
                }
                if let Some(note) = line.note.clone() {
                    <span>(format!("Their note: \"{note}\""))</span>
                }
                news_by(line: line.clone())
            </span>
            <span class="share-actions">
                if line.approves {
                    <form method="post" action=(answer)>
                        <input type="hidden" name="answer" value="approve" />
                        <button class="btn btn-solid device-remove" type="submit">"Approve"</button>
                    </form>
                }
                <form method="post" action=(declining)>
                    <input type="hidden" name="answer" value="decline" />
                    <button class="btn btn-ghost device-remove" type="submit">"Decline"</button>
                </form>
            </span>
        </li>
    })
}

/// One change by an account that manages the TIN.
#[component]
async fn changed_row(line: profile_news::Line) -> Result<impl View> {
    Ok(view! {
        <li class="device-row share-row">
            <span class="device-icon">icon(name: "group")</span>
            <span class="device-text">
                <strong>(line.what.clone())</strong>
                news_by(line: line)
            </span>
        </li>
    })
}

/// Who suggested or changed it, and in which TIN.
#[component]
async fn news_by(line: profile_news::Line) -> Result<impl View> {
    let by = line.by.unwrap_or_else(|| "An account that is gone".to_owned());
    Ok(view! {
        <span>(by) " · " (line.tin)</span>
        if let Some(name) = line.by_name {
            <span>(calls_itself(&name))</span>
        }
    })
}

/// One access in the People section: who, what they may do, since when,
/// with the role change and the revoke, and whether they read the TIN's
/// letters: a switch, there while the owner has Mail.
#[component]
async fn share_grant_row(access: Option<Access>, grant: sharing::WebGrant, mail_on: bool) -> Result<impl View> {
    let tin = crate::account::tin::Tin::parse_any(&grant.tin_root, &grant.branch_code)
        .expect("stored TINs have the shape of one");
    let role = format!("/tins/claims/{}/grants/{}/role", grant.owner_claim_id, grant.id);
    let revoke = format!("/tins/claims/{}/grants/{}/revoke", grant.owner_claim_id, grant.id);
    let other = if grant.role == "file" { "view" } else { "file" };
    let other_label = if grant.role == "file" { "Change to view only" } else { "Change to filing" };
    let role_label = match (access, grant.role.as_str()) {
        (Some(access), _) if !access.is_legacy() => access.words(),
        (_, "file") => "view and file".to_owned(),
        _ => "view only".to_owned(),
    };
    // One word cannot change what a share by form allows.
    let one_word = grant.access == "legacy";
    let mail = format!("/tins/claims/{}/grants/{}/mail", grant.owner_claim_id, grant.id);
    let mail_line_id = format!("mail-line-{}", grant.id);
    let (checked, read, mail_line) = if grant.can_read_mail {
        ("true", "off", "This person can read the BIR's letters for this TIN, the older ones too.")
    } else {
        (
            "false",
            "on",
            "Off until you switch it on. Then this person can read the BIR's letters for this TIN, the older ones too.",
        )
    };
    Ok(view! {
        <li class="device-row share-row">
            <span class="device-icon">icon(name: "group")</span>
            <span class="device-text">
                <strong>(grant.grantee_email.clone())</strong>
                if let Some(name) = grant.grantee_name.clone() {
                    <span>(calls_itself(&name))</span>
                }
                <span>(role_label) " · " (tin.masked()) " · " (grant.registered_name.clone())</span>
                <span>(format!("since {}", short_date(grant.created_at)))</span>
                if !one_word {
                    <span>(FORMS_ARE_VIEWED)</span>
                }
            </span>
            <span class="share-actions">
                if one_word {
                    <form method="post" action=(role)>
                        <input type="hidden" name="role" value=(other) />
                        <button class="btn btn-ghost device-remove" type="submit">(other_label)</button>
                    </form>
                }
                <form method="post" action=(revoke)>
                    <button class="btn btn-ghost device-remove" type="submit">"Revoke"</button>
                </form>
            </span>
            if mail_on && !tin.is_test() {
                <form class="mail-switch" method="post" action=(mail)>
                    <input type="hidden" name="read" value=(read) />
                    <button type="submit" role="switch" aria-checked=(checked) aria-describedby=(mail_line_id.clone())>
                        <span class="mail-switch-track" aria-hidden="true"></span>
                        "Can read mail"
                    </button>
                    <p id=(mail_line_id)>(mail_line)</p>
                </form>
            }
        </li>
    })
}
