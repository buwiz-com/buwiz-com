//! D44: reading and checking the BIR's confirmation mail as it arrived
//! (docs/design/1.0.1-account-profiles.md §9, relay-protocol.md §11). The
//! header checks and the candidate filter need no key; the DKIM key lookup
//! is the only part that is not pure, and it goes through [`Checker`]'s key
//! source, so a test never reaches DNS.
//!
//! The BIR's lines (`File name:`, the receipt date and time) are read only
//! from the signed body, each label at most once: a label on more than one
//! line reads as not readable, so text echoed from a return can never add
//! a line that wins.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mail_auth::crypto::Algorithm;
use mail_auth::dkim::record::VerifySignature;
use mail_auth::dkim::{DkimError, DomainKey, Signature};
use mail_auth::dns::TxtRecordParser;
use mail_auth::hickory_resolver::config::{ResolverConfig, ResolverOpts};
use mail_auth::hickory_resolver::proto::rr::RData;
use mail_auth::{
    AuthenticatedMessage, DkimResult, DnsCache, MessageAuthenticator, NoCache, Parameters, ResolverCache, TxtRecord,
};
use rsa::RsaPublicKey;
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use time::{Date, Duration, Month, OffsetDateTime, Time};

use crate::account::tin::Tin;
use crate::filing::submissions;
use crate::uptime::keys::MANILA;

/// How old a mail's `Date` may be when the mail server accepts the mail
/// (D44): its sender tries again for some days when a mail does not get
/// through.
const MAX_AGE: Duration = Duration::days(7);

/// What a push's raw mail reads as.
pub enum Answer {
    /// D44 accepted it: a candidate signature verified.
    Accepted(Box<Accepted>),
    /// A refusal: not the BIR's mail (D44). The answer waits for the
    /// repeat check (relay-protocol.md §11.2).
    NotBir,
    /// A key lookup failed for now: the push answers `503 try_later`.
    TryLater,
}

/// An accepted mail: the repeat key and the BIR's lines.
pub struct Accepted {
    /// The accepted signature's decoded `b=` bytes: the repeat key and
    /// the stored `signature` (D45).
    pub signature: Vec<u8>,
    /// The decoded `b=` of every signature that counts, each once, the
    /// accepted one first: all are stored, so a mail signed twice repeats
    /// under either (D45).
    pub signatures: Vec<Vec<u8>>,
    /// The accepted signature's `d=` (`bir.gov.ph` when it counts).
    pub signing_domain: String,
    /// The BIR's lines, read from the signed body.
    pub lines: Lines,
}

/// The BIR's lines as read, each label at most once.
pub struct Lines {
    /// The text after `File name:` on the first such line, trimmed; none
    /// when the label is missing.
    pub file_name: Option<String>,
    /// The file name read as `{TIN}-{form}-{period}`, or none when the
    /// label is missing, unreadable or repeated (D44: nine digits
    /// included).
    pub name: Option<FileName>,
    /// The BIR's receipt minute in Manila time, or none when either line
    /// is missing, unreadable or repeated.
    pub bir_received_at: Option<OffsetDateTime>,
}

/// A file name that reads (D44).
pub struct FileName {
    /// The TIN as read: root and 5-digit branch.
    pub tin: Tin,
    pub form_type: String,
    pub period: String,
}

/// The answer one key name gives.
#[derive(Clone)]
pub enum KeyAnswer {
    /// TXT records as pushed, each with its character strings joined.
    Found(Vec<Vec<u8>>),
    /// NXDOMAIN or no TXT data: a final answer.
    NotFound,
    /// A lookup that failed for now (a timeout, SERVFAIL).
    Failed,
}

/// The DKIM checker held in state: the authenticator and the key source.
/// Production's source is system DNS; a test's is a fixed map on an
/// authenticator with no name servers, so any query mail-auth makes on
/// its own fails inside the process.
pub struct Checker {
    authenticator: MessageAuthenticator,
    keys: Keys,
}

enum Keys {
    Dns,
    Fixed(HashMap<String, KeyAnswer>),
}

