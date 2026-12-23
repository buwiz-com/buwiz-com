//! A photo without what the phone wrote into the file beside the picture:
//! where and when it was taken, with which camera, whose it is. The photo of
//! a paper is stored that way ([`picture_only`]).
//!
//! The picture is never decoded or made again. The file's parts are walked
//! as a reader walks them: those that show the picture stay byte for byte,
//! the others go. One thing is kept of those: which way up the photo is, by
//! which readers and the OCR turn it. Where a file cannot be walked any
//! further (cut short, or no photo after all), the rest of it stays as it
//! came.

use std::ops::Range;

/// `bytes`, a file of the type `content_type` ([`super::claims::sniff`]),
/// with nothing in it but the picture. A PDF stays as it is.
pub fn picture_only(content_type: &str, bytes: Vec<u8>) -> Vec<u8> {
    match content_type {
        "image/jpeg" => jpeg(&bytes),
        "image/png" => png(&bytes),
        "image/webp" => webp(&bytes),
        "image/heic" => heic(bytes),
        _ => bytes,
    }
}

/// How the photo is to be turned, 2 to 8, from the TIFF structure of its
/// EXIF. `None` when it is upright already, or does not say.
fn turn(tiff: &[u8]) -> Option<u8> {
    let big_end_first = match tiff.first_chunk()? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let bytes = *tiff.get(at..)?.first_chunk()?;
        Some(if big_end_first { u16::from_be_bytes(bytes) } else { u16::from_le_bytes(bytes) })
    };
    let u32_at = |at: usize| {
        let bytes = *tiff.get(at..)?.first_chunk()?;
        Some(if big_end_first { u32::from_be_bytes(bytes) } else { u32::from_le_bytes(bytes) })
    };
    let directory = usize::try_from(u32_at(4)?).ok()?;
    for entry in (0..usize::from(u16_at(directory)?)).map(|n| directory + 2 + 12 * n) {
        // Orientation: one short number.
        if (u16_at(entry)?, u16_at(entry + 2)?, u32_at(entry + 4)?) == (0x0112, 3, 1) {
            return u8::try_from(u16_at(entry + 8)?).ok().filter(|turn| (2..=8).contains(turn));
        }
    }
    None
}

/// The TIFF structure of an EXIF that says only how to turn the photo.
#[rustfmt::skip]
fn only_turn(turn: u8) -> [u8; 26] {
    [
        b'M', b'M', 0, 42, 0, 0, 0, 8,
        0, 1,
        0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, turn, 0, 0,
        0, 0, 0, 0,
    ]
}

const JPEG_START: u8 = 0xD8;
const JPEG_END: u8 = 0xD9;
const JPEG_SCAN: u8 = 0xDA;

/// The next marker from `at` on, and where what belongs to it begins. What
/// lies between two segments is skipped, as readers skip it.
fn jpeg_marker(bytes: &[u8], mut at: usize) -> Option<(u8, usize)> {
    loop {
        at += bytes.get(at..)?.iter().position(|byte| *byte == 0xFF)?;
        at += bytes[at..].iter().position(|byte| *byte != 0xFF)?;
        if bytes[at] != 0 {
            return Some((bytes[at], at + 1));
        }
        at += 1;
    }
}

/// Where the picture data from `at` on ends: before the first marker that
/// is not a part of it, as the restart markers are.
fn jpeg_scan_end(bytes: &[u8], mut at: usize) -> usize {
    while let Some((marker, next)) = jpeg_marker(bytes, at) {
        if !(0xD0..=0xD7).contains(&marker) {
            return next - 2;
        }
        at = next;
    }
    bytes.len()
}

