use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use flate2::read::MultiGzDecoder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::{xxh3_64, xxh3_128};

use crate::block::{self, BlockIndex, BlockMeta, HEADER_LEN};
use crate::entry::{Dialect, Format, detect};
use crate::error::{Error, Result};
use crate::split::{RawBlock, Splitter};

const MAGIC: &[u8; 8] = b"LOGHOLW1";
const HEAD_BYTES: u64 = 4096;
const SAMPLE_BYTES: u64 = 512 * 1024;
const SAMPLE_LINES: usize = 400;
const BATCH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    modified: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Header {
    source: String,
    format: Format,
    gzip: bool,
    stamp: Stamp,
    head_len: u32,
    head_hash: u64,
}

#[derive(Debug)]
pub struct Block {
    pub meta: BlockMeta,
    pub first_entry: u32,
    pub first_line: u64,
    segment: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Unchanged,
    Extended,
    Rebuilt,
}

#[derive(Debug)]
pub struct LogFile {
    pub path: PathBuf,
    pub dialect: Dialect,
    pub gzip: bool,
    pub blocks: Vec<Block>,
    pub warnings: Vec<String>,
    sealed: usize,
    stamp: Stamp,
    head: (u32, u64),
    file: File,
}

struct Opened {
    file: File,
    stamp: Stamp,
    head: Vec<u8>,
    gzip: bool,
}

fn read_at(file: &File, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        let mut bytes = vec![0; length];
        let mut done = 0;
        while done < length {
            let at = offset + done as u64;
            match std::os::windows::fs::FileExt::seek_read(file, &mut bytes[done..], at)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                count => done += count,
            }
        }
        Ok(bytes)
    }
    #[cfg(unix)]
    {
        let mut bytes = vec![0; length];
        std::os::unix::fs::FileExt::read_exact_at(file, &mut bytes, offset)?;
        Ok(bytes)
    }
}

fn open(path: &Path) -> Result<Opened> {
    let file = File::open(path).map_err(Error::io("open", path))?;
    let meta = file.metadata().map_err(Error::io("inspect", path))?;
    if !meta.is_file() {
        return Err(Error::NotAFile(path.to_path_buf()));
    }
    let modified = meta.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    let stamp = Stamp {
        size: meta.len(),
        modified: modified.map_or(0, |elapsed| elapsed.as_micros() as i64),
    };
    let head =
        read_at(&file, 0, stamp.size.min(HEAD_BYTES) as usize).map_err(Error::io("read", path))?;
    let gzip = head.starts_with(&[0x1f, 0x8b]);
    Ok(Opened { file, stamp, head, gzip })
}

pub struct Source {
    reader: Box<dyn Read + Send>,
    problem: Option<String>,
}

impl Source {
    fn at(file: &File, path: &Path, gzip: bool, start: u64, end: u64) -> Result<Self> {
        let mut file = file.try_clone().map_err(Error::io("open", path))?;
        file.seek(SeekFrom::Start(start)).map_err(Error::io("read", path))?;
        let limited = BufReader::with_capacity(1 << 18, file.take(end - start));
        let reader: Box<dyn Read + Send> =
            if gzip { Box::new(MultiGzDecoder::new(limited)) } else { Box::new(limited) };
        Ok(Self { reader, problem: None })
    }
}

impl Read for Source {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.problem.is_some() {
            return Ok(0);
        }
        match self.reader.read(buffer) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData
                        | io::ErrorKind::InvalidInput
                        | io::ErrorKind::UnexpectedEof
                ) =>
            {
                self.problem = Some(format!("the gzip data ends early or is damaged: {error}"));
                Ok(0)
            }
            other => other,
        }
    }
}

fn detect_format(source: Source, reference: i64) -> io::Result<Format> {
    let mut sample = Vec::new();
    source.take(SAMPLE_BYTES).read_to_end(&mut sample)?;
    let text = String::from_utf8_lossy(&sample);
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    Ok(detect(lines.take(SAMPLE_LINES), reference))
}