impl Checker {
    /// The production checker, on system DNS.
    pub fn system() -> anyhow::Result<Self> {
        Ok(Self { authenticator: MessageAuthenticator::new_system_conf()?, keys: Keys::Dns })
    }

    /// A test checker: `keys` answers every lookup, and the authenticator
    /// has no name servers.
    pub fn for_tests(keys: HashMap<String, KeyAnswer>) -> Self {
        let authenticator =
            MessageAuthenticator::new(ResolverConfig::from_parts(None, vec![], vec![]), ResolverOpts::default())
                .expect("a resolver without name servers builds");
        Self { authenticator, keys: Keys::Fixed(keys) }
    }
}

/// The TXT-only DNS cache of one push, fresh each time so nothing in it
/// goes stale. Only the keys this module measured go in, so `verify_dkim`
/// asks DNS for no key.
pub struct TxtCache(Mutex<HashMap<Box<str>, (TxtRecord, Instant)>>);

impl Default for TxtCache {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

impl ResolverCache<Box<str>, TxtRecord> for TxtCache {
    fn get<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        let map = self.0.lock().unwrap();
        let (value, expires) = map.get(name)?;
        (*expires > Instant::now()).then(|| value.clone())
    }

    fn remove<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.0.lock().unwrap().remove(name).map(|(value, _)| value)
    }

    fn insert(&self, key: Box<str>, value: TxtRecord, valid_until: Instant) {
        self.0.lock().unwrap().insert(key, (value, valid_until));
    }
}

pub struct Caches {
    txt: TxtCache,
}

impl DnsCache for Caches {
    type Txt = TxtCache;
    type Mx = NoCache;
    type Ipv4 = NoCache;
    type Ipv6 = NoCache;
    type Ptr = NoCache;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(&self.txt)
    }
    fn mx(&self) -> Option<&Self::Mx> {
        None
    }
    fn ipv4(&self) -> Option<&Self::Ipv4> {
        None
    }
    fn ipv6(&self) -> Option<&Self::Ipv6> {
        None
    }
    fn ptr(&self) -> Option<&Self::Ptr> {
        None
    }
}

/// Whose mail counts for an address: the BIR's, or for a test TIN the one
/// tester's (D53). The receiver of the mail boxes has the same rule.
#[derive(Clone, Copy)]
pub struct Sender<'a> {
    pub address: &'a str,
    domain: &'a str,
    /// Whether the signature must also cover the headers that say how the
    /// text is to be read.
    signs_content: bool,
}

impl<'a> Sender<'a> {
    /// The BIR's address for its confirmations.
    pub const BIR: Sender<'static> =
        Sender { address: "ebirforms-noreply@bir.gov.ph", domain: "bir.gov.ph", signs_content: true };

    /// The tester of the test TINs, or none when `address` is not one plain
    /// address, or is the BIR's. Everyday mail services do not sign the
    /// content headers, so a test letter need not have them signed.
    pub fn tester(address: &'a str) -> Option<Self> {
        let (local, domain) = address.split_once('@')?;
        let made_of = |text: &str, also: &[u8]| {
            !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || also.contains(&byte))
        };
        let whole = domain.contains('.') && !domain.starts_with(['.', '-']) && !domain.ends_with(['.', '-']);
        (whole && made_of(local, b"._+-") && made_of(domain, b".-") && !domain.eq_ignore_ascii_case(Sender::BIR.domain))
            .then_some(Self { address, domain, signs_content: false })
    }
}

