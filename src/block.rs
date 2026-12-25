use std::borrow::Cow;

use xxhash_rust::xxh3::xxh3_64;

use crate::bloom::{self, Collector};
use crate::entry::{Dialect, Parsed, parse};
use crate::level::Level;
use crate::query::{Expr, Test, TimeTest, canonical};
use crate::split::{RawBlock, trim_entry};

pub const UNDATED: i64 = i64::MIN;
pub const HEADER_LEN: usize = 96;
const MAGIC: u32 = 0x3147_534c;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlockMeta {
    pub base: u64,
    pub raw_len: u32,
    pub entries: u32,
    pub newlines: u32,
    pub dated: u32,
    pub first_time: i64,
    pub last_time: i64,
    pub levels: u8,
    pub columns_len: u32,
    pub filter_len: u32,
    pub data_len: u32,
    pub raw_hash: u64,
    pub body_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Columns {
    pub starts: Vec<u32>,
    pub lines: Vec<u32>,
    pub times: Vec<i64>,
    pub levels: Vec<u8>,
}

pub struct Indexed {
    pub meta: BlockMeta,
    pub segment: Vec<u8>,
    pub yearless: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Never,
    Maybe,
    Always,
}

impl BlockMeta {
    pub fn segment_len(&self) -> usize {
        HEADER_LEN + self.index_len() + self.data_len as usize
    }

    pub fn index_len(&self) -> usize {
        self.columns_len as usize + self.filter_len as usize
    }

    pub fn end(&self) -> u64 {
        self.base + u64::from(self.raw_len)
    }

    fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0; HEADER_LEN];
        let mut pos = 0;
        let mut put = |bytes: &[u8]| {
            out[pos..pos + bytes.len()].copy_from_slice(bytes);
            pos += bytes.len();
        };
        put(&MAGIC.to_le_bytes());
        put(&self.raw_len.to_le_bytes());
        put(&self.base.to_le_bytes());
        put(&self.entries.to_le_bytes());
        put(&self.newlines.to_le_bytes());
        put(&self.dated.to_le_bytes());
        put(&u32::from(self.levels).to_le_bytes());
        put(&self.first_time.to_le_bytes());
        put(&self.last_time.to_le_bytes());
        put(&self.columns_len.to_le_bytes());
        put(&self.filter_len.to_le_bytes());
        put(&self.data_len.to_le_bytes());
        put(&0_u32.to_le_bytes());
        put(&self.raw_hash.to_le_bytes());
        put(&self.body_hash.to_le_bytes());
        let hash = xxh3_64(&out[..HEADER_LEN - 8]);
        out[HEADER_LEN - 8..].copy_from_slice(&hash.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; HEADER_LEN]) -> Option<Self> {
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or_default());
        let long = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default());
        let intact = word(0) == MAGIC && long(HEADER_LEN - 8) == xxh3_64(&bytes[..HEADER_LEN - 8]);
        intact.then(|| Self {
            raw_len: word(4),
            base: long(8),
            entries: word(16),
            newlines: word(20),
            dated: word(24),
            levels: word(28) as u8,
            first_time: long(32) as i64,
            last_time: long(40) as i64,
            columns_len: word(48),
            filter_len: word(52),
            data_len: word(56),
            raw_hash: long(64),
            body_hash: long(72),
        })
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn take_varint(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*pos)?;
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

