//! Filing and the relay, the Gatekeeper's side: device keys, tickets,
//! sealed envelopes, submissions, receipts and the trust list, and the link
//! to the Sender. The pipe is [`crate::relay`] and the Sender is
//! [`crate::sender`]. See `docs/relay.md`.

pub mod apple_models;
pub mod bir_mail;
pub mod confirmations;
pub mod confirmations_feed;
pub mod copy;
pub mod copy_worker;
pub mod cursor;
pub mod devices;
pub mod envelope;
pub mod filings;
pub mod firm_drafts;
pub mod gate;
pub mod hand_over;
pub mod jws;
pub mod link;
pub mod mail_box;
pub mod record;
pub mod returns;
pub mod submissions;
pub mod test_letters;
pub mod tickets;
pub mod tin_mail;
pub mod trust;