/// A DKIM signature that can count for `sender`'s mail (D44): `d=` is
/// exactly the sender's domain as DNS names compare, the algorithm is
/// `rsa-sha256` or `ed25519-sha256` (never `rsa-sha1`, RFC 8301), there
/// is no `l=` tag, and `h=` covers `From`, `To` and `Date`, plus, for the
/// BIR, `Content-Type` and `Content-Transfer-Encoding` when the mail has
/// them.
pub fn candidate(signature: &Signature, sender: &Sender<'_>, has_content_type: bool, has_cte: bool) -> bool {
    if !signature.d.eq_ignore_ascii_case(sender.domain) {
        return false;
    }
    if !matches!(signature.a, Algorithm::RsaSha256 | Algorithm::Ed25519Sha256) {
        return false;
    }
    if signature.l != 0 {
        return false;
    }
    let has = |name: &str| signature.h.iter().any(|signed| signed.eq_ignore_ascii_case(name));
    if !has("from") || !has("to") || !has("date") {
        return false;
    }
    if !sender.signs_content {
        return true;
    }
    if has_content_type && !has("content-type") {
        return false;
    }
    if has_cte && !has("content-transfer-encoding") {
        return false;
    }
    true
}

/// The strength D44 asks of a key record, measured on the record's own
/// bytes: `k=rsa` (or no `k=`) whose `p=` decodes, as SubjectPublicKeyInfo
/// or PKCS#1, to a modulus of 2048 bits or more, or `k=ed25519` with a
/// 32-byte key.
fn strong_enough(record: &[u8]) -> bool {
    let text = match std::str::from_utf8(record) {
        Ok(text) => text,
        Err(_) => return false,
    };
    let mut kind = "rsa";
    let mut p = None;
    for tag in text.split(';') {
        let tag = tag.trim();
        if let Some((name, value)) = tag.split_once('=') {
            match name.trim().to_ascii_lowercase().as_str() {
                "k" => kind = value.trim(),
                "p" => p = Some(value.trim()),
                _ => {}
            }
        }
    }
    let Some(p) = p else { return false };
    // Decoded as mail-auth's own DomainKey::parse reads it, so the bytes
    // measured are the bytes verified: lenient skips ASCII whitespace and
    // accepts a missing pad.
    let Ok(key) = encodify::base64::LENIENT.decode(p) else { return false };
    match kind.to_ascii_lowercase().as_str() {
        "rsa" => {
            let key = RsaPublicKey::from_public_key_der(&key).or_else(|_| RsaPublicKey::from_pkcs1_der(&key));
            match key {
                Ok(key) => key.n().bits() >= 2048,
                Err(_) => false,
            }
        }
        "ed25519" => key.len() == 32,
        _ => false,
    }
}

/// The first record `DomainKey` accepts, when it is strong enough: the key
/// measured is the key used.
fn domain_key(records: &[Vec<u8>]) -> Option<DomainKey> {
    for record in records {
        if let Ok(key) = DomainKey::parse(record) {
            return strong_enough(record).then_some(key);
        }
    }
    None
}

/// One name's key records, from the checker's source. Production joins
/// each TXT record's strings as mail-auth's own `query_txt` does.
async fn lookup(checker: &Checker, name: &str) -> KeyAnswer {
    match &checker.keys {
        Keys::Fixed(map) => map.get(name).cloned().unwrap_or(KeyAnswer::NotFound),
        Keys::Dns => {
            use mail_auth::hickory_resolver::proto::rr::Name;
            let Ok(name) = Name::from_str_relaxed(name) else { return KeyAnswer::NotFound };
            match checker.authenticator.resolver().txt_lookup(name).await {
                Ok(lookup) => {
                    let mut entry = Vec::new();
                    for record in lookup.answers() {
                        if let RData::TXT(txt) = &record.data {
                            let mut data = Vec::new();
                            for chunk in txt.txt_data.iter() {
                                data.extend_from_slice(chunk);
                            }
                            entry.push(data);
                        }
                    }
                    if entry.is_empty() { KeyAnswer::NotFound } else { KeyAnswer::Found(entry) }
                }
                Err(error) => {
                    if error.is_no_records_found() {
                        KeyAnswer::NotFound
                    } else {
                        KeyAnswer::Failed
                    }
                }
            }
        }
    }
}

