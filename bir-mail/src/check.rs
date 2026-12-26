//! Which letters count. Everything is read from the letter's raw bytes: what
//! another server reports about a letter counts for nothing.
//!
//! The Buwiz server runs the same rule on every letter that is handed to it
//! (src/filing/bir_mail.rs at the top of this repository). Change both
//! together.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::{DecodePaddingMode, Engine as _};
use mail_auth::crypto::Algorithm;
use mail_auth::dkim::record::VerifySignature;
use mail_auth::dkim::{DkimError, DomainKey, Signature};
use mail_auth::dns::TxtRecordParser;
use mail_auth::{
    AuthenticatedMessage, DkimResult, DnsCache, MessageAuthenticator, NoCache, Parameters, ResolverCache, TxtRecord,
};
use mail_parser::{AddressList, Headers, MessageParser};
use rsa::RsaPublicKey;
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;

use crate::{MAX_BYTES, Outside, Request, within};

const DOH_ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// How old a letter may be when it comes: a mail server that is told "later",
/// or is slow itself, tries for some days.
const MAX_AGE: i64 = 7 * 86_400;
/// Key names looked up for one letter; signatures past them count for nothing.
const MAX_KEY_NAMES: usize = 8;
// What one letter may cost, whatever the library allows. The BIR's letters are
// far below each limit; a letter above one is not the BIR's.
const MAX_HEADERS: usize = 500;
const MAX_SIGNATURES: usize = 16;
const MAX_SIGNATURE_BYTES: u32 = 8_192;
const MAX_SIGNED_FIELDS: usize = 256;

/// Whose letters count for an address.
#[derive(Clone, Copy)]
pub struct Sender<'a> {
    address: &'a str,
    domain: &'a str,
    /// Whether the signature must also cover the headers that say how the text
    /// is to be read.
    signs_content: bool,
}

impl<'a> Sender<'a> {
    /// The BIR's address for its confirmations.
    pub const BIR: Sender<'static> =
        Sender { address: "ebirforms-noreply@bir.gov.ph", domain: "bir.gov.ph", signs_content: true };

    /// The one tester of the test TINs, or None when this is not one plain
    /// address, or is the BIR's. Everyday mail services do not sign the
    /// content headers, so a test letter need not have them signed.
    #[must_use]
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

/// Whether a From header names an address of the BIR, at its domain or below
/// it. Anybody can write one, so it lets no letter in: it only decides how a
/// letter that does not count is turned away.
#[must_use]
pub fn names_the_bir(from: &str) -> bool {
    from.split('@').skip(1).any(|after| {
        let end = after.find(|sign: char| !(sign.is_ascii_alphanumeric() || matches!(sign, '.' | '-')));
        let domain = after[..end.unwrap_or(after.len())].to_ascii_lowercase();
        let above = domain.trim_end_matches('.').strip_suffix(Sender::BIR.domain);
        above.is_some_and(|name| name.is_empty() || name.ends_with('.'))
    })
}

/// What a raw letter reads as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The sender's own letter for this address.
    Accepted,
    /// Anything else.
    Refused(Why),
    /// The sender's key could not be fetched for now.
    TryLater,
}

/// Why a letter does not count. It is written to the log and never sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Larger than [MAX_BYTES].
    Size,
    /// Not readable as a letter.
    Unreadable,
    /// More headers or signatures than an honest letter has.
    Costly,
    /// A header is missing, or there twice.
    Headers,
    /// From is somebody else.
    Sender,
    /// To is not exactly the address the letter came to.
    Recipient,
    /// The date is too old or lies ahead.
    Date,
    /// No signature that could count.
    Unsigned,
    /// No signature holds.
    Signature,
}

impl Why {
    /// The words for the log.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Size => "too big",
            Self::Unreadable => "not readable as a letter",
            Self::Costly => "too many headers or signatures",
            Self::Headers => "a header is missing or there twice",
            Self::Sender => "another sender",
            Self::Recipient => "another address in To",
            Self::Date => "the date is too old or lies ahead",
            Self::Unsigned => "no signature that could count",
            Self::Signature => "no signature holds",
        }
    }
}

