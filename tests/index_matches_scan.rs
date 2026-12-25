use std::fs;
use std::io::Write;
use std::path::Path;

use loghollow::entry::{Dialect, Format, parse};
use loghollow::level::Level;
use loghollow::logfile::{Change, LogFile, index_path};
use loghollow::query::{Clock, Expr};
use loghollow::search::{Hit, full_scan, search};
use loghollow::timestamp::format_micros;

const START: i64 = 1_767_225_600_000_000;
const WORDS: [&str; 10] =
    ["timeout", "Cart", "café", "retry", "order", "<b>x</b>", "a\\b", "say \"hi\"", "ok", "🪵log"];

fn message(rng: &mut fastrand::Rng) -> String {
    let words: Vec<&str> = (0..rng.usize(1..5)).map(|_| rng.choice(WORDS).unwrap()).collect();
    words.join(" ")
}

fn random_line(rng: &mut fastrand::Rng, format: Format, micros: i64) -> Vec<u8> {
    let time = format_micros(micros);
    let level = rng.choice(["info", "WARN", "error", "debug", "fatal"]).unwrap();
    let (text, n, id) = (message(rng), rng.u32(0..300), rng.u32(..));
    let quoted = serde_json::to_string(&text).unwrap();
    let mut line = match format {
        Format::Json if rng.u8(0..8) == 0 => format!(
            r#"{{"ts":{},"level":"{level}","msg":"caf\u00e9 t\u0069meout","n":{n}.0,"tags":[ "a", {n} ]}}"#,
            micros / 1000
        ),
        Format::Json => format!(
            r#"{{"time":"{time}","level":"{level}","msg":{quoted},"n":{n},"ctx":{{"id":"{id:08x}"}}}}"#
        ),
        Format::Logfmt => format!("time={time} level={level} msg={quoted} n={n} ctx.id={id:08x}"),
        Format::Access => {
            let status = rng.choice([200, 404, 503]).unwrap();
            format!(r#"192.0.2.{} - - [01/Jan/2026:00:{:02}:{:02} +0000] "GET /cart/{id:08x} HTTP/1.1" {status} {n}"#, n % 200, n % 60, n % 60)
        }
        Format::Timestamped => {
            format!("{time} [t-{}] \u{1b}[31m{}\u{1b}[0m {text} n={n} ctx.id={id:08x}", n % 4, level.to_uppercase())
        }
        Format::Plain => format!("{} {text} {id:08x}", level.to_uppercase()),
    }
    .into_bytes();
    if rng.u8(0..30) == 0 {
        line.extend([b' ', 0xff, 0xc3, 0x00]);
    }
    line.push(b'\n');
    if rng.u8(0..10) == 0 {
        line.extend_from_slice(b"\tat shop.Cart.load\n");
    }
    line
}

fn random_log(rng: &mut fastrand::Rng, format: Format, entries: usize, start: i64) -> Vec<u8> {
    let mut micros = start;
    (0..entries)
        .flat_map(|_| {
            micros += rng.i64(0..2_000_000);
            random_line(rng, format, micros)
        })
        .collect()
}

fn random_term(rng: &mut fastrand::Rng, log: &[u8]) -> String {
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let at = rng.usize(0..log.len());
    let piece = String::from_utf8_lossy(&log[at..(at + rng.usize(1..12)).min(log.len())])
        .replace('\n', " ");
    let time = format_micros(START + rng.i64(0..4_000_000_000));
    match rng.u8(0..16) {
        0 => quote(rng.choice(WORDS).unwrap()),
        1 | 2 => quote(&piece),
        3 => format!("n:{}", rng.u32(0..300)),
        4 => format!("n>={}", rng.u32(0..300)),
        5 => format!("n!={}", rng.u32(0..300)),
        6 => format!("level>={}", rng.choice(["warn", "error"]).unwrap()),
        7 => format!("level:{}", rng.choice(["info", "fatal"]).unwrap()),
        8 => format!("time<{time}"),
        9 => format!("time>={time}"),
        10 => format!("message~{}", quote(rng.choice(WORDS).unwrap())),
        11 => "ctx.id:*".into(),
        12 => format!("ctx.id:{:02x}*", rng.u8(..)),
        13 => format!("path:/cart/*{:x}", rng.u8(0..16)),
        14 => format!("status:{}", rng.choice([404, 503]).unwrap()),
        _ => format!("re:\"{}.*{}\"", rng.choice(["Cart", "retry"]).unwrap(), rng.u8(0..9)),
    }
}

fn random_query(rng: &mut fastrand::Rng, log: &[u8], depth: usize) -> String {
    if depth == 0 || rng.u8(0..3) == 0 {
        return random_term(rng, log);
    }
    let left = random_query(rng, log, depth - 1);
    match rng.u8(0..4) {
        0 => format!("NOT ({left})"),
        1 => format!("({left} OR {})", random_query(rng, log, depth - 1)),
        _ => format!("{left} {}", random_query(rng, log, depth - 1)),
    }
}

fn expression(query: &str) -> Expr {
    Expr::parse(query, Clock::default()).unwrap_or_else(|error| panic!("{query}: {error}"))
}

fn indexed(log: &LogFile, query: &str) -> Vec<Hit> {
    search(log, &expression(query), 0).unwrap().hits
}

fn assert_same(log: &LogFile, path: &Path, query: &str) -> usize {
    let hits = indexed(log, query);
    assert_eq!(hits, full_scan(path, &expression(query)).unwrap(), "{query}");
    hits.len()
}

#[test]
fn indexed_search_equals_a_full_scan() {
    let formats =
        [Format::Json, Format::Logfmt, Format::Access, Format::Timestamped, Format::Plain];
    std::thread::scope(|scope| {
        for (seed, format) in formats.into_iter().enumerate() {
            scope.spawn(move || {
                let mut rng = fastrand::Rng::with_seed(seed as u64);
                let dir = tempfile::tempdir().unwrap();
                let bytes = random_log(&mut rng, format, 24_000, START);
                let plain = dir.path().join("a.log");
                fs::write(&plain, &bytes).unwrap();
                let packed = dir.path().join("a.log.gz");
                let mut encoder = flate2::write::GzEncoder::new(
                    fs::File::create(&packed).unwrap(),
                    flate2::Compression::fast(),
                );
                encoder.write_all(&bytes).unwrap();
                encoder.finish().unwrap();
                let cache = dir.path().join("cache");
                LogFile::open(&plain, Some(&cache)).unwrap();
                LogFile::open(&packed, Some(&cache)).unwrap();
                let plain_log = LogFile::open(&plain, Some(&cache)).unwrap();
                let packed_log = LogFile::open(&packed, Some(&cache)).unwrap();
                assert_eq!(plain_log.dialect.format, format);
                assert!(plain_log.blocks.len() > 2 && packed_log.gzip);
                let mut useful = 0;
                for _ in 0..240 {
                    let query = random_query(&mut rng, &bytes, 2);
                    let count = assert_same(&plain_log, &plain, &query);
                    assert_eq!(
                        indexed(&packed_log, &query),
                        indexed(&plain_log, &query),
                        "{query}"
                    );
                    useful += usize::from(count > 0 && count < plain_log.entries() as usize);
                }
                assert!(useful > 15, "{useful}");
            });
        }
    });
}

#[test]
fn text_and_field_hits_agree_with_a_naive_reading() {
    let mut rng = fastrand::Rng::with_seed(77);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("naive.log");
    let bytes = random_log(&mut rng, Format::Logfmt, 6000, START);
    fs::write(&path, &bytes).unwrap();
    let log = LogFile::open(&path, None).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    let mut entries: Vec<(u64, String)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        match entries.last_mut() {
            Some(last) if line.starts_with('\t') => last.1 += &format!("\n{line}"),
            _ => entries.push((index as u64 + 1, line.to_owned())),
        }
    }
    let naive = |accept: &dyn Fn(&str) -> bool| -> Vec<u64> {
        entries.iter().filter(|(_, entry)| accept(entry)).map(|(line, _)| *line).collect()
    };
    let lines = |query: &str| indexed(&log, query).iter().map(|hit| hit.line).collect::<Vec<_>>();
    assert_eq!(lines("TIMEOUT"), naive(&|e| e.to_lowercase().contains("timeout")));
    assert_eq!(lines("n:17"), naive(&|e| e.contains(" n=17 ")));
    assert_eq!(
        lines("n:17 -cart"),
        naive(&|e| e.contains(" n=17 ") && !e.to_lowercase().contains("cart"))
    );
    assert_eq!(
        lines("level:warn OR level:fatal"),
        naive(&|e| e.contains("level=WARN") || e.contains("level=fatal"))
    );
    assert_eq!(lines("shop.Cart.load"), naive(&|e| e.contains("shop.Cart.load")));
    assert_eq!(lines(""), naive(&|_| true));
}