/// The decoded `b=` of every DKIM-Signature the mail carries for
/// `sender`'s domain, no key needed: a repeat's stored signature is one of
/// these even when the mail can no longer verify (the key record gone,
/// the signature's own `x=` passed).
pub fn signatures(raw: &[u8], sender: &Sender<'_>) -> Vec<Vec<u8>> {
    let Some(parsed) = mail_parser::MessageParser::default().parse(raw) else { return Vec::new() };
    let mut out = Vec::new();
    for header in parsed.root_part().headers().iter() {
        if !header.name().as_str().eq_ignore_ascii_case("dkim-signature") {
            continue;
        }
        let value = String::from_utf8_lossy(header.raw_value());
        let mut domain = None;
        let mut b = None;
        for tag in value.split(';') {
            let tag = tag.trim();
            if let Some((name, content)) = tag.split_once('=') {
                match name.trim().to_ascii_lowercase().as_str() {
                    "d" => domain = Some(content.trim().to_owned()),
                    "b" => b = Some(content.split_whitespace().collect::<String>()),
                    _ => {}
                }
            }
        }
        if domain.is_some_and(|domain| domain.eq_ignore_ascii_case(sender.domain))
            && let Some(b) = b
            && let Ok(decoded) = encodify::base64::LENIENT.decode(b)
        {
            out.push(decoded);
        }
    }
    out
}

/// D44's check of the raw mail: the header checks and the candidate
/// filter first, the keys after, the verification last. The BIR's lines
/// are read only when a candidate verifies.
pub async fn check(
    checker: &Checker,
    raw: &[u8],
    sender: &Sender<'_>,
    envelope_to: &str,
    received_at: OffsetDateTime,
) -> Answer {
    let Some(parsed) = mail_parser::MessageParser::default().parse(raw) else { return Answer::NotBir };
    let mut message = AuthenticatedMessage::from_parsed(&parsed, raw, true);

    // Headers, no key needed. Names compare without regard to case; the
    // addresses come from the structured parse.
    let root = parsed.root_part();
    let count =
        |name: &str| root.headers().iter().filter(|header| header.name().as_str().eq_ignore_ascii_case(name)).count();
    let (froms, tos, dates, cts, ctes) =
        (count("from"), count("to"), count("date"), count("content-type"), count("content-transfer-encoding"));
    if froms != 1 || tos != 1 || dates != 1 || cts > 1 || ctes > 1 {
        return Answer::NotBir;
    }
    let one_address = |list: Option<mail_parser::AddressList<'_>>, want: &str| {
        list.is_some_and(|list| {
            let mut mailboxes = list.mailboxes();
            mailboxes.next().is_some()
                && mailboxes.next().is_none()
                && list
                    .mailboxes()
                    .next()
                    .and_then(|mailbox| mailbox.address())
                    .is_some_and(|address| address.eq_ignore_ascii_case(want))
        })
    };
    if !one_address(parsed.from(), sender.address) || !one_address(parsed.to(), envelope_to) {
        return Answer::NotBir;
    }
    let Some(date) = parsed.date() else { return Answer::NotBir };
    let date = date.to_timestamp();
    let accepted = received_at.unix_timestamp();
    if date < accepted - MAX_AGE.whole_seconds() || date > accepted + 3_600 {
        return Answer::NotBir;
    }

    // Candidates, no key needed. With none, no key is fetched.
    let (has_ct, has_cte) = (cts == 1, ctes == 1);
    let candidates: Vec<String> = message
        .dkim_signatures()
        .iter()
        .filter(|header| candidate(&header.header, sender, has_ct, has_cte))
        .map(|header| header.header.domain_key())
        .collect();
    if candidates.is_empty() {
        return Answer::NotBir;
    }

    // Keys. Each candidate's record is measured on its own bytes and the
    // same bytes fill the cache, so the key measured is the key used. All
    // lookups together have 10 seconds; a timeout fails for now.
    let caches = Caches { txt: TxtCache::default() };
    let mut any_failed = false;
    let lookups = async {
        for name in &candidates {
            if caches.txt.get(name.as_str()).is_some() {
                continue;
            }
            match lookup(checker, name).await {
                KeyAnswer::Found(records) => {
                    if let Some(key) = domain_key(&records) {
                        caches.txt.insert(
                            name.as_str().into(),
                            TxtRecord::DomainKey(Arc::new(key)),
                            Instant::now() + Duration::minutes(5),
                        );
                    }
                }
                KeyAnswer::NotFound => {}
                KeyAnswer::Failed => any_failed = true,
            }
        }
    };
    if tokio::time::timeout(std::time::Duration::from_secs(10), lookups).await.is_err() {
        any_failed = true;
    }

    // Only candidates whose key is in the cache stay, so mail-auth asks
    // DNS for no key. The report and ATPS lookups it can still make fail
    // inside the process on a test's no-server authenticator; the tests
    // use neither tag.
    message.retain_dkim_signatures(|signature| {
        if candidate(signature, sender, has_ct, has_cte) && caches.txt.get(signature.domain_key().as_str()).is_some() {
            Ok(())
        } else {
            Err(DkimError::UnsupportedKeyType)
        }
    });
    let outputs = checker.authenticator.verify_dkim(Parameters::new(&message).with_cache(&caches)).await;
    let passed: Vec<&Signature> = outputs
        .iter()
        .filter(|output| output.result() == &DkimResult::Pass)
        .filter_map(|output| output.signature())
        .filter(|signature| candidate(signature, sender, has_ct, has_cte))
        .collect();
    if let Some(first) = passed.first() {
        // A signature header given twice verifies twice: its bytes count
        // once, as each is stored under a unique key.
        let mut signatures: Vec<Vec<u8>> = Vec::with_capacity(passed.len());
        for signature in &passed {
            if !signatures.contains(&signature.b) {
                signatures.push(signature.b.clone());
            }
        }
        return Answer::Accepted(Box::new(Accepted {
            signature: first.b.clone(),
            signatures,
            signing_domain: first.d.clone(),
            lines: read_lines(&parsed),
        }));
    }
    if any_failed { Answer::TryLater } else { Answer::NotBir }
}