/// Checks a raw letter that came at now: the headers first, then the keys,
/// then the signature.
pub async fn check<O: Outside>(outside: &O, raw: &[u8], sender: &Sender<'_>, to: &str, now: i64) -> Verdict {
    if raw.len() > MAX_BYTES {
        return Verdict::Refused(Why::Size);
    }
    let Some(parsed) = MessageParser::default().parse(raw) else {
        return Verdict::Refused(Why::Unreadable);
    };
    let root = parsed.root_part();
    if costs_too_much(&root.headers()) {
        return Verdict::Refused(Why::Costly);
    }
    let count =
        |name: &str| root.headers().iter().filter(|header| header.name().as_str().eq_ignore_ascii_case(name)).count();
    let content_types = count("content-type");
    let encodings = count("content-transfer-encoding");
    if count("from") != 1 || count("to") != 1 || count("date") != 1 || content_types > 1 || encodings > 1 {
        return Verdict::Refused(Why::Headers);
    }
    if !is_one_address(parsed.from(), sender.address) {
        return Verdict::Refused(Why::Sender);
    }
    if !is_one_address(parsed.to(), to) {
        return Verdict::Refused(Why::Recipient);
    }
    let Some(date) = parsed.date().map(|date| date.to_timestamp()) else {
        return Verdict::Refused(Why::Headers);
    };
    if date < now - MAX_AGE || date > now + 3_600 {
        return Verdict::Refused(Why::Date);
    }

    let mut message = AuthenticatedMessage::from_parsed(&parsed, raw, true);
    let counts = |signature: &Signature| is_candidate(signature, sender, content_types == 1, encodings == 1);
    let mut names: Vec<String> = Vec::new();
    for header in message.dkim_signatures() {
        let name = header.header.domain_key();
        if counts(&header.header) && !names.contains(&name) && names.len() < MAX_KEY_NAMES {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Verdict::Refused(Why::Unsigned);
    }

    // The record measured is the record verified with: it goes into the
    // cache, and only signatures whose key is there stay, so the library
    // looks up no key of its own.
    let keys = KeyCache::default();
    let lookups = async {
        let mut failed = false;
        for name in &names {
            match lookup_key(outside, name).await {
                KeyAnswer::Found(records) => {
                    if let Some(key) = strong_key(&records) {
                        keys.fill(name, key);
                    }
                }
                KeyAnswer::NotFound => {}
                KeyAnswer::Failed => failed = true,
            }
        }
        failed
    };
    let any_failed = within(outside, LOOKUP_TIMEOUT, lookups).await.unwrap_or(true);

    // A failure report (r=) or a third-party signature (atps=) would make the
    // library ask DNS by itself; an honest letter uses neither.
    message.retain_dkim_signatures(|signature| {
        if counts(signature)
            && !signature.r
            && signature.atps.is_none()
            && keys.get(signature.domain_key().as_str()).is_some()
        {
            Ok(())
        } else {
            Err(DkimError::UnsupportedKeyType)
        }
    });
    let passed = MessageAuthenticator::new_doh(DOH_ENDPOINT)
        .verify_dkim(Parameters::new(&message).with_cache(&keys))
        .await
        .iter()
        .any(|output| output.result() == &DkimResult::Pass && output.signature().is_some_and(counts));
    if passed {
        Verdict::Accepted
    } else if any_failed {
        Verdict::TryLater
    } else {
        Verdict::Refused(Why::Signature)
    }
}

/// Whether checking a letter with these headers could take long: the work
/// grows with the signatures, the fields each one signs, and all headers
/// together.
fn costs_too_much(headers: &Headers<'_>) -> bool {
    let signatures: Vec<u32> = headers
        .iter()
        .filter(|header| header.name().as_str().eq_ignore_ascii_case("dkim-signature"))
        .map(|header| header.offset_end().saturating_sub(header.offset_field()))
        .collect();
    headers.len() > MAX_HEADERS
        || signatures.len() > MAX_SIGNATURES
        || signatures.iter().any(|length| *length > MAX_SIGNATURE_BYTES)
}

fn is_one_address(list: Option<AddressList<'_>>, wanted: &str) -> bool {
    list.is_some_and(|list| {
        let mut mailboxes = list.mailboxes();
        let first = mailboxes.next();
        mailboxes.next().is_none()
            && first.and_then(|mailbox| mailbox.address()).is_some_and(|address| address.eq_ignore_ascii_case(wanted))
    })
}

/// Whether a signature can count, before its key is known.
fn is_candidate(signature: &Signature, sender: &Sender<'_>, has_content_type: bool, has_encoding: bool) -> bool {
    let covers = |name: &str| signature.h.iter().any(|signed| signed.eq_ignore_ascii_case(name));
    signature.d.eq_ignore_ascii_case(sender.domain)
        && matches!(signature.a, Algorithm::RsaSha256 | Algorithm::Ed25519Sha256)
        && signature.l == 0
        && signature.h.len() <= MAX_SIGNED_FIELDS
        // The sender chooses the selector, and it goes into a lookup.
        && !signature.s.is_empty()
        && signature.s.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && covers("from")
        && covers("to")
        && covers("date")
        && (!sender.signs_content
            || (!has_content_type || covers("content-type"))
                && (!has_encoding || covers("content-transfer-encoding")))
}

enum KeyAnswer {
    Found(Vec<Vec<u8>>),
    /// The name or its TXT record does not exist: a final answer.
    NotFound,
    Failed,
}

async fn lookup_key<O: Outside>(outside: &O, name: &str) -> KeyAnswer {
    let request = Request {
        method: "GET",
        url: format!("{DOH_ENDPOINT}?name={}&type=16", name.trim_end_matches('.')),
        headers: vec![("accept", "application/dns-json".to_owned())],
        body: String::new(),
    };
    match outside.send(request).await {
        Ok(response) if response.status == 200 => read_key_answer(&response.body),
        _ => KeyAnswer::Failed,
    }
}

fn read_key_answer(body: &[u8]) -> KeyAnswer {
    let Ok(answer) = serde_json::from_slice::<serde_json::Value>(body) else {
        return KeyAnswer::Failed;
    };
    match answer["Status"].as_u64() {
        Some(0) if answer["TC"].as_bool() != Some(true) => {}
        Some(3) => return KeyAnswer::NotFound,
        _ => return KeyAnswer::Failed,
    }
    let records = answer["Answer"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|record| record["type"].as_u64() == Some(16))
        .filter_map(|record| record["data"].as_str())
        .map(txt_value)
        .collect::<Vec<_>>();
    if records.is_empty() { KeyAnswer::NotFound } else { KeyAnswer::Found(records) }
}

/// Joins a TXT record's quoted strings. A key record needs no escape other
/// than an escaped semicolon and the like, so a backslash only drops out.
fn txt_value(data: &str) -> Vec<u8> {
    if !data.starts_with('"') {
        return data.as_bytes().to_vec();
    }
    let mut value = Vec::with_capacity(data.len());
    let mut quoted = false;
    let mut bytes = data.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => quoted = !quoted,
            b'\\' if quoted => value.extend(bytes.next()),
            _ if quoted => value.push(byte),
            _ => {}
        }
    }
    value
}