impl Columns {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.starts.len() * 6);
        let mut last_start = 0;
        let mut last_line = 0;
        let mut last_time = 0_i64;
        for index in 0..self.starts.len() {
            let time = self.times[index];
            let dated = time != UNDATED;
            out.push(self.levels[index] | u8::from(dated) << 3);
            put_varint(&mut out, u64::from(self.starts[index] - last_start));
            put_varint(&mut out, u64::from(self.lines[index] - last_line));
            last_start = self.starts[index];
            last_line = self.lines[index];
            if dated {
                let delta = time.wrapping_sub(last_time);
                put_varint(&mut out, ((delta << 1) ^ (delta >> 63)) as u64);
                last_time = time;
            }
        }
        lz4_flex::compress_prepend_size(&out)
    }

    fn decode(bytes: &[u8], entries: usize) -> Option<Self> {
        let raw = lz4_flex::decompress_size_prepended(bytes).ok()?;
        let mut columns = Self::default();
        let (mut pos, mut start, mut line, mut time) = (0, 0_u32, 0_u32, 0_i64);
        for _ in 0..entries {
            let flags = *raw.get(pos)?;
            pos += 1;
            start = start.checked_add(u32::try_from(take_varint(&raw, &mut pos)?).ok()?)?;
            line = line.checked_add(u32::try_from(take_varint(&raw, &mut pos)?).ok()?)?;
            columns.starts.push(start);
            columns.lines.push(line);
            columns.levels.push(flags & 7);
            if flags & 8 == 0 {
                columns.times.push(UNDATED);
                continue;
            }
            let coded = take_varint(&raw, &mut pos)?;
            time = time.wrapping_add((coded >> 1) as i64 ^ -((coded & 1) as i64));
            columns.times.push(time);
        }
        (pos == raw.len()).then_some(columns)
    }

    pub fn entry_bytes<'a>(&self, raw: &'a [u8], index: usize) -> &'a [u8] {
        let start = self.starts[index] as usize;
        let end = self.starts.get(index + 1).map_or(raw.len(), |next| *next as usize);
        trim_entry(&raw[start..end])
    }
}

pub fn build(block: &RawBlock, base: u64, dialect: Dialect, keep_data: bool) -> Indexed {
    let mut collector = Collector::default();
    let mut columns = Columns::default();
    let mut meta = BlockMeta {
        base,
        raw_len: block.bytes.len() as u32,
        entries: block.spans.len() as u32,
        first_time: i64::MAX,
        last_time: i64::MIN,
        raw_hash: xxh3_64(&block.bytes),
        ..BlockMeta::default()
    };
    columns.starts = block.spans.iter().map(|span| span.start).collect();
    let mut yearless = false;
    for (index, span) in block.spans.iter().enumerate() {
        let text = String::from_utf8_lossy(columns.entry_bytes(&block.bytes, index));
        let parsed = parse(&text, dialect);
        collector.add_text(text.to_ascii_lowercase().as_bytes());
        collect_fields(&mut collector, &parsed);
        yearless |= parsed.yearless;
        columns.lines.push(meta.newlines);
        columns.times.push(parsed.time.unwrap_or(UNDATED));
        columns.levels.push(parsed.level as u8);
        meta.newlines += span.newlines;
        meta.levels |= parsed.level.bit();
        if let Some(time) = parsed.time {
            meta.dated += 1;
            meta.first_time = meta.first_time.min(time);
            meta.last_time = meta.last_time.max(time);
        }
    }
    let mut body = columns.encode();
    meta.columns_len = body.len() as u32;
    body.extend(collector.finish());
    meta.filter_len = body.len() as u32 - meta.columns_len;
    meta.body_hash = xxh3_64(&body);
    if keep_data {
        let data = lz4_flex::compress_prepend_size(&block.bytes);
        meta.data_len = data.len() as u32;
        body.extend(data);
    }
    let mut segment = Vec::with_capacity(HEADER_LEN + body.len());
    segment.extend_from_slice(&meta.encode());
    segment.extend(body);
    Indexed { meta, segment, yearless }
}

fn collect_fields(collector: &mut Collector, parsed: &Parsed) {
    let message = (Cow::Borrowed("message"), parsed.message.clone());
    for (name, value) in parsed.fields.iter().chain([&message]) {
        let name = name.to_ascii_lowercase();
        collector.add(bloom::field_id(&name));
        collector.add(bloom::pair_id(&name, &canonical(value)));
        if let Cow::Owned(decoded) = value {
            collector.add_text(decoded.to_ascii_lowercase().as_bytes());
        }
    }
}

pub struct BlockIndex {
    pub columns: Columns,
    filter: Vec<u8>,
}

impl BlockIndex {
    pub fn decode(meta: &BlockMeta, body: &[u8]) -> Option<Self> {
        if body.len() != meta.index_len() || xxh3_64(body) != meta.body_hash {
            return None;
        }
        let (columns, filter) = body.split_at(meta.columns_len as usize);
        let columns = Columns::decode(columns, meta.entries as usize)?;
        Some(Self { columns, filter: filter.to_vec() })
    }
}

