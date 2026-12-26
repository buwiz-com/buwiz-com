//! Mail (`/mail`): the boxes of a person's TINs, their letters and one open
//! letter. On a computer the three stand side by side; on a phone the boxes
//! are cards, the letters stand under them by day, and an open letter covers
//! the page. It is one page for both: mail_page.css shows each its parts, and
//! account.js only saves loading a page. Which boxes and letters a person
//! reads is [`mail_box`]'s to say, in every read here.

use http::StatusCode;
use sqlx::PgPool;
use topcoat::view::Unescaped;

use super::*;
use crate::account::letter_words::{self as words, Words};
use crate::account::sharing;
use crate::filing::mail_box::{self, Branch, Letter, Mail, MailBox, Order, Page};
use crate::filing::{bir_mail, gate};

/// How many letters a page lists.
const PAGE: usize = 50;
/// A search reads this many letters at a time, and this many times at most;
/// "Older letters" goes on from there.
const SEARCH_STEP: i64 = 500;
const SEARCH_STEPS: usize = 10;
/// From this many cards on, a button with the whole list takes the place of
/// the dots.
const MANY_CARDS: usize = 10;
/// With more TINs than this, the list of boxes has a search field.
const FEW_TINS: usize = 6;
/// The colors a card can have: `.hue-0` to `.hue-11` in mail_page.css.
const HUES: u32 = 12;

/// For a person with no TIN and no lent mail, as a firm on its first day.
const FIRST_DAY: &str =
    "Your clients can let you read their mail. They switch it on at account.buwiz.com, under My TINs.";

/// Signs the icon font does not have.
const INBOX: &str = r#"<svg class="mail-sign" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M3 13h5l1.5 3h5l1.5-3h5"/><path d="M6 5h12l3 8v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-5z"/></svg>"#;
const COPY: &str = r#"<svg class="mail-sign" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5.5 15H4V5a1 1 0 0 1 1-1h10v1.5"/></svg>"#;
const PRINT: &str = r#"<svg class="mail-sign" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M7 9V3.5h10V9M7 17H4v-8h16v8h-3"/><path d="M7 14h10v6.5H7z"/></svg>"#;
const SHARE: &str = r#"<svg class="mail-sign" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M12 15V4M8 7.5l4-4 4 4"/><path d="M6 11H5v9h14v-9h-1"/></svg>"#;