fn jpeg(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 2.min(bytes.len());
    out.extend_from_slice(&bytes[..at]);
    let (mut drawn, mut turned) = (false, false);
    while let Some((marker, start)) = jpeg_marker(bytes, at) {
        if matches!(marker, JPEG_START | JPEG_END) && drawn {
            // What follows the picture is not a part of it: a short video, a
            // second picture, the maker's own notes.
            out.extend_from_slice(&[0xFF, JPEG_END]);
            return out;
        }
        let length = bytes.get(start..).and_then(<[u8]>::first_chunk).map_or(0, |two| u16::from_be_bytes(*two));
        let end = start + usize::from(length);
        let Some(content) = bytes.get(start + 2..end) else {
            break;
        };
        let shows_the_picture = match marker {
            JPEG_START | JPEG_END => break,
            0xC0..=0xDF => true,
            0xE0 => content.starts_with(b"JFIF\0"),
            // The colors, and how they are stored.
            0xE2 => content.starts_with(b"ICC_PROFILE\0"),
            0xEE => content.starts_with(b"Adobe"),
            _ => false,
        };
        if shows_the_picture {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&bytes[start..end]);
        } else if marker == 0xE1
            && !turned
            && let Some(turn) = content.strip_prefix(b"Exif\0\0").and_then(turn)
        {
            turned = true;
            out.extend_from_slice(b"\xFF\xE1\0\x22Exif\0\0");
            out.extend_from_slice(&only_turn(turn));
        }
        at = end;
        if marker == JPEG_SCAN {
            drawn = true;
            at = jpeg_scan_end(bytes, end);
            out.extend_from_slice(&bytes[end..at]);
        }
    }
    out.extend_from_slice(&bytes[at..]);
    out
}

/// The chunks of a PNG that show the picture, beside those every reader
/// must know (their names begin with a capital letter).
const PNG_PICTURE: &[&[u8; 4]] = &[
    b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI", b"bKGD", b"hIST", b"pHYs",
    b"sPLT", b"acTL", b"fcTL", b"fdAT",
];

fn png(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 8.min(bytes.len());
    out.extend_from_slice(&bytes[..at]);
    while let Some(length) = bytes.get(at..).and_then(<[u8]>::first_chunk).map(|four| u32::from_be_bytes(*four)) {
        // The length, the name, the content and the checksum.
        let Some(chunk) = usize::try_from(length).ok().and_then(|length| bytes.get(at..at + 12 + length)) else {
            break;
        };
        let (name, content) = (&chunk[4..8], &chunk[8..chunk.len() - 4]);
        if name[0].is_ascii_uppercase() || PNG_PICTURE.iter().any(|picture| *picture == name) {
            out.extend_from_slice(chunk);
        } else if name == b"eXIf"
            && let Some(turn) = turn(content)
        {
            let tiff = only_turn(turn);
            let checked = [name, &tiff].concat();
            out.extend_from_slice(&26u32.to_be_bytes());
            out.extend_from_slice(&checked);
            out.extend_from_slice(&crc32(&checked).to_be_bytes());
        }
        at += chunk.len();
        if name == b"IEND" {
            return out;
        }
    }
    out.extend_from_slice(&bytes[at..]);
    out
}

/// A PNG chunk's checksum, over its name and content.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Bits of the flags in a WebP's `VP8X` chunk: the file has an EXIF, an XMP.
const WEBP_EXIF: u8 = 0x08;
const WEBP_XMP: u8 = 0x04;

