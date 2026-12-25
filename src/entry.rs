use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::json::{self, Field, MAX_FIELDS};
use crate::level::Level;
use crate::timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Json,
    Logfmt,
    Access,
    Timestamped,
    Plain,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Json => "json",
            Format::Logfmt => "logfmt",
            Format::Access => "access",
            Format::Timestamped => "timestamped",
            Format::Plain => "plain",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialect {
    pub format: Format,
    pub reference: i64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Parsed<'a> {
    pub time: Option<i64>,
    pub level: Level,
    pub message: Cow<'a, str>,
    pub fields: Vec<Field<'a>>,
}

const TIME_KEYS: [&str; 8] =
    ["time", "timestamp", "@timestamp", "ts", "datetime", "date", "eventtime", "t"];
const LEVEL_KEYS: [&str; 6] = ["level", "severity", "lvl", "loglevel", "log.level", "levelname"];
const MESSAGE_KEYS: [&str; 5] = ["message", "msg", "event", "log", "body"];
const LEVEL_SEARCH_TOKENS: usize = 8;

impl Parsed<'_> {
    fn into_owned(self) -> Parsed<'static> {
        let own = |text: Cow<str>| Cow::Owned(text.into_owned());
        Parsed {
            time: self.time,
            level: self.level,
            message: own(self.message),
            fields: self.fields.into_iter().map(|(k, v)| (own(k), own(v))).collect(),
        }
    }

    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_ref())
    }
}

pub fn parse<'a>(text: &'a str, dialect: Dialect) -> Parsed<'a> {
    match strip_ansi(text) {
        Cow::Borrowed(clean) => parse_clean(clean, dialect),
        Cow::Owned(clean) => parse_clean(&clean, dialect).into_owned(),
    }
}

fn parse_clean(text: &str, dialect: Dialect) -> Parsed<'_> {
    let first = first_line(text);
    let structured = match dialect.format {
        Format::Json => parse_json(first),
        Format::Logfmt => parse_logfmt(first),
        Format::Access => parse_access(first),
        Format::Timestamped | Format::Plain => None,
    };
    structured
        .or_else(|| parse_timestamped(first, dialect.reference))
        .unwrap_or_else(|| parse_plain(first))
}

pub fn first_line(text: &str) -> &str {
    let end = memchr::memchr(b'\n', text.as_bytes()).unwrap_or(text.len());
    text[..end].trim_end_matches('\r')
}

pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    if memchr::memchr(0x1b, text.as_bytes()).is_none() {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(offset) = memchr::memchr(0x1b, &bytes[pos..]) {
        out.push_str(&text[pos..pos + offset]);
        pos = escape_end(bytes, pos + offset);
    }
    out.push_str(&text[pos..]);
    Cow::Owned(out)
}

fn escape_end(bytes: &[u8], start: usize) -> usize {
    match bytes.get(start + 1) {
        Some(b'[') => {
            let mut pos = start + 2;
            while bytes.get(pos).is_some_and(|b| (0x20..0x40).contains(b)) {
                pos += 1;
            }
            if bytes.get(pos).is_some_and(|b| (0x40..0x7f).contains(b)) { pos + 1 } else { pos }
        }
        Some(b']') => {
            let mut pos = start + 2;
            while let Some(byte) = bytes.get(pos) {
                match byte {
                    0x07 => return pos + 1,
                    0x1b if bytes.get(pos + 1) == Some(&b'\\') => return pos + 2,
                    b'\n' => return pos,
                    _ => pos += 1,
                }
            }
            pos
        }
        _ => start + 1,
    }
}

fn lookup<'f, 'a>(fields: &'f [Field<'a>], keys: &[&str]) -> Option<&'f Cow<'a, str>> {
    keys.iter().find_map(|wanted| {
        fields.iter().find(|(key, _)| key.eq_ignore_ascii_case(wanted)).map(|(_, value)| value)
    })
}

fn from_fields<'a>(line: &'a str, fields: Vec<Field<'a>>) -> Parsed<'a> {
    let time = TIME_KEYS
        .iter()
        .find_map(|key| lookup(&fields, &[key]).and_then(|v| timestamp::from_field(v)));
    let level = LEVEL_KEYS
        .iter()
        .find_map(|key| lookup(&fields, &[key]).and_then(|v| Level::from_field(v)))
        .unwrap_or_default();
    let message = lookup(&fields, &MESSAGE_KEYS).cloned().unwrap_or(Cow::Borrowed(line));
    Parsed { time, level, message, fields }
}

