use std::io::{self, Read};

use crate::entry::{Dialect, starts_entry};

pub const BLOCK_TARGET: usize = 256 * 1024;
pub const MAX_LINE: usize = 4 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRY_LINES: u32 = 5000;
pub const MAX_BLOCK_ENTRIES: usize = 8192;
const READ_SIZE: usize = 1024 * 1024;
const LINE_START_WINDOW: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub newlines: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBlock {
    pub bytes: Vec<u8>,
    pub spans: Vec<Span>,
    pub complete: bool,
}

pub struct Splitter<R> {
    source: R,
    dialect: Dialect,
    buffer: Vec<u8>,
    scanned: usize,
    searched: usize,
    after_cut: bool,
    spans: Vec<Span>,
    ended: bool,
}

pub fn line_head(line: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&line[..line.len().min(LINE_START_WINDOW)])
}

impl<R: Read> Splitter<R> {
    pub fn new(source: R, dialect: Dialect) -> Self {
        Self {
            source,
            dialect,
            buffer: Vec::new(),
            scanned: 0,
            searched: 0,
            after_cut: false,
            spans: Vec::new(),
            ended: false,
        }
    }

    pub fn next_block(&mut self) -> io::Result<Option<RawBlock>> {
        loop {
            if let Some(end) = self.line_end() {
                if let Some(block) = self.accept_line(end) {
                    return Ok(Some(block));
                }
            } else if self.ended {
                return Ok(self.finish());
            } else {
                self.fill()?;
            }
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        let before = self.buffer.len();
        let read = (&mut self.source).take(READ_SIZE as u64).read_to_end(&mut self.buffer)?;
        debug_assert_eq!(self.buffer.len(), before + read);
        self.ended = read == 0;
        Ok(())
    }

    fn line_end(&mut self) -> Option<usize> {
        let limit = self.buffer.len().min(self.scanned + MAX_LINE);
        if let Some(offset) = memchr::memchr(b'\n', &self.buffer[self.searched..limit]) {
            return Some(self.searched + offset + 1);
        }
        self.searched = limit;
        if limit == self.scanned + MAX_LINE || (self.ended && limit > self.scanned) {
            return Some(limit);
        }
        None
    }

    fn accept_line(&mut self, end: usize) -> Option<RawBlock> {
        let start = self.scanned;
        let has_newline = self.buffer[end - 1] == b'\n';
        let begins = self.begins_entry(start, end);
        let block = if begins && self.block_is_full(start) { Some(self.seal(start)) } else { None };
        let offset = if block.is_some() { start } else { 0 };
        if begins {
            self.spans.push(Span { start: (start - offset) as u32, newlines: 0 });
        }
        if let Some(span) = self.spans.last_mut() {
            span.newlines += u32::from(has_newline);
        }
        self.scanned = end - offset;
        self.searched = self.scanned;
        self.after_cut = !has_newline;
        block
    }

    fn begins_entry(&self, start: usize, end: usize) -> bool {
        let Some(open) = self.spans.last() else { return true };
        self.after_cut
            || start - open.start as usize >= MAX_ENTRY_BYTES
            || open.newlines >= MAX_ENTRY_LINES
            || starts_entry(&line_head(&self.buffer[start..end]), self.dialect)
    }

    fn block_is_full(&self, start: usize) -> bool {
        start >= BLOCK_TARGET || self.spans.len() >= MAX_BLOCK_ENTRIES
    }

    fn seal(&mut self, end: usize) -> RawBlock {
        let rest = self.buffer.split_off(end);
        let bytes = std::mem::replace(&mut self.buffer, rest);
        RawBlock { bytes, spans: std::mem::take(&mut self.spans), complete: true }
    }

    fn finish(&mut self) -> Option<RawBlock> {
        if self.buffer.is_empty() {
            return None;
        }
        self.scanned = 0;
        self.searched = 0;
        let bytes = std::mem::take(&mut self.buffer);
        Some(RawBlock { bytes, spans: std::mem::take(&mut self.spans), complete: false })
    }
}

pub fn trim_entry(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|b| !matches!(b, b'\n' | b'\r')).map_or(0, |at| at + 1);
    &bytes[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Format;

    fn dialect(format: Format) -> Dialect {
        Dialect { format, reference: 1_767_225_600_000_000 }
    }

    struct Dribble<'a>(&'a [u8], fastrand::Rng);

