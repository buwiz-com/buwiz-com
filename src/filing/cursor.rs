//! The cursor of a feed read by change: a time and an id, so rows of the
//! same instant still page.

use base64::Engine as _;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

/// Where a reader is: after the row `1` of the time `0`.
pub type Cursor = (OffsetDateTime, Uuid);

/// A change is dated when it is written and seen when it is committed, so
/// the last page's cursor stays this far behind: a change may come twice,
/// none is missed.
const SETTLED: Duration = Duration::seconds(30);

/// `<unix microseconds>:<id>`, standard base64 with padding. Microseconds,
/// as the database's times carry them.
pub fn encode((at, id): Cursor) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{}:{id}", at.unix_timestamp_nanos() / 1_000))
}

pub fn decode(raw: &str) -> Option<Cursor> {
    let decoded = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (micros, id) = text.split_once(':')?;
    let nanos = micros.parse::<i128>().ok()?.checked_mul(1_000)?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(nanos).ok()?;
    // Outside what a Postgres timestamptz holds a cursor can never match
    // a row, so it is no cursor of ours. Postgres starts at 4714-11-24 BC:
    // most of year -4713 fails to bind it, so only -4712 on is safe; the
    // time crate's own end at 9999 caps the other side.
    if at.year() < -4712 {
        return None;
    }
    Some((at, Uuid::parse_str(id).ok()?))
}

/// A cursor with what decided which rows the reader could see, a short text
/// without a dot. A row that comes into sight has not changed, so once that
/// text is another one the cursor says nothing and the feed starts over.
pub fn encode_with(cursor: Cursor, sight: &str) -> String {
    format!("{}.{sight}", encode(cursor))
}

/// What [`encode_with`] joined; no text for a cursor without one.
pub fn decode_with(raw: &str) -> Option<(Cursor, &str)> {
    let (cursor, sight) = raw.split_once('.').unwrap_or((raw, ""));
    Some((decode(cursor)?, sight))
}

/// The cursor for the next read of a feed of changes: the last row's while
/// there is more, else [`SETTLED`] behind now, and never behind `since`.
pub fn next(last: Option<Cursor>, since: Option<Cursor>, more: bool, now: OffsetDateTime) -> Cursor {
    let settled = (now - SETTLED, Uuid::nil());
    match last {
        Some(last) if more => last,
        last => {
            let reached = last.or(since).map_or(settled, |cursor| cursor.min(settled));
            since.map_or(reached, |since| reached.max(since.min(settled)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_cursor_stays_behind_now_and_not_behind_the_reader() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let at = |seconds: i64| (now - Duration::seconds(seconds), Uuid::from_u128(5));
        let settled = (now - SETTLED, Uuid::nil());
        assert_eq!(next(None, None, false, now), settled);
        assert_eq!(next(Some(at(3)), None, true, now), at(3), "a full page goes on where it ended");
        assert_eq!(next(Some(at(3)), Some(at(90)), false, now), settled);
        assert_eq!(next(Some(at(60)), Some(at(90)), false, now), at(60));
        assert_eq!(next(None, Some(at(90)), false, now), at(90));
        assert_eq!(decode(&encode(at(60))), Some(at(60)));
        assert_eq!(decode_with(&encode_with(at(60), "ab12")), Some((at(60), "ab12")));
        assert_eq!(decode_with(&encode(at(60))), Some((at(60), "")));
    }
}