fn webp(bytes: &[u8]) -> Vec<u8> {
    let u32_at = |at: usize| {
        let four = *bytes.get(at..)?.first_chunk()?;
        usize::try_from(u32::from_le_bytes(four)).ok()
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 12.min(bytes.len());
    out.extend_from_slice(&bytes[..at]);
    let file_end = u32_at(4).map_or(bytes.len(), |size| size + 8);
    let (mut drawn, mut turned) = (false, false);
    while !(drawn && at >= file_end) {
        let Some(chunk) = u32_at(at + 4).and_then(|length| bytes.get(at..at + 8 + length)) else {
            break;
        };
        let (name, content) = (&chunk[..4], &chunk[8..]);
        let is_drawing = matches!(name, b"VP8 " | b"VP8L" | b"ANMF");
        if is_drawing || matches!(name, b"VP8X" | b"ALPH" | b"ANIM" | b"ICCP") {
            drawn |= is_drawing;
            out.extend_from_slice(chunk);
            // A chunk of an odd length has one more byte after it.
            if chunk.len() % 2 == 1 {
                out.push(0);
            }
        } else if name == b"EXIF"
            && !turned
            && let Some(turn) = turn(content.strip_prefix(b"Exif\0\0").unwrap_or(content))
        {
            turned = true;
            out.extend_from_slice(b"EXIF\x1A\0\0\0");
            out.extend_from_slice(&only_turn(turn));
        }
        at = (at + chunk.len().next_multiple_of(2)).min(bytes.len());
    }
    if !(drawn && at >= file_end) {
        out.extend_from_slice(&bytes[at..]);
    }
    if out != bytes {
        if let Some(size) = out.len().checked_sub(8).and_then(|size| u32::try_from(size).ok()) {
            out[4..8].copy_from_slice(&size.to_le_bytes());
        }
        if out.get(12..16) == Some(b"VP8X")
            && let Some(flags) = out.get_mut(20)
        {
            *flags &= !(WEBP_EXIF | WEBP_XMP);
            if turned {
                *flags |= WEBP_EXIF;
            }
        }
    }
    out
}

/// A box of a HEIC file: its name and where its content is.
struct HeicBox {
    name: [u8; 4],
    name_at: usize,
    content: Range<usize>,
}

/// The boxes in `range`, one after the other, up to the first that is not
/// whole.
fn heic_boxes(bytes: &[u8], range: Range<usize>) -> impl Iterator<Item = HeicBox> {
    let mut at = range.start;
    std::iter::from_fn(move || {
        let left = bytes.get(at..range.end)?;
        let mut head = Numbers(left);
        let (size, name) = (head.next(4)?, *left.get(4..)?.first_chunk()?);
        let (head_length, size) = match size {
            0 => (8, left.len()),
            1 => (16, Numbers(left.get(8..)?).next(8)?),
            size => (8, size),
        };
        if size < head_length || size > left.len() {
            return None;
        }
        let found = HeicBox { name, name_at: at + 4, content: at + head_length..at + size };
        at += size;
        Some(found)
    })
}

/// Reads numbers one after the other.
struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    /// The next number, of `size` bytes, the big end first. No bytes are 0.
    fn next(&mut self, size: usize) -> Option<usize> {
        let (number, left) = self.0.split_at_checked(size)?;
        self.0 = left;
        number.iter().try_fold(0usize, |sum, byte| sum.checked_mul(256)?.checked_add(usize::from(*byte)))
    }
}

/// The boxes of a HEIC file that show the picture, at the top and in
/// `meta`; and the properties of a picture that say when it was made or
/// changed, and what someone called it.
const HEIC_PICTURE: &[&[u8; 4]] = &[b"ftyp", b"meta", b"mdat", b"imda"];
const HEIC_META_PICTURE: &[&[u8; 4]] =
    &[b"hdlr", b"dinf", b"pitm", b"iinf", b"iref", b"iprp", b"idat", b"iloc", b"ipro", b"grpl"];
const HEIC_NOTES: &[&[u8; 4]] = &[b"crtt", b"mdft", b"udes"];