/// The first record that is a DKIM key, when it is strong enough: RSA of
/// 2048 bits or more, or Ed25519.
fn strong_key(records: &[Vec<u8>]) -> Option<DomainKey> {
    records.iter().find_map(|record| DomainKey::parse(record).ok().map(|key| is_strong(record).then_some(key)))?
}

fn is_strong(record: &[u8]) -> bool {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let Ok(text) = std::str::from_utf8(record) else {
        return false;
    };
    let mut kind = "rsa";
    let mut key = None;
    for (name, value) in text.split(';').filter_map(|tag| tag.split_once('=')) {
        match name.trim().to_ascii_lowercase().as_str() {
            "k" => kind = value.trim(),
            "p" => key = Some(value.split_ascii_whitespace().collect::<String>()),
            _ => {}
        }
    }
    let Some(key) = key.and_then(|key| LENIENT.decode(key).ok()) else {
        return false;
    };
    if kind.eq_ignore_ascii_case("ed25519") {
        return key.len() == 32;
    }
    kind.eq_ignore_ascii_case("rsa")
        && RsaPublicKey::from_public_key_der(&key)
            .or_else(|_| RsaPublicKey::from_pkcs1_der(&key))
            .is_ok_and(|key| key.n().bits() >= 2_048)
}

/// The keys of one letter, by the name the library asks for.
#[derive(Default)]
struct KeyCache(Mutex<HashMap<Box<str>, TxtRecord>>);