pub fn judge_by_meta(expr: &Expr, meta: &BlockMeta, file_name: &str) -> Verdict {
    judge(expr, &|leaf| match leaf {
        Expr::Levels(mask) => {
            if meta.levels & mask == 0 {
                Verdict::Never
            } else if meta.levels & !mask == 0 {
                Verdict::Always
            } else {
                Verdict::Maybe
            }
        }
        Expr::Time(test) => judge_time(test, meta),
        Expr::File(test) if test.accepts(file_name) => Verdict::Always,
        Expr::File(_) => Verdict::Never,
        _ => Verdict::Maybe,
    })
}

fn judge_time(test: &TimeTest, meta: &BlockMeta) -> Verdict {
    if meta.dated == 0 {
        return Verdict::Never;
    }
    let all_dated = meta.dated == meta.entries;
    let (always, never) = match test {
        TimeTest::Known => (true, false),
        TimeTest::Within(from, to) => (
            meta.first_time >= *from && meta.last_time < *to,
            meta.last_time < *from || meta.first_time >= *to,
        ),
        TimeTest::Outside(from, to) => (
            meta.last_time < *from || meta.first_time >= *to,
            meta.first_time >= *from && meta.last_time < *to,
        ),
    };
    match (never, always && all_dated) {
        (true, _) => Verdict::Never,
        (_, true) => Verdict::Always,
        _ => Verdict::Maybe,
    }
}

pub fn judge_by_filter(expr: &Expr, index: &BlockIndex) -> bool {
    let filter = &index.filter;
    let possible = |found: bool| if found { Verdict::Maybe } else { Verdict::Never };
    let verdict = judge(expr, &|leaf| match leaf {
        Expr::Text(needle) => possible(bloom::may_contain_text(filter, &needle.lower)),
        Expr::Field(name, test) => possible(
            bloom::contains(filter, bloom::field_id(name))
                && match test {
                    Test::Equal(value) => bloom::contains(filter, bloom::pair_id(name, value)),
                    Test::Contains(needle) => bloom::may_contain_text(filter, &needle.lower),
                    Test::Glob(pieces) => {
                        pieces.iter().all(|piece| bloom::may_contain_text(filter, piece))
                    }
                    Test::Exists | Test::NotEqual(_) | Test::Compare(..) => true,
                },
        ),
        _ => Verdict::Maybe,
    });
    verdict != Verdict::Never
}

fn judge(expr: &Expr, leaf: &dyn Fn(&Expr) -> Verdict) -> Verdict {
    match expr {
        Expr::All => Verdict::Always,
        Expr::And(items) => {
            let mut result = Verdict::Always;
            for item in items {
                match judge(item, leaf) {
                    Verdict::Never => return Verdict::Never,
                    Verdict::Maybe => result = Verdict::Maybe,
                    Verdict::Always => {}
                }
            }
            result
        }
        Expr::Or(items) => {
            let mut result = Verdict::Never;
            for item in items {
                match judge(item, leaf) {
                    Verdict::Always => return Verdict::Always,
                    Verdict::Maybe => result = Verdict::Maybe,
                    Verdict::Never => {}
                }
            }
            result
        }
        Expr::Not(inner) => match judge(inner, leaf) {
            Verdict::Never => Verdict::Always,
            Verdict::Maybe => Verdict::Maybe,
            Verdict::Always => Verdict::Never,
        },
        other => leaf(other),
    }
}

pub struct Candidate<'a> {
    pub time: i64,
    pub level: Level,
    pub line: u64,
    pub file_name: &'a str,
    pub dialect: Dialect,
    pub bytes: &'a [u8],
}

pub fn matches(expr: &Expr, candidate: &Candidate) -> bool {
    let mut lazy = Lazy { candidate, lower: None, parsed: None };
    let text = if expr.needs_text() {
        String::from_utf8_lossy(candidate.bytes)
    } else {
        Cow::Borrowed("")
    };
    lazy.evaluate(expr, &text)
}

struct Lazy<'a, 'b> {
    candidate: &'b Candidate<'a>,
    lower: Option<String>,
    parsed: Option<Parsed<'b>>,
}