pub fn parse_json(line: &str) -> Option<Parsed<'_>> {
    line.trim_start().starts_with('{').then_some(())?;
    Some(from_fields(line, json::flatten_object(line)?))
}

fn key_length(bytes: &[u8]) -> usize {
    let valid_start = bytes.first().is_some_and(|b| b.is_ascii_alphabetic() || b"_@".contains(b));
    if !valid_start {
        return 0;
    }
    bytes
        .iter()
        .position(|b| !(b.is_ascii_alphanumeric() || b"_@.-/".contains(b)))
        .unwrap_or(bytes.len())
}

pub fn starts_like_logfmt(line: &str) -> bool {
    let bytes = line.as_bytes();
    let length = key_length(bytes);
    length > 0 && bytes.get(length) == Some(&b'=')
}

pub fn parse_logfmt(line: &str) -> Option<Parsed<'_>> {
    if !starts_like_logfmt(line) {
        return None;
    }
    let fields = key_values(line, false);
    (fields.len() >= 2).then(|| from_fields(line, fields))
}

fn key_values(line: &str, embedded: bool) -> Vec<Field<'_>> {
    let bytes = line.as_bytes();
    let mut fields: Vec<Field> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() && fields.len() < MAX_FIELDS {
        let boundary = pos == 0
            || bytes[pos - 1].is_ascii_whitespace()
            || (embedded && b",([{".contains(&bytes[pos - 1]));
        let length = if boundary { key_length(&bytes[pos..]) } else { 0 };
        if length == 0 || bytes.get(pos + length) != Some(&b'=') {
            pos += length.max(1);
            while !line.is_char_boundary(pos) {
                pos += 1;
            }
            continue;
        }
        let key = &line[pos..pos + length];
        let (value, end) = pair_value(line, pos + length + 1, embedded);
        pos = end;
        match fields.iter_mut().find(|(known, _)| known == key) {
            Some(existing) => existing.1 = value,
            None => fields.push((Cow::Borrowed(key), value)),
        }
    }
    fields
}

fn pair_value(line: &str, start: usize, embedded: bool) -> (Cow<'_, str>, usize) {
    if line.as_bytes().get(start) == Some(&b'"')
        && let Some(found) = quoted_value(line, start + 1)
    {
        return found;
    }
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || (embedded && ",;)]}".contains(c)))
        .unwrap_or(rest.len());
    (Cow::Borrowed(&rest[..end]), start + end)
}

fn quoted_value(line: &str, start: usize) -> Option<(Cow<'_, str>, usize)> {
    let bytes = line.as_bytes();
    let mut pos = start;
    let mut escaped = false;
    loop {
        pos += memchr::memchr2(b'"', b'\\', &bytes[pos..])?;
        if bytes[pos] == b'"' {
            break;
        }
        escaped = true;
        pos += 2;
        if pos > bytes.len() {
            return None;
        }
    }
    let raw = &line[start..pos];
    let value = if escaped { Cow::Owned(unescape_simple(raw)) } else { Cow::Borrowed(raw) };
    Some((value, pos + 1))
}

fn unescape_simple(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(current) = chars.next() {
        if current != '\\' {
            out.push(current);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other @ ('"' | '\\')) => out.push(other),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

fn quoted_slice<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let inner = rest.strip_prefix('"')?;
    let bytes = inner.as_bytes();
    let mut pos = 0;
    loop {
        pos += memchr::memchr2(b'"', b'\\', bytes.get(pos..)?)?;
        if bytes[pos] == b'"' {
            break;
        }
        pos += 2;
    }
    *rest = &inner[pos + 1..];
    Some(&inner[..pos])
}

fn word_slice<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let (word, tail) = rest.split_once(' ').unwrap_or((rest, ""));
    *rest = tail;
    (!word.is_empty()).then_some(word)
}