/// A HEIC file names its parts by where they are in the file, so nothing in
/// it moves: what is not the picture is made empty in its place.
fn heic(mut bytes: Vec<u8>) -> Vec<u8> {
    let whole = 0..bytes.len();
    let Some(meta) = heic_boxes(&bytes, whole.clone()).find(|found| &found.name == b"meta") else {
        return bytes;
    };
    // Its version and flags come before its boxes.
    let meta = meta.content.start + 4..meta.content.end;
    let within = |outer: Range<usize>, name: &[u8; 4]| heic_boxes(&bytes, outer).find(|found| &found.name == name);

    let mut empty: Vec<HeicBox> = heic_boxes(&bytes, whole.clone())
        .filter(|found| !HEIC_PICTURE.contains(&&found.name))
        .chain(heic_boxes(&bytes, meta.clone()).filter(|found| !HEIC_META_PICTURE.contains(&&found.name)))
        .collect();
    if let Some(properties) = within(meta.clone(), b"iprp").and_then(|found| within(found.content, b"ipco")) {
        empty.extend(heic_boxes(&bytes, properties.content).filter(|found| HEIC_NOTES.contains(&&found.name)));
    }
    let (mut notes, picture_end) = heic_parts(&bytes, meta).unwrap_or((Vec::new(), usize::MAX));

    // What follows the last box that shows the picture is cut off, unless a
    // part of the picture is there: in a box that was cut short.
    let cut = heic_boxes(&bytes, whole)
        .filter(|found| HEIC_PICTURE.contains(&&found.name))
        .map(|found| found.content.end)
        .last()
        .filter(|end| picture_end <= *end);

    for found in empty {
        bytes[found.name_at..found.name_at + 4].copy_from_slice(b"free");
        notes.push(found.content);
    }
    // Each byte once, however many of them a made-up file names twice.
    notes.sort_by_key(|note| note.start);
    let mut done = 0;
    for note in notes {
        let end = note.end.min(bytes.len());
        let start = note.start.max(done);
        if start < end {
            bytes[start..end].fill(0);
            done = end;
        }
    }
    if let Some(cut) = cut {
        bytes.truncate(cut);
    }
    bytes
}