impl<'b> Lazy<'_, 'b> {
    fn evaluate(&mut self, expr: &Expr, text: &'b str) -> bool {
        match expr {
            Expr::All => true,
            Expr::And(items) => items.iter().all(|item| self.evaluate(item, text)),
            Expr::Or(items) => items.iter().any(|item| self.evaluate(item, text)),
            Expr::Not(inner) => !self.evaluate(inner, text),
            Expr::Levels(mask) => mask & self.candidate.level.bit() != 0,
            Expr::Time(test) => time_accepts(test, self.candidate.time),
            Expr::File(test) => test.accepts(self.candidate.file_name),
            Expr::Line(test) => test.accepts(&self.candidate.line.to_string()),
            Expr::Pattern(pattern) => pattern.is_match(text),
            Expr::Text(needle) => {
                needle.found_in_lower(self.lower.get_or_insert_with(|| text.to_ascii_lowercase()))
            }
            Expr::Field(name, test) => {
                let dialect = self.candidate.dialect;
                let parsed = self.parsed.get_or_insert_with(|| parse(text, dialect));
                field_value(parsed, name).is_some_and(|value| test.accepts(value))
            }
        }
    }
}

pub fn field_value<'p>(parsed: &'p Parsed, name: &str) -> Option<&'p str> {
    if name == "message" { Some(&parsed.message) } else { parsed.field(name) }
}

fn time_accepts(test: &TimeTest, time: i64) -> bool {
    time != UNDATED
        && match test {
            TimeTest::Known => true,
            TimeTest::Within(from, to) => (*from..*to).contains(&time),
            TimeTest::Outside(from, to) => !(*from..*to).contains(&time),
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Format;
    use crate::query::Clock;
    use crate::split::Splitter;

    const DIALECT: Dialect = Dialect { format: Format::Json, reference: 0 };

    fn indexed(text: &str) -> (BlockMeta, BlockIndex, Vec<u8>) {
        let block = Splitter::new(text.as_bytes(), DIALECT).next_block().unwrap().unwrap();
        let built = build(&block, 0, DIALECT, true);
        let header = built.segment[..HEADER_LEN].try_into().unwrap();
        let meta = BlockMeta::decode(&header).unwrap();
        assert_eq!(meta, built.meta);
        assert_eq!(meta.segment_len(), built.segment.len());
        let body = &built.segment[HEADER_LEN..HEADER_LEN + meta.index_len()];
        (meta.clone(), BlockIndex::decode(&meta, body).unwrap(), built.segment)
    }

    #[test]
    fn columns_round_trip() {
        let mut rng = fastrand::Rng::with_seed(2);
        let mut columns = Columns::default();
        for index in 0..500_u32 {
            columns.starts.push(index * 40);
            columns.lines.push(index * 2);
            columns.times.push(if rng.bool() { UNDATED } else { rng.i64(i64::MIN + 1..) });
            columns.levels.push(rng.u8(0..7));
        }
        assert_eq!(Columns::decode(&columns.encode(), 500), Some(columns.clone()));
        assert_eq!(Columns::decode(&columns.encode(), 501), None);
        assert_eq!(Columns::decode(b"junk", 1), None);
    }

    #[test]
    fn damaged_segments_are_noticed() {
        let (meta, _, segment) = indexed("{\"a\":1}\n{\"b\":2}\n");
        for at in 0..HEADER_LEN + meta.index_len() {
            let mut broken = segment.clone();
            broken[at] ^= 0x10;
            let header = BlockMeta::decode(&broken[..HEADER_LEN].try_into().unwrap());
            let body = BlockIndex::decode(&meta, &broken[HEADER_LEN..HEADER_LEN + meta.index_len()]);
            assert!(header.is_none() || body.is_none(), "byte {at}");
        }
    }

    #[test]
    fn filter_sees_decoded_and_numeric_values() {
        let (_, index, _) = indexed(r#"{"name":"caf\u00e9 \"bar\"","n":5e2}"#);
        for (query, expected) in [
            ("name~\"café\"", true),
            ("name:\"café \\\"bar\\\"\"", true),
            ("name~\"fé \\\"ba\"", true),
            ("n:500", true),
            ("n:501", false),
            ("missing:*", false),
            ("absent", false),
            ("NOT absent", true),
        ] {
            let expr = Expr::parse(query, Clock::default()).unwrap();
            assert_eq!(judge_by_filter(&expr, &index), expected, "{query}");
        }
    }
}