pub fn parse_access(line: &str) -> Option<Parsed<'_>> {
    let mut rest = line;
    let host = word_slice(&mut rest)?;
    word_slice(&mut rest)?;
    let (user, tail) = rest.split_once(" [")?;
    let found = timestamp::leading(tail, 0).filter(|found| !found.yearless)?;
    rest = tail[found.end..].strip_prefix("] ")?;
    let request_start = line.len() - rest.len();
    let request = quoted_slice(&mut rest)?;
    rest = rest.strip_prefix(' ')?;
    let status = word_slice(&mut rest)?;
    let code: u32 = status.parse().ok().filter(|_| status.len() == 3)?;
    let size = word_slice(&mut rest)?;
    if size != "-" && !size.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let size_end = size.as_ptr() as usize - line.as_ptr() as usize + size.len();

    let mut fields: Vec<Field> = Vec::with_capacity(10);
    let mut add = |name: &'static str, value: &'_ str| {
        if !value.is_empty() && value != "-" {
            let start = value.as_ptr() as usize - line.as_ptr() as usize;
            fields.push((Cow::Borrowed(name), Cow::Borrowed(&line[start..start + value.len()])));
        }
    };
    add("remote_addr", host);
    add("user", user);
    let mut parts = request.split(' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(path), Some(protocol), None) => {
            add("method", method);
            add("path", path);
            add("protocol", protocol);
        }
        _ => add("path", request),
    }
    add("status", status);
    add("bytes", size);
    if let Some(referer) = quoted_slice(&mut rest) {
        add("referer", referer);
        rest = rest.trim_start();
        if let Some(agent) = quoted_slice(&mut rest) {
            add("user_agent", agent);
        }
    }
    Some(Parsed {
        time: Some(found.micros),
        level: Level::from_status(code),
        message: Cow::Borrowed(&line[request_start..size_end]),
        fields,
    })
}

fn syslog_priority(line: &str) -> Option<(Level, &str)> {
    let (digits, tail) = line.strip_prefix('<')?.split_once('>')?;
    let value: u32 = digits.parse().ok().filter(|v| *v < 192 && digits.len() <= 3)?;
    let tail = tail.strip_prefix("1 ").unwrap_or(tail);
    Some((Level::from_syslog_severity(value % 8), tail))
}

pub fn leading_time(line: &str, reference: i64) -> Option<timestamp::Found> {
    let line = line.trim_start_matches('\u{feff}');
    timestamp::leading(syslog_priority(line).map_or(line, |(_, tail)| tail), reference)
}

fn parse_timestamped(line: &str, reference: i64) -> Option<Parsed<'_>> {
    let line = line.trim_start_matches('\u{feff}');
    let (priority, body) = match syslog_priority(line) {
        Some((level, tail)) => (Some(level), tail),
        None => (None, line),
    };
    let found = timestamp::leading(body, reference)?;
    let mut rest = body[found.end..].trim_start();
    let mut fields = Vec::new();
    if found.yearless || priority.is_some() {
        rest = syslog_origin(rest, &mut fields);
    }
    let (level, message) = text_level(rest);
    fields.extend(key_values(message, true));
    Some(Parsed {
        time: Some(found.micros),
        level: priority.unwrap_or(level),
        message: Cow::Borrowed(message),
        fields,
    })
}

fn syslog_origin<'a>(rest: &'a str, fields: &mut Vec<Field<'a>>) -> &'a str {
    let Some((host, tail)) = rest.split_once(' ') else { return rest };
    let Some((tag, message)) = tail.split_once(": ") else { return rest };
    if tag.contains(' ') || tag.is_empty() || host.is_empty() {
        return rest;
    }
    fields.push((Cow::Borrowed("host"), Cow::Borrowed(host)));
    match tag.strip_suffix(']').and_then(|open| open.split_once('[')) {
        Some((process, pid)) => {
            fields.push((Cow::Borrowed("process"), Cow::Borrowed(process)));
            fields.push((Cow::Borrowed("pid"), Cow::Borrowed(pid)));
        }
        None => fields.push((Cow::Borrowed("process"), Cow::Borrowed(tag))),
    }
    message
}

fn parse_plain(line: &str) -> Parsed<'_> {
    let (level, message) = text_level(line);
    Parsed { level, message: Cow::Borrowed(message), ..Parsed::default() }
}

fn text_level(text: &str) -> (Level, &str) {
    let mut consumed = 0;
    for (index, token) in text.split_ascii_whitespace().take(LEVEL_SEARCH_TOKENS).enumerate() {
        let end = token.as_ptr() as usize - text.as_ptr() as usize + token.len();
        if let Some(level) = level_token(token) {
            if index == 0 {
                consumed = end;
            }
            let rest = text[consumed..].trim_start_matches([' ', '-', ':', '|', '\t']);
            return (level, if rest.is_empty() { text } else { rest });
        }
    }
    (Level::None, text)
}

