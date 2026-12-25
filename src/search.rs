use rayon::prelude::*;

use crate::block::{Candidate, UNDATED, Verdict, judge_by_filter, judge_by_meta, matches};
use crate::error::{Error, Result};
use crate::level::Level;
use crate::logfile::{Block, LogFile, open_stream, shown_path};
use crate::query::Expr;
use crate::split::{Splitter, trim_entry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub entry: u32,
    pub line: u64,
    pub time: Option<i64>,
    pub level: Level,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub blocks: usize,
    pub blocks_read: usize,
}

pub fn search(log: &LogFile, expr: &Expr, first_block: usize) -> Result<Found> {
    let name = log.name();
    let blocks = &log.blocks[first_block.min(log.blocks.len())..];
    let parts: Vec<(Vec<Hit>, bool)> = blocks
        .par_iter()
        .map(|block| search_block(log, block, expr, &name))
        .collect::<Result<_>>()?;
    let mut found = Found { blocks: blocks.len(), ..Found::default() };
    for (hits, read) in parts {
        found.hits.extend(hits);
        found.blocks_read += usize::from(read);
    }
    Ok(found)
}

fn search_block(log: &LogFile, block: &Block, expr: &Expr, name: &str) -> Result<(Vec<Hit>, bool)> {
    let verdict = judge_by_meta(expr, &block.meta, name);
    if verdict == Verdict::Never {
        return Ok((Vec::new(), false));
    }
    let index = log.load_index(block)?;
    if verdict == Verdict::Maybe && !judge_by_filter(expr, &index) {
        return Ok((Vec::new(), false));
    }
    let needs_text = verdict == Verdict::Maybe && expr.needs_text();
    let raw = if needs_text { log.load_raw(block)? } else { Vec::new() };
    let columns = &index.columns;
    let mut hits = Vec::new();
    for position in 0..columns.starts.len() {
        let candidate = Candidate {
            time: columns.times[position],
            level: Level::from_index(columns.levels[position]),
            line: block.first_line + u64::from(columns.lines[position]) + 1,
            file_name: name,
            dialect: log.dialect,
            bytes: if needs_text { columns.entry_bytes(&raw, position) } else { &[] },
        };
        if verdict == Verdict::Always || matches(expr, &candidate) {
            hits.push(Hit {
                entry: block.first_entry + position as u32,
                line: candidate.line,
                time: (candidate.time != UNDATED).then_some(candidate.time),
                level: candidate.level,
            });
        }
    }
    Ok((hits, needs_text))
}

pub fn read_entries<E: From<Error>>(
    log: &LogFile,
    hits: &[Hit],
    mut visit: impl FnMut(&Hit, &str) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let mut rest = hits;
    for block in &log.blocks {
        let Some(first) = rest.first() else { break };
        let end = block.first_entry + block.meta.entries;
        if first.entry >= end {
            continue;
        }
        let (here, later) = rest.split_at(rest.partition_point(|hit| hit.entry < end));
        let raw = log.load_raw(block)?;
        let columns = log.load_index(block)?.columns;
        for hit in here {
            let bytes = columns.entry_bytes(&raw, (hit.entry - block.first_entry) as usize);
            visit(hit, &String::from_utf8_lossy(bytes))?;
        }
        rest = later;
    }
    Ok(())
}

pub fn full_scan(path: &std::path::Path, expr: &Expr) -> Result<Vec<Hit>> {
    let path = std::fs::canonicalize(path).map_err(Error::io("open", path))?;
    let (source, dialect) = open_stream(&path)?;
    let name = shown_path(&path);
    let mut splitter = Splitter::new(source, dialect);
    let mut hits = Vec::new();
    let (mut entry, mut line) = (0, 1);
    while let Some(block) = splitter.next_block().map_err(Error::io("read", &path))? {
        for (position, span) in block.spans.iter().enumerate() {
            let end = block.spans.get(position + 1).map_or(block.bytes.len(), |s| s.start as usize);
            let bytes = trim_entry(&block.bytes[span.start as usize..end]);
            let text = String::from_utf8_lossy(bytes);
            let parsed = crate::entry::parse(&text, dialect);
            let candidate = Candidate {
                time: parsed.time.unwrap_or(UNDATED),
                level: parsed.level,
                line,
                file_name: &name,
                dialect,
                bytes,
            };
            if matches(expr, &candidate) {
                hits.push(Hit { entry, line, time: parsed.time, level: parsed.level });
            }
            entry += 1;
            line += u64::from(span.newlines);
        }
    }
    Ok(hits)
}