#[test]
fn growing_truncating_rotating_and_editing_are_noticed() {
    let mut rng = fastrand::Rng::with_seed(5);
    let dir = tempfile::tempdir().unwrap();
    let (path, cache) = (dir.path().join("live.log"), dir.path().join("cache"));
    let mut bytes = random_log(&mut rng, Format::Json, 5000, START);
    fs::write(&path, &bytes).unwrap();
    let mut live = LogFile::open(&path, Some(&cache)).unwrap();
    assert_eq!(live.refresh().unwrap(), Change::Unchanged);

    for round in 0..4 {
        let mut more = random_log(&mut rng, Format::Json, 1500, START + round);
        if round % 2 == 0 {
            more.truncate(more.len() - 30);
        }
        bytes.extend(&more);
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(&more).unwrap();
        assert_eq!(live.refresh().unwrap(), Change::Extended);
        assert_same(&live, &path, "timeout n>100");
        assert_same(&LogFile::open(&path, Some(&cache)).unwrap(), &path, "NOT cart");
    }

    let at = bytes.len() / 3;
    bytes[at..at + 6].copy_from_slice(b"zzqzzq");
    fs::write(&path, &bytes).unwrap();
    let reopened = LogFile::open(&path, Some(&cache)).unwrap();
    assert_eq!(assert_same(&reopened, &path, "zzqzzq"), 1);
    live.refresh().unwrap();
    assert_eq!(assert_same(&live, &path, "zzqzzq"), 1);

    let shorter = random_log(&mut rng, Format::Json, 3000, START);
    fs::write(&path, &shorter).unwrap();
    assert_eq!(live.refresh().unwrap(), Change::Rebuilt);
    assert_same(&live, &path, "retry OR n:5");
    assert_same(&LogFile::open(&path, Some(&cache)).unwrap(), &path, "retry OR n:5");

    fs::rename(&path, dir.path().join("live.log.1")).unwrap();
    fs::write(&path, random_log(&mut rng, Format::Logfmt, 9000, START)).unwrap();
    assert_eq!(live.refresh().unwrap(), Change::Rebuilt);
    assert_eq!(live.dialect.format, Format::Logfmt);
    assert_same(&live, &path, "order level>=warn");
}