pub fn open_stream(path: &Path) -> Result<(Source, Dialect)> {
    let opened = open(path)?;
    let source = || Source::at(&opened.file, path, opened.gzip, 0, opened.stamp.size);
    let reference = opened.stamp.modified;
    let format = detect_format(source()?, reference).map_err(Error::io("read", path))?;
    Ok((source()?, Dialect { format, reference }))
}

fn next_batch(splitter: &mut Splitter<&mut Source>) -> io::Result<Vec<RawBlock>> {
    let mut batch = Vec::new();
    let mut bytes = 0;
    while bytes < BATCH_BYTES {
        let Some(block) = splitter.next_block()? else { break };
        bytes += block.bytes.len();
        batch.push(block);
    }
    Ok(batch)
}

impl LogFile {
    pub fn open(path: &Path, cache: Option<&Path>) -> Result<Self> {
        let path = fs::canonicalize(path).map_err(Error::io("open", path))?;
        let opened = open(&path)?;
        let stored = cache.and_then(|dir| load(&index_path(dir, &path), &path));
        let (mut log, change) = match stored {
            Some((header, blocks)) if header.gzip == opened.gzip => {
                Self::from_stored(path, header, blocks, opened)?
            }
            _ => (Self::build(path, opened)?, Change::Rebuilt),
        };
        let worth_saving = change != Change::Unchanged && log.sealed > 0 && log.warnings.is_empty();
        if let (Some(dir), true) = (cache, worth_saving)
            && let Err(error) = log.save(dir)
        {
            log.warnings.push(format!("the index was not saved: {error}"));
        }
        Ok(log)
    }

    fn from_stored(
        path: PathBuf,
        header: Header,
        blocks: Vec<Block>,
        opened: Opened,
    ) -> Result<(Self, Change)> {
        let unchanged = header.stamp == opened.stamp;
        let mut log = Self {
            path,
            dialect: Dialect { format: header.format, reference: opened.stamp.modified },
            gzip: header.gzip,
            sealed: blocks.len(),
            blocks,
            warnings: Vec::new(),
            stamp: header.stamp,
            head: (header.head_len, header.head_hash),
            file: opened.file.try_clone().map_err(Error::io("open", Path::new(&header.source)))?,
        };
        if unchanged {
            if !log.gzip {
                log.extend(opened)?;
            }
            return Ok((log, Change::Unchanged));
        }
        let change = log.advance(opened)?;
        Ok((log, change))
    }

    pub fn refresh(&mut self) -> Result<Change> {
        let opened = open(&self.path)?;
        if opened.stamp == self.stamp {
            return Ok(Change::Unchanged);
        }
        self.advance(opened)
    }

    pub fn rebuild(&mut self) -> Result<()> {
        *self = Self::build(self.path.clone(), open(&self.path)?)?;
        Ok(())
    }

    fn advance(&mut self, opened: Opened) -> Result<Change> {
        if self.continues(&opened) {
            self.extend(opened)?;
            return Ok(Change::Extended);
        }
        let grew = !self.gzip && opened.stamp.size >= self.stamp.size && self.same_head(&opened);
        *self = Self::build(self.path.clone(), opened)?;
        Ok(if grew && self.sealed == 0 { Change::Extended } else { Change::Rebuilt })
    }

    fn same_head(&self, opened: &Opened) -> bool {
        let known = opened.head.get(..self.head.0 as usize);
        known.is_some_and(|head| xxh3_64(head) == self.head.1)
    }

    pub fn name(&self) -> String {
        shown_path(&self.path)
    }

    pub fn ends_with_newline(&self) -> Result<bool> {
        let Some(last) = self.blocks.last() else { return Ok(true) };
        Ok(self.load_raw(last)?.ends_with(b"\n"))
    }