/// The signed body's text: the mail's own text or, in a multipart mail,
/// its first `text/plain` part, else its first `text/html` part read as
/// text, each decoded as its `Content-Type` and `Content-Transfer-Encoding`
/// say.
pub(crate) fn body_text<'x>(parsed: &'x mail_parser::Message<'x>) -> Option<std::borrow::Cow<'x, str>> {
    // D44's order: the first text/plain part, else the first text/html
    // part read as text. mail-parser's text-body list skips non-text
    // parts and converts HTML as its own conversion does.
    let root = parsed.root();
    root.text_body()
        .find(|part| matches!(part.kind(), mail_parser::PartKind::Text))
        .and_then(|part| part.text())
        .or_else(|| root.text_bodies().next())
}

/// The BIR's lines from the signed body, each label read at most once: a
/// label on more than one line reads as not readable.
pub fn read_lines(parsed: &mail_parser::Message<'_>) -> Lines {
    let text = body_text(parsed);
    let mut file_names = Vec::new();
    let mut dates = Vec::new();
    let mut times = Vec::new();
    if let Some(text) = &text {
        for line in text.lines() {
            let line = line.trim();
            for (label, into) in [
                ("File name:", &mut file_names),
                ("Date received by BIR:", &mut dates),
                ("Time received by BIR:", &mut times),
            ] {
                if let Some(rest) = line.strip_prefix(label) {
                    into.push(rest.trim().to_owned());
                }
            }
        }
    }
    let file_name = file_names.first().cloned();
    let name = if file_names.len() == 1 { read_file_name(&file_names[0]) } else { None };
    let bir_received_at = match (dates.len(), times.len()) {
        (1, 1) => read_received(&dates[0], &times[0]),
        _ => None,
    };
    Lines { file_name, name, bir_received_at }
}