/// Where the parts of a HEIC file are, at the places `iloc` gives them: its
/// EXIF, XMP and other notes, which `iinf` names as no pictures, and the end
/// of the last of the others.
fn heic_parts(bytes: &[u8], meta: Range<usize>) -> Option<(Vec<Range<usize>>, usize)> {
    let within = |name: &[u8; 4]| heic_boxes(bytes, meta.clone()).find(|found| &found.name == name);

    let names = within(b"iinf")?.content;
    let version = *bytes.get(names.start)?;
    let first = names.start + if version == 0 { 6 } else { 8 };
    let mut ids = std::collections::HashSet::new();
    for entry in heic_boxes(bytes, first..names.end).filter(|found| &found.name == b"infe") {
        let entry = &bytes[entry.content];
        let id_size = if entry.first() == Some(&3) { 4 } else { 2 };
        let mut numbers = Numbers(entry.get(4..)?);
        let (id, _protection) = (numbers.next(id_size)?, numbers.next(2)?);
        if entry[0] >= 2 && matches!(numbers.0.first_chunk()?, b"Exif" | b"mime" | b"uri ") {
            ids.insert(id);
        }
    }

    let places = within(b"iloc")?.content;
    let inner = within(b"idat").map(|found| found.content);
    let version = *bytes.get(places.start)?;
    let mut numbers = Numbers(bytes.get(places.start + 4..places.end)?);
    let sizes = numbers.next(2)?;
    let (offset_size, length_size, base_size) = (sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15);
    let index_size = if matches!(version, 1 | 2) { sizes & 15 } else { 0 };
    if ![offset_size, length_size, base_size, index_size].iter().all(|size| matches!(size, 0 | 4 | 8)) {
        return None;
    }
    let id_size = if version < 2 { 2 } else { 4 };
    let mut notes = Vec::new();
    let mut picture_end = 0;
    for _ in 0..numbers.next(id_size)? {
        let id = numbers.next(id_size)?;
        let method = if matches!(version, 1 | 2) { numbers.next(2)? & 15 } else { 0 };
        let _file = numbers.next(2)?;
        let base = numbers.next(base_size)?;
        let source = match method {
            0 => Some(0..bytes.len()),
            1 => inner.clone(),
            _ => None,
        };
        let pieces = numbers.next(2)?;
        // Pieces that take no bytes to name are all the same one.
        let pieces = if index_size + offset_size + length_size == 0 { pieces.min(1) } else { pieces };
        for _ in 0..pieces {
            numbers.next(index_size)?;
            let (offset, length) = (numbers.next(offset_size)?, numbers.next(length_size)?);
            let Some(source) = &source else {
                continue;
            };
            let start = source.start.checked_add(base)?.checked_add(offset)?;
            // A part of no length is all there is.
            let end = if length == 0 { source.end } else { start.checked_add(length)? };
            if !ids.contains(&id) {
                picture_end = picture_end.max(end);
            } else if length > 0 {
                notes.push(start..end.min(source.end));
            }
        }
    }
    Some((notes, picture_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An EXIF as a phone writes one: who made it, how to turn the photo
    /// and, in words here, where it was taken.
    fn exif(turn: u8) -> Vec<u8> {
        let mut tiff = b"MM\0*\0\0\0\x08\0\x02\x01\x0F\0\x02\0\0\0\x04Make".to_vec();
        tiff.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, turn, 0, 0]);
        tiff.extend(b"\0\0\0\0GPS 14.5995 N, 120.9842 E");
        tiff
    }

    fn says(bytes: &[u8], word: &str) -> bool {
        bytes.windows(word.len()).any(|part| part == word.as_bytes())
    }

    #[test]
    fn only_a_turned_photos_exif_says_how_to_turn_it() {
        for turned in 2..=8 {
            assert_eq!(turn(&exif(turned)), Some(turned));
            assert_eq!(turn(&only_turn(turned)), Some(turned));
        }
        for upright in [0, 1, 9, 255] {
            assert_eq!(turn(&exif(upright)), None);
        }
        // The little end first, as other phones write it.
        let mut little = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x08\0\0\0\0\0\0\0".to_vec();
        assert_eq!(turn(&little), Some(8));
        little[4] = 200;
        assert_eq!(turn(&little), None, "its directory is not in the file");
        assert_eq!(turn(b"II"), None);
    }

    fn segment(marker: u8, content: &[u8]) -> Vec<u8> {
        let length = u16::try_from(content.len() + 2).unwrap().to_be_bytes();
        [&[0xFF, marker], &length[..], content].concat()
    }

    /// A scan of a JPEG, with a byte 0xFF and a restart in its data.
    fn scan(data: u8) -> Vec<u8> {
        [&segment(JPEG_SCAN, b"\x01\x01\0\0\x3F\0")[..], &[data, 0xFF, 0, data, 0xFF, 0xD0, data]].concat()
    }

    /// A JPEG as a phone writes it, turned as `turned` says; and the same
    /// with only the picture in it, to be put together with `turned`'s note.
    fn phone_jpeg(turned: u8) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let start = [&[0xFF, JPEG_START][..], &segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0")].concat();
        let colors = segment(0xE2, b"ICC_PROFILE\0\x01\x01the colors");
        let adobe = segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let tables = [segment(0xDB, &[7; 65]), segment(0xC2, b"\x08\0\x02\0\x02\x01\x01\x11\0")].concat();
        let more = segment(0xC4, &[1; 20]);
        let end = [0xFF, JPEG_END];
        let whole = [
            &start[..],
            &segment(0xE1, &[b"Exif\0\0", &exif(turned)[..]].concat()),
            &segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>GPS</x:xmpmeta>"),
            &segment(0xFE, b"GPS, as a comment"),
            &colors,
            &segment(0xE2, b"MPF\0GPS"),
            &adobe,
            &segment(0xED, b"Photoshop 3.0\0GPS"),
            // Two fill bytes before a marker.
            &[0xFF, 0xFF],
            &tables,
            &scan(1),
            &segment(0xFE, b"GPS, between two scans"),
            &more,
            &scan(2),
            &end,
            b"\0\0\0\x18ftypmp42 a short video with GPS",
        ]
        .concat();
        let picture = [&colors[..], &adobe, &tables, &scan(1), &more, &scan(2), &end].concat();
        (whole, start, picture)
    }

    #[test]
    fn a_jpeg_keeps_its_picture_its_colors_and_how_to_turn_it() {
        let (phone, start, picture) = phone_jpeg(6);
        let turned = segment(0xE1, &[b"Exif\0\0", &only_turn(6)[..]].concat());
        let stored = picture_only("image/jpeg", phone);
        assert_eq!(stored, [&start[..], &turned, &picture].concat());
        assert_eq!(picture_only("image/jpeg", stored.clone()), stored, "a second time");

        // An upright one says nothing, and one without notes stays as it is.
        let (phone, start, picture) = phone_jpeg(1);
        let plain = [start, picture].concat();
        assert_eq!(picture_only("image/jpeg", phone), plain);
        assert_eq!(picture_only("image/jpeg", plain.clone()), plain);
    }

    #[test]
    fn a_jpeg_cut_short_keeps_what_there_is_of_its_picture() {
        let (phone, ..) = phone_jpeg(6);
        let in_the_last_scan = phone.len() - 40;
        let stored = picture_only("image/jpeg", phone[..in_the_last_scan].to_vec());
        assert!(!says(&stored, "GPS") && !says(&stored, "Make"));
        assert_eq!(stored.last(), phone[..in_the_last_scan].last());
    }

    fn chunk(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let checked = [&name[..], content].concat();
        let length = u32::try_from(content.len()).unwrap().to_be_bytes();
        [&length[..], &checked, &crc32(&checked).to_be_bytes()].concat()
    }

    fn phone_png(turned: u8) -> Vec<u8> {
        [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"IHDR", b"\0\0\0\x02\0\0\0\x02\x08\x02\0\0\0"),
            chunk(b"iCCP", b"the colors"),
            chunk(b"eXIf", &exif(turned)),
            chunk(b"tIME", b"\x07\xEA\x0C\x17\x0A\x0F\x1E"),
            chunk(b"iTXt", b"XML:com.adobe.xmp\0GPS"),
            chunk(b"IDAT", b"one"),
            chunk(b"IDAT", b"two"),
            chunk(b"tEXt", b"Comment\0GPS"),
            chunk(b"IEND", b""),
            b"GPS after the end".to_vec(),
        ]
        .concat()
    }

    #[test]
    fn a_png_keeps_its_picture_its_colors_and_how_to_turn_it() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082, "as every PNG ends");
        let png = |turned: &[u8]| {
            [
                b"\x89PNG\r\n\x1a\n",
                &chunk(b"IHDR", b"\0\0\0\x02\0\0\0\x02\x08\x02\0\0\0")[..],
                &chunk(b"iCCP", b"the colors"),
                turned,
                &chunk(b"IDAT", b"one"),
                &chunk(b"IDAT", b"two"),
                &chunk(b"IEND", b""),
            ]
            .concat()
        };
        assert_eq!(picture_only("image/png", phone_png(8)), png(&chunk(b"eXIf", &only_turn(8))));
        assert_eq!(picture_only("image/png", phone_png(1)), png(&[]));
        assert_eq!(picture_only("image/png", png(&[])), png(&[]));
    }

    fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (name, content) in chunks {
            body.extend_from_slice(&name[..]);
            body.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
            body.extend_from_slice(content);
            body.resize(body.len().next_multiple_of(2), 0);
        }
        [b"RIFF", &u32::try_from(body.len()).unwrap().to_le_bytes()[..], &body].concat()
    }

    fn phone_webp(turned: u8) -> Vec<u8> {
        let file = riff(&[
            (b"VP8X", &[0x2C, 0, 0, 0, 1, 0, 0, 1, 0, 0]),
            (b"ICCP", b"the colors"),
            (b"VP8L", b"picture"),
            (b"EXIF", &[b"Exif\0\0", &exif(turned)[..]].concat()),
            (b"XMP ", b"<x:xmpmeta>GPS</x:xmpmeta>"),
            (b"note", b"GPS"),
        ]);
        [&file[..], b"GPS after the end"].concat()
    }

    #[test]
    fn a_webp_keeps_its_picture_its_colors_and_how_to_turn_it() {
        let colors: (&[u8; 4], &[u8]) = (b"ICCP", b"the colors");
        let picture: (&[u8; 4], &[u8]) = (b"VP8L", b"picture");
        let turned = riff(&[(b"VP8X", &[0x28, 0, 0, 0, 1, 0, 0, 1, 0, 0]), colors, picture, (b"EXIF", &only_turn(3))]);
        assert_eq!(picture_only("image/webp", phone_webp(3)), turned);
        let upright = riff(&[(b"VP8X", &[0x20, 0, 0, 0, 1, 0, 0, 1, 0, 0]), colors, picture]);
        assert_eq!(picture_only("image/webp", phone_webp(1)), upright);
        let plain = riff(&[(b"VP8 ", b"picture")]);
        assert_eq!(picture_only("image/webp", plain.clone()), plain);
    }

    fn iso(name: &[u8; 4], content: &[u8]) -> Vec<u8> {
        [&u32::try_from(content.len() + 8).unwrap().to_be_bytes()[..], name, content].concat()
    }

    /// A HEIC as a phone writes it: the picture, its EXIF and a second copy
    /// of it in `mdat`, its XMP in `idat`, and a short video at the end.
    fn phone_heic() -> Vec<u8> {
        let ftyp = iso(b"ftyp", b"heic\0\0\0\0mif1heic");
        let named = |id: u8, kind: &[u8; 4]| iso(b"infe", &[&[2, 0, 0, 0, 0, id, 0, 0], &kind[..], b"\0"].concat());
        let names = [&[0, 0, 0, 0, 0, 3][..], &named(1, b"hvc1"), &named(2, b"Exif"), &named(3, b"mime")].concat();
        let properties = iso(b"ipco", &[iso(b"ispe", &[1; 12]), iso(b"crtt", b"\0\0\0\0GPS time")].concat());
        let (picture, exif, xmp) = (b"the picture".as_slice(), exif(6), b"<x:xmpmeta>GPS".as_slice());
        let meta = |mdat: usize| {
            let place = |id: u8, method: u8, pieces: &[(usize, usize)]| {
                let mut place = vec![0, id, 0, method, 0, 0, 0, u8::try_from(pieces.len()).unwrap()];
                for (offset, length) in pieces {
                    place.extend(u32::try_from(*offset).unwrap().to_be_bytes());
                    place.extend(u32::try_from(*length).unwrap().to_be_bytes());
                }
                place
            };
            let after = mdat + picture.len();
            let places = [
                &[1, 0, 0, 0, 0x44, 0, 0, 3][..],
                &place(1, 0, &[(mdat, picture.len())]),
                &place(2, 0, &[(after, 10), (after + 10, exif.len() - 10)]),
                &place(3, 1, &[(4, xmp.len())]),
            ]
            .concat();
            let boxes = [
                iso(b"hdlr", b"\0\0\0\0\0\0\0\0pict"),
                iso(b"pitm", &[0, 0, 0, 0, 0, 1]),
                iso(b"iinf", &names),
                iso(b"iprp", &properties),
                iso(b"idat", &[b"left", xmp].concat()),
                iso(b"iloc", &places),
                iso(b"xml ", b"\0\0\0\0GPS"),
            ];
            iso(b"meta", &[vec![0; 4], boxes.concat()].concat())
        };
        // The places are of one size whatever they say, so it is known where
        // the picture begins before they are written.
        let mdat = ftyp.len() + meta(0).len() + 8;
        let media = iso(b"mdat", &[picture, &exif].concat());
        [ftyp, meta(mdat), media, iso(b"mpvd", b"a short video with GPS")].concat()
    }

    #[test]
    fn a_heic_keeps_its_picture_where_it_is_and_its_notes_are_empty() {
        let phone = phone_heic();
        let stored = picture_only("image/heic", phone.clone());
        for word in ["GPS", "Make", "xmpmeta", "crtt", "xml ", "mpvd", "video"] {
            assert!(says(&phone, word), "{word}");
            assert!(!says(&stored, word), "{word}");
        }
        assert_eq!(stored.len(), phone.len() - 30, "only the video's box is cut off");
        for (at, (kept, was)) in stored.iter().zip(&phone).enumerate() {
            assert!(kept == was || *kept == 0 || (b"free".contains(kept)), "{at}");
        }
        for word in ["the picture", "left", "hvc1", "Exif", "ispe", "iloc"] {
            assert!(says(&stored, word), "{word}");
        }
        assert_eq!(picture_only("image/heic", stored.clone()), stored, "a second time");
    }

    #[test]
    fn a_heic_ends_with_its_picture() {
        let phone = phone_heic();
        let stored = picture_only("image/heic", phone.clone());
        for more in ["GPS", "GPS, in the maker's own way"] {
            assert_eq!(picture_only("image/heic", [&phone[..], more.as_bytes()].concat()), stored, "{more}");
        }
        let in_the_video = phone.len() - 10;
        assert_eq!(picture_only("image/heic", phone[..in_the_video].to_vec()), stored);
        let in_the_picture = stored.len() - 10;
        assert_eq!(picture_only("image/heic", phone[..in_the_picture].to_vec()), stored[..in_the_picture]);

        // A small one, with its picture in `meta` itself.
        let boxes = [
            iso(b"iinf", &[&[0, 0, 0, 0, 0, 1], &iso(b"infe", b"\x02\0\0\0\0\x01\0\0hvc1\0")[..]].concat()),
            iso(b"iloc", b"\x01\0\0\0\x44\0\0\x01\0\x01\0\x01\0\0\0\x01\0\0\0\0\0\0\0\x0B"),
            iso(b"idat", b"the picture"),
        ];
        let small = [iso(b"ftyp", b"heic"), iso(b"meta", &[vec![0; 4], boxes.concat()].concat())].concat();
        assert_eq!(picture_only("image/heic", [&small[..], b"GPS after the end"].concat()), small);
    }

    #[test]
    fn a_file_that_is_no_photo_and_a_pdf_stay_as_they_came() {
        for (kind, file) in [
            ("application/pdf", b"%PDF-1.7\nscan /GPS".as_slice()),
            ("image/jpeg", b"\xFF\xD8\xFFjpeg"),
            ("image/jpeg", b"\xFF\xD8\xFF\xD9 no picture"),
            ("image/png", b"\x89PNG\r\n\x1a\nphoto"),
            ("image/webp", b"RIFF\0\0\0\0WEBPVP8 "),
            ("image/heic", b"\0\0\0\x18ftypheic...."),
        ] {
            assert_eq!(picture_only(kind, file.to_vec()), file, "{kind}");
        }
    }

    /// Whatever a file says about itself, reading it ends, and nothing is
    /// added to it but the note of how to turn it.
    #[test]
    fn a_broken_or_made_up_file_is_read_to_its_end() {
        for (kind, file) in [
            ("image/jpeg", phone_jpeg(6).0),
            ("image/png", phone_png(6)),
            ("image/webp", phone_webp(6)),
            ("image/heic", phone_heic()),
        ] {
            for end in 0..=file.len() {
                assert!(picture_only(kind, file[..end].to_vec()).len() <= end + 1, "{kind} up to {end}");
            }
            for at in 0..file.len() {
                for byte in [0, 1, 0x7F, 0xFF] {
                    let mut changed = file.clone();
                    changed[at] = byte;
                    assert!(picture_only(kind, changed).len() <= file.len() + 1, "{kind} with {byte} at {at}");
                }
            }
        }
    }
}