impl KeyCache {
    fn fill(&self, name: &str, key: DomainKey) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(name.into(), TxtRecord::DomainKey(Arc::new(key)));
    }
}

impl ResolverCache<Box<str>, TxtRecord> for KeyCache {
    fn get<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).get(name).cloned()
    }

    fn remove<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: std::borrow::Borrow<Q>,
        Q: std::hash::Hash + Eq + ?Sized,
    {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).remove(name)
    }

    /// Nothing the library fetched by itself is kept.
    fn insert(&self, _: Box<str>, _: TxtRecord, _: web_time::Instant) {}
}

impl DnsCache for KeyCache {
    type Txt = Self;
    type Mx = NoCache;
    type Ipv4 = NoCache;
    type Ipv6 = NoCache;
    type Ptr = NoCache;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(self)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tester_is_one_plain_address() {
        for address in ["ana@example.test", "ana.b+buwiz@mail.example.test", "a_1-2@x.example"] {
            let sender = Sender::tester(address).expect(address);
            assert_eq!(format!("{}@{}", address.split('@').next().expect("name"), sender.domain), address);
            assert!(!sender.signs_content);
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
    fn the_bir_is_named_by_an_address_at_its_domain_or_below() {
        for from in [
            "ebirforms-noreply@bir.gov.ph",
            "Bureau of Internal Revenue <Contact_Us@BIR.gov.ph>",
            "\"ebirforms-noreply@bir.gov.ph\" <ebirforms-noreply@bir.gov.ph>",
            "noreply@mail.bir.gov.ph",
            "noreply@bir.gov.ph.",
            "ana@mail.example, ebirforms-noreply@bir.gov.ph",
        ] {
            assert!(names_the_bir(from), "{from}");
        }
        for from in [
            "",
            "bir.gov.ph",
            "Bureau of Internal Revenue <bir.gov.ph@mail.example>",
            "ana@bir.gov.ph.mail.example",
            "ana@notbir.gov.ph",
            "ana@not-bir.gov.ph",
            "ana@gov.ph",
            "ana@",
            "@",
        ] {
            assert!(!names_the_bir(from), "{from}");
        }
    }

    #[test]
    fn a_name_server_answer_is_read_as_a_key_or_as_none_or_as_a_failure() {
        let read = |body: &str| match read_key_answer(body.as_bytes()) {
            KeyAnswer::Found(records) => {
                records.iter().map(|record| String::from_utf8_lossy(record).into_owned()).collect::<Vec<_>>().join("|")
            }
            KeyAnswer::NotFound => "none".to_owned(),
            KeyAnswer::Failed => "failed".to_owned(),
        };
        let two_strings = r#"{"Status":0,"Answer":[{"type":5,"data":"alias."},{"type":16,"data":"\"v=DKIM1\\; k=rsa; \" \"p=AB\""}]}"#;
        assert_eq!(read(two_strings), "v=DKIM1; k=rsa; p=AB");
        assert_eq!(read(r#"{"Status":0,"Answer":[{"type":16,"data":"v=DKIM1; p=AB"}]}"#), "v=DKIM1; p=AB");
        for none in [r#"{"Status":3}"#, r#"{"Status":0}"#, r#"{"Status":0,"Answer":[{"type":5,"data":"alias."}]}"#] {
            assert_eq!(read(none), "none", "{none}");
        }
        for failed in ["", "<html>", "{}", r#"{"Status":2}"#, r#"{"Status":0,"TC":true,"Answer":[]}"#] {
            assert_eq!(read(failed), "failed", "{failed}");
        }
    }

    #[test]
    fn a_withdrawn_or_broken_key_is_not_strong() {
        for record in ["v=DKIM1; k=rsa; p=", "v=DKIM1; k=rsa", "v=DKIM1; k=rsa; p=AAAA", "v=DKIM1; k=ed25519; p=AAAA"] {
            assert!(!is_strong(record.as_bytes()), "{record}");
        }
        let ed25519 = format!("v=DKIM1; k=ed25519; p={}", "A".repeat(43));
        assert!(is_strong(ed25519.as_bytes()));
    }
}
