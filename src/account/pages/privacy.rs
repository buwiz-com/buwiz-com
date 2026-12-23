//! The privacy policy of the Buwiz Forms app (`/privacy` on the filing site),
//! the address the app stores list. The text is the app's own
//! `PRIVACY_POLICY.md` (hexuria/buwiz-forms) of December 14, 2026, with a version
//! line that covers 1.0.0 and later, kept beside this file as
//! `privacy_policy.md`; a test checks that the page says exactly what that
//! copy says, so a new version of the policy is a new copy and then this
//! page to match. Styles are in `src/sites/home.css`.

use http::header;

use super::home::footer;
use super::*;
use crate::sites::canonical::Site;

pub(super) const TITLE: &str = "Privacy Policy for Buwiz Forms · Buwiz";
pub(super) const DESCRIPTION: &str =
    "What the Buwiz Forms app for macOS, Windows, Linux, iPhone, iPad and Android stores, what it sends, and to whom.";

#[page("/privacy")]
pub async fn privacy_page(cx: &Cx) -> Result<impl View> {
    let host = headers(cx).get(header::HOST).and_then(|value| value.to_str().ok()).unwrap_or_default();
    // The filing site's only: buwiz.com is the Bot site's, and the account
    // and API hosts have no public pages.
    if Site::for_host(host) != Site::Forms {
        return Err(topcoat::router::error::not_found().into());
    }
    Ok(view! {
        <main class="home landing">
            <section class="section policy-page">
                <article class="policy">
                    <h1>"Privacy Policy for Buwiz Forms"</h1>
                    <p class="policy-updated"><strong>"Last updated:"</strong>" December 22, 2026"</p>
                    <p>"This policy covers Buwiz Forms for macOS, Windows, Linux, iPhone, iPad and Android, version 1.0.0 and later, published by Goldcoders Corp. It says what the app stores, what it sends, and to whom."</p>
                    <p>"Four things it describes are in the app from version 1.0.2, and not in versions 1.0.0 and 1.0.1: syncing profile details with your account, sharing a TIN, BIR confirmations at a TIN's Buwiz address, and sending papers to verify a TIN."</p>

                    <h2>"In short"</h2>
                    <ul>
                        <li>"Your taxpayer profiles and returns are stored on your own device. The registration details of a profile can also sync to your Buwiz account so they come back on your other devices; the synced details object is encrypted on our server."</li>
                        <li>"You need a Buwiz account to use the app. Goldcoders holds the account's email address, the TINs registered with it, the documents sent to verify a TIN, such as a TIN ID and a selfie (for a limited time; see section 1), sharing and permission records, BIR confirmations received at a TIN's Buwiz address when the account service turns that feature on, and a record of each return sent."</li>
                        <li>"When you send a return, it travels through Buwiz's sending service on its way to the Bureau of Internal Revenue (BIR). That service opens the return in memory to check it and to encrypt it the way the BIR requires. It does not keep the return's contents after the send."</li>
                        <li>"A return is sent only when you press Queue."</li>
                        <li>"The app has no analytics, no advertising, no crash reporting and no usage tracking."</li>
                    </ul>

                    <h2>"1. Your Buwiz account"</h2>
                    <p>
                        "The app asks you to sign in to a Buwiz account before it can be used. You enter the account's email address in the app; the account server sends a six-digit code to that address, and you enter the code in the app. Account management pages such as My TINs open on "
                        <code>"account.buwiz.com"</code>
                        " in your browser. The app never sees a password; there is none."
                    </p>
                    <p><strong>"What Goldcoders holds about the account"</strong></p>
                    <ul>
                        <li>"The email address and an account id, and any staff action on the account (a ban, for example), with the staff member who took it."</li>
                        <li>"A record of each sign-in code you asked for: the email address, the times, the number of attempts, and the code only in scrambled form. These records are deleted after 30 days."</li>
                        <li>"Each device you have signed in on: the name the app gives it (such as \"Buwiz Forms on macos\", or a similar name from an earlier version), its operating system, an install id, a public key the app created on that device, and when it was registered and last used. A device you remove is marked as removed; its record stays."</li>
                        <li>"The install id tells one installation of the app from another. The app sends it from the first sign-in request on. Our server uses it to keep one record per device, to mail you when a new device signs in, and to hold back repeated requests for a code. A sign-in request is deleted after 30 days; the record of a device keeps the id for as long as that record stays. On Android it is a scrambled form (a salted hash) of the Android device id; on a computer, of the system's id and your user name there; on iPhone and iPad it is a random id that can stay when the app is deleted. The ids it is made from never leave the device."</li>
                        <li>"The sign-in sessions and tokens needed to keep you signed in."</li>
                    </ul>
                    <p>"We do not store your IP address. To measure whether the BIR's servers are reachable, we keep for 90 days a scrambled code of the network a request came from and one of the account (not the address or the account itself, and both made with a key that changes daily and is never stored), together with the app's name and version. They cannot be traced back to your account once the day's key is gone."</p>
                    <p>
                        <strong>"The TINs on your account."</strong>
                        " A return can be sent only for a TIN that is registered and approved on your account, or for a TIN another account has shared with yours for filing. For each TIN we hold: the TIN and branch code, the registered name and trade name, whether it is personal or business, its status, who decided it and when, any note or reason our staff recorded (for a correction, a pause or a removal), and the result of our automatic check (scores, not the text that was read). A TIN that was once approved keeps its record after you remove it, because the records of returns sent for it refer to it."
                    </p>
                    <p>
                        <strong>"The documents you send to verify a TIN."</strong>
                        " For a personal TIN we ask for your TIN ID and a selfie, a photo of your face; for a business TIN, form 2303 and a government ID. You can add others, such as a National ID or proof that you can act for a business. You send them on "
                        <code>"account.buwiz.com"</code>
                        ", from a computer or a phone, or from the app in versions that offer it. The app keeps them in memory only until they are sent; it does not save them on your device."
                    </p>
                    <ul>
                        <li>
                            <strong>"The selfie"</strong>
                            " is only for our staff to see, by eye, that the TIN ID belongs to the person sending it. No computer reads it or compares it with anything: we do not use face recognition or face matching, and we keep no face data."
                        </li>
                        <li>
                            <strong>"Documents are encrypted on our server before they are stored."</strong>
                            " Our staff open them only to review the request."
                        </li>
                        <li>
                            <strong>"Our server reads the text on a TIN ID or form 2303"</strong>
                            " (the TIN, names, birth date, RDO) to check it against what you typed. This runs on our own server, and no outside service reads your documents. When the text matches, we may approve the TIN at once; our staff then check its documents within 30 days, or the TIN is paused."
                        </li>
                        <li>
                            <strong>"Documents are deleted"</strong>
                            " when our staff decide the request or you withdraw it, when you replace or remove one, and, for a TIN approved at once, when our staff confirm it. Their file name, type, size and a fingerprint stay as a record that they were provided, unless you delete the request first. Documents on a TIN that you never send for review are drafts: they do not reach the review queue, and they are deleted, record and file together, 30 days after they were uploaded. Text we read from a document to check it is deleted with the document."
                        </li>
                    </ul>
                    <p>
                        <strong>"Profile details synced to your account."</strong>
                        " A tax profile's registration details — taxpayer type, registered address, ZIP code, RDO code, phone, email, line of business and birth date — can travel with your account in a details object. The registered name travels with the TIN rows the account syncs, and the server also places it inside the row's details object as a read-only value the app does not write; where a row has a trade name, the server places it inside the details object the same way. When a profile on the account is created or its details change, the app writes those details to the account server; when the app starts, when its window returns, or when you refresh, it reads them back and applies them to the account's profiles on that device. This makes the same details appear on your other devices signed in to the account."
                    </p>
                    <p>"The synced details object is encrypted before it is stored in the account server's database (sealed with AES-256-GCM). The registered name also appears in the TIN review row described above. The ciphertext is tied to the account, TIN and branch, so it cannot be moved to another profile. The server refuses any detail outside the listed profile fields: PINs, recovery keys, authenticator secrets, device keys, mailbox passwords, Google tokens and other secrets are never sent in this sync. Signing out clears lent confirmation addresses and copy settings that came through the account from profiles on that device; it does not delete the profile details or returns already stored there."</p>
                    <p>
                        <strong>"Sharing a TIN."</strong>
                        " Sharing happens only when the owner invites another account or when one account asks to file and the owner approves. There is no public directory and no open user-to-user message."
                    </p>
                    <ul>
                        <li>
                            "A "
                            <strong>"view"</strong>
                            " share lets the other account see the TIN in its list and prepare or print returns for it, but not send them."
                        </li>
                        <li>
                            "A "
                            <strong>"file"</strong>
                            " share lets the other account prepare and send returns for it while the owner's TIN is approved and not paused."
                        </li>
                        <li>"The owner sees the asking account's email address, the TIN and registered name, and can decline, allow viewing or allow filing. The person asking does not learn the owner's account email address through Ask to file."</li>
                        <li>
                            "For an invitation, the invitee sees the inviter's email address, the TIN in masked form, the registered name, and the role offered. An invite address is normalized and stored only in scrambled (HMAC) form; the owner's list shows a hint such as "
                            <code>"r***@example.com"</code>
                            ", not the address itself."
                        </li>
                        <li>"While a share is live, the receiving account can see the shared TIN and registered name and prepare returns for it under the role the owner allowed."</li>
                        <li>"Each account's sign-in, devices, verification papers, locks and returns remain separate. A share never hands over the owner's passwordless sign-in, device keys, verification documents or local database."</li>
                    </ul>
                    <p>"Sharing can be ended by the owner or the receiving account. The audit record that a share or ask existed can remain in staff records, without the invitee's clear email address, after it ends."</p>
                    <p>
                        <strong>"What the app keeps on your device:"</strong>
                        " the saved sign-in (tokens, your email address and account id), in the operating system's credential store and in a file beside the app's database; and the device's key and id, in the credential store, or in files beside the database where the system has none."
                    </p>
                    <p>
                        <strong>"When the app contacts our server ("<code>"api.buwiz.com"</code>"):"</strong>
                        " when you sign in or out or reset a forgotten lock PIN, each time the app starts (to renew the sign-in), while it is open and unlocked, to check that you are still signed in (every five minutes, every minute while a return is queued, and when its window comes back), when it syncs account TINs, profile details and the account's confirmations, when you add papers to verify a TIN or remove one, send a TIN for review or delete its row, start a phone hand-off or check how a review stands, when you ask to file a TIN, answer an ask, invite or share, or look at the account's shares, when you open a confirmation to read its email, and when you send a return. A send also renews the sign-in if it has expired, registers the device the first time (its name, operating system, install id and public key), and downloads two public documents: our signed list of trusted keys and servers, and the sending service's public key. Preparing, checking and printing a return works without a connection to our server once you have signed in."
                    </p>
                    <p>
                        <strong>"Practice accounts."</strong>
                        " An administrator can mark an account as a practice account (the kind app-store reviewers use). Its profile details and TIN rows are stored in the same way so the app can be tried. Queue does not send for a practice account: our server refuses the permission request before any ticket is issued, the return is never sealed or handed to the sending service, and nothing from that account is ever sent to the BIR. Every verification write — adding papers, sending a TIN for review, or starting a phone hand-off — is refused for a practice account: Buwiz never reviews its papers. Sharing and the confirmation-copy feature are not performed for practice accounts."
                    </p>

                    <h2>"2. What is stored on your device"</h2>
                    <p>"The app keeps its data in one folder:"</p>
                    <div class="policy-table">
                        <table>
                            <thead>
                                <tr><th>"System"</th><th>"Folder"</th></tr>
                            </thead>
                            <tbody>
                                <tr>
                                    <td>"macOS"</td>
                                    <td><code>"~/Library/Application Support/dev.goldcoders.bir/"</code>" (inside the app's container for the Mac App Store version)"</td>
                                </tr>
                                <tr>
                                    <td>"Windows"</td>
                                    <td><code>"%LOCALAPPDATA%\\dev.goldcoders.bir\\"</code></td>
                                </tr>
                                <tr>
                                    <td>"Linux"</td>
                                    <td><code>"$XDG_DATA_HOME/dev.goldcoders.bir"</code>", or "<code>"~/.local/share/dev.goldcoders.bir"</code></td>
                                </tr>
                                <tr>
                                    <td>"iPhone, iPad and Android"</td>
                                    <td>"The app's own storage on the device"</td>
                                </tr>
                            </tbody>
                        </table>
                    </div>
                    <p>"It holds:"</p>
                    <ul>
                        <li>
                            <strong>"Taxpayer profiles:"</strong>
                            " name, TIN, RDO code, line of business, registered address, phone, email, taxpayer type and the other registration details you enter."
                        </li>
                        <li>
                            <strong>"Returns:"</strong>
                            " drafts, sent copies, amendments, the signed receipt for each send made through Buwiz, and BIR confirmation emails the app has downloaded."
                        </li>
                        <li>
                            <strong>"The saved sign-in,"</strong>
                            " and the device's key where the system has no credential store."
                        </li>
                        <li>
                            <strong>"Settings and locks:"</strong>
                            " if you set a PIN, a recovery key or an authenticator, the app stores what it needs to check them (a hash for the PIN and the recovery key). If you unlock the app with Touch ID, Face ID or Windows Hello, your device checks your face or fingerprint and tells the app only whether that worked. The app never receives your face or fingerprint. On Apple devices it also keeps, on the device, a code from the system that changes when a face or fingerprint is added or removed there, so that it can ask for your PIN again; the code shows neither."
                        </li>
                        <li>
                            <strong>"Inbox access, if you turn on receipt tracking:"</strong>
                            " the mailbox address and either an app password or the Google sign-in tokens kept by an inbox connected in version 0.2."
                        </li>
                        <li>
                            <strong>"Logs:"</strong>
                            " daily files kept for 7 days unless you change that. Passwords and tokens are removed from logs. A TIN keeps only its last three root digits, plus a written branch code."
                        </li>
                    </ul>
                    <p>
                        <strong>"The database is a standard SQLite file and the app does not encrypt it."</strong>
                        " Anyone who can read your user account's files can read it, including a saved inbox password or Google token. Protect it the way you protect other private files: a password on your user account and disk encryption (FileVault, BitLocker or LUKS). On iPhone, iPad and Android the database is left out of device backups; on a computer, your own backups include it."
                    </p>
                    <p>"To remove everything the app has stored on a device, sign out first (that clears the sign-in and the device's key from the credential store), then delete the folder above."</p>
                    <p>"On an iPhone, iPad or Android device there is no folder to delete: deleting the app removes what it stored, except the install id on an iPhone or iPad (section 1). Deleting the app does not remove the device from your Buwiz account: sign out first, or remove the device on the account site."</p>

                    <h2>"3. Sending a return to the BIR"</h2>
                    <p>"Nothing is sent until you press Queue on a return. The app first downloads our signed list of trusted keys and servers, and seals nothing unless the sending service's key is on a list signed by the key built into the app. Then:"</p>
                    <ol>
                        <li>
                            <strong>"The app asks our server for permission to send."</strong>
                            " That request carries your sign-in, the device's id and a signature made with the device's key, the app's name and version and the operating system's name, the TIN, the form, the period, the email address the BIR should confirm to, a fingerprint (a hash) of the return, and a request id. Our server checks that the TIN can send on your account — your own approved TIN, or one shared with filing permission — and that you are within the send limits. It refuses a practice account before any ticket is issued, so that refusal leaves no ticket or send record; the attempt is covered by the id-only server logs described below. Otherwise the server answers with a signed ticket."
                        </li>
                        <li>
                            <strong>"The app seals the return on your device"</strong>
                            " for Buwiz's sending service, and hands it to our server. Our server stores it sealed and cannot open it; only the sending service holds the key that opens it."
                        </li>
                        <li>
                            <strong>"The sending service opens the return in memory,"</strong>
                            " checks that it matches the ticket (the same TIN, form and period), and encrypts it in the format the BIR requires. It writes the return to no disk, no database and no log, and its memory is never swapped to disk."
                        </li>
                        <li>
                            <strong>"Everything that goes to the BIR travels through connections your device opens."</strong>
                            " The app connects only to the BIR servers named on our signed list and passes the bytes along without reading them, so the BIR sees your own network address, not ours. First the sending service asks the BIR's server where to upload; that request contains the first nine digits of the TIN and the form number, and uses HTTPS, falling back to plain HTTP if the BIR's server does not answer over HTTPS (those digits then cross your own network unencrypted). The upload itself is encrypted between our sending service and the BIR. The file's name contains the TIN and the confirmation email address, as the BIR requires. The BIR then emails its confirmation to that address."
                        </li>
                        <li>
                            <strong>"Our server gives the app a signed receipt."</strong>
                            " The app checks its signature against the keys on our signed list before it marks the return as sent, and keeps the receipt with the return."
                        </li>
                    </ol>
                    <p><strong>"What we keep about each send, and for how long"</strong></p>
                    <ul>
                        <li>"A record of the send: the account, the device, the TIN, the form, the period, the file name (it contains the TIN and the confirmation email address), fingerprints of the return and of the file sent to the BIR, the times, the outcome, an error message if it failed, the ticket from step 1, and a copy of the signed receipt. We keep these records for as long as the account exists, and delete them when the account is deleted."</li>
                        <li>"When a send is held because the BIR's servers were offline or busy, a record of that (the account, the TIN, the form and the period) is kept for 90 days, so that an outage on a deadline day can be shown. A signed proof of an outage names the TIN only in masked form."</li>
                        <li>"The sealed return itself is deleted from our database as soon as the send ends, whether it succeeded or failed. A return that was handed over but never sent is deleted within about 70 minutes."</li>
                        <li>"Our database provider keeps a history of changes for 6 hours, so the database can be restored after a fault. A record or a sealed return that was deleted can still exist in that history for up to 6 hours, and is then gone. (Read from the provider's settings on 2026-11-25.)"</li>
                        <li>"Our server's logs record ids, not TINs or email addresses, and are kept for 30 days. They record which page or address was asked for, never what was typed after it."</li>
                    </ul>
                    <p>
                        <strong>"What does not go through us."</strong>
                        " The app's own dry run (a simulation you can switch on; development builds use it by default) sends nothing to the BIR and nothing about a return to us."
                    </p>

                    <h2>"4. BIR confirmations at the TIN's Buwiz address"</h2>
                    <p>"This section applies only when the account service turns the Buwiz confirmation address, account feed or copy feature on for the account. Those parts are server-controlled; where the service has not turned them on, the TIN has no Buwiz confirmation address, feed or copy."</p>
                    <p>
                        "For a verified TIN, the account server can give that TIN an address of the form "
                        <code>"123456789@buwiz.com"</code>
                        " — the first nine digits of the TIN at Buwiz's mail domain. When a return carries that address, the BIR's confirmation email is delivered there."
                    </p>
                    <ul>
                        <li>"The confirmation mail service, which we run on Cloudflare, receives the message and hands it to the account server. Only a confirmation that passes the sender, signature, size, file-name and approved-TIN checks is accepted into the account's confirmations."</li>
                        <li>"When the account server accepts a message, or finally refuses it, the mail service deletes its copy. If the account server cannot answer yet, the mail service retries with growing gaps for at most 30 days and then deletes its copy. After a successful hand-off the mail service keeps no copy."</li>
                        <li>"The account server stores the accepted confirmation email encrypted (sealed) and shows it in the account feed. The feed matches it to a return when the confirmation names the return's ticket. For a return sent through a share it can say that someone the TIN is shared with sent it; otherwise it shows that no return could be matched. The app reads only the feed item first; it downloads the email itself when you open it, and then keeps that copy on your device."</li>
                        <li>"A TIN row's confirmations are kept for at most 400 days and end with that row. They are deleted when the account is deleted."</li>
                        <li>"For a return filed through a share, the confirmation belongs to the TIN owner's account feed. The account that pressed Queue does not receive the owner's confirmation mail."</li>
                    </ul>
                    <p>
                        <strong>"The optional copy to your own email."</strong>
                        " On the website's My TINs page, the owner can turn on a copy for a TIN's Buwiz confirmations. The copy address is confirmed with a code sent to it. A confirmed address is sealed before it is stored, and it is shown only as a hint such as "
                        <code>"r***@example.com"</code>
                        ". A confirmed new or changed address takes effect 24 hours after confirmation; until then the address already in force, if any, still receives copies. Turning the copy off is immediate, though one send already under way may still arrive once. While an address is in force, each new BIR confirmation is sent once to it through the same email sender used for sign-in codes, with the BIR's message attached as an email message. Confirmations received while the copy is off or still waiting for its first address are not copied later. Confirming a new address mails a notice naming only its hint to the account's own email address and to the copy address already in force, if any."
                    </p>
                    <p>"The address in clear and the scrambled code are kept in the same kind of code record used for sign-in, including after confirmation, until that record is deleted 30 days after it was made. The sender keeps its own delivery record for its own retention period. Practice accounts and test TINs carry no Buwiz confirmation address, and no copies are sent for them."</p>

                    <h2>"5. Receipt tracking for another mailbox (optional)"</h2>
                    <p>
                        "A Buwiz confirmation address is separate from receipt tracking. If you turn on receipt tracking for a taxpayer, the app reads that taxpayer's chosen mailbox for the BIR's confirmation emails, so a return can move to Confirmed on its own. Receipt tracking does not mark a return Paid; where a form supports that payment state, it is yours to set in the app after confirmation. You connect the mailbox with an "
                        <strong>"app password"</strong>
                        " you enter. The app has settings for Gmail and Workspace, Yahoo Mail, iCloud Mail, Fastmail and Zoho Mail; "
                        <strong>"Other"</strong>
                        " is another IMAP server you name. For Gmail, an app password comes from your Google account and needs 2-Step Verification. An app password lets the app sign in to your whole mailbox, as a mail program does. The app opens only the inbox and reads only messages from "
                        <code>"ebirforms-noreply@bir.gov.ph"</code>
                        ", and does not change them. Outlook.com, Hotmail, Live and Microsoft 365 mailboxes cannot be used: Microsoft accepts only its own sign-in for this kind of access, not a password or an app password."
                    </p>
                    <p>
                        "Version 0.2 also offered "
                        <strong>"Google sign-in"</strong>
                        ". Versions 1.0.0 and later do not offer a new Google connection: an inbox connected that way in version 0.2 and kept through the upgrade still has its Google tokens on the device until you switch it to an app password or disconnect it. If Google sign-in returns in a later version, this policy will describe what it may access before that version is released."
                    </p>
                    <p>"The mailbox is read from your device. Nothing from it is sent to Goldcoders. Disconnecting removes the saved password or tokens from your device; it does not change anything Google or your mail provider holds. Goldcoders does not operate that mailbox service, and Buwiz sends nothing to it. Your mail provider handles the mailbox and its app passwords under its own terms and privacy policy."</p>

                    <h2>"6. Who else handles this data"</h2>
                    <p>"We use these companies to run the service. Each receives only what its job needs."</p>
                    <div class="policy-table">
                        <table>
                            <thead>
                                <tr><th>"Company"</th><th>"What it does for us"</th><th>"What it receives"</th></tr>
                            </thead>
                            <tbody>
                                <tr>
                                    <td>"Cloudflare"</td>
                                    <td>"Carries all traffic to our servers and protects sign-in from abuse; stores the encrypted TIN documents; receives mail sent to "<code>"buwiz.com"</code>" addresses and runs our confirmation mail service"</td>
                                    <td>"Everything the app sends to our server passes through it, including the permission request in step 1 of section 3. The sealed return stays sealed, and the upload to the BIR stays encrypted. For the sign-in check it receives your network address. Where a TIN has a Buwiz address, each BIR confirmation sent there passes through it, with the TIN and the return's file name in it, and is held there until our server has taken or refused it, for at most 30 days."</td>
                                </tr>
                                <tr>
                                    <td>"Neon"</td>
                                    <td>"Our database (hosted in Singapore)"</td>
                                    <td>"Everything listed in sections 1, 3 and 4 as held by us, including encrypted profile details, verification-paper records, sharing records and encrypted confirmations"</td>
                                </tr>
                                <tr>
                                    <td>"Amazon Web Services"</td>
                                    <td>"The servers that run our service (Singapore)"</td>
                                    <td>"The same data while it is being processed, and server logs"</td>
                                </tr>
                                <tr>
                                    <td>"Resend"</td>
                                    <td>"Sends our account mails: the codes (sign-in, account deletion, PIN reset, confirmation copy), notices about your account (a new device, a repeated sign-in, a PIN reset, a changed copy address), and the optional confirmation copies"</td>
                                    <td>"The email address and what the mail says: the code, or for a notice the device, the time or the hint of the new address; for a copy, the confirmed copy address and the BIR confirmation attached as an email message. Resend keeps its own log of sent messages for its own retention period."</td>
                                </tr>
                            </tbody>
                        </table>
                    </div>
                    <p>"If you turn on receipt tracking, your device connects directly to your own mail provider; Goldcoders does not use that provider for the app's service, and Buwiz sends nothing to it."</p>
                    <p>"The BIR receives the return you send and its file name. We do not sell personal data, and we do not share it for advertising."</p>

                    <h2>"7. Update checks"</h2>
                    <p>"The Mac App Store, Microsoft Store, App Store (iPhone and iPad) and Google Play versions never check for updates themselves; the store delivers them. Versions downloaded from the app's website or its release page ask GitHub, where the releases are published, whether a newer version exists, shortly after starting and every few hours. Where the app can update itself, it also downloads the newer version from there by itself, unless you turn off \"Download updates automatically\" in Settings. These requests carry no information about you beyond what any web request does, such as your IP address."</p>

                    <h2>"8. What the app does not do"</h2>
                    <ul>
                        <li>"No analytics, advertising, behavioural tracking, crash reporting or remote logging."</li>
                        <li>"No access to your contacts, microphone or location. The camera and your photos are used only when you choose to photograph or pick a document to verify a TIN, in versions that offer it."</li>
                        <li>"No sale of personal data and no sharing for advertising. A tax profile is shared with another account only when its owner invites that account or approves its Ask to file request, as section 1 says."</li>
                    </ul>

                    <h2>"9. Deleting your account"</h2>
                    <p>
                        "Use Settings > Account > Delete account in the app, which opens "
                        <code>"account.buwiz.com/delete"</code>
                        ", or open that page yourself. You sign in, ask for a code by email, and type it; that code is separate from the one you sign in with. The page "
                        <code>"https://forms.buwiz.com/delete-account"</code>
                        " explains the steps and needs no sign-in."
                    </p>
                    <p>
                        <strong>"What is deleted:"</strong>
                        " the account and its email address; your devices, sign-ins and tokens (the app is signed out); the TINs on the account with their documents; synced profile details; sharing invitations, requests and grants involving the account; confirmation-copy settings and queued copies; BIR confirmations received at those TINs' Buwiz addresses; the records of the returns you sent, with their tickets and receipts; the records of sends held during a BIR outage; and the records of sign-in codes you asked for."
                    </p>
                    <p>
                        <strong>"What stays:"</strong>
                        " lines in our staff audit logs, which name a TIN only in masked form and the account only by its id; the scrambled records described in section 1, for their 90 days; server logs, which carry ids only, for their 30 days; and whatever our database provider's backups and our email provider's message log still hold for their own limited time."
                    </p>
                    <p>
                        <strong>"When deletion is refused:"</strong>
                        " an account with a staff role must ask an administrator; an account that is named in staff work on other accounts must write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        "; an account that has been banned must write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        " from its address, and we delete it for you; and while a return is being sent, try again a few minutes later."
                    </p>
                    <p>"Deleting the account does not delete what is stored on your device; sign out and delete the folder in section 2 for that. It does not withdraw returns the BIR has already received."</p>

                    <h2>"10. Children"</h2>
                    <p>"Buwiz Forms is a tool for filing tax returns and is not directed at children."</p>

                    <h2>"11. Changes"</h2>
                    <p>"When this policy changes, the date at the top changes with it. The history of this file is public in the app's repository."</p>

                    <h2>"12. Contact"</h2>
                    <p>
                        "Write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        ". The app's website is "
                        <a href="https://forms.buwiz.com">"https://forms.buwiz.com"</a>
                        "."
                    </p>
                </article>
            </section>
            footer()
        </main>
    })
}