fn sign(svg: &'static str) -> Unescaped<&'static str> {
    Unescaped::new_unchecked(svg)
}

pub(super) fn is_mail(path: &str) -> bool {
    path == "/mail" || path.starts_with("/mail/")
}

fn gone() -> topcoat::Error {
    topcoat::router::error::not_found().into()
}

/// The letter this address opens.
fn asked_letter(cx: &Cx) -> Option<Uuid> {
    if !is_mail(uri(cx).path()) {
        return None;
    }
    query(cx, "letter")?.parse().ok()
}

/// Whether the browser only loads the page ahead, before anybody asked.
fn is_prefetch(cx: &Cx) -> bool {
    ["sec-purpose", "purpose"].iter().any(|name| {
        headers(cx).get(*name).and_then(|value| value.to_str().ok()).is_some_and(|value| value.contains("prefetch"))
    })
}

/// The account's Mail, read once per request for the header and the page.
/// The letter this address opens is marked as read first, so both count it
/// as read.
#[memoize(as_ref)]
async fn my_mail(cx: &Cx) -> Result<Mail> {
    let Some(account) = current(cx).await? else {
        return Ok(Mail::default());
    };
    let (db, config) = (&state(cx).db, &state(cx).config);
    if let Some(letter) = asked_letter(cx).filter(|_| !is_prefetch(cx)) {
        mail_box::mark_read(db, config, account.id, &[letter]).await?;
    }
    Ok(mail_box::mail(db, config, account.id).await?)
}

/// How many letters are new, or none for an account without Mail.
pub(super) async fn new_letters(cx: &Cx) -> Result<Option<usize>> {
    let mail = my_mail(cx).await?;
    Ok(mail.on.then_some(mail.unread.len()))
}

/// The account's rows that have a mail box: the cards on My TINs with a way
/// to it.
pub(super) async fn rows_with_a_box(cx: &Cx) -> Result<Vec<Uuid>> {
    let mail = my_mail(cx).await?;
    Ok(mail.boxes.iter().flat_map(|mail_box| &mail_box.branches).map(|branch| branch.profile_id).collect())
}

/// One TIN of the person: a box, or a TIN that has none yet.
struct Tin {
    /// What its address carries: the row of the head office, else of the
    /// lowest branch.
    id: Uuid,
    root: String,
    name: String,
    number: String,
    address: String,
    lent: bool,
    branches: Vec<Branch>,
    new: usize,
    locked: Option<Locked>,
}

/// Why a TIN has no box yet, and the button that gets it one.
struct Locked {
    line: String,
    button: Option<(&'static str, String)>,
}

impl Tin {
    fn of(mail_box: &MailBox, unread: &[(Uuid, Uuid)]) -> Self {
        let has = |id: Uuid| mail_box.branches.iter().any(|branch| branch.profile_id == id);
        Self {
            id: mail_box.branches[0].profile_id,
            root: mail_box.root.clone(),
            name: mail_box.name.clone(),
            number: number(&mail_box.root),
            address: mail_box.address(),
            lent: mail_box.is_lent(),
            branches: mail_box.branches.clone(),
            new: unread.iter().filter(|(_, profile_id)| has(*profile_id)).count(),
            locked: None,
        }
    }

    fn locked(claim: &ClaimRow) -> Self {
        let papers = |step: &str| format!("/tins/claims/{}/{step}", claim.id);
        let line = match claim.status.as_str() {
            "unverified" => "It opens when this TIN is verified.".to_owned(),
            status => gate::classify(claim.id, status, false, &claim.fix_reasons).list_message(),
        };
        let button = match claim.status.as_str() {
            "unverified" => Some(("Verify this TIN", papers("verify"))),
            "needs_fix" => Some(("Fix it", papers("fix"))),
            _ => None,
        };
        Self {
            id: claim.id,
            root: claim.tin_root.clone(),
            name: claim.registered_name.clone(),
            number: number(&claim.tin_root),
            address: String::new(),
            lent: false,
            branches: Vec::new(),
            new: 0,
            locked: Some(Locked { line, button }),
        }
    }

    fn has(&self, id: Uuid) -> bool {
        self.id == id || self.branches.iter().any(|branch| branch.profile_id == id)
    }

    fn hue(&self) -> u32 {
        self.root.parse::<u32>().unwrap_or_default() % HUES
    }
}

/// `000-123-453`.
fn number(root: &str) -> String {
    root.as_bytes().chunks(3).map(String::from_utf8_lossy).collect::<Vec<_>>().join("-")
}

/// Two letters for a TIN's round sign: `SB` of `Santos Bakery`.
fn two_letters(name: &str) -> String {
    name.split_whitespace().filter_map(|word| word.chars().find(|c| c.is_alphanumeric())).take(2).collect::<String>()
}

/// The person's own TINs that have no box yet, by name. One that somebody
/// shares with the person is left out: whether its mail is lent is the
/// owner's to say.
async fn locked_tins(db: &PgPool, account_id: Uuid, boxes: &[MailBox]) -> Result<Vec<Tin>> {
    let mut claims = claims::for_account(db, account_id).await?;
    // Newest first: a TIN that was not approved stays until it is added
    // again, as on My TINs.
    let mut seen = Vec::new();
    claims.retain(|claim| {
        let tin = (claim.tin_root.clone(), claim.branch_code.clone());
        let newest = !seen.contains(&tin);
        seen.push(tin);
        match claim.status.as_str() {
            "unverified" | "pending" | "needs_fix" => true,
            "rejected" => newest,
            _ => false,
        }
    });
    claims.sort_by(|a, b| (&a.tin_root, &a.branch_code).cmp(&(&b.tin_root, &b.branch_code)));
    let mut tins: Vec<Tin> = Vec::new();
    for claim in &claims {
        let known = boxes.iter().any(|mail_box| mail_box.root == claim.tin_root)
            || tins.iter().any(|tin| tin.root == claim.tin_root);
        if known || claim.tin().is_test() {
            continue;
        }
        if sharing::grants_for_claim(db, account_id, claim.id).await?.iter().any(sharing::grant_live) {
            continue;
        }
        tins.push(Tin::locked(claim));
    }
    tins.sort_by_key(|tin| tin.name.to_lowercase());
    Ok(tins)
}

/// Where the page is: the address of the list a letter is opened from.
#[derive(Clone)]
struct Place {
    path: String,
    branch: Option<String>,
    /// Sealed, as [`mail_box::seal_search`] makes it.
    search: Option<String>,
    before: Option<String>,
    waiting: bool,
}

impl Place {
    fn with(&self, more: &[(&str, &str)]) -> String {
        let mut params: Vec<(&str, &str)> = Vec::new();
        for (key, value) in [("branch", &self.branch), ("q", &self.search), ("before", &self.before)] {
            if let Some(value) = value {
                params.push((key, value.as_str()));
            }
        }
        if self.waiting {
            params.push(("waiting", "1"));
        }
        params.extend_from_slice(more);
        link(&self.path, None, &params)
    }

    fn letter(&self, id: Uuid) -> String {
        self.with(&[("letter", id.to_string().as_str())])
    }
}

/// Where a page of letters ends, as its address says it: the time in
/// microseconds, as the database keeps it, and the letter's id.
fn cursor(place: (OffsetDateTime, Uuid)) -> String {
    format!("{}.{}", place.0.unix_timestamp_nanos() / 1_000, place.1)
}

fn read_cursor(raw: &str) -> Option<(OffsetDateTime, Uuid)> {
    let (micros, id) = raw.split_once('.')?;
    let nanos = micros.parse::<i128>().ok()?.checked_mul(1_000)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).ok()?;
    let id = id.parse().ok()?;
    // No letter is older, and a database holds no time much older.
    (at.year() >= 1970).then_some((at, id))
}

/// One page of letters.
struct Found {
    letters: Vec<Letter>,
    /// Where the next page starts, if there is one.
    older: Option<String>,
    /// The next page's first letter, for "Next letter".
    next: Option<Uuid>,
}

async fn find_letters(
    cx: &Cx,
    account_id: Uuid,
    tins: &[Tin],
    profiles: Option<Vec<Uuid>>,
    search: Option<&str>,
    before: Option<(OffsetDateTime, Uuid)>,
) -> Result<Found> {
    let mut letters: Vec<Letter> = Vec::new();
    let mut after = before;
    let limit = if search.is_some() { SEARCH_STEP } else { PAGE as i64 + 1 };
    for _ in 0..SEARCH_STEPS {
        let page = Page { profiles: profiles.clone(), own_only: false, order: Order::Received, after, limit };
        let read = mail_box::letters(&state(cx).db, &state(cx).config, account_id, &page).await?;
        let last = (read.len() as i64) < limit;
        after = if last { None } else { read.last().map(|letter| Order::Received.place(letter)) };
        letters.extend(read.into_iter().filter(|letter| {
            let words = Words::read(letter.form_type.as_deref(), letter.period.as_deref());
            tins.iter().find(|tin| tin.has(letter.profile_id)).is_some_and(|tin| {
                search.is_none_or(|search| fits(search, tin, letter.tin().branch(), &branch_of(tin, letter), &words))
            })
        }));
        if last || letters.len() > PAGE {
            break;
        }
    }
    let next = letters.get(PAGE).map(|letter| letter.id);
    letters.truncate(PAGE);
    if next.is_some() {
        after = letters.last().map(|letter| Order::Received.place(letter));
    }
    Ok(Found { letters, older: after.map(cursor), next })
}

/// Whether a letter or a waiting return is what a person looks for: by name,
/// TIN, branch, form or time, as the page shows them. `code` and `branch`
/// are its branch's.
fn fits(search: &str, tin: &Tin, code: &str, branch: &str, words: &Words) -> bool {
    let mut text =
        vec![tin.name.clone(), format!("{}-{code}", tin.number), format!("{}{code}", tin.root), branch.to_owned()];
    if let Some((form, period)) = &words.about {
        text.push(format!("{form} {}", period.long()));
        text.push(format!("{form} {}", period.short()));
    }
    let search = search.to_lowercase();
    text.iter().any(|text| text.to_lowercase().contains(&search))
}

/// The branch a letter is for. One for a branch on no account says its
/// code.
fn branch_of(tin: &Tin, letter: &Letter) -> String {
    let code = letter.tin().branch().to_owned();
    tin.branches
        .iter()
        .find(|branch| branch.profile_id == letter.profile_id && branch.code == code)
        .map_or_else(|| format!("Branch {code}"), |branch| branch.label.clone())
}

/// `Santos Bakery`, or `Santos Bakery · Cebu branch`.
fn whose(tin: &Tin, branch: &str) -> String {
    if branch == "Head office" { tin.name.clone() } else { format!("{} · {branch}", tin.name) }
}

/// A box in the lists of boxes.
#[derive(Clone)]
struct BoxLink {
    href: String,
    id: String,
    name: String,
    number: String,
    letters: String,
    hue: u32,
    new: usize,
    locked: bool,
    lent: bool,
    here: bool,
    /// The branch filter, under the box that is open.
    branches: Vec<BranchLink>,
}

#[derive(Clone)]
struct BranchLink {
    href: String,
    label: String,
    here: bool,
}

/// A card of the phone's strip.
struct Card {
    href: String,
    id: String,
    name: String,
    address: String,
    letters: String,
    hue: u32,
    new: usize,
    locked: bool,
    here: bool,
    /// `2 of 5`, spoken.
    spoken: String,
    /// What the button over the letters says on this card.
    rank: String,
}

/// A letter in the list.
struct Row {
    id: Uuid,
    box_id: Uuid,
    href: String,
    what: String,
    amended: bool,
    /// A test letter whose line does not say so by itself.
    test_mark: bool,
    who: String,
    /// The small line of a computer, where it is another than a phone's.
    clock_line: bool,
    date: String,
    clock: String,
    new: bool,
    open: bool,
}

/// A return without a letter.
struct WaitingRow {
    what: String,
    amended: bool,
    who: String,
    sent: String,
}

/// The list's empty state.
struct Nothing {
    picture: &'static str,
    title: &'static str,
    line: String,
    button: Option<(&'static str, String)>,
}

/// The middle column, and a phone's page under the cards.
struct List {
    all: bool,
    name: String,
    under: String,
    copy: Option<String>,
    /// What the page was asked for and does not have, and its own address
    /// without that.
    lost: Option<(&'static str, String)>,
    /// What the letters were searched for, and the page without the search.
    search: Option<(String, String)>,
    branches: Vec<BranchLink>,
    waiting: Vec<WaitingRow>,
    only_waiting: bool,
    strip: String,
    days: Vec<(String, Vec<Row>)>,
    older: Option<String>,
    nothing: Option<Nothing>,
}

/// The open letter.
struct Paper {
    id: Uuid,
    box_id: Uuid,
    /// The server opened it, not the person: a computer shows it, a phone
    /// does not, and account.js marks it as read where it is seen.
    by_itself: bool,
    new: bool,
    test: bool,
    heading: String,
    /// The heading in a phone's three lines.
    large: Option<(&'static str, String, String)>,
    receipt: bool,
    full_time: String,
    near_time: String,
    name: String,
    tin: String,
    branch: String,
    from: Option<String>,
    to: String,
    text: String,
    original: bool,
    see: String,
    hide: String,
    close: String,
    next: Option<String>,
}

/// Mail, on all boxes or on the only one.
#[page("/mail")]
pub async fn mail_page(cx: &Cx) -> Result<impl View> {
    mail_view(cx, None).await
}

pub mod box_id {
    use super::*;

    /// One box. Its address carries its first row's id, never the TIN. What
    /// is no id is no box's, as the nil one.
    #[page("/mail/{box_id}")]
    pub async fn box_page(cx: &Cx) -> Result<impl View> {
        mail_view(cx, Some(path_id(cx, 0).unwrap_or_default())).await
    }
}

async fn mail_view(cx: &Cx, id: Option<Uuid>) -> Result<impl View> {
    let account = signed_in(cx).await?;
    let mail = my_mail(cx).await?;
    if !mail.on {
        return Err(gone());
    }
    let (db, config) = (&state(cx).db, &state(cx).config);
    let now = OffsetDateTime::now_utc();

    // The person's own first, then the lent ones.
    let (own, lent): (Vec<Tin>, Vec<Tin>) =
        mail.boxes.iter().map(|mail_box| Tin::of(mail_box, &mail.unread)).partition(|tin| !tin.lent);
    let locked = locked_tins(db, account.id, &mail.boxes).await?;
    let tins: Vec<Tin> = own.into_iter().chain(locked).chain(lent).collect();

    // A box or a letter that is not there any more, or not for this person,
    // is said over the letters there are.
    let mut lost = None;
    let asked_box = id.map(|id| tins.iter().find(|tin| tin.has(id)));
    if matches!(asked_box, Some(None)) {
        lost = Some("This mail box is no longer here.");
    }
    let here = asked_box.flatten().or_else(|| tins.first().filter(|_| tins.len() == 1));
    let all = here.is_none();
    let branch = query(cx, "branch")
        .and_then(|code| here.filter(|tin| tin.branches.len() > 1)?.branches.iter().find(|branch| branch.code == code));
    // What was searched for stands sealed in the address, and goes on so in
    // the page's links.
    let opened_words = |sealed: &String| mail_box::open_search(config, account.id, sealed);
    let (sealed, search) = query(cx, "q").and_then(|sealed| opened_words(&sealed).map(|words| (sealed, words))).unzip();
    let before = query(cx, "before").as_deref().and_then(read_cursor);
    let mut place = Place {
        path: if lost.is_some() { "/mail".to_owned() } else { uri(cx).path().to_owned() },
        branch: branch.map(|branch| branch.code.clone()),
        search: sealed.clone(),
        before: before.map(cursor),
        waiting: false,
    };
    let profiles = match (branch, here) {
        (Some(branch), _) => Some(vec![branch.profile_id]),
        (None, Some(tin)) => Some(tin.branches.iter().map(|branch| branch.profile_id).collect::<Vec<_>>()),
        (None, None) => None,
    };

    // The returns without a letter, of this box and branch.
    let mut waiting = Vec::new();
    for sent in mail_box::waiting(db, config, account.id).await? {
        if profiles.as_ref().is_some_and(|profiles| !profiles.contains(&sent.profile_id)) {
            continue;
        }
        let Some(tin) = tins.iter().find(|tin| tin.has(sent.profile_id)) else {
            continue;
        };
        let Some(branch) = tin.branches.iter().find(|branch| branch.profile_id == sent.profile_id) else {
            continue;
        };
        let words = Words::read(Some(&sent.form_type), Some(&sent.period));
        if search.as_deref().is_some_and(|search| !fits(search, tin, &branch.code, &branch.label, &words)) {
            continue;
        }
        waiting.push(WaitingRow {
            what: match &words.about {
                Some(_) => words.line(false),
                None => words::form(&sent.form_type).to_owned(),
            },
            amended: words.amended,
            who: if all { whose(tin, &branch.label) } else { branch.label.clone() },
            sent: words::sent(sent.sent_at, now),
        });
    }
    let only_waiting = query(cx, "waiting").as_deref() == Some("1") && !waiting.is_empty();
    let strip = if only_waiting { place.with(&[]) } else { place.with(&[("waiting", "1")]) };
    place.waiting = only_waiting;

    let mut asked = None;
    if let Some(id) = asked_letter(cx) {
        asked = mail_box::letter(db, config, account.id, id).await?;
        if asked.is_none() {
            lost = lost.or(Some("This letter is no longer here."));
        }
    }
    let found = if only_waiting || here.is_some_and(|tin| tin.locked.is_some()) {
        Found { letters: Vec::new(), older: None, next: None }
    } else {
        find_letters(cx, account.id, &tins, profiles, search.as_deref(), before).await?
    };

    // The newest letter opens by itself, but never a test letter, and never
    // in the place of one that is gone.
    let by_itself = asked.is_none();
    let opened = match asked {
        Some(letter) => Some(letter),
        None if before.is_none() && search.is_none() && lost.is_none() => {
            found.letters.iter().find(|letter| !letter.test).cloned()
        }
        None => None,
    };
    let paper = match &opened {
        Some(letter) => {
            let tin = tins.iter().find(|tin| tin.has(letter.profile_id)).ok_or_else(gone)?;
            let next = match found.letters.iter().position(|listed| listed.id == letter.id) {
                None => None,
                Some(at) => match found.letters.get(at + 1) {
                    Some(next) => Some(place.letter(next.id)),
                    None => found.next.map(|id| Place { before: found.older.clone(), ..place.clone() }.letter(id)),
                },
            };
            Some(open_paper(cx, account.id, &place, tin, letter, by_itself, next).await?)
        }
        None => None,
    };

    let mut days: Vec<(String, Vec<Row>)> = Vec::new();
    for letter in &found.letters {
        let Some(tin) = tins.iter().find(|tin| tin.has(letter.profile_id)) else {
            continue;
        };
        let words = Words::read(letter.form_type.as_deref(), letter.period.as_deref());
        let branch = branch_of(tin, letter);
        let row = Row {
            id: letter.id,
            box_id: tin.id,
            href: place.letter(letter.id),
            what: words.line(letter.test),
            amended: words.amended,
            test_mark: letter.test && words.about.is_some(),
            who: if all { whose(tin, &branch) } else { branch },
            clock_line: !all && tin.branches.len() == 1,
            date: words::day_in_list(letter.at(), now),
            clock: words::clock(letter.at()),
            new: letter.is_new,
            open: opened.as_ref().is_some_and(|opened| opened.id == letter.id),
        };
        let day = words::day_heading(letter.at(), now);
        match days.last_mut() {
            Some((last, rows)) if *last == day => rows.push(row),
            _ => days.push((day, vec![row])),
        }
    }

    let boxes = tins.iter().filter(|tin| tin.locked.is_none()).count();
    let mail_boxes = if boxes == 1 { "1 mail box".to_owned() } else { format!("{boxes} mail boxes") };
    let branches = branch_links(here, branch, &place.path, None);
    let clear = Place { search: None, before: None, ..place.clone() }.with(&[]);
    let nothing = match here.and_then(|tin| tin.locked.as_ref()) {
        Some(locked) => Some(Nothing {
            picture: "lock",
            title: "No mail box yet",
            line: locked.line.clone(),
            button: locked.button.clone(),
        }),
        None if only_waiting || !days.is_empty() => None,
        None if search.is_some() => Some(Nothing {
            picture: "search",
            title: "Nothing found",
            line: "Try another name or form.".to_owned(),
            button: None,
        }),
        None => Some(Nothing {
            picture: "mail",
            title: "No letters yet",
            line: "They come here by themselves after you send a return.".to_owned(),
            button: None,
        }),
    };
    let list = List {
        all,
        name: here.map_or("All mail".to_owned(), |tin| tin.name.clone()),
        under: match here {
            None => mail_boxes.clone(),
            Some(tin) if tin.locked.is_some() => tin.number.clone(),
            Some(tin) => tin.address.clone(),
        },
        copy: here.filter(|tin| tin.locked.is_none()).map(|tin| tin.address.clone()),
        lost: lost.map(|lost| (lost, place.with(&[]))),
        search: search.clone().map(|search| (search, clear.clone())),
        branches: branch_links(here, branch, &place.path, sealed.as_deref()),
        waiting: if before.is_none() { waiting } else { Vec::new() },
        only_waiting,
        strip,
        days,
        older: found.older.map(|older| Place { before: Some(older), ..place.clone() }.with(&[])),
        nothing,
    };

    let here_id = here.map(|tin| tin.id);
    let look_for = query(cx, "find").as_ref().and_then(opened_words).map(|text| text.to_lowercase());
    let links: Vec<BoxLink> = tins
        .iter()
        .filter(|tin| {
            look_for.as_deref().is_none_or(|text| tin.name.to_lowercase().contains(text) || tin.number.contains(text))
        })
        .map(|tin| BoxLink {
            href: format!("/mail/{}", tin.id),
            id: tin.id.to_string(),
            name: tin.name.clone(),
            number: tin.number.clone(),
            letters: two_letters(&tin.name),
            hue: tin.hue(),
            new: tin.new,
            locked: tin.locked.is_some(),
            lent: tin.lent,
            here: here_id == Some(tin.id),
            branches: if here_id == Some(tin.id) { branches.clone() } else { Vec::new() },
        })
        .collect();
    let new = mail.unread.len();
    let shelf = Shelf {
        at: place.path.clone(),
        find: look_for,
        field: tins.len() > FEW_TINS,
        all: (tins.len() > 1).then_some((all, new)),
        links,
    };
    let cards = cards(&tins, here_id, all, sealed.as_deref(), &mail_boxes, new);
    let rank = cards.iter().find(|card| card.here).map(|card| card.rank.clone()).unwrap_or_default();
    let many = cards.len() >= MANY_CARDS;
    let folded = tins.len() > 1 || !branches.is_empty();
    let button = list.name.clone();
    let finds = shelf.find.is_some();
    let branch_code = place.branch.clone();
    let class = match (&paper, tins.is_empty()) {
        (_, true) => "home mail mail-bare",
        (Some(paper), _) if !paper.by_itself => "home mail mail-opened",
        _ => "home mail",
    };
    Ok(view! {
        cx =>
        if lost.is_some() {
            (StatusCode::NOT_FOUND)
        }
        <main class=(class) data-mail="" data-copy-group="">
            <p class="mail-toast" role="status"></p>
            <div class="mail-top" data-mail-part="top">
                <h1>"Mail"</h1>
                if !cards.is_empty() {
                    <details class="mail-find" open=(search.is_some()) data-clear=(clear)>
                        <summary>
                            <span class="mail-find-open">icon(name: "search") <span class="visually-hidden">"Search"</span></span>
                            <span class="mail-find-close">icon(name: "close") <span class="visually-hidden">"Close search"</span></span>
                        </summary>
                        <form method="post" action="/mail/search" role="search">
                            <input type="hidden" name="at" value=(place.path.clone())>
                            if let Some(code) = branch_code {
                                <input type="hidden" name="branch" value=(code)>
                            }
                            <input type="search" name="q" value=(search.unwrap_or_default()) maxlength="100" placeholder="Name, TIN or form" aria-label="Search" autocomplete="off">
                        </form>
                    </details>
                }
            </div>
            if cards.is_empty() {
                if let Some(lost) = lost {
                    <p class="mail-lost">(lost)</p>
                }
                empty_state(picture: "mail", title: "No mail box yet", line: FIRST_DAY.to_owned(), button: Some(("Open My TINs", "/tins".to_owned())))
            } else {
                deck(cards: cards, many: many)
                if folded {
                    <details class=(if many { "mail-whose many" } else { "mail-whose" }) open=(finds) data-mail-part="whose">
                        <summary>
                            <span class="wide-only">(button)</span>
                            <span class="phone-only" data-mail-rank="">(rank)</span>
                            icon(name: "expand_more")
                        </summary>
                        <div class="mail-whose-panel">
                            <h2>"Whose mail?"</h2>
                            box_shelf(shelf: shelf.clone(), sheet: true)
                        </div>
                    </details>
                }
                <div class="mail-columns">
                    <nav class="mail-boxes" aria-label="Mail boxes" data-mail-part="boxes">
                        box_shelf(shelf: shelf, sheet: false)
                    </nav>
                    list_part(list: list)
                    letter_part(paper: paper)
                </div>
            }
        </main>
    })
}

/// The branch filter of the open box, when it has more than one branch. The
/// one over the letters keeps the `search` they are filtered by.
fn branch_links(here: Option<&Tin>, chosen: Option<&Branch>, path: &str, search: Option<&str>) -> Vec<BranchLink> {
    let Some(tin) = here.filter(|tin| tin.branches.len() > 1) else {
        return Vec::new();
    };
    let href = |code: Option<&str>| {
        let params: Vec<(&str, &str)> =
            [("branch", code), ("q", search)].into_iter().filter_map(|(key, value)| Some((key, value?))).collect();
        link(path, None, &params)
    };
    let every = BranchLink { href: href(None), label: "All branches".to_owned(), here: chosen.is_none() };
    let each = tin.branches.iter().map(|branch| BranchLink {
        href: href(Some(&branch.code)),
        label: branch.label.clone(),
        here: chosen.is_some_and(|chosen| chosen.profile_id == branch.profile_id),
    });
    std::iter::once(every).chain(each).collect()
}

/// The cards in the phone's order: all mail, the TINs with new letters, the
/// others, those without a box. The search stays on while a person swipes.
fn cards(tins: &[Tin], here: Option<Uuid>, all: bool, search: Option<&str>, mail_boxes: &str, new: usize) -> Vec<Card> {
    let params: Vec<(&str, &str)> = search.iter().map(|search| ("q", *search)).collect();
    let mut sorted: Vec<&Tin> = tins.iter().collect();
    sorted.sort_by_key(|tin| (tin.locked.is_some(), tin.new == 0));
    let mut cards = Vec::new();
    if tins.len() > 1 {
        cards.push(Card {
            href: link("/mail", None, &params),
            id: "all".to_owned(),
            name: "All mail".to_owned(),
            address: mail_boxes.to_owned(),
            letters: String::new(),
            hue: 0,
            new,
            locked: false,
            here: all,
            spoken: String::new(),
            rank: format!("All {} TINs", tins.len()),
        });
    }
    for (at, tin) in sorted.into_iter().enumerate() {
        cards.push(Card {
            href: link(&format!("/mail/{}", tin.id), None, &params),
            id: tin.id.to_string(),
            name: tin.name.clone(),
            address: if tin.locked.is_some() { "Not verified yet".to_owned() } else { tin.address.clone() },
            letters: two_letters(&tin.name),
            hue: tin.hue(),
            new: tin.new,
            locked: tin.locked.is_some(),
            here: here == Some(tin.id),
            spoken: String::new(),
            rank: format!("{} of {}", at + 1, tins.len()),
        });
    }
    let count = cards.len();
    if count > 1 {
        for (at, card) in cards.iter_mut().enumerate() {
            card.spoken = format!("{} of {count}", at + 1);
        }
    }
    cards
}

/// The letter `letter` of the box `tin`, with its own text.
async fn open_paper(
    cx: &Cx,
    account_id: Uuid,
    place: &Place,
    tin: &Tin,
    letter: &Letter,
    by_itself: bool,
    next: Option<String>,
) -> Result<Paper> {
    let raw = mail_box::original(&state(cx).db, &state(cx).config, account_id, letter.id)
        .await
        .map_err(fail)?
        .ok_or_else(gone)?;
    let (from, text) = read_mail(&raw);
    let words = Words::read(letter.form_type.as_deref(), letter.period.as_deref());
    let receipt = !letter.test && letter.bir_received_at.is_some() && words.about.is_some();
    let at = if receipt { letter.at() } else { letter.received_at };
    let lead = if letter.test { "A test letter for" } else { "The BIR has your" };
    let id = letter.id.to_string();
    Ok(Paper {
        id: letter.id,
        box_id: tin.id,
        by_itself,
        new: letter.is_new,
        test: letter.test,
        heading: words.heading(letter.test, receipt),
        large: words.about.clone().filter(|_| letter.test || receipt).map(|(form, period)| (lead, form, period.long())),
        receipt,
        full_time: words::full_time(at),
        near_time: words::near_time(at, OffsetDateTime::now_utc()),
        name: tin.name.clone(),
        tin: letter.tin().to_string(),
        branch: branch_of(tin, letter),
        // A test letter's own From says nothing: the server took it out.
        from: match (letter.test, letter.form_type.is_some()) {
            (true, true) => Some("Buwiz".to_owned()),
            (true, false) => Some("Your own address".to_owned()),
            (false, _) => from,
        },
        to: tin.address.clone(),
        text,
        original: query(cx, "original").as_deref() == Some("1"),
        see: place.with(&[("letter", id.as_str()), ("original", "1")]),
        hide: place.letter(letter.id),
        close: format!("{}#letter-{id}", place.with(&[])),
        next,
    })
}

/// Who sent a mail, and its text. Never its HTML, a link or a picture: the
/// page shows the text as text.
fn read_mail(raw: &[u8]) -> (Option<String>, String) {
    let Some(parsed) = mail_parser::MessageParser::default().parse(raw) else {
        return (None, String::new());
    };
    let from =
        parsed.from().and_then(|from| from.mailboxes().next()).and_then(|mailbox| mailbox.address().map(str::to_owned));
    let text = bir_mail::body_text(&parsed).map(|text| text.trim().to_owned()).unwrap_or_default();
    (from, text)
}

/// The number of new letters, of the box `of` or of `all`; nothing for none.
#[component]
pub(super) async fn new_count(new: usize, of: String) -> Result<impl View> {
    let short = if new > 99 { "99+".to_owned() } else { new.to_string() };
    Ok(view! {
        if new > 0 {
            <span class="mail-count" data-new-of=(of) data-count=(new.to_string())>
                <span aria-hidden="true">(short)</span>
                <span class="visually-hidden">(format!(" {new} new"))</span>
            </span>
        }
    })
}

/// The boxes with their filter: the left column, and what the button opens
/// on a smaller screen (`sheet`).
#[derive(Clone)]
struct Shelf {
    at: String,
    find: Option<String>,
    field: bool,
    /// The row "All mail" of more than one TIN: whether it is open, and its
    /// new letters.
    all: Option<(bool, usize)>,
    links: Vec<BoxLink>,
}

#[component]
async fn box_shelf(shelf: Shelf, sheet: bool) -> Result<impl View> {
    let (own, lent): (Vec<BoxLink>, Vec<BoxLink>) = shelf.links.into_iter().partition(|link| !link.lent);
    let empty = own.is_empty() && lent.is_empty();
    let all = shelf.all.filter(|_| shelf.find.is_none());
    let field = if sheet { "Name or TIN" } else { "Find a TIN" };
    let (none, hint) = if sheet { ("Nothing found", "Try another name or TIN.") } else { ("No TIN like that", "") };
    Ok(view! {
        <div class="mail-shelf" data-shelf="">
            if shelf.field {
                <form class="mail-shelf-find" method="post" action="/mail/search" role="search">
                    <input type="hidden" name="at" value=(shelf.at)>
                    <input type="search" name="find" value=(shelf.find.unwrap_or_default()) maxlength="100" placeholder=(field) aria-label=(field) autocomplete="off">
                </form>
            }
            if let Some((here, new)) = all {
                <a class="mail-box" href="/mail" data-shelf-all="" if here { aria-current="true" }>
                    <span class="mail-round mail-round-all" aria-hidden="true">(sign(INBOX))</span>
                    <span class="mail-box-name">
                        <b>"All mail"</b>
                        if sheet { <small>"Every TIN together"</small> }
                    </span>
                    new_count(new: new, of: "all".to_owned())
                </a>
            }
            box_group(title: "Your TINs", links: own)
            box_group(title: "Shared with you", links: lent)
            <div class="mail-shelf-none" data-shelf-none="" hidden=(!empty)>
                <h2>(none)</h2>
                <p>(hint)</p>
            </div>
        </div>
    })
}

#[component]
async fn box_group(title: &'static str, links: Vec<BoxLink>) -> Result<impl View> {
    Ok(view! {
        if !links.is_empty() {
            <section data-shelf-group="">
                <h2>(title)</h2>
                <ul>
                    for link in links {
                        box_row(row: link)
                    }
                </ul>
            </section>
        }
    })
}

#[component]
async fn box_row(row: BoxLink) -> Result<impl View> {
    let find = format!("{} {}", row.name.to_lowercase(), row.number);
    let round = format!("mail-round hue-{}", row.hue);
    Ok(view! {
        <li data-find=(find)>
            <a class="mail-box" href=(row.href) if row.here { aria-current="true" }>
                <span class=(round) aria-hidden="true">(row.letters)</span>
                <span class="mail-box-name">
                    <b>(row.name)</b>
                    if row.locked {
                        <small><span class="wide-only mono">(row.number)</span><span class="phone-only">"Not verified yet"</span></small>
                    } else {
                        <small class="mono">(row.number)</small>
                    }
                </span>
                if row.locked {
                    icon(name: "lock")
                    <span class="visually-hidden wide-only">"Not verified yet"</span>
                }
                new_count(new: row.new, of: row.id)
            </a>
            if !row.branches.is_empty() {
                branch_list(branches: row.branches, class: "mail-branches", every: "All branches")
            }
        </li>
    })
}

#[component]
async fn branch_list(branches: Vec<BranchLink>, class: &'static str, every: &'static str) -> Result<impl View> {
    Ok(view! {
        <ul class=(class) aria-label="Branch">
            for (at, branch) in branches.into_iter().enumerate() {
                <li>
                    <a href=(branch.href) if branch.here { aria-current="true" }>
                        (if at == 0 { every.to_owned() } else { branch.label })
                    </a>
                </li>
            }
        </ul>
    })
}

/// The phone's strip of cards, and its dots.
#[component]
async fn deck(cards: Vec<Card>, many: bool) -> Result<impl View> {
    let dots: Vec<bool> = cards.iter().map(|card| card.here).collect();
    let dots = if many || dots.len() < 2 { Vec::new() } else { dots };
    Ok(view! {
        <div class="mail-deck" data-mail-part="deck">
            <ul class="mail-cards" aria-label="Mail boxes">
                for card in cards {
                    mail_card(card: card)
                }
            </ul>
            if !dots.is_empty() {
                <p class="mail-dots" aria-hidden="true">
                    for on in dots {
                        <span class=(if on { "on" } else { "" })></span>
                    }
                </p>
            }
        </div>
    })
}

#[component]
async fn mail_card(card: Card) -> Result<impl View> {
    let all = card.id == "all";
    let look = if all { "mail-card mail-card-all".to_owned() } else { format!("mail-card hue-{}", card.hue) };
    let copy = (!all && !card.locked).then(|| card.address.clone());
    let copy_label = format!("Copy the address of {}", card.name);
    Ok(view! {
        <li class=(look) data-rank=(card.rank)>
            <a href=(card.href) if card.here { aria-current="true" }>
                <span class="mail-card-round" aria-hidden="true">
                    if all {
                        (sign(INBOX))
                    } else if card.locked {
                        icon(name: "lock")
                    } else {
                        (card.letters)
                    }
                </span>
                if card.new > 0 {
                    <span class="mail-card-new" data-new-of=(card.id) data-count=(card.new.to_string())>
                        (if card.new > 99 { "99+ new".to_owned() } else { format!("{} new", card.new) })
                    </span>
                }
                <b>(card.name)</b>
                <span class="mail-card-address">(card.address)</span>
                <span class="visually-hidden">(card.spoken)</span>
            </a>
            if let Some(address) = copy {
                <button type="button" aria-label=(copy_label) data-copy=(address.clone()) data-copied=(format!("Copied {address}")) hidden=(true)>
                    (sign(COPY))
                </button>
            }
        </li>
    })
}

#[component]
async fn list_part(list: List) -> Result<impl View> {
    let count = list.waiting.len();
    let strip = match (list.only_waiting, count) {
        (true, _) => "Back to the letters".to_owned(),
        (false, 1) => "1 return has no letter yet".to_owned(),
        (false, count) => format!("{count} returns have no letter yet"),
    };
    let class = match (list.all, list.only_waiting) {
        (true, true) => "mail-list all waits",
        (true, false) => "mail-list all",
        (false, true) => "mail-list waits",
        (false, false) => "mail-list",
    };
    // On a phone the returns without a letter stand in the list already.
    let empty_class = if count > 0 { "wide-only" } else { "" };
    let letters = !list.days.is_empty();
    let all = list.all;
    let under_class = if list.copy.is_some() { "mono" } else { "" };
    Ok(view! {
        <section class=(class) aria-label="Letters" data-mail-part="list">
            <div class="mail-list-head">
                <div>
                    <h2>(list.name)</h2>
                    <p class=(under_class)>(list.under)</p>
                </div>
                if let Some(address) = list.copy {
                    <button class="btn btn-ghost" type="button" data-copy=(address.clone()) data-copied=(format!("Copied {address}")) hidden=(true)>
                        (sign(COPY)) "Copy"
                    </button>
                }
            </div>
            if let Some((lost, here)) = list.lost {
                <p class="mail-lost" data-here=(here)>(lost)</p>
            }
            if let Some((search, all)) = list.search {
                <p class="mail-searched wide-only">
                    <span>"Letters with “" (search) "”"</span>
                    <a href=(all)>"Show all"</a>
                </p>
            }
            if !list.branches.is_empty() {
                branch_list(branches: list.branches, class: "mail-chips", every: "All")
            }
            if count > 0 {
                <a class="mail-strip" href=(list.strip)>
                    if list.only_waiting {
                        icon(name: "arrow_back")
                    } else {
                        icon(name: "schedule")
                    }
                    (strip)
                </a>
                <section class="mail-day mail-waiting">
                    <h3>"No letter yet"</h3>
                    <ul>
                        for row in list.waiting {
                            <li class="mail-row">
                                <span class="mail-clock" aria-hidden="true">icon(name: "schedule")</span>
                                <span class="mail-lines">
                                    <span class="mail-what">(row.what) if row.amended { " · amended" }</span>
                                    <span class="mail-who">(row.who)</span>
                                </span>
                                <span class="mail-when">(row.sent)</span>
                            </li>
                        }
                    </ul>
                </section>
            }
            for (day, rows) in list.days {
                <section class="mail-day">
                    <h3>(day)</h3>
                    <ul>
                        for row in rows {
                            letter_row(row: row, all: all)
                        }
                    </ul>
                </section>
            }
            if let Some(empty) = list.nothing {
                <div class=(empty_class)>
                    empty_state(picture: empty.picture, title: empty.title, line: empty.line, button: empty.button)
                </div>
            }
            if let Some(older) = list.older {
                <a class="mail-older" href=(older)>"Older letters"</a>
            } else if letters {
                <p class="mail-end">"Letters stay here for 400 days."</p>
            }
        </section>
    })
}

#[component]
async fn letter_row(row: Row, all: bool) -> Result<impl View> {
    let id = row.id.to_string();
    Ok(view! {
        <li id=(format!("letter-{id}"))>
            <a class=(if row.new { "mail-row new" } else { "mail-row" }) href=(row.href) data-letter=(id) data-box=(row.box_id.to_string()) if row.open { aria-current="true" }>
                <span class="mail-dot" aria-hidden="true"></span>
                <span class="mail-lines">
                    if row.new {
                        <span class="visually-hidden" data-new-word="">"New: "</span>
                    }
                    <span class="mail-what">
                        (row.what)
                        if row.amended { " · amended" }
                        if row.test_mark && all { <span class="wide-only">" · test letter"</span> }
                    </span>
                    <span class="mail-who">
                        if row.clock_line {
                            <span class="wide-only">(row.clock.clone())</span>
                            <span class="phone-only">(row.who)</span>
                        } else {
                            (row.who)
                        }
                        if row.test_mark && all {
                            <span class="phone-only">" · test letter"</span>
                        } else if row.test_mark {
                            " · test letter"
                        }
                    </span>
                </span>
                <span class="mail-when">
                    <span class="wide-only">(row.date)</span>
                    <span class="phone-only">(row.clock)</span>
                </span>
                <span class="mail-read">icon(name: "check") <span class="visually-hidden">"read"</span></span>
            </a>
        </li>
    })
}

/// A picture, two lines and a button where there is nothing to list.
#[component]
async fn empty_state(
    picture: &'static str,
    title: &'static str,
    line: String,
    button: Option<(&'static str, String)>,
) -> Result<impl View> {
    Ok(view! {
        <div class="mail-nothing">
            <span class="mail-nothing-picture">icon(name: picture)</span>
            <h2>(title)</h2>
            <p>(line)</p>
            if let Some((label, href)) = button {
                <a class="btn btn-solid" href=(href)>(label)</a>
            }
        </div>
    })
}

#[component]
async fn letter_part(paper: Option<Paper>) -> Result<impl View> {
    let class = match &paper {
        Some(paper) if paper.by_itself => "mail-letter by-itself",
        Some(_) => "mail-letter",
        None => "mail-letter no-letter",
    };
    Ok(view! {
        <section class=(class) aria-label="Letter" data-mail-part="letter">
            if let Some(paper) = paper {
                paper_view(paper: paper)
            } else {
                <div class="mail-nothing">
                    <span class="mail-nothing-picture">icon(name: "mail")</span>
                    <p>"Pick a letter"</p>
                </div>
            }
        </section>
    })
}

#[component]
async fn paper_view(paper: Paper) -> Result<impl View> {
    let class = match (paper.original, paper.test) {
        (true, true) => "mail-paper original test",
        (true, false) => "mail-paper original",
        (false, true) => "mail-paper test",
        (false, false) => "mail-paper",
    };
    let (seal, tag_icon) = if paper.test { ("science", "science") } else { ("check", "verified_user") };
    let full_time = paper.full_time.clone();
    let has_large = paper.large.is_some();
    let test = paper.test;
    let marked = paper.new && paper.by_itself;
    Ok(view! {
        <article class=(class) data-paper=(paper.id.to_string()) data-box=(paper.box_id.to_string()) data-unseen=(marked.then_some(""))>
            <div class="mail-paper-bar">
                <a class="mail-close" href=(paper.close) data-mail-close="">icon(name: "close") <span class="visually-hidden">"Close"</span></a>
                <div class="mail-views" role="group" aria-label="View">
                    <a href=(paper.hide.clone()) data-view="short" if !paper.original { aria-current="true" }>"Short"</a>
                    <a href=(paper.see.clone()) data-view="original" if paper.original { aria-current="true" }>"Original"</a>
                </div>
                if let Some(next) = paper.next {
                    <a class="mail-next" href=(next) data-mail-next="">icon(name: "arrow_forward") <span class="visually-hidden">"Next letter"</span></a>
                } else {
                    <span class="mail-next off" aria-hidden="true">icon(name: "arrow_forward")</span>
                }
            </div>
            <div class="mail-short">
                <span class="mail-seal" aria-hidden="true">icon(name: seal)</span>
                <h2 tabindex="-1" data-mail-heading="">
                    if let Some((lead, form, time)) = paper.large {
                        <span class="phone-only">
                            <span class="mail-lead">(lead) " "</span>
                            <span class="mail-form">(form) " "</span>
                            <span class="mail-time">(time)</span>
                        </span>
                    }
                    <span class=(if has_large { "wide-only" } else { "mail-plain" })>(paper.heading)</span>
                </h2>
                <p class="mail-tag">
                    icon(name: tag_icon)
                    if test {
                        <span class="wide-only">"Test letter, not from the BIR"</span>
                        <span class="phone-only">"Test, not from the BIR"</span>
                    } else {
                        "From the BIR, checked"
                    }
                </p>
                <dl>
                    <div><dt>"For"</dt><dd>(paper.name)</dd></div>
                    <div><dt>"TIN"</dt><dd class="mono">(paper.tin)</dd></div>
                    <div><dt>"Branch"</dt><dd>(paper.branch)</dd></div>
                    <div class="mail-came">
                        <dt>
                            if paper.receipt {
                                <span class="wide-only">"BIR got it"</span>
                                <span class="phone-only">"Received"</span>
                            } else {
                                "Came in"
                            }
                        </dt>
                        <dd>
                            <span class="wide-only">(paper.full_time)</span>
                            <span class="phone-only">(paper.near_time)</span>
                        </dd>
                    </div>
                </dl>
            </div>
            <div class="mail-buttons">
                <a class="btn btn-ghost mail-see" href=(paper.see) data-view="original">icon(name: "mail") "See the original"</a>
                <a class="btn btn-ghost mail-hide" href=(paper.hide) data-view="short">icon(name: "mail") "Hide the original"</a>
                <button class="btn btn-ghost mail-print" type="button" data-mail-print="" hidden=(true)>(sign(PRINT)) "Print or save"</button>
                <button class="btn btn-solid mail-share" type="button" data-mail-share="" hidden=(true)>(sign(SHARE)) "Share"</button>
            </div>
            <div class="mail-original">
                <dl>
                    if let Some(from) = paper.from {
                        <div><dt>"From"</dt><dd>(from)</dd></div>
                    }
                    <div><dt>"To"</dt><dd>(paper.to)</dd></div>
                    <div class="mail-date"><dt>"Date"</dt><dd>(full_time)</dd></div>
                </dl>
                <div class="mail-text" data-mail-text="">(paper.text)</div>
            </div>
        </article>
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_marker_comes_back_as_it_went() {
        let at = OffsetDateTime::from_unix_timestamp_nanos(1_796_900_040_123_456_000).unwrap();
        let id = Uuid::from_u128(7);
        assert_eq!(read_cursor(&cursor((at, id))), Some((at, id)));
        for raw in ["", "1", "x.y", "99999999999999999999999.00000000-0000-0000-0000-000000000007", "-99999999999999.7"]
        {
            assert_eq!(read_cursor(raw), None, "{raw}");
        }
    }

    #[test]
    fn a_mails_text_is_only_its_text() {
        let raw = b"From: BIR <no-reply@example.test>\r\nContent-Type: text/plain\r\n\r\n<b>Hi</b>\r\nthere\r\n";
        let (from, text) = read_mail(raw);
        assert_eq!(from.as_deref(), Some("no-reply@example.test"));
        assert!(text.starts_with("<b>Hi</b>") && text.ends_with("there"));
    }

    #[test]
    fn a_tin_has_a_number_and_two_letters() {
        assert_eq!(number("000123453"), "000-123-453");
        assert_eq!(two_letters("Dela Paz Catering"), "DP");
        assert_eq!(two_letters("(Reyes) Hardware"), "RH");
    }
}