/// `File name:`'s text as `{TIN}-{form}-{period}`: a final `.xml` (any
/// case) and a trailing `#…#` part dropped, 12 or 14 digits, and the form
/// and period `submissions::parse_filename` takes.
pub fn read_file_name(text: &str) -> Option<FileName> {
    let mut rest = text.trim();
    // Byte-safe: when the last four bytes are `.xml`, len - 4 is a char
    // boundary.
    let bytes = rest.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".xml") {
        rest = rest[..rest.len() - 4].trim_end();
    }
    if rest.ends_with('#')
        && let Some(at) = rest.find('#')
    {
        rest = rest[..at].trim_end();
    }
    let mut parts = rest.splitn(3, '-');
    let (Some(digits), Some(form_type), Some(period)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    if !matches!(digits.len(), 12 | 14) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !submissions::form_part(form_type) || !submissions::period_part(period) {
        return None;
    }
    let tin = Tin::parse_any(&digits[..9], &digits[9..]).ok()?;
    Some(FileName { tin, form_type: form_type.to_owned(), period: period.to_owned() })
}

/// ASCII digits only, read as a number: `str::parse` would also take a
/// leading `+`.
fn digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The receipt minute: `3 November 2026` and `10:43 AM`, in Manila time.
/// `12:xx AM` is 00:xx.
pub fn read_received(date: &str, time: &str) -> Option<OffsetDateTime> {
    let months = [
        ("january", Month::January),
        ("february", Month::February),
        ("march", Month::March),
        ("april", Month::April),
        ("may", Month::May),
        ("june", Month::June),
        ("july", Month::July),
        ("august", Month::August),
        ("september", Month::September),
        ("october", Month::October),
        ("november", Month::November),
        ("december", Month::December),
    ];
    let mut date_parts = date.split_whitespace();
    let (Some(day), Some(month), Some(year), None) =
        (date_parts.next(), date_parts.next(), date_parts.next(), date_parts.next())
    else {
        return None;
    };
    let day: u8 = digits(day)?;
    let month = months.iter().find(|(name, _)| *name == month.to_ascii_lowercase())?.1;
    let year: i32 = digits(year)?;
    let date = Date::from_calendar_date(year, month, day).ok()?;

    let time = time.trim();
    let mut parts = time.split_whitespace();
    let (Some(clock), Some(half), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let (hour, minute) = clock.split_once(':')?;
    let hour: u8 = digits(hour)?;
    let minute: u8 = digits(minute)?;
    if !(1..=12).contains(&hour) || minute > 59 {
        return None;
    }
    let hour24 = match (hour, half.to_ascii_uppercase().as_str()) {
        (12, "AM") => 0,
        (h, "AM") => h,
        (12, "PM") => 12,
        (h, "PM") => h + 12,
        _ => return None,
    };
    let time = Time::from_hms(hour24, minute, 0).ok()?;
    Some(date.with_time(time).assume_offset(MANILA))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn signature(domain: &str, algorithm: Algorithm, l: u64, h: &[&str]) -> Signature {
        Signature {
            d: domain.to_owned(),
            a: algorithm,
            l,
            h: h.iter().map(|name| (*name).to_owned()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_file_name_reader_takes_12_and_14_digits_with_and_without_the_hash_part() {
        for (text, root, branch, form, period) in [
            ("123456789001-1601Cv2018-102026.xml", "123456789", "00001", "1601Cv2018", "102026"),
            ("12345678900001-1601Cv2018-102026.xml", "123456789", "00001", "1601Cv2018", "102026"),
            ("123456789001-1601Cv2018-102026#you@example.com#.xml", "123456789", "00001", "1601Cv2018", "102026"),
            ("123456789001-1601Cv2018-102026#you@example.com#", "123456789", "00001", "1601Cv2018", "102026"),
            ("123456789001-1601Cv2018-102026.XML", "123456789", "00001", "1601Cv2018", "102026"),
            ("123456789001-1601C-102026", "123456789", "00001", "1601C", "102026"),
            // The longest title number of a 1606 or 1706.
            (
                "12345678900001-1706-06152025_ABCDEFGHIJ1234567890.xml",
                "123456789",
                "00001",
                "1706",
                "06152025_ABCDEFGHIJ1234567890",
            ),
        ] {
            let name = read_file_name(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(
                (name.tin.root(), name.tin.branch(), name.form_type.as_str(), name.period.as_str()),
                (root, branch, form, period),
                "{text}"
            );
        }
        // Nine digits, a bad form and everything else unreadable: none.
        for bad in [
            "123456789-1601Cv2018-102026.xml",
            "123456789001-1601C v2018-102026.xml",
            "123456789001--102026.xml",
            "123456789001-1601C-.xml",
            "1234567890011601Cv2018-102026.xml",
            "not-a-file-name.xml",
            "\u{20ac}ab",
            "x#\u{fc}\u{20ac}\u{e9}#",
            "123456789001-1601Cv2018",
            "12345678900001-1706-06152025_ABCDEFGHIJ12345678901.xml",
            "",
        ] {
            assert!(read_file_name(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_receipt_minute_reads_english_months_and_a_12_hour_clock_in_manila() {
        let at = read_received("3 November 2026", "10:43 AM").unwrap();
        assert_eq!(at.unix_timestamp(), 1_793_673_780); // 2026-11-03 02:43:00 UTC
        // Whitespace of any width between the clock and AM/PM.
        assert_eq!(read_received("3 November 2026", "10:43\u{a0}AM").unwrap(), at);
        assert_eq!(read_received("3 November 2026", "10:43  AM").unwrap(), at);
        // A sign is not a digit.
        for (date, time) in [
            ("+3 November 2026", "10:43 AM"),
            ("3 November +2026", "10:43 AM"),
            ("3 November 2026", "+10:43 AM"),
            ("3 November 2026", "10:+43 AM"),
        ] {
            assert_eq!(read_received(date, time), None, "{date} {time}");
        }
        assert_eq!(at.offset().as_hms(), (8, 0, 0));
        let ten_pm = read_received("3 November 2026", "10:43 PM").unwrap();
        assert_eq!(ten_pm - at, Duration::hours(12));
        // 12:xx AM is 00:xx; 12:xx PM is noon.
        assert_eq!(
            read_received("3 November 2026", "12:00 AM").unwrap() - at,
            Duration::hours(-10) - Duration::minutes(43)
        );
        assert_eq!(
            read_received("3 November 2026", "12:00 PM").unwrap() - at,
            Duration::hours(1) + Duration::minutes(17)
        );
        assert_eq!(read_received("13 December 2025", "1:05 AM").unwrap().offset().as_hms(), (8, 0, 0));
        for (date, time) in [
            ("November 3 2026", "10:43 AM"),
            ("3 Nobember 2026", "10:43 AM"),
            ("3 November 2026 4", "10:43 AM"),
            ("3 November", "10:43 AM"),
            ("3 November 2026", "10:43"),
            ("3 November 2026", "10:43 XM"),
            ("3 November 2026", "25:43 AM"),
            ("3 November 2026", "10:60 AM"),
            ("3 November 2026", "0:43 AM"),
        ] {
            assert!(read_received(date, time).is_none(), "{date} / {time}");
        }
    }

    #[test]
    fn the_candidate_filter() {
        let counts = |signature: &Signature, has_ct, has_cte| candidate(signature, &Sender::BIR, has_ct, has_cte);
        let sha256 = Algorithm::RsaSha256;
        let ed25519 = Algorithm::Ed25519Sha256;
        let all = &["From", "To", "Date", "Content-Type", "Content-Transfer-Encoding"];
        // The BIR's own domain passes, either algorithm, case ignored.
        assert!(counts(&signature("bir.gov.ph", sha256, 0, all), true, true));
        assert!(counts(&signature("BIR.gov.PH", ed25519, 0, all), true, true));
        // Without Content-Type or CTE on the mail, h= need not name them.
        assert!(counts(&signature("bir.gov.ph", sha256, 0, &["From", "To", "Date"]), false, false));
        // A subdomain does not count.
        assert!(!counts(&signature("mail.bir.gov.ph", sha256, 0, all), true, true));
        // rsa-sha1 never counts.
        assert!(!counts(&signature("bir.gov.ph", Algorithm::RsaSha1, 0, all), true, true));
        // An l= tag drops it.
        assert!(!counts(&signature("bir.gov.ph", sha256, 1, all), true, true));
        // h= missing To, or a Content-Type the mail has.
        assert!(!counts(
            &signature("bir.gov.ph", sha256, 0, &["From", "Date", "Content-Type", "Content-Transfer-Encoding"]),
            true,
            true
        ));
        assert!(!counts(
            &signature("bir.gov.ph", sha256, 0, &["From", "To", "Date", "Content-Transfer-Encoding"]),
            true,
            true
        ));
        assert!(!counts(&signature("bir.gov.ph", sha256, 0, &["From", "To", "Date", "Content-Type"]), true, true));
        assert!(counts(&signature("bir.gov.ph", sha256, 0, &["From", "To", "Date", "Content-Type"]), true, false));
    }

    #[test]
    fn the_testers_signature_need_not_cover_the_content_headers() {
        let tester = Sender::tester("ana@mail.example.test").unwrap();
        let sha256 = Algorithm::RsaSha256;
        let usual = &["To", "Subject", "Message-ID", "Date", "From", "MIME-Version"];
        assert!(candidate(&signature("mail.example.test", sha256, 0, usual), &tester, true, true));
        // The rest of the rule is the BIR's: the exact domain, From, To and
        // Date signed, no l=, no rsa-sha1.
        for refused in [
            signature("example.test", sha256, 0, usual),
            signature("bir.gov.ph", sha256, 0, usual),
            signature("mail.example.test", Algorithm::RsaSha1, 0, usual),
            signature("mail.example.test", sha256, 1, usual),
            signature("mail.example.test", sha256, 0, &["From", "Date"]),
        ] {
            assert!(!candidate(&refused, &tester, true, true), "{refused:?}");
        }
    }

    #[test]
    fn the_tester_is_one_plain_address_and_never_the_bir() {
        for address in ["ana@example.test", "ana.b+buwiz@mail.example.test", "a_1-2@x.co"] {
            assert!(Sender::tester(address).is_some(), "{address}");
        }
        for address in [
            "",
            "ana",
            "@example.test",
            "ana@",
            "ana@example",
            "ana@.example.test",
            "ana@example.test.",
            "ana@example.test, ben@example.test",
            "Ana <ana@example.test>",
            "ana@ben@example.test",
            "ana @example.test",
            "*@example.test",
            "ebirforms-noreply@bir.gov.ph",
            "ana@BIR.gov.ph",
        ] {
            assert!(Sender::tester(address).is_none(), "{address}");
        }
    }

    #[test]
    fn the_key_measurement_reads_p_as_mail_auth_does() {
        // A 2048-bit RSA record passes with folding whitespace inside p=.
        let key2048 = mail_auth::dkim::generate::DkimKeyPair::generate_rsa(2048).unwrap();
        let b64 = key2048.encoded_public_key();
        let folded = format!("v=DKIM1; k=rsa; p={} {}", &b64[..20], &b64[20..]);
        assert!(strong_enough(folded.as_bytes()));
        assert!(strong_enough(format!("v=DKIM1; k=rsa; p={b64}").as_bytes()));
        // A 1024-bit RSA record fails even when DomainKey would parse it.
        let key1024 = mail_auth::dkim::generate::DkimKeyPair::generate_rsa(1024).unwrap();
        let b64w = key1024.encoded_public_key();
        assert!(!strong_enough(format!("v=DKIM1; k=rsa; p={b64w}").as_bytes()));
        // An ed25519 record passes without its pad: 32 bytes encode to 44
        // characters ending in one `=`; without it the decode is lenient.
        let raw32 = [7u8; 32];
        let padded = base64::engine::general_purpose::STANDARD.encode(raw32);
        let unpadded = padded.trim_end_matches('=');
        assert!(padded.ends_with('='), "32 bytes pad to one =");
        assert!(strong_enough(format!("v=DKIM1; k=ed25519; p={unpadded}").as_bytes()));
        assert!(strong_enough(format!("v=DKIM1; k=ed25519; p={padded}").as_bytes()));
        // 31 bytes is not a key.
        let short = base64::engine::general_purpose::STANDARD.encode([7u8; 31]);
        assert!(!strong_enough(format!("v=DKIM1; k=ed25519; p={short}").as_bytes()));
    }
}