    impl Read for Dribble<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let count = self.1.usize(1..64).min(self.0.len()).min(out.len());
            out[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    fn blocks(bytes: &[u8], format: Format) -> Vec<RawBlock> {
        let mut splitter = Splitter::new(bytes, dialect(format));
        std::iter::from_fn(|| splitter.next_block().unwrap()).collect()
    }

    fn entries(blocks: &[RawBlock]) -> Vec<String> {
        blocks
            .iter()
            .flat_map(|block| {
                (0..block.spans.len()).map(|index| {
                    let start = block.spans[index].start as usize;
                    let end = block.spans.get(index + 1).map_or(block.bytes.len(), |s| s.start as usize);
                    String::from_utf8_lossy(trim_entry(&block.bytes[start..end])).into_owned()
                })
            })
            .collect()
    }

    #[test]
    fn joins_stack_traces() {
        let text = "2025-01-01 00:00:00 ERROR a\njava.lang.X: b\n\tat c\n\n2025-01-01 00:00:01 INFO d";
        let found = entries(&blocks(text.as_bytes(), Format::Timestamped));
        assert_eq!(found, ["2025-01-01 00:00:00 ERROR a\njava.lang.X: b\n\tat c", "2025-01-01 00:00:01 INFO d"]);
        let text = "boom\n  at x\nCaused by: y\n  at z\nnext\r\n";
        let found = entries(&blocks(text.as_bytes(), Format::Plain));
        assert_eq!(found, ["boom\n  at x\nCaused by: y\n  at z", "next"]);
    }

    #[test]
    fn empty_input_has_no_blocks() {
        assert!(blocks(b"", Format::Plain).is_empty());
        assert_eq!(entries(&blocks(b"\n\n", Format::Plain)), [""]);
    }

    #[test]
    fn very_long_lines_are_cut_into_pieces() {
        let mut bytes = vec![b'x'; MAX_LINE * 2 + 10];
        bytes.extend_from_slice(b"\nnext\n");
        let found = blocks(&bytes, Format::Plain);
        let lengths: Vec<usize> = entries(&found).iter().map(String::len).collect();
        assert_eq!(lengths, [MAX_LINE, MAX_LINE, 10, 4]);
        let newlines: Vec<u32> = found.iter().flat_map(|b| b.spans.iter().map(|s| s.newlines)).collect();
        assert_eq!(newlines, [0, 0, 1, 1]);
    }

    #[test]
    fn endless_continuations_are_bounded() {
        let mut text = String::from("start\n");
        text.push_str(&"  more\n".repeat(MAX_ENTRY_LINES as usize * 2));
        let found = blocks(text.as_bytes(), Format::Plain);
        assert_eq!(entries(&found).len(), 3);
    }

    fn random_log(rng: &mut fastrand::Rng, lines: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..lines {
            match rng.u8(0..12) {
                0 => out.extend_from_slice(b"\tat frame"),
                1 => {}
                2 => out.extend_from_slice(b"loose text"),
                3 => out.extend((0..rng.usize(0..900)).map(|_| rng.u8(..)).filter(|b| *b != b'\n')),
                _ => out.extend_from_slice(
                    format!("2025-01-01 00:00:{:02} n={}", rng.u8(0..60), rng.u32(..)).as_bytes(),
                ),
            }
            out.push(b'\n');
        }
        out
    }

    #[test]
    fn blocks_cover_every_byte_whatever_the_read_size() {
        let mut rng = fastrand::Rng::with_seed(9);
        for format in [Format::Timestamped, Format::Plain, Format::Json] {
            let bytes = random_log(&mut rng, 30_000);
            let whole = blocks(&bytes, format);
            assert!(whole.len() > 2);
            let joined: Vec<u8> = whole.iter().flat_map(|b| b.bytes.clone()).collect();
            assert_eq!(joined, bytes);
            let mut dribble = Splitter::new(Dribble(&bytes, rng.fork()), dialect(format));
            let again: Vec<_> = std::iter::from_fn(|| dribble.next_block().unwrap()).collect();
            assert_eq!(whole, again);
        }
    }

    #[test]
    fn restarting_at_a_block_boundary_gives_the_same_blocks() {
        let mut rng = fastrand::Rng::with_seed(10);
        let bytes = random_log(&mut rng, 40_000);
        let whole = blocks(&bytes, Format::Timestamped);
        let mut offset = 0;
        for index in 0..whole.len() {
            assert_eq!(blocks(&bytes[offset..], Format::Timestamped), whole[index..]);
            offset += whole[index].bytes.len();
        }
    }
}