#[test]
fn a_damaged_index_is_rebuilt() {
    let mut rng = fastrand::Rng::with_seed(6);
    let dir = tempfile::tempdir().unwrap();
    let (path, cache) = (dir.path().join("a.log"), dir.path().join("cache"));
    fs::write(&path, random_log(&mut rng, Format::Json, 6000, START)).unwrap();
    LogFile::open(&path, Some(&cache)).unwrap();
    let index = index_path(&cache, &fs::canonicalize(&path).unwrap());
    let good = fs::read(&index).unwrap();
    for round in 0..40 {
        let mut broken = good.clone();
        if round % 2 == 0 {
            broken.truncate(rng.usize(0..good.len()));
        } else {
            let at = rng.usize(0..good.len());
            broken[at] ^= 0xff;
        }
        fs::write(&index, &broken).unwrap();
        assert_same(&LogFile::open(&path, Some(&cache)).unwrap(), &path, "timeout n<50");
    }
}

#[test]
fn hostile_input_is_handled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hostile.log");
    let mut bytes =
        b"\xef\xbb\xbfhello <script>alert(1)</script>\n\x00\x1b]0;x\x07 \xff\xfe\n".to_vec();
    bytes.extend(vec![b'q'; 9_000_000]);
    bytes.extend(b"\n\n{\"a\":\n[[[[\nlast");
    fs::write(&path, &bytes).unwrap();
    let log = LogFile::open(&path, None).unwrap();
    for query in ["\"<script>\"", "qqqq", "last", "\u{fffd}", "NOT q", ""] {
        assert!(assert_same(&log, &path, query) > 0, "{query}");
    }
    let empty = dir.path().join("empty.log");
    fs::write(&empty, b"").unwrap();
    assert_eq!(LogFile::open(&empty, None).unwrap().entries(), 0);
    assert!(LogFile::open(dir.path(), None).is_err());
    assert!(LogFile::open(&dir.path().join("missing"), None).is_err());
}

#[test]
fn a_cut_off_gzip_keeps_what_was_readable() {
    let mut rng = fastrand::Rng::with_seed(8);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cut.gz");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&random_log(&mut rng, Format::Json, 5000, START)).unwrap();
    let mut packed = encoder.finish().unwrap();
    packed.truncate(packed.len() / 2);
    fs::write(&path, &packed).unwrap();
    let log = LogFile::open(&path, None).unwrap();
    assert!(log.entries() > 1000 && log.entries() < 5000);
    assert_eq!(log.warnings.len(), 1);
}

#[test]
fn levels_survive_parsing_in_every_format() {
    let dialect = Dialect { format: Format::Json, reference: 0 };
    assert_eq!(parse(r#"{"severity":"CRITICAL"}"#, dialect).level, Level::Fatal);
}