    fn continues(&self, opened: &Opened) -> bool {
        let sealed = &self.blocks[..self.sealed];
        let Some(last) = sealed.last() else { return false };
        if self.gzip
            || opened.gzip
            || opened.stamp.size < self.stamp.size
            || !self.same_head(opened)
        {
            return false;
        }
        let same = |block: &Block| {
            read_at(&opened.file, block.meta.base, block.meta.raw_len as usize)
                .is_ok_and(|bytes| xxh3_64(&bytes) == block.meta.raw_hash)
        };
        if opened.stamp.size == self.stamp.size { sealed.par_iter().all(same) } else { same(last) }
    }

    fn build(path: PathBuf, opened: Opened) -> Result<Self> {
        let reference = opened.stamp.modified;
        let sample = Source::at(&opened.file, &path, opened.gzip, 0, opened.stamp.size)?;
        let format = detect_format(sample, reference).map_err(Error::io("read", &path))?;
        let mut log = Self {
            dialect: Dialect { format, reference },
            gzip: opened.gzip,
            blocks: Vec::new(),
            warnings: Vec::new(),
            sealed: 0,
            stamp: opened.stamp,
            head: (opened.head.len() as u32, xxh3_64(&opened.head)),
            file: opened.file.try_clone().map_err(Error::io("open", &path))?,
            path,
        };
        log.extend(opened)?;
        Ok(log)
    }

    fn extend(&mut self, opened: Opened) -> Result<()> {
        self.blocks.truncate(self.sealed);
        self.dialect.reference = opened.stamp.modified;
        let mut base = self.unpacked_size();
        let mut source = Source::at(&opened.file, &self.path, self.gzip, base, opened.stamp.size)?;
        let mut splitter = Splitter::new(&mut source, self.dialect);
        loop {
            let batch = next_batch(&mut splitter).map_err(Error::io("read", &self.path))?;
            if batch.is_empty() {
                break;
            }
            let mut placed = Vec::with_capacity(batch.len());
            for raw in batch {
                let start = base;
                base += raw.bytes.len() as u64;
                placed.push((start, raw));
            }
            let (dialect, gzip) = (self.dialect, self.gzip);
            let built: Vec<_> = placed
                .par_iter()
                .map(|(start, raw)| (block::build(raw, *start, dialect, gzip), raw.complete))
                .collect();
            for (indexed, complete) in built {
                self.push(indexed.meta, indexed.segment)?;
                self.sealed += usize::from(complete || self.gzip);
            }
        }
        self.warnings.extend(source.problem);
        self.stamp = opened.stamp;
        self.file = opened.file;
        Ok(())
    }

    fn push(&mut self, meta: BlockMeta, segment: Vec<u8>) -> Result<()> {
        let too_many = || Error::TooManyEntries(self.path.clone());
        let first_entry = self.entries();
        first_entry.checked_add(meta.entries).ok_or_else(too_many)?;
        let first_line = self.lines();
        self.blocks.push(Block { meta, first_entry, first_line, segment });
        Ok(())
    }

    pub fn entries(&self) -> u32 {
        self.blocks.last().map_or(0, |block| block.first_entry + block.meta.entries)
    }

    pub fn lines(&self) -> u64 {
        self.blocks.last().map_or(0, |block| block.first_line + u64::from(block.meta.newlines))
    }

    pub fn unpacked_size(&self) -> u64 {
        self.blocks.last().map_or(0, |block| block.meta.end())
    }

    pub fn index_size(&self) -> u64 {
        self.blocks.iter().map(|block| block.segment.len() as u64).sum()
    }

    pub fn time_range(&self) -> Option<(i64, i64)> {
        let dated = || self.blocks.iter().filter(|block| block.meta.dated > 0);
        let first = dated().map(|block| block.meta.first_time).min()?;
        Some((first, dated().map(|block| block.meta.last_time).max()?))
    }