fn level_token(token: &str) -> Option<Level> {
    let enclosed = token.starts_with(['[', '<', '(']);
    let word = token.trim_matches(|c: char| "[]<>():,|".contains(c));
    let word = if enclosed { word.rsplit(':').next()? } else { word };
    let shouting = word.bytes().all(|b| b.is_ascii_uppercase());
    let labelled = token.ends_with(':') && token.len() == word.len() + 1;
    (enclosed || shouting || labelled).then(|| Level::from_word(word)).flatten()
}

pub fn looks_like_continuation(line: &str) -> bool {
    line.starts_with([' ', '\t', '}', ']', ')'])
        || line.starts_with("Caused by:")
        || line.starts_with("Traceback (")
        || line.starts_with("... ")
        || line.starts_with("at ")
}

pub fn starts_entry(line: &str, dialect: Dialect) -> bool {
    let clean = strip_ansi(line);
    if clean.trim().is_empty() {
        return false;
    }
    match dialect.format {
        Format::Json => clean.starts_with('{') || !looks_like_continuation(&clean),
        Format::Timestamped => leading_time(&clean, dialect.reference).is_some(),
        Format::Logfmt | Format::Access | Format::Plain => !looks_like_continuation(&clean),
    }
}

pub fn detect<'a>(lines: impl Iterator<Item = &'a str>, reference: i64) -> Format {
    let mut considered = 0;
    let mut votes =
        [(Format::Json, 0), (Format::Access, 0), (Format::Timestamped, 0), (Format::Logfmt, 0)];
    for line in lines {
        let clean = strip_ansi(line);
        if clean.trim().is_empty() || looks_like_continuation(&clean) {
            continue;
        }
        considered += 1;
        let vote = if parse_json(&clean).is_some() {
            0
        } else if parse_access(&clean).is_some() {
            1
        } else if leading_time(&clean, reference).is_some() {
            2
        } else if parse_logfmt(&clean).is_some() {
            3
        } else {
            continue;
        };
        votes[vote].1 += 1;
    }
    let best = votes.iter().rev().max_by_key(|(_, count)| *count);
    match best {
        Some((format, count)) if *count > 0 && count * 5 >= considered => *format,
        _ => Format::Plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timestamp::format_micros;

    fn dialect(format: Format) -> Dialect {
        Dialect { format, reference: 1_767_225_600_000_000 }
    }

    fn time(parsed: &Parsed) -> String {
        format_micros(parsed.time.unwrap())
    }

    #[test]
    fn json_line() {
        let text = r#"{"ts":"2025-01-02T03:04:05Z","level":"WARNING","msg":"disk \"low\"","http":{"status":503}}"#;
        let parsed = parse(text, dialect(Format::Json));
        assert_eq!(time(&parsed), "2025-01-02T03:04:05.000Z");
        assert_eq!(parsed.level, Level::Warn);
        assert_eq!(parsed.message, "disk \"low\"");
        assert_eq!(parsed.field("HTTP.status"), Some("503"));
    }

    #[test]
    fn logfmt_line() {
        let text = r#"time=2025-01-02T03:04:05Z level=error msg="bad \"thing\"" empty= n=5 bare"#;
        let parsed = parse(text, dialect(Format::Logfmt));
        assert_eq!(parsed.level, Level::Error);
        assert_eq!(parsed.message, "bad \"thing\"");
        assert_eq!(parsed.field("empty"), Some(""));
        assert_eq!(parsed.field("n"), Some("5"));
        assert_eq!(parsed.field("bare"), None);
    }

    #[test]
    fn combined_access_line() {
        let text = r#"203.0.113.9 - ana [10/Oct/2025:13:55:36 +0200] "GET /a?b=1 HTTP/1.1" 404 512 "-" "Agent \"x\" 1""#;
        let parsed = parse(text, dialect(Format::Access));
        assert_eq!(time(&parsed), "2025-10-10T11:55:36.000Z");
        assert_eq!(parsed.level, Level::Warn);
        assert_eq!(parsed.field("path"), Some("/a?b=1"));
        assert_eq!(parsed.field("user"), Some("ana"));
        assert_eq!(parsed.field("referer"), None);
        assert_eq!(parsed.field("user_agent"), Some(r#"Agent \"x\" 1"#));
        assert_eq!(parsed.message, r#""GET /a?b=1 HTTP/1.1" 404 512"#);
    }

    #[test]
    fn access_line_with_broken_request_still_parses() {
        let text = r#"::1 - - [10/Oct/2025:13:55:36 +0000] "\x16\x03\x01" 400 -"#;
        let parsed = parse(text, dialect(Format::Access));
        assert_eq!(parsed.field("path"), Some(r"\x16\x03\x01"));
        assert_eq!(parsed.field("bytes"), None);
    }

    #[test]
    fn generic_lines() {
        let cases = [
            (
                "2025-01-02 03:04:05,678 [main] ERROR c.a.Pool - no conn (host=db1, wait=30)",
                Level::Error,
            ),
            ("2025/01/02 03:04:05 [error] 12#0: *1 open() failed host=db1", Level::Error),
            ("[Thu Jan 02 03:04:05.1 2025] [core:crit] [pid 3] boom host=db1", Level::Fatal),
            ("<11>Jan  2 03:04:05 box app[42]: started host=db1", Level::Error),
            ("<14>1 2025-01-02T03:04:05Z box app: started host=db1", Level::Info),
            ("2025-01-02 03:04:05 the error was minor host=db1", Level::None),
        ];
        for (text, level) in cases {
            let parsed = parse(text, dialect(Format::Timestamped));
            assert!(time(&parsed).starts_with("2025-01-02T03:04:05"), "{text}");
            assert_eq!(parsed.level, level, "{text}");
            assert!(parsed.fields.iter().any(|(k, _)| k == "host"), "{text}");
        }
        let parsed = parse(cases[0].0, dialect(Format::Timestamped));
        assert_eq!(parsed.field("wait"), Some("30"));
        let parsed = parse(cases[3].0, dialect(Format::Timestamped));
        assert_eq!(parsed.field("pid"), Some("42"));
        assert_eq!(parsed.message, "started host=db1");
    }

    #[test]
    fn colour_codes_do_not_hide_structure() {
        let text = "\u{1b}[2m2025-01-02T03:04:05Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m db \u{1b}]0;title\u{7}down";
        let parsed = parse(text, dialect(Format::Timestamped));
        assert_eq!(parsed.level, Level::Error);
        assert_eq!(parsed.message, "db down");
        assert!(starts_entry(text, dialect(Format::Timestamped)));
    }

    #[test]
    fn unfinished_escapes_are_safe() {
        for text in ["\u{1b}", "\u{1b}[", "\u{1b}[12", "\u{1b}]0;x", "a\u{1b}é", "\u{1b}[é"] {
            let _ = parse(text, dialect(Format::Plain));
        }
        assert_eq!(strip_ansi("a\u{1b}[é"), "aé");
    }

    #[test]
    fn detection() {
        let detect = |text: &str| detect(text.lines(), 1_767_225_600_000_000);
        assert_eq!(detect("{\"a\":1}\n{\"b\":2}"), Format::Json);
        assert_eq!(detect("a=1 b=2\nc=3 d=4"), Format::Logfmt);
        assert_eq!(
            detect("1.1.1.1 - - [10/Oct/2025:13:55:36 +0000] \"GET / HTTP/1.1\" 200 1"),
            Format::Access
        );
        assert_eq!(detect("2025-01-02 03:04:05 x\njava.lang.X\n\tat y"), Format::Timestamped);
        assert_eq!(detect("hello\nworld"), Format::Plain);
        assert_eq!(detect(""), Format::Plain);
    }

    #[test]
    fn random_text_never_panics() {
        let mut rng = fastrand::Rng::with_seed(3);
        let pieces = [
            "{\"",
            "\":",
            "\\",
            "\"",
            "=",
            " ",
            "[",
            "]",
            "<13>",
            "2025-01-02 03:04:05",
            "é",
            "🪵",
            "\u{1b}[31m",
            "\u{1b}]",
            "\n",
            "ERROR",
            "k",
            "- - [10/Oct/2025:13:55:36 +0000] ",
            "}",
            "/",
            "200",
            "GET",
            "\0",
            "Jan  2 03:04:05",
        ];
        for _ in 0..60_000 {
            let text: String =
                (0..rng.usize(0..14)).map(|_| *rng.choice(&pieces).unwrap()).collect();
            for format in
                [Format::Json, Format::Logfmt, Format::Access, Format::Timestamped, Format::Plain]
            {
                let _ = parse(&text, dialect(format));
                let _ = starts_entry(&text, dialect(format));
            }
        }
    }
}
