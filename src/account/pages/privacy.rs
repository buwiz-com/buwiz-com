//! The privacy policy of the Buwiz Forms app (`/privacy` on the filing site),
//! the address the app stores list. The text is the app's own
//! `PRIVACY_POLICY.md` (hexuria/buwiz-forms), kept beside this file as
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
                    <p class="policy-updated"><strong>"Last updated:"</strong>" December 27, 2026"</p>
                    <p>"This policy covers Buwiz Forms for macOS, Windows, Linux, iPhone, iPad and Android, version 1.0.0 and later, published by Goldcoders Corp. It says what the app stores, what it sends, and to whom."</p>
                    <p>"Three things it describes are in the app from version 1.0.2, and not in versions 1.0.0 and 1.0.1: syncing profile details with your account, sharing a TIN, and sending papers to verify a TIN. The Buwiz address of a TIN, and Mail, the page that shows the BIR's letters sent there (section 4), are in the app from version 1.0.3. The name in parts, the suffix and the gender (section 1) come with a version after 1.0.5. Keeping whole returns online (section 1) is in the app from version 1.0.5, and only for a person who turns it on; a return filed for a TIN that another account shares goes online when that TIN's owner turned it on and the person who files agreed to give it. Sharing by form, the name an account gives itself, suggestions for a tax profile, certificates of registration and the clients of a firm (section 1) come with a version after 1.0.5, and only for an account that we turned them on for."</p>

                    <h2>"In short"</h2>
                    <ul>
                        <li>"Your taxpayer profiles and returns are stored on your own device. If you turn on keeping returns online, your returns are also stored on our server, encrypted, so that your other devices have them. A return you file for a TIN that another account shares with you is also stored, whole, in that owner's account, if you agreed to that in the app and the owner keeps returns online. The registration details of a profile on your Buwiz account also sync to that account by themselves, so they come back on your other devices. Our server encrypts these details (such as the address, phone, email, birth date and gender) before it stores them; the TIN, the registered name and the trade name are in a list that is not encrypted in this way."</li>
                        <li>"You need a Buwiz account to use the app. Goldcoders holds the account's email address, your devices and sign-ins with an id for the app on each device, the TINs registered with it, the documents and personal details sent to verify a TIN, such as a TIN ID, a selfie and your birth date (until the request is decided or you remove them; see section 1), sharing and permission records, the BIR's confirmation letters that came to a TIN's Buwiz address, with a mark for each one you opened, a record of each return sent, and the returns kept online."</li>
                        <li>"When you send a return, it travels through Buwiz's sending service on its way to the Bureau of Internal Revenue (BIR). That service opens the return in memory to check it and to encrypt it the way the BIR requires. It does not keep the return's contents after the send."</li>
                        <li>"A return is sent to the BIR only when you press Queue."</li>
                        <li>"The app has no analytics, no advertising, no crash reporting and no usage tracking."</li>
                    </ul>

                    <h2>"1. Your Buwiz account"</h2>
                    <p>
                        "The app asks you to sign in to a Buwiz account before it can be used. You enter the account's email address in the app; the account server sends a six-digit code to that address, and you enter the code in the app. Account management pages such as My TINs open on "
                        <code>"account.buwiz.com"</code>
                        " in your browser. A Buwiz account has no password, so the app never sees one."
                    </p>
                    <p><strong>"What Goldcoders holds about the account"</strong></p>
                    <ul>
                        <li>"The email address and an account id; any staff action on the account (a ban, for example), with the staff member who took it; and a history of the changes to your TINs and their documents and of each completed PIN reset: what was done, when and by whom, for a personal TIN also that our staff checked it with the BIR and whether it matched, with a TIN in masked form and, for a PIN reset, the name and id of the device."</li>
                        <li>"A record of each code you asked for (to sign in, to reset a forgotten lock PIN, to delete the account or to confirm a copy address): the email address, the times, the number of attempts, and the code only in scrambled form; for a PIN reset also the device. These records are deleted after about 30 days."</li>
                        <li>"Each device the app has registered on your account, which it does the first time you send a return from it: the name the app gives it (such as \"Buwiz Forms on macos\", or a similar name from an earlier version), its operating system, an install id, a public key the app created on that device, and when it was registered and last used. A device you remove is marked as removed; its record stays until the account is deleted."</li>
                        <li>"The install id tells the app on one device from the app on another. The app sends it from the first sign-in request on. Our server uses it to keep one record per device, to mail you when a new sign-in replaces an earlier one on the same device or when a sign-in you approved in the browser comes from a new device, and to hold back repeated requests for a code. A sign-in request is deleted after about 30 days; the records of your devices and of your sign-ins keep the id for as long as those records stay. On Android it is a scrambled form (a salted hash) of the Android device id; on a computer, of the system's id and your user name there, so it is normally the same again when you delete the app and install it again; where Android or the computer gives no id, it is a random id. On iPhone and iPad it is always a random id, which can stay when the app is deleted. The ids it is made from never leave the device."</li>
                        <li>"Each sign-in on the website, in the app, or of an AI agent you allowed (section 6): its times, its tokens (only in scrambled form) and, for the app, the operating system and the install id. These records stay after you sign out, until the account is deleted."</li>
                    </ul>
                    <p>"We do not store your IP address. To measure whether the BIR's servers are reachable, we keep for 90 days, for each attempt to reach them, the time, the result, the app's name and version, and two scrambled codes: one of the network the request came from and one of the account (not the address or the account itself, and both made with a key that changes daily and is never stored). A BIR server proves who it is with a digital key. For each such key we have seen, we keep the 50 newest pairs of these codes after the 90 days, with no end date, to show how many people saw the same key. Once the day's key is gone, the codes themselves cannot be turned back into your account or your network."</p>
                    <p>
                        <strong>"The TINs on your account."</strong>
                        " A return can be sent only for a TIN that is registered and approved on your account, for a TIN another account has shared with yours for filing, or for a client of your firm (below). For each TIN we hold: the TIN and branch code, the registered name and trade name, whether it is personal or business, its status, who decided it and when, any note or reason our staff recorded (for a decision, a correction, a pause or a removal), and the result of our automatic check (its scores, or the reasons why it left the request to our staff). The details this check reads from a paper, such as the TIN, name and birth date, are kept only until that paper is deleted. A TIN that was once approved keeps its record after you remove it, until the account is deleted, because the records of returns sent for it refer to it."
                    </p>
                    <p>
                        <strong>"The personal details you send to verify a TIN."</strong>
                        " Where we turned this on, we also ask, for a personal TIN, for your first name, your middle name (or that you have none), your last name, suffix, gender and birth date. They are what the BIR's own TIN verification asks for. Our staff use them to check that the TIN is yours, and for that they may enter them, with the TIN, on the BIR's website. You type them on "
                        <code>"account.buwiz.com"</code>
                        " or in the app (from a version after 1.0.5). They are encrypted on our server before they are stored. They are deleted when our staff approve or reject the request, when you withdraw it or delete it, and, for a TIN approved automatically, when our staff confirm it. On a TIN that you never send for review, they are deleted 30 days after you typed them."
                    </p>
                    <p>
                        <strong>"The documents you send to verify a TIN."</strong>
                        " For a personal TIN we ask for your TIN ID and a selfie, a photo of your face; you can add a National ID. For a business TIN we ask for form 2303 and a government ID and, for a company, proof that you can act for it; the app asks for that proof for an estate or a trust too. On the website you can also add other papers. You send them on "
                        <code>"account.buwiz.com"</code>
                        ", from a computer or a phone, or from the app (from version 1.0.2). The app keeps them in memory until they are sent and does not save them with its data. While you take a photo on an Android device, the photo is in a temporary file of the app, which the app deletes as soon as it has read it; if the app is closed while the camera is open, that file can stay in the app's private storage until you take another photo at least a day later, or until you delete the app. When you pick a file on an iPhone or iPad, the system gives the app a temporary copy in the app's own storage; the app does not delete that copy itself, the system clears it with its temporary files, or it goes with the app. A photo you take in the app is sent without the hidden details a camera writes (such as when and where it was taken). A file you choose, in the app or on the website, can still hold such details, and we store it as it was sent."
                    </p>
                    <ul>
                        <li>
                            <strong>"The selfie"</strong>
                            " is only for our staff to see, by eye, that the TIN ID belongs to the person sending it. No computer reads it or compares it with anything: we do not use face recognition or face matching, and we make no face measurements from it. We keep only the photo itself, encrypted, until it is deleted as described below."
                        </li>
                        <li>
                            <strong>"Documents are encrypted on our server before they are stored."</strong>
                            " Our staff open them only to review the request."
                        </li>
                        <li>
                            <strong>"Our server reads the text on a TIN ID or form 2303"</strong>
                            " (the TIN, names, birth date, RDO) to check it against what you typed. This runs on our own server; we do not send your documents to an outside service to be read. When this check finds nothing to doubt, we may approve a personal TIN automatically; our staff then check its documents within 30 days, or the TIN is paused."
                        </li>
                        <li>
                            <strong>"Documents are deleted"</strong>
                            " when our staff approve or reject the request, when you withdraw it or delete it, when you replace or remove one, and, for a TIN approved automatically, when our staff confirm it, even if you removed the TIN before that. A request that waits for our staff, or that they sent back to you for a correction, keeps its documents until then. After that, their file name, type, size and a check code calculated from the file (a hash) stay as a record that they were provided, until the request or the account is deleted. For a document you remove or replace, that record is deleted too, except when our staff sent the request back to you and you replace the document on the website as you send the request again. Documents on a TIN that you never send for review are drafts: they do not reach the review queue, and they are deleted, record and file together, 30 days after they were uploaded. Text we read from a document to check it is deleted with the document."
                        </li>
                    </ul>
                    <p>
                        <strong>"Profile details synced to your account."</strong>
                        " A tax profile's registration details — taxpayer type, registered address, ZIP code, RDO code, phone, email, line of business, birth date and, for an individual, the name in parts (first, middle and last name, with the suffix) and the gender — are sent to your account by the app itself: when a profile on the account is created or its details change, when you add the TIN of a profile that is already on your device to the account, and when a version with this feature first syncs the profiles you already have. The app reads them back with the account's TINs (for example when the app starts, when you sign in, when its window returns, when a page shows a TIN's status, when you queue a return or when you refresh) and applies them to the account's profiles on that device. This makes the same details appear on your other devices signed in to the account. The registered name belongs to the TIN's entry on the account (above); the app sends a new name with the details only when you change the name of a profile whose TIN is not verified yet."
                    </p>
                    <p>"The synced details are encrypted before they are stored in the account server's database (sealed with AES-256-GCM) and tied to the account, TIN and branch, so they cannot be moved to another profile. The TIN, the registered name and the trade name are also in our list of TINs (above), which is not encrypted in this way. The app sends only these details, and our server refuses anything else: PINs, recovery keys, authenticator secrets, device keys, mailbox passwords, Google tokens and other secrets are never sent. The synced details are deleted within about an hour after the TIN is no longer on your account, and at once when you delete the account. When you sign out, the app removes from its profiles the Buwiz confirmation addresses and copy settings that came from your account; your profile details and returns stay on the device."</p>
                    <p>
                        <strong>"Tax facts synced to your account."</strong>
                        " Where we turned this on, the app also keeps on your account, for each taxable year of a tax profile, the BIR forms it files and its tax facts: the kind of taxpayer, the income tax choice, the size and the start of the business, the line of business, whether it withholds for the government, and its tax codes (ATC). It sends them when you set or change one, and reads them back as it does the profile details, so that a return is computed in the same way on each of your devices. It keeps the tax facts only after your yes: with returns kept online (below), or for a TIN whose tax profile you share by form or fully managed. It keeps the list of forms then, and where sharing by form is on. The tax facts are encrypted like the synced details; the list of forms is not. Both are deleted with the synced details, and the tax facts also within about an hour after you turned returns kept online off and no such share is left. Another account sees them only where you share the tax profile by form, or share the TIN fully managed (below), and the tax facts only if you agreed to that with the share."
                    </p>
                    <p>
                        <strong>"Returns kept online."</strong>
                        " Where we turned this on, the app can keep your returns on your account from version 1.0.5, drafts and filed ones, so that each of your devices has the same ones and a lost device does not lose them. It does so only after you turn it on, and only for a TIN that is verified on your account or shared with it, or a client of your firm. There are two exceptions, both only if the owner of a TIN that another account shares with you turned it on: a return you file for that TIN is also given to that owner once you agreed to it, and so is each draft you prepare for it where the TIN is shared by form (the parts on sharing, below). The app then sends each return when you save it: everything you entered in it, such as names, TINs, addresses and tax amounts (section 3 says what a return can hold), and for a filed return the file that was sent, when it was sent and confirmed, and whether you marked it Paid. It does not send a payment receipt's place on your device or anything that could send the return from another device."
                    </p>
                    <p>"Our server encrypts each return before it stores it (sealed with AES-256-GCM) and ties it to your account. The server holds the key, so that a new device needs only your sign-in; it opens a return only to give it to you. Beside it, not sealed, we keep the TIN, the form, the period, whether it is a draft, queued or filed, its size and the times. We keep a return until you delete it, there is no other end date. A deleted return's content is gone from our server at once, and a mark that it was deleted stays for 90 days, so that your other devices learn of it. When you turn this off, the app asks whether to delete what is stored, and our server takes no more returns from any of your devices until you turn it on again. The copies on your devices stay either way. When a TIN is no longer on your account, because you removed it or our staff ended or rejected it, its returns cannot be read online, and they are deleted 30 days later, unless the TIN is on your account again before that; all of them are deleted at once with your account."</p>
                    <p>
                        <strong>"Sharing a TIN."</strong>
                        " Sharing happens only when one account asks to file for a TIN and its owner approves, or when an owner invites another account, where the app or the website offers invitations. There is no public list of users, and users cannot send each other messages."
                    </p>
                    <ul>
                        <li>
                            "A "
                            <strong>"view"</strong>
                            " share lets the other account see the TIN, its registered name and the profile details synced for it (trade name, taxpayer type, address, ZIP code, RDO code, phone, email, line of business, birth date and the name in parts, but not the gender), and prepare or print returns for it, but not send them."
                        </li>
                        <li>
                            "A "
                            <strong>"file"</strong>
                            " share lets the other account do the same and also send returns for the TIN while it is approved on the owner's account and not paused."
                        </li>
                        <li>
                            <strong>"Can read mail"</strong>
                            " is a switch of its own. Viewing and filing do not include it, and it is off until the owner turns it on for that account on the website. While it is on, that account can read the confirmation letters at the TIN's Buwiz address (section 4), also the ones that came before."
                        </li>
                        <li>"The owner sees the asking account's email address, the TIN and registered name, and can decline, allow viewing or allow filing. Ask to file by itself does not show the person asking the owner's account email address."</li>
                        <li>
                            "With an invitation, the invited person sees the inviter's email address, the TIN in masked form, the registered name, and the role offered. We store the invited email address only in scrambled form, with a hint such as "
                            <code>"r***@example.com"</code>
                            " (its first letter and its domain); the owner's list of invitations shows the hint, not the address itself."
                        </li>
                        <li>"While a share is live, the owner sees the receiving account's email address."</li>
                        <li>"Each account's sign-in, devices, verification papers, locks and returns remain separate. When an account files a return for a TIN shared with it, its person agreed to give the owner those returns, and the owner keeps returns online, the app also gives the owner that whole return: everything the filing account entered in it, and the file that was sent. That includes returns it filed before both turned this on, while the share lasts. The person can take the yes back in the app, for the returns not given yet. It does not depend on whether the filing account keeps its own returns online. An account that you allow to file for your TIN can tell whether you keep returns online, but not how many or which ones, unless you share by form with it (below). The return is stored in the owner's account and is the owner's from then on, also after the share has ended. The filing record of the TIN (section 3) is common to both while the share is live: the owner sees which returns the other account filed for the TIN, and the other account can see which returns were filed for it, each with its form, period, state and date. It shows no amounts, and says only that the owner or another account filed, not who. The BIR's confirmation of a return that carries the TIN's Buwiz address goes to the owner's account, also when the other account sent the return (section 4). A share never hands over the owner's passwordless sign-in, device keys, verification documents or local database."</li>
                    </ul>
                    <p>
                        <strong>"Sharing by form."</strong>
                        " Where we turned this on, the owner decides for each BIR form what another account may do. An account that asks names the forms it needs, what it wants to do with each, and whether it needs the tax profile; the owner can allow all of it, less of it, or nothing. We do not tell the account that asks which forms the owner's tax profile holds. A share made before stays a view or a file share, as described above, until the owner changes it. Where this is on, the app also keeps the BIR forms of each taxable year on your account, and the tax facts if you agreed to it (above)."
                    </p>
                    <ul>
                        <li>
                            <strong>"View"</strong>
                            " lets the other account read the returns of that form that the owner keeps online, drafts included, and see the filing record of that form. It cannot change or delete the owner's returns."
                        </li>
                        <li>
                            <strong>"Prepare"</strong>
                            " also lets it keep its own drafts of that form in the owner's account. While the owner keeps returns online, such a draft is stored there, encrypted like any return kept online, and the owner sees it, with the account that made it. That is so whether or not the other account keeps its own returns online. While the owner does not, or has no room left, our server takes no such draft: a return can then be filed without the owner having seen a draft of it."
                        </li>
                        <li>
                            <strong>"File"</strong>
                            " also lets it send returns of that form for the TIN."
                        </li>
                        <li>
                            <strong>"The tax profile"</strong>
                            " is a permission of its own. With it the other account sees the synced details (but not the gender), the BIR forms of each taxable year, the tax facts if you agreed to it, and the certificates of registration, and it can suggest corrections and send a certificate. The owner sees each suggestion with the value of now, who made it and, where we turned notes on, the note they wrote, and nothing changes until the owner approves it. An answered suggestion is deleted after 90 days, and a certificate that waits for an answer after 30 days."
                        </li>
                        <li>
                            <strong>"Fully managed"</strong>
                            " is one permission for all of it: every form, now and later, up to filing, and changes to the tax profile and its certificates without asking each time. The owner is shown each change with the value before it. We keep that note, encrypted, for 90 days after the owner has read it, and for a year at most. Where we turned this on, we also mail the owner, at most once a day, how many changes wait to be read and which account made them, not what changed."
                        </li>
                        <li>"Where we turned this on, an account can give itself a name, such as the name of a firm. The owners it asks or shares a TIN with see it beside its email address. We do not check that name."</li>
                        <li>"When the share ends, the other account can no longer read any of this on our server. Its open suggestions are deleted. The drafts it kept in the owner's account, and what the owner approved or it changed on a managed share, stay with the owner."</li>
                    </ul>
                    <p>
                        <strong>"Certificates of registration."</strong>
                        " Where we turned this on, you can add the BIR certificate of registration (COR) of a TIN to its tax profile and say for which taxable years it holds. We keep up to 30 for a TIN, as photos or PDF files. Our server encrypts each file before it is stored. The accounts you shared the tax profile with in the new way, by the permission above, can open them; an account with a view or a file share from before cannot. A certificate stays until you delete it, the TIN is no longer on your account, or you delete the account; its files are then deleted within about an hour, or later if they cannot be deleted at that moment. There is one exception: when an account has suggested the same paper to you, it stays, and that account can open it, until the suggestion is answered or taken back, for at most 30 days. These are not the papers you send to verify a TIN, which our staff open and which are deleted after the review."
                    </p>
                    <p>
                        <strong>"Clients of a firm."</strong>
                        " Where we turned this on, a firm whose own business TIN is active on its account can add a taxpayer as its client, and file for that TIN while it is not active on any other account. A client needs no Buwiz account. This is what we hold of one:"
                    </p>
                    <ul>
                        <li>"The firm gives us the TIN and its branch, the name, whether it is a person or a company, the certificate of registration or, for a person without one, the TIN ID, and an email address if it chooses to. For each client it confirms that it holds the taxpayer's written consent. We keep that confirmation with the TIN, the time and the firm's account, without an end date."</li>
                        <li>"Our server encrypts the certificate or the TIN ID before it is stored. It stays while the firm has the client, and for 30 days after that."</li>
                        <li>"We encrypt the email address, send it one mail that names the firm, the email address of the firm's account and the last three digits of the TIN, and then delete it. We also delete it when the mail could not be sent after several tries, when the TIN becomes active with its owner or the firm stops working for the client before that, and in any case after 90 days. So that nobody is mailed twice about the same TIN, we keep a scrambled form of the address with the TIN until the firm's account is deleted."</li>
                        <li>"A link in that mail lets the reader tell us that the firm is not theirs. We then stop the firm's sending for that client until our staff have looked at it, and keep a record that we were told."</li>
                        <li>"When a firm types a TIN, it learns whether that TIN is active on another account, and nothing about whose account that is. We keep the list of TINs it looked up for 31 days."</li>
                        <li>"What the firm files for a client is in its own records and in the filing record (section 3), and whole in its account if it keeps returns online."</li>
                        <li>"When the taxpayer later makes the TIN active on an account of their own, we show them the firm's registered name and email address, since when it has them as a client, and which forms it filed and how many. They decide what the firm may do from then on. The firm is told that the TIN is active with its owner and whether it may go on, and for which forms; it is not told when the owner says that it was never theirs. The owner sees the filing record of what the firm filed for the TIN. Once the owner has answered, and keeps returns online, and if the firm agreed to it, the owner also gets those returns whole, but not from a firm that the owner says was never theirs."</li>
                        <li>"A client without an account can ask us to see, correct or delete what a firm gave us: write to support@buwiz.com."</li>
                    </ul>
                    <p>"Sharing can be ended by the owner or the receiving account. The other account can then no longer read the synced details, the TIN's letters or the filing record, or send for the TIN. Its own entry for the TIN, with the TIN and the registered name, stays on that account until it is removed there, and the profiles and returns already on its devices, and its own returns for the TIN that it keeps online, stay there. Our record that a share or a request existed stays as well; it names the accounts by an id, not by their email address, and for a share by form also the BIR forms and what each allowed."</p>
                    <p>
                        <strong>"Rules and blocking."</strong>
                        " Where we turned this on, you accept our rules for sharing ("
                        <a href="https://forms.buwiz.com/rules">"https://forms.buwiz.com/rules"</a>
                        ") before you first share a TIN by form, ask for one, send a suggestion, keep a draft in another account or agree to give an owner a return. We keep which version you accepted and when. You can block another account: that ends the shares, requests and invitations between the two of you, and the other account can ask you for nothing new. We do not tell it. We keep the block until you lift it or one of the two accounts is deleted. You can also report an account to us from the app. We keep the report, with the reason you chose, for 12 months or until the reported account is deleted. It names what you reported and holds no copy of it. If you delete your own account, the report stays without your address. Our staff read it and see how many accounts blocked that account, not which. We do not tell the other account who reported it."
                    </p>
                    <p>
                        <strong>"What the app keeps on your device:"</strong>
                        " the saved sign-in (tokens, your email address and account id) and the device's key and id. On iPhone, iPad and Android they are in files in the app's own storage. On a computer they are in the operating system's credential store, or in files in the app's data folder where that store cannot be used; the saved sign-in is always in such a file as well. The app itself does not encrypt these files. While a sign-in waits for its code, the email address you typed and the secret of that request are kept in the same places."
                    </p>
                    <p>
                        <strong>"When the app contacts our server ("<code>"api.buwiz.com"</code>"),"</strong>
                        " always over an encrypted connection (HTTPS):"
                    </p>
                    <ul>
                        <li>"when you sign in or out or reset a forgotten lock PIN, and each time the app starts, to check the sign-in and renew it where needed;"</li>
                        <li>"while it is open and unlocked, to check that you are still signed in (every five minutes, every minute while a return is queued, and when its window comes back);"</li>
                        <li>"when it syncs the account's TINs, the profile details, the filing record (section 3), the returns kept online and the requests from others to file for your TINs;"</li>
                        <li>"when it asks whether Mail is on for you and whether new letters came: when the app starts, when you sign in or unlock it, when you open Mail, about every ten minutes while the app is running (two minutes after a try that failed), about a minute after you open a letter, and every minute while a sent return waits for its confirmation;"</li>
                        <li>"when you add a TIN to your account, add papers to verify a TIN or remove one, send a TIN for review or remove it, continue on your phone to photograph the papers (while that is open, the app asks every few seconds whether the photos have arrived) or check how a review stands;"</li>
                        <li>"when you ask to file for a TIN or answer such a request;"</li>
                        <li>"when you open a letter for the first time, in Mail or elsewhere in the app, or print a confirmed return whose letter is not on this device yet, to fetch the letter; and to say which letters you have opened in Mail;"</li>
                        <li>"when you send a return, and to ask how a send that was cut off ended."</li>
                    </ul>
                    <p>"A send also renews the sign-in if it has expired, registers the device the first time (its name, operating system, install id and public key), and downloads two public documents: our signed list of trusted keys and servers, and the sending service's public key. Preparing, checking and printing a return works without a connection to our server once you have signed in."</p>
                    <p>
                        <strong>"Practice accounts."</strong>
                        " An administrator can mark an account as a practice account (the kind app-store reviewers use). Its profile details and TIN rows are stored in the same way so the app can be tried. Queue does not send for a practice account: our server says no when the app asks for permission to send (section 3), the return never leaves the device, and nothing from that account is ever sent to the BIR. In the app, a practice account cannot add papers, send a TIN for review or continue on a phone; sharing and the copy of confirmations are not available to it. Its Mail holds only test letters (section 4), each marked as one, and never a letter of a real taxpayer."
                    </p>

                    <h2>"2. What is stored on your device"</h2>
                    <p>"The app keeps its data in this folder:"</p>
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
                                    <td><code>"%LOCALAPPDATA%\\dev.goldcoders.bir\\"</code>" (for the Microsoft Store version it can be inside the app's package folder); the window's size and position and a few window settings are in "<code>"%APPDATA%\\dev.goldcoders.bir\\"</code></td>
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
                            " drafts, sent copies, amendments, the signed receipt for each send made through Buwiz, BIR confirmation emails the app has downloaded, a temporary PDF of a return you preview or print, safety copies of the app's data made before an import or an upgrade, and on a phone or tablet a temporary copy of a file you import."
                        </li>
                        <li>
                            <strong>"Mail:"</strong>
                            " your mail boxes, the list of their letters, which of them you opened, and the text of each letter the app has fetched, so that Mail also works without a connection. A letter leaves Mail 400 days after it came, and, at the app's next contact with our server, when you may no longer read it. If it is your own letter and it confirmed a return on this device, its email then stays with that return, because the return's receipt page is made from it. A return that somebody else's letter confirmed stays confirmed without the letter."
                        </li>
                        <li>
                            <strong>"The saved sign-in"</strong>
                            " (always), and the device's key and id when they are not in the system's credential store."
                        </li>
                        <li>
                            <strong>"The accounts used on this device:"</strong>
                            " the email address and account id of each Buwiz account that has signed in here. This list stays after you sign out, so that the app can open that account's data again."
                        </li>
                        <li>
                            <strong>"Settings and locks:"</strong>
                            " if you set a PIN, a recovery key or an authenticator, the app stores what it needs to check them (a hash for the PIN and the recovery key). If you unlock the app with Touch ID, Face ID or Windows Hello, your device checks your face or fingerprint (Windows Hello may also accept its own PIN) and tells the app only whether that worked. The app never receives your face or fingerprint from this check. On Apple devices it also keeps, on the device, a code from the system that changes when a face or fingerprint is added or removed there, so that it can ask for your PIN again; the code shows neither."
                        </li>
                        <li>
                            <strong>"Inbox access, if you turn on receipt tracking:"</strong>
                            " the mailbox address and either an app password or the Google sign-in tokens kept by an inbox connected in version 0.2."
                        </li>
                        <li>
                            <strong>"Logs:"</strong>
                            " daily files kept for 7 days unless you change that. Passwords and tokens are removed from logs. A TIN is shortened to its last three root digits and a written branch code, and an email address to its first two characters and its domain."
                        </li>
                    </ul>
                    <p>
                        <strong>"The database is a standard SQLite file and the app does not encrypt it."</strong>
                        " Anyone who can read your user account's files can read it, including a saved inbox password or Google token. Protect it the way you protect other private files: a password on your user account and disk encryption (FileVault, BitLocker or LUKS). On iPhone, iPad and Android the database is left out of device backups; on a computer, your own backups include it."
                    </p>
                    <p>
                        "To remove everything the app has stored on a computer, sign out first (that clears the sign-in and the device's key from the credential store), then delete the folder above (on Windows both folders) and clear the system's temporary files. If you used version 0.1 of the app, its earlier data is still in its own folder, which the app only reads: "
                        <code>"~/Library/Group Containers/group.dev.goldcoders.bir"</code>
                        " on macOS, the folder "
                        <code>"Taxman"</code>
                        " in "
                        <code>"%LOCALAPPDATA%"</code>
                        " on Windows, "
                        <code>"~/.taxman-ebir"</code>
                        " on Linux. Delete that folder too, and the entry "
                        <code>"com.ebir.rust"</code>
                        " in the system's credential store."
                    </p>
                    <p>"On an iPhone, iPad or Android device there is no folder to delete: deleting the app removes what it stored, except the install id on an iPhone or iPad (section 1). Deleting the app does not end that device's access to your Buwiz account: sign out first, or remove the device on the account site."</p>

                    <h2>"3. Sending a return to the BIR"</h2>
                    <p>"A return holds what its form asks for, such as your name, TIN, address, phone number, email address and line of business or occupation, and the tax amounts. Some forms also ask for a birth date, citizenship, civil status, a foreign tax number, details of a spouse, the names, TINs and addresses of other people (such as a buyer, a seller, an employer, a person you paid, a person who receives a gift or a company's officers), a tax agent's accreditation number or a lawyer's roll number, the location and title number of a property, shares or other things you sold or gave away (with a stock certificate number), or the bank and the check or reference number of a payment. The estate tax return 1801 also asks for the date of death, the administrator's name and TIN and what the estate owns, and can hold a bank account number."</p>
                    <p>"Nothing from a return is sent to the BIR until you press Queue on it. While you keep returns online, and when you prepare a draft for the owner of a TIN shared by form, each save of a return also goes to our server (section 1). The app first downloads our signed list of trusted keys and servers, and seals nothing unless the sending service's key is on a list signed by the key built into the app. Then:"</p>
                    <ol>
                        <li>
                            <strong>"The app asks our server for permission to send."</strong>
                            " That request carries your sign-in, the device's id and a signature made with the device's key, the app's name and version and the operating system's name, the TIN, the form, the period, whether it is an amended return, the email address the BIR should confirm to, a check code calculated from the return (a hash), and a request id. Our server checks that the TIN can send on your account — your own approved TIN, one shared with filing permission, or a client of your firm — and that you are within the send limits. It refuses a practice account before any ticket is issued, so that refusal leaves no ticket and no send record; asking can register the device on the account (section 1). Otherwise the server answers with a signed permission for this one return (a ticket)."
                        </li>
                        <li>
                            <strong>"The app seals the return on your device"</strong>
                            " (encrypts it so that only Buwiz's sending service can open it) and hands it to our server. Our server stores it sealed and cannot open it; only the sending service, a separate program that we run, holds the key that opens it."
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
                        <li>"A record of the send: the account, the device, the TIN, the form, the period, the file name (it contains the TIN and the confirmation email address), check codes of the return and of the file sent to the BIR, the times, the outcome, an error message if it failed, the ticket from step 1, and a copy of the signed receipt. We keep these records for as long as the account exists, and delete them when the account is deleted."</li>
                        <li>"The permission from step 1 is kept in the same way, also when no return follows it: with the TIN, the form, the period, the confirmation email address and the check code of the return."</li>
                        <li>"A filing record for each approved TIN and each client of a firm, made from the records of its sends: which form was filed for which period, whether it was an original or an amended return, how the send stands (under way, sent, confirmed by the BIR, or cut off), when, and which account and device sent it. It holds no amounts, no file name and no email address. With it the app shows the same state on all your devices, and our server warns you, or says no, before the same return is filed twice. It belongs to the TIN's owner. When the owner removes the TIN from the account, the record stays, is shown to nobody, and counts again if the owner adds the TIN again, so that a return is not filed twice. When a firm and another account send the same return of the firm's client, our staff see that for 30 days: the last digits of the TIN, the form, the period and the accounts. It is deleted with the owner's account."</li>
                        <li>"The sealed return itself is deleted from our database as soon as the send ends, whether it succeeded or failed. A return that was handed over but never sent is deleted within about 70 minutes."</li>
                        <li>"Our database provider keeps a history of changes for 6 hours, so the database can be restored after a fault. A record or a sealed return that was deleted can still exist in that history for up to 6 hours, and is then gone."</li>
                        <li>"Our server's logs record ids, not TINs or email addresses, and are kept for 30 days. They can also show which page of our site was opened, never what was typed there."</li>
                    </ul>
                    <p>
                        <strong>"What is never sent to the BIR."</strong>
                        " A simulated send, which development builds of the app use by default, sends nothing to the BIR and nothing about a return to us. A return for one of our own test TINs goes through our server like any other and leaves a record there, but it is never sent to the BIR."
                    </p>

                    <h2>"4. Mail: the BIR's letters at the TIN's Buwiz address"</h2>
                    <p>
                        "For a verified TIN, the account server can give that TIN an address of the form "
                        <code>"123456789@buwiz.com"</code>
                        " — the first nine digits of the TIN at Buwiz's mail domain. When a return carries that address, the BIR's confirmation email is delivered there. Once the address is on for a TIN, new returns for it carry it by themselves; you can put another address in the email box of a return, and the BIR then writes there."
                    </p>
                    <p>"We turn the Buwiz confirmation address, Mail (the page that shows the letters, in the app and on the website) and the copy on for an account. Until then the app and the website show none of them. A BIR confirmation that still reaches the address of a verified TIN is checked, kept and deleted as described here."</p>
                    <p>
                        <strong>"What a letter holds."</strong>
                        " The BIR writes one when it has received a return. It names the return's file, with the TIN, the form and the period, and the day and time the BIR received it. It does not carry the return itself."
                    </p>
                    <p><strong>"Who can read the letters"</strong></p>
                    <ul>
                        <li>"You, for each TIN that is verified on your account, also while that TIN is paused. A letter for a branch that is on nobody's account goes to the owner of the TIN's head office."</li>
                        <li>
                            "An account you share the TIN with, only while you have "
                            <strong>"Can read mail"</strong>
                            " turned on for it on the website. It is off until you turn it on. That account then reads the same letters as you, also the ones that came before."
                        </li>
                        <li>"Nobody else, apart from the copy you can turn on yourself (below). The pages of our staff do not show the letters, and an AI agent you allowed (section 6) cannot read them."</li>
                    </ul>
                    <p>"We keep, for each account, a mark for every letter it opened, so that a letter is not shown as new again on your other devices. An account sees only its own marks. A mark is deleted with its letter."</p>
                    <p><strong>"How a letter comes in, and how long it stays"</strong></p>
                    <ul>
                        <li>"The confirmation mail service, which we run on Cloudflare, receives the message and hands it to the account server. Only a confirmation that passes our checks (that it really comes from the BIR and belongs to an approved TIN) is accepted. Any other mail to the address is refused. Cloudflare, which receives the mail for us, also lists each message that comes to these addresses for about a month: the sender, the address (it contains the TIN), the subject, the time, the result of its own checks and whether the message was accepted. The message itself is not in that list."</li>
                        <li>"When the account server accepts a message, or finally refuses it, the mail service deletes its copy. If the account server cannot give a final answer yet, the mail service retries with growing gaps for at most 30 days and then deletes its copy. After a successful hand-off the mail service keeps no copy."</li>
                        <li>"The account server stores the letter encrypted (sealed). Beside it, not sealed, it keeps the file name (it contains the TIN), the form, the period, the times, the size, the mail server's signature on the email and the id of the matching send. Our server matches a letter to a send by the TIN, the form, the period and the time in the email."</li>
                        <li>"The app shows the letter in Mail, and with the return on the device that has that return. It reads the list first; it downloads a letter when you open it, or when you print the confirmed return it belongs to (the return's receipt page is made from it), and then keeps that copy on your device (section 2). It shows the text without links and without pictures. When you print, save or share a letter, that copy goes where you send it."</li>
                        <li>"A TIN's letters are kept for at most 400 days. Nobody can delete one sooner by hand, and nothing can be sent from the address. If the TIN is removed from your account, they are deleted within about an hour, and when the account is deleted, with it."</li>
                        <li>"When a return filed through a share carries the TIN's Buwiz address, the letter goes to the TIN owner's Mail. The account that pressed Queue reads it only while the owner has Can read mail on for it. When the return carries another email address, the BIR sends the confirmation there."</li>
                    </ul>
                    <p><strong>"What can be turned off"</strong></p>
                    <ul>
                        <li>"You can put another email address in a return, as said above."</li>
                        <li>"You can turn Can read mail off for an account at any time. From then on our server gives that account none of the TIN's letters, and its app deletes the ones it has at its next contact with our server."</li>
                        <li>"You can remove the TIN from your account; its letters are then deleted."</li>
                        <li>"We can turn Mail off. The app and the website then show no Mail. The letters that came stay stored, with us and on your device, until they are deleted as described above, and show again if we turn Mail back on. While Mail is off, no copies go to your own email, and none are sent later for letters that came meanwhile."</li>
                    </ul>
                    <p>"Our two test TINs, which our staff and the practice accounts use, hold only test letters: some our server makes, the others we send ourselves. Each is marked as a test letter. The BIR never writes to these TINs."</p>
                    <p>
                        <strong>"The optional copy to your own email."</strong>
                        " On the website's My TINs page, the owner can turn on a copy for a TIN's Buwiz confirmations. The copy address is confirmed with a code sent to it. In the settings of the copy the address is stored encrypted (sealed), and it is shown only as a hint such as "
                        <code>"r***@example.com"</code>
                        ". A confirmed new or changed address takes effect 24 hours after confirmation; until then the address already in force, if any, still receives copies. Turning the copy off is immediate, though one send already under way may still arrive once. While an address is in force, each new BIR confirmation is sent to it, at most once, through the same email sender used for sign-in codes, with the BIR's message attached as an email message; if the sender cannot take it for about a day, no copy is sent and our staff are told, by ids only. Confirmations received while the copy is off or still waiting for its first address are not copied later. Confirming a new address mails a notice naming only its hint to the account's own email address and to the copy address already in force, if any."
                    </p>
                    <p>"The record of the code we sent to a copy address holds the address in clear and the code in scrambled form, including after confirmation, until that record is deleted about 30 days after it was made. The address a copy went to is kept, sealed, with that confirmation until the confirmation is deleted, also after the copy is turned off. Section 6 says what Amazon, which sends our mails, keeps of them. A practice account cannot turn on the copy, and there is no copy of the letters of our test TINs."</p>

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
                    <p>"The mailbox is read from your device. Nothing from it is sent to Goldcoders. Disconnecting a Google inbox removes its saved tokens from your device. A saved app password stays on your device until you replace it or delete that taxpayer in the app; turning receipt tracking off does not remove it. A safety copy of the app's data made earlier (section 2) can still hold a password or token. None of this changes anything Google or your mail provider holds; you can cancel an app password there, and it then no longer works anywhere. Goldcoders does not operate that mailbox service, and our servers never connect to it: only the app on your device does, to sign in with the address and the app password (or the Google token) and to look for the BIR's messages. Mails we send you still arrive there if it is the mailbox of your account's address or of a copy address. Your mail provider handles the mailbox and its app passwords under its own terms and privacy policy."</p>

                    <h2>"6. Who else handles this data"</h2>
                    <p>"We use these companies to run the service; the table says what each of them receives. Versions from our website also ask GitHub for updates (section 7)."</p>
                    <div class="policy-table">
                        <table>
                            <thead>
                                <tr><th>"Company"</th><th>"What it does for us"</th><th>"What it receives"</th></tr>
                            </thead>
                            <tbody>
                                <tr>
                                    <td>"Cloudflare"</td>
                                    <td>"Carries all traffic to our servers and protects sign-in from abuse; stores the encrypted TIN documents and certificates of registration; receives mail sent to "<code>"buwiz.com"</code>" addresses and runs our confirmation mail service"</td>
                                    <td>"Everything the app and your browser send to our server passes through it, including TIN documents and the permission request in step 1 of section 3, and with it your IP address (your network address). A return on its way to the BIR passes through it sealed, and the upload to the BIR stays encrypted. A return kept online, and one given to the owner of a shared TIN, is not sealed in that way: it passes through Cloudflare, encrypted on its way to Cloudflare and from there to our server, as the documents do. For the check against robots at sign-in, your browser runs a script from Cloudflare, which reads technical details of the browser. The name of a certificate's file holds the TIN, the branch and the year; the certificate itself is encrypted. Where a TIN has a Buwiz address, each BIR confirmation sent there passes through it, with the TIN and the return's file name in it, and is held there until our server has taken it or finally refused it, for at most 30 days. Cloudflare's own list of received messages (sender, address, subject, time, the result of its checks, accepted or not) is kept for about a month. Mails you write to "<a href="mailto:support@buwiz.com">"support@buwiz.com"</a>" arrive there too, with your address, your message and what you attach."</td>
                                </tr>
                                <tr>
                                    <td>"Neon"</td>
                                    <td>"Our database (hosted in Singapore)"</td>
                                    <td>"Everything listed in sections 1, 3 and 4 as held by us, including encrypted profile details, the encrypted returns kept online and drafts kept for an owner, the encrypted suggestions and changes of tax profiles, the records of certificates of registration, what firms gave us of their clients, the encrypted personal details sent to verify a TIN, verification-paper records, sharing records and encrypted confirmations, but not the TIN documents and the certificates themselves or the server logs"</td>
                                </tr>
                                <tr>
                                    <td>"Amazon Web Services"</td>
                                    <td>"The servers that run our service (Singapore)"</td>
                                    <td>"The same data, and the TIN documents and certificates of registration while they are being processed, the return itself while the sending service has it open in memory, and server logs"</td>
                                </tr>
                                <tr>
                                    <td>"Amazon Web Services, its mail service"</td>
                                    <td>"Sends our account mails, from Singapore: the codes (sign-in, account deletion, PIN reset, confirmation copy), notices about your account (a new device, a repeated sign-in, a PIN reset, a changed copy address), notices to a firm, its client and the owner of a client's TIN (section 1), the daily notice about a fully managed TIN (section 1), and the optional confirmation copies"</td>
                                    <td>"The email address and what the mail says: the code, or for a notice the device, the time or the hint of the new address, and for one about a firm's client the firm (with its account's email address in the mail to the client), the TIN in masked form, the client's name in a mail to the firm, and the days that count; for one about a fully managed TIN the TIN in masked form, the number of changes and the email address of the account that made them; for a copy, the confirmed copy address and the BIR confirmation attached as an email message; in an alert to our own staff, only ids (of an account, a confirmation or a request). Before it sends a mail, Amazon checks whether the address can receive it; if not, the mail is not sent. Amazon can archive the mails it sends for us; we have not turned that on. An address that could not be reached, or whose owner reported a mail as spam, goes on our list there, so that no more mail is sent to it, and stays on it until we remove it; an address that could not be reached is also on a list of Amazon's own for up to 14 days. When a mail is not delivered or is reported as spam, Amazon also sends us a notice about it, with the address; we do not keep these notices. Resend, which sent these mails before, keeps its log of them for its own retention period."</td>
                                </tr>
                            </tbody>
                        </table>
                    </div>
                    <p>"Some of our code mails ask your mail program to load our logo from our own site, and nothing else. A mail program that does so shows our site your IP address. The logo has the same address for everyone."</p>
                    <p>"If you turn on receipt tracking, your device connects directly to your own mail provider (section 5); our servers take no part in that."</p>
                    <p>"If you allow an AI agent to connect to your account on the account site, it can read your account's email address and id, the list of your devices and sign-ins, your TINs in masked form (only the last three digits and the branch code show), their registered names and review status, with the reason a request was sent back or rejected, the records of the returns you sent, and what the filing record says of a return of a TIN on your account or shared with it: how its send stands, whether it was an amended return, when it was filed, and whether you, the owner of the TIN or another account filed it, but not the full TIN, the email address the BIR confirms to, or the receipt. It cannot send a return, see your documents or the returns kept online, or read your letters. What it reads goes to the company that runs the agent, under that company's own terms. You can end the connection on the account site."</p>
                    <p>"The BIR receives the return you send, its file name (with the TIN and the confirmation email address), the short request before it that section 3 describes, and your IP address. When our staff check a personal TIN on the BIR's website, the BIR also receives the TIN and the personal details you sent for it (section 1). We do not sell personal data, and we do not share it for advertising."</p>

                    <h2>"7. Update checks"</h2>
                    <p>"The Mac App Store, Microsoft Store, App Store (iPhone and iPad) and Google Play versions never check for updates themselves; the store delivers them. Versions for macOS, Windows and Linux downloaded from the app's website or its release page ask GitHub, where the releases are published, whether a newer version exists, shortly after starting and every few hours. Where the app can update itself, it also downloads the newer version from there by itself; if you turn off \"Download updates automatically\" in Settings, it downloads it only when you check for updates yourself. These requests carry no information about you beyond what any web request does, such as your IP address."</p>

                    <h2>"8. What the app does not do"</h2>
                    <ul>
                        <li>"No analytics, advertising, behavioural tracking, crash reporting or remote logging."</li>
                        <li>"The app does not ask your device for your contacts, microphone or location. A photo file you choose yourself can hold the place where it was taken (section 1). The camera and your photos are used only when you choose to photograph or pick a document, or take the selfie, to verify a TIN (from version 1.0.2) or to add a certificate of registration (section 1)."</li>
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
                    <p><strong>"What is deleted:"</strong></p>
                    <ul>
                        <li>"the account and its email address;"</li>
                        <li>"your devices, sign-ins and tokens (the app is signed out);"</li>
                        <li>"the TINs on the account with their documents and the personal details sent with them, and the synced profile details;"</li>
                        <li>"the sharing invitations you made, the requests to file you made or got, and the access you gave or were given;"</li>
                        <li>"the accounts you blocked, and your yes to the rules for sharing;"</li>
                        <li>"confirmation-copy settings and queued copies, the BIR's letters that came to those TINs' Buwiz addresses, and your marks for the letters you opened;"</li>
                        <li>"the records of the returns you sent, with their tickets and receipts, and the filing record of your TINs;"</li>
                        <li>"the returns kept online;"</li>
                        <li>"your certificates of registration, the BIR forms and tax facts of your tax profiles, and the suggestions and changes made to them;"</li>
                        <li>"the drafts that other accounts kept in your account, and the name you gave your account;"</li>
                        <li>"if you have a firm: your clients with what you gave us of them (section 1), and the TINs you looked up;"</li>
                        <li>"the records of the codes we sent to the account's email address."</li>
                    </ul>
                    <p>"If a stored document cannot be deleted at that moment, our server tries again every hour until it is gone."</p>
                    <p><strong>"What stays:"</strong></p>
                    <ul>
                        <li>"the history of the account and its TINs (section 1), with a line that the account was deleted: what was done and when, with a TIN in masked form and the account by its id; a line can also hold the reason our staff wrote and, for a PIN reset, the name and id of the device;"</li>
                        <li>"a record of each sharing step, returns sent under a share included, and of each change of a confirmation copy: it names accounts by ids only, and for a share by form also the BIR forms and what each allowed;"</li>
                        <li>"reports you made about another account, without saying who made them, until their 12 months are over or the reported account is deleted;"</li>
                        <li>"if our staff made or changed your login, or added or moved a TIN on it, with their setup tool, the records of that, with your email address and the TIN in masked form;"</li>
                        <li>"the record of a code sent to a confirmation-copy address, with that address, for up to about 30 days;"</li>
                        <li>"if another account invited you to a TIN, its record of that invitation, with your address in scrambled form and a hint of it;"</li>
                        <li>"if another account sends or sent copies of its BIR confirmations to your address: your address, encrypted, in that setting and with each confirmation that was copied, until that confirmation is deleted;"</li>
                        <li>"if you shared a TIN, the other account's own entry for it, with the TIN and the registered name, its records of the returns it sent for it, and the returns for it that the other account keeps online;"</li>
                        <li>"the BIR's confirmations of returns you sent for a TIN that another account shared with you, which belong to that account;"</li>
                        <li>"that account's filing record of those returns, which then no longer says which account sent them;"</li>
                        <li>"the returns you sent for such a TIN that were given to its owner (section 1), which are the owner's;"</li>
                        <li>"the drafts you kept in the account of such a TIN's owner, and what you changed in that owner's tax profile or the owner approved there, without your email address;"</li>
                        <li>"if you have a firm: that you confirmed a client's written consent, with the TIN, the time and your account's id, and the filing record and the returns of a client whose TIN is active with its owner, which are the owner's;"</li>
                        <li>"if our staff deleted the account of a firm whose sending they had stopped: for 12 months a scrambled code of its email address with the date, so that a new account from that address sends nothing for clients or for TINs shared with it until our staff have looked at it;"</li>
                        <li>"copies of your returns that an account you showed them to already has on its devices;"</li>
                        <li>"the records of whether the BIR's servers could be reached (section 1), which hold scrambled codes instead of your account;"</li>
                        <li>"the mails you wrote to support, with your address, and our answers (section 12);"</li>
                        <li>"our server's logs, which carry ids only, for their 30 days;"</li>
                        <li>"the history our database provider keeps for restoring the database (section 3), for its own limited time;"</li>
                        <li>"what the companies that sent our mails keep of them (section 6)."</li>
                    </ul>
                    <p>"The history and the records of sharing have no end date: we keep them so that we can show who did what."</p>
                    <p><strong>"When deletion is refused:"</strong></p>
                    <ul>
                        <li>"while a return is being sent: try again a few minutes later;"</li>
                        <li>"while our staff have stopped your sending for your clients: write to support@buwiz.com from the account's address; an administrator can then delete it, and the reason they note stays in the history;"</li>
                        <li>"if you have a staff role at Buwiz: ask an administrator to remove it first;"</li>
                        <li>
                            "if our staff records about other accounts name your account: write to "
                            <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                            ";"
                        </li>
                        <li>
                            "if the account has been banned: write to "
                            <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                            " from its address; we then delete its data by hand and tell you if a record has to stay."
                        </li>
                    </ul>
                    <p>"Deleting the account does not delete what is stored on your device. On a computer, open the app once afterwards, so that it signs out by itself, and then follow the steps at the end of section 2; on an iPhone, iPad or Android device, delete the app. Files you exported stay where you saved them. Deleting the account does not withdraw returns the BIR has already received."</p>

                    <h2>"10. Children"</h2>
                    <p>"Buwiz Forms is a tool for filing tax returns and is not directed at children."</p>

                    <h2>"11. Changes"</h2>
                    <p>
                        "When this policy changes, the date at the top changes with it. Its earlier versions are public in the app's source code repository (the file "
                        <code>"PRIVACY_POLICY.md"</code>
                        ")."
                    </p>

                    <h2>"12. Contact"</h2>
                    <p>
                        "Write to "
                        <a href="mailto:support@buwiz.com">"support@buwiz.com"</a>
                        ". If you write to support, we receive your address, your message and what you attach, and keep them to answer you; deleting your account does not delete these mails. The app's website is "
                        <a href="https://forms.buwiz.com">"https://forms.buwiz.com"</a>
                        "."
                    </p>
                </article>
            </section>
            footer()
        </main>
    })
}
