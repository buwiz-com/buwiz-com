//! Messages shown to people after a form post. Redirects carry only the
//! code (`?notice=tin_digits`), so a crafted link cannot put its own words
//! on our pages.

use crate::account::claims::{max_file_mb, max_supporting_files, max_unverified};
use crate::account::web::claim_total_mb;

macro_rules! notices {
    ($($variant:ident = $code:literal => $tone:ident $message:expr,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Notice {
            $($variant,)*
        }

        impl Notice {
            pub fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code,)*
                }
            }

            pub fn message(self) -> &'static str {
                match self {
                    $(Self::$variant => $message,)*
                }
            }

            pub fn is_error(self) -> bool {
                match self {
                    $(Self::$variant => notices!(@error $tone),)*
                }
            }

            pub fn from_code(code: &str) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
    (@error error) => { true };
    (@error info) => { false };
}

notices! {
    EmailInvalid = "email_invalid" => error "Enter a valid email address.",
    CodeSent = "code_sent" => info "Please check your email",
    CodeForAccounts = "code_for_accounts" => info "New here? We can't send codes to new addresses right now. Please try again later.",
    CodeTooMany = "code_too_many" => error "Too many codes were sent to this address. Try again in an hour.",
    CodeNetworkTooMany = "code_network_too_many" => error "Too many codes were asked for from your network. Try again in an hour.",
    NotHuman = "not_human" => error "We could not confirm that you are not a robot. Wait a moment, then try again.",
    CodeInvalid = "code_invalid" => error "That code is wrong or has expired. Request a new one.",
    CodeTriesTooMany = "code_tries_too_many" => error "Too many sign-in codes are being checked right now. Try again in an hour.",
    SignInBusy = "sign_in_busy" => error "Buwiz is busy. Try again in a moment.",
    SignedOut = "signed_out" => info "You are signed out.",
    SignInFirst = "sign_in_first" => info "Sign in to continue.",
    DeviceInvalid = "device_invalid" => error "That code is wrong or has expired. Start the sign-in again in the app.",
    DeviceApproved = "device_approved" => info "Done. Go back to the app; it is signing you in.",
    TinCheckApproved = "tin_check_approved" => info "Done. Go back to the helper; it can read the waiting TINs for 15 minutes.",
    TinCheckElsewhere = "tin_check_elsewhere" => error "That code was asked for on another connection, so it was not approved. Start the helper on this computer and type its code here. Never type a code someone sent you.",
    DeviceDenied = "device_denied" => info "Sign-in declined. The app was not signed in.",
    DeviceRevoked = "device_revoked" => info "Device removed. It can no longer send returns; sign in again on it to use it.",
    TinDigits = "tin_digits" => error "The TIN must have 9 digits.",
    TinZero = "tin_zero" => error "That TIN is not valid.",
    TinReserved = "tin_reserved" => error "This TIN is reserved for testing. If it is yours, write to support@buwiz.com.",
    TinBranch = "tin_branch" => error "The branch code must have 3 or 5 digits (head office is 00000).",
    KindMissing = "kind_missing" => error "Choose whether this is a personal or a business TIN.",
    NameMissing = "name_missing" => error "Enter the registered name exactly as it appears on your document.",
    NameTooLong = "name_too_long" => error "That name is too long: it can have at most 200 bytes, so fewer than 200 letters when it has accents like ñ.",
    PersonMissing = "person_details_missing" => error "Fill in the first, middle and last name, the suffix, the gender and the birth date. If there is no middle name, tick that box.",
    PersonNotAsked = "person_not_asked" => error "These details are only for a personal TIN.",
    Need2303 = "need_2303" => error "Attach a scan or photo of your BIR Form 2303.",
    NeedId = "need_id" => error "Attach a scan or photo of a government ID.",
    NeedTinId = "need_tin_id" => error "Attach a photo of your TIN ID, or the digital TIN ID file from ORUS.",
    NeedSelfie = "need_selfie" => error "Attach a selfie: a photo of you, taken now, so we can see the TIN is yours.",
    WrongDocuments = "wrong_documents" => error "Attach only the papers asked for this kind of TIN.",
    TooManySupporting = "too_many_supporting" => error concat!("Attach at most ", max_supporting_files!(), " supporting documents."),
    FileTooBig = "file_too_big" => error concat!("Each file must be ", max_file_mb!(), " MB or smaller, and all files together ", claim_total_mb!(), " MB or smaller."),
    FileType = "file_type" => error "Files must be PDF, JPEG, PNG, WebP or HEIC.",
    PhotosOnly = "photos_only" => error "This one must be a photo: JPEG, PNG, WebP or HEIC, never a PDF.",
    BadUpload = "bad_upload" => error "The upload did not finish. Try again.",
    TinAlreadyActive = "tin_already_active" => error "This TIN is already active on your account.",
    ClaimAlreadyPending = "claim_already_pending" => error "You already have a claim for this TIN waiting for review.",
    ClaimSubmitted = "claim_submitted" => info "Thanks. We will review your documents and email you when the TIN is active.",
    ClaimWithdrawn = "claim_withdrawn" => info "Claim withdrawn. Its documents were deleted.",
    ClaimResent = "claim_resent" => info "Thanks. We will check it again, usually within one business day.",
    NotSentBack = "not_sent_back" => error "This claim is not waiting for a fix.",
    FixNeedsChange = "fix_needs_change" => error "Upload a new file or correct the name before sending it again.",
    FixNeedsNewFile = "fix_needs_new_file" => error "A photo or document was flagged: upload a new file before sending it again.",
    ClaimMissing = "claim_missing" => error "That claim does not exist.",
    OwnClaim = "own_claim" => error "You cannot decide your own claim.",
    BirCheckSaved = "bir_check_saved" => info "Saved in the claim's history. The claim still waits for a decision.",
    AlreadyDecided = "already_decided" => error "This claim was already decided.",
    RejectNeedsNote = "reject_needs_note" => error "Say why the claim is rejected; the claimant sees this note.",
    TinOwnedElsewhere = "tin_owned_elsewhere" => error "Another account already owns this TIN. Reject this claim, or end the other ownership first.",
    ClaimDecided = "claim_decided" => info "Decision saved. The claim's documents were deleted.",
    FixNeedsReason = "fix_needs_reason" => error "Pick a reason or write a note; the person sees it on My TINs.",
    ClaimSentBack = "claim_sent_back" => info "Sent back. The person sees your reasons on My TINs.",
    ClaimDeleted = "claim_deleted" => info "Claim deleted, with its files.",
    ClaimNotDeletable = "claim_not_deletable" => error "This TIN was active, so its record stays with the returns sent for it. Remove the TIN instead.",
    ClaimKeepsReturns = "claim_keeps_returns" => error "Returns were sent with this TIN, so its record stays with them.",
    TinNotActive = "tin_not_active" => error "Only an active TIN can be removed or revoked.",
    TinRemoved = "tin_removed" => info "TIN removed. It is no longer active, and returns already sent stay in your history. You can add it again any time.",
    OwnershipRevoked = "ownership_revoked" => info "Ownership revoked. The TIN is no longer active on that account and can be claimed again.",
    ReasonMissing = "reason_missing" => error "Write a reason. It is kept in the account's history.",
    FilesLocked = "files_locked" => error "Files can change only while a TIN is not verified yet, its claim is being checked, or it is waiting for a fix.",
    ClaimClosed = "claim_closed" => error "This claim is decided: its files cannot change any more.",
    LinkSpent = "link_spent" => error "This link has taken all the uploads it can. Make a new one on your computer.",
    DocumentMissing = "document_missing" => error "That file is no longer on the claim.",
    FileRequired = "file_required" => error "This document is required. Replace it with a new file instead.",
    ChooseFile = "choose_file" => error "Choose a file to upload.",
    FileReplaced = "file_replaced" => info "File replaced. The old one was deleted.",
    FileRemoved = "file_removed" => info "File removed and deleted.",
    FilesAdded = "files_added" => info "Photos received — they are in the claim. Tap Done below when nothing is missing.",
    SignedOutEverywhere = "signed_out_everywhere" => info "Signed out of every browser, app and AI agent.",
    AppSignedOut = "app_signed_out" => info "That app was signed out.",
    TinSaved = "tin_saved" => info "Saved as Not verified. You can prepare returns for this TIN now; verify it with its papers to send them.",
    TinAlreadyAdded = "tin_already_added" => error "This TIN is already on My TINs. Verify it there to send returns.",
    NotUnverified = "not_unverified" => error "This TIN already has its papers. See where it stands on My TINs.",
    TooManyUnverified = "too_many_unverified" => error concat!("You have ", max_unverified!(), " TINs waiting to be verified. Verify or remove some first."),
    AdminOnly = "admin_only" => error "Only an admin can do this.",
    OwnAccount = "own_account" => error "You can't do this to your own account.",
    RoleChanged = "role_changed" => info "Role changed.",
    RoleUnknown = "role_unknown" => error "Pick Admin, Support or No staff role.",
    LastAdmin = "last_admin" => error "Buwiz needs at least one admin. Make someone else an admin first.",
    RoleFromServer = "role_from_server" => error "This person is an admin through the server setting ADMIN_EMAILS. Change it there.",
    PracticeAccount = "practice_account" => error "This is a practice account. Practice accounts never hold a staff role.",
    AccountMissing = "account_missing" => error "That account does not exist.",
    AccountBanned = "account_banned" => error "This account can't be used on Buwiz. If you think this is a mistake, write to support@buwiz.com.",
    AccountBannedStaff = "account_banned_staff" => info "Account banned. It can't sign in or send until you lift the ban.",
    BanLifted = "ban_lifted" => info "Ban lifted. The person can sign in again.",
    BanAdmin = "ban_admin" => error "Change this person's role first; an admin can't be banned.",
    FirmOpened = "firm_opened" => info "Opened. This firm can send for all its clients.",
    FirmRefused = "firm_refused" => info "Kept as it is. Its first clients go on, the others wait.",
    FirmFrozen = "firm_frozen" => info "Stopped. This firm sends for its own TINs only until you lift it.",
    FirmLifted = "firm_lifted" => info "Lifted. This firm can send for its clients again.",
    ReportDone = "report_done" => info "Saved. The report leaves the list.",
    ClientKept = "client_kept" => info "Kept. This firm sends nothing for that client.",
    ClientLifted = "client_lifted" => info "Lifted. This firm can send for that client again.",
    AccountDeletedStaff = "account_deleted_staff" => info "Deleted. The account and what goes with it are gone. For 12 months, a new account from its address sends nothing for clients or shared TINs until you lift that.",
    DeleteNotStopped = "delete_not_stopped" => error "Not deleted: this firm's sending is not stopped, so the person can delete the account on their own.",
    DeleteOtherAddress = "delete_other_address" => error "Not deleted: type the account's own email address.",
    DeleteHeld = "delete_held" => error "Not deleted: a return is being sent, the account is banned or has a staff role, or staff records about other accounts name it.",
    TestMarked = "test_marked" => info "Marked as a test account.",
    ReturnsDeleted = "returns_deleted" => info "Deleted. No returns are kept on your account now.",
    ReturnsBusy = "returns_busy" => error "Nothing was deleted: your account is saving returns now. Try again in a minute.",
    ShareAnswered = "share_answered" => info "Answer saved.",
    ShareRevoked = "share_revoked" => info "Access revoked. That account can no longer use this TIN.",
    ShareRoleChanged = "share_role_changed" => info "Access changed.",
    ShareMailOn = "share_mail_on" => info "They can read the mail of this TIN now.",
    ShareMailOff = "share_mail_off" => info "They can no longer read the mail of this TIN.",
    FirmAnswered = "firm_answered" => info "Saved. The firm gets a mail with your answer.",
    FirmNotHired = "firm_not_hired" => info "Saved. This firm sends nothing more for you, and a person at Buwiz looks at it.",
    FirmNothing = "firm_nothing" => error "Choose at least one form, or the tax profile.",
    ShareGone = "share_gone" => error "That request or access is no longer open.",
    ShareInApp = "share_in_app" => error "This request can be allowed in the app only. You can decline it here.",
    SuggestionApproved = "suggestion_approved" => info "Approved. Your tax profile has it now.",
    SuggestionDeclined = "suggestion_declined" => info "Declined. Your tax profile stays as it is.",
    SuggestionStale = "suggestion_stale" => error "Your tax profile changed since this was suggested. It can only be declined.",
    SuggestionNeedsOther = "suggestion_needs_other" => error "This doesn't fit your tax profile yet. Answer the other suggestions first, such as the taxpayer type.",
    SuggestionInApp = "suggestion_in_app" => error "This suggestion can't be approved here. Open it in the Buwiz app.",
    ChangesRead = "changes_read" => info "Marked as read.",
    RulesFirst = "rules_first" => error "The rules for sharing are new on this page. Read them below, then choose again.",
    ShareTooMany = "share_too_many" => error "This TIN is shared with too many accounts already.",
    TestUnmarked = "test_unmarked" => info "No longer marked as a test account.",
    PausedLocked = "paused_locked" => error "This TIN is paused. Write to support@buwiz.com to remove it.",
    TinIsPaused = "tin_is_paused" => error "This TIN is on My TINs, and sending for it is paused. Write to support@buwiz.com.",
    TinPaused = "tin_paused" => info "Sending paused. The owner sees your reason on My TINs.",
    TinResumed = "tin_resumed" => info "Sending resumed.",
    NotPausable = "not_pausable" => error "Only an active TIN can be paused.",
    NotPaused = "not_paused" => error "This TIN is not paused.",
    TinActivated = "tin_activated" => info "Activated without papers. The reason is in the account's history.",
    ClaimantBanned = "claimant_banned" => error "This account is banned. Lift the ban before making its TIN active.",
    AutoConfirmed = "auto_confirmed" => info "Confirmed. The papers were deleted.",
    NotAuto = "not_auto" => error "This TIN was not activated automatically, or it was already confirmed.",
    ReasonTooLong = "reason_too_long" => error "Keep it to 500 characters.",
    RoleUnchanged = "role_unchanged" => info "Nothing changed: they already have that role.",
    AppAlreadySignedOut = "app_already_signed_out" => info "That app was already signed out. Nothing changed.",
    OwnClaimDelete = "own_claim_delete" => error "This is your own claim: delete it from My TINs.",
    AccountExists = "account_exists" => error "An account with this email already exists. Find it in the list.",
    NotTestTin = "not_test_tin" => error "Only a TIN whose root is reserved for testing, at any branch, is added here. A real TIN is added the usual way, and verified.",
    NotTestAccount = "not_test_account" => error "Only a test account can hold a test TIN. Mark it as a test account first.",
    TestTinThere = "test_tin_there" => error "This account already has that test TIN.",
    TestTinOwnedElsewhere = "test_tin_owned_elsewhere" => error "Another account holds this test TIN. Pick another branch, or revoke it there first.",
    TestTinAdded = "test_tin_added" => info "Test TIN added, active now. Returns for it are never sent to the BIR.",
    TestTinsHeld = "test_tins_held" => error "This account holds test TINs. Revoke them first, then remove the label.",
    NotSignedInYet = "not_signed_in_yet" => error "They must sign in once first, so the address is proven. Then give them the role.",
    TestLabelFromServer = "test_label_from_server" => error "This address is an admin through the server setting ADMIN_EMAILS, and their page can't take a test label off, so it gets no test label or test TIN here.",
    OwnNeedsReason = "own_needs_reason" => error "This is your own TIN: write why you make it active. It is kept in your history.",
    LoginCreated = "login_created" => info "Login made. No email was sent: they sign in with a code sent to this address when they ask for one.",
    AdminMustDecide = "admin_must_decide" => error "An admin must decide this one: sending for this TIN was paused before. It stays waiting.",
    FixedCodeSet = "fixed_code_set" => info "Fixed sign-in code set. No code is mailed to this address while it stands. It is not shown again.",
    FixedCodeChanged = "fixed_code_changed" => info "Fixed sign-in code changed. The old one no longer signs in; the new one is not shown again.",
    FixedCodeCleared = "fixed_code_cleared" => info "Fixed sign-in code cleared. This address gets a random code by email again.",
    FixedCodeNone = "fixed_code_none" => info "Nothing changed: this account has no fixed sign-in code.",
    FixedCodeDigits = "fixed_code_digits" => error "The fixed code must be exactly six digits.",
    FixedCodeNotTest = "fixed_code_not_test" => error "Only a test account gets a fixed sign-in code. Mark it as a test account first.",
    FixedCodeStaff = "fixed_code_staff" => error "Staff never sign in with a fixed code. Take the staff role away first, if that is what you want.",
    FixedCodeFromServer = "fixed_code_from_server" => error "This address is an admin through the server setting ADMIN_EMAILS, so it never signs in with a fixed code.",
    FixedCodeBanned = "fixed_code_banned" => error "This account is banned. Lift the ban before setting a fixed code.",
    FixedCodeHeld = "fixed_code_held" => error "This account has a fixed sign-in code. Clear it first, then remove the label.",
    AdminMustConfirm = "admin_must_confirm" => error "Sending for this TIN is paused: an admin confirms it, and lifting Buwiz's pause takes a reason.",
    DeleteCodeSent = "delete_code_sent" => info "We sent a 6-digit code to your email. Type it below to delete your account.",
    CopySignInFresh = "copy_sign_in_fresh" => info "Sign in again to change a copy of BIR confirmations, then come back here.",
    CopyCodeSent = "copy_code_sent" => info "We sent a 6-digit code to the new address. Type it into the TIN's copy box to start the copy.",
    CopyCodeBusy = "copy_code_busy" => error "Too many codes were asked for. Try again later.",
    CopyStarted = "copy_started" => info "The copy starts 24 hours from now, and a notice went to both addresses. A new change in that time starts the 24 hours again.",
    CopyStopped = "copy_stopped" => info "The copy is off. Copies already sent stay sent.",
    DeleteCodeInvalid = "delete_code_invalid" => error "That code is wrong or has expired. Send a new one.",
    DeleteStaff = "delete_staff" => error "Your account has a staff role. Ask an Admin to remove the role first, then delete the account.",
    DeleteAdminList = "delete_admin_list" => error "Your address is an Admin through the server setting ADMIN_EMAILS. Have it taken out of that setting first, then delete the account.",
    DeleteBanned = "delete_banned" => error "This account is banned, so it can't be deleted here. Write to support@buwiz.com from its address: we then delete its data by hand, and tell you if a record has to stay.",
    DeleteFirmFrozen = "delete_firm_frozen" => error "Buwiz stopped the sending for your clients, so this account can't be deleted here. Write to support@buwiz.com from its address: we then look at it and delete the account.",
    DeleteReferenced = "delete_referenced" => error "Staff records about other accounts name this account, so it can't be deleted here. Write to support@buwiz.com to delete it.",
    DeleteSending = "delete_sending" => error "A return is being sent right now; try again in a few minutes.",
    AccountDeleted = "account_deleted" => info "Your Buwiz account is deleted, and every app is signed out of it.",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip() {
        for notice in [Notice::EmailInvalid, Notice::TinBranch, Notice::ClaimDecided] {
            assert_eq!(Notice::from_code(notice.code()), Some(notice));
        }
        assert_eq!(Notice::from_code("<script>"), None);
    }

    #[test]
    fn limits_in_notices_are_the_limits() {
        use crate::account::claims::{MAX_FILE_BYTES, MAX_SUPPORTING_FILES, MAX_UNVERIFIED};
        assert!(Notice::TooManyUnverified.message().contains(&format!(" {MAX_UNVERIFIED} ")));
        assert!(Notice::TooManySupporting.message().contains(&format!(" {MAX_SUPPORTING_FILES} ")));
        let reason = crate::account::admin::MAX_REASON_CHARS;
        assert!(Notice::ReasonTooLong.message().contains(&format!(" {reason} ")));
        let file_mb = MAX_FILE_BYTES / 1024 / 1024;
        assert!(Notice::FileTooBig.message().contains(&format!(" {file_mb} MB")));
        let name = crate::account::claims::MAX_NAME_BYTES;
        assert!(Notice::NameTooLong.message().contains(&format!(" {name} bytes")));
    }
}