    pub fn load_index(&self, block: &Block) -> Result<BlockIndex> {
        let body = &block.segment[HEADER_LEN..HEADER_LEN + block.meta.index_len()];
        BlockIndex::decode(&block.meta, body).ok_or_else(|| Error::Changed(self.path.clone()))
    }

    pub fn load_raw(&self, block: &Block) -> Result<Vec<u8>> {
        let changed = || Error::Changed(self.path.clone());
        let length = block.meta.raw_len as usize;
        let bytes = if self.gzip {
            let packed = &block.segment[HEADER_LEN + block.meta.index_len()..];
            let packed = packed.get(4..).ok_or_else(changed)?;
            lz4_flex::decompress(packed, length).map_err(|_| changed())?
        } else {
            read_at(&self.file, block.meta.base, length).map_err(|_| changed())?
        };
        if xxh3_64(&bytes) == block.meta.raw_hash { Ok(bytes) } else { Err(changed()) }
    }

    fn save(&self, dir: &Path) -> Result<()> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(dir).map_err(Error::io("create", dir))?;
        let target = index_path(dir, &self.path);
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = target.with_extension(format!("{}-{serial}.tmp", std::process::id()));
        let written = self.write_index(&temp).and_then(|()| fs::rename(&temp, &target));
        written.map_err(|error| {
            let _ = fs::remove_file(&temp);
            Error::io("write", &target)(error)
        })
    }

    fn write_index(&self, temp: &Path) -> io::Result<()> {
        let header = Header {
            source: self.path.display().to_string(),
            format: self.dialect.format,
            gzip: self.gzip,
            stamp: self.stamp,
            head_len: self.head.0,
            head_hash: self.head.1,
        };
        let body = serde_json::to_vec(&header)?;
        let mut out = io::BufWriter::new(File::create_new(temp)?);
        out.write_all(MAGIC)?;
        out.write_all(&(body.len() as u32).to_le_bytes())?;
        out.write_all(&xxh3_64(&body).to_le_bytes())?;
        out.write_all(&body)?;
        for block in &self.blocks[..self.sealed] {
            out.write_all(&block.segment)?;
        }
        out.flush()
    }
}

pub fn shown_path(path: &Path) -> String {
    let full = path.display().to_string();
    full.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(full)
}

pub fn index_path(dir: &Path, source: &Path) -> PathBuf {
    dir.join(format!("{:032x}.lhx", xxh3_128(source.as_os_str().as_encoded_bytes())))
}

fn load(index: &Path, source: &Path) -> Option<(Header, Vec<Block>)> {
    let bytes = fs::read(index).ok()?;
    let rest = bytes.strip_prefix(MAGIC)?;
    let (length, rest) = rest.split_first_chunk::<4>()?;
    let (hash, rest) = rest.split_first_chunk::<8>()?;
    let (body, mut rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    if xxh3_64(body) != u64::from_le_bytes(*hash) {
        return None;
    }
    let header: Header = serde_json::from_slice(body).ok()?;
    if header.source != source.display().to_string() {
        return None;
    }
    let mut blocks: Vec<Block> = Vec::new();
    let (mut first_entry, mut first_line, mut base) = (0_u32, 0_u64, 0_u64);
    while !rest.is_empty() {
        let meta = BlockMeta::decode(rest.first_chunk()?)?;
        let (segment, tail) = rest.split_at_checked(meta.segment_len())?;
        let index = &segment[HEADER_LEN..HEADER_LEN + meta.index_len()];
        if meta.base != base || xxh3_64(index) != meta.body_hash {
            return None;
        }
        base = meta.end();
        let next_entry = first_entry.checked_add(meta.entries)?;
        let next_line = first_line + u64::from(meta.newlines);
        blocks.push(Block { meta, first_entry, first_line, segment: segment.to_vec() });
        (first_entry, first_line, rest) = (next_entry, next_line, tail);
    }
    (!blocks.is_empty()).then_some((header, blocks))
}
