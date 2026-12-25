use std::fmt;

use memchr::memmem::Finder;
use regex::{Regex, RegexBuilder};
use serde::Serialize;

use crate::level::{ALL_LEVELS, Level};
use crate::timestamp;

const MAX_QUERY_BYTES: usize = 8192;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryError {
    pub message: String,
    pub start: usize,
    pub end: usize,
}

impl QueryError {
    fn new(message: impl Into<String>, start: usize, end: usize) -> Self {
        Self { message: message.into(), start, end }
    }

    pub fn pointer(&self, query: &str) -> String {
        let before = query[..self.start].chars().count();
        let width = query[self.start..self.end].chars().count().max(1);
        let line: String = query.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        format!("  {line}\n  {}{}", " ".repeat(before), "^".repeat(width))
    }

    pub fn utf16_span(&self, query: &str) -> (usize, usize) {
        let units = |end: usize| query[..end].encode_utf16().count();
        (units(self.start), units(self.end))
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (at byte {})", self.message, self.start)
    }
}

impl std::error::Error for QueryError {}

#[derive(Debug, Clone)]
pub struct Needle {
    pub lower: String,
    finder: Box<Finder<'static>>,
}

impl Needle {
    pub fn new(text: &str) -> Self {
        let lower = text.to_ascii_lowercase();
        let finder = Box::new(Finder::new(lower.as_bytes()).into_owned());
        Self { lower, finder }
    }

    pub fn found_in_lower(&self, haystack: &str) -> bool {
        self.finder.find(haystack.as_bytes()).is_some()
    }

    pub fn found_in(&self, haystack: &str) -> bool {
        self.found_in_lower(&haystack.to_ascii_lowercase())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Order {
    fn accepts(self, ordering: std::cmp::Ordering) -> bool {
        match self {
            Order::Less => ordering.is_lt(),
            Order::LessOrEqual => ordering.is_le(),
            Order::Greater => ordering.is_gt(),
            Order::GreaterOrEqual => ordering.is_ge(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Test {
    Exists,
    Equal(String),
    NotEqual(String),
    Contains(Needle),
    Glob(Vec<String>),
    Compare(Order, String),
}

impl Test {
    pub fn accepts(&self, value: &str) -> bool {
        match self {
            Test::Exists => true,
            Test::Equal(wanted) => canonical(value) == *wanted,
            Test::NotEqual(wanted) => canonical(value) != *wanted,
            Test::Contains(needle) => needle.found_in(value),
            Test::Glob(pieces) => glob_matches(pieces, &value.to_ascii_lowercase()),
            Test::Compare(order, wanted) => {
                compare(value, wanted).is_some_and(|o| order.accepts(o))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeTest {
    Known,
    Within(i64, i64),
    Outside(i64, i64),
}

#[derive(Debug, Clone)]
pub enum Expr {
    All,
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Text(Needle),
    Pattern(Regex),
    Levels(u8),
    Time(TimeTest),
    Field(String, Test),
    File(Test),
    Line(Test),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Clock {
    pub now: i64,
    pub end: Option<i64>,
}

pub fn numeric(text: &str) -> Option<Number> {
    let first = *text.as_bytes().first()?;
    if text.len() > 64 || !(first.is_ascii_digit() || b"+-.".contains(&first)) {
        return None;
    }
    if let Ok(whole) = text.parse::<i128>() {
        return Some(Number::Whole(whole));
    }
    let value: f64 = text.parse().ok().filter(|v: &f64| v.is_finite())?;
    if value.fract() == 0.0 && value.abs() < 9e15 {
        return Some(Number::Whole(value as i128));
    }
    Some(Number::Real(value))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Whole(i128),
    Real(f64),
}

impl Number {
    fn real(self) -> f64 {
        match self {
            Number::Whole(value) => value as f64,
            Number::Real(value) => value,
        }
    }

    fn order(self, other: Number) -> Option<std::cmp::Ordering> {
        match (self, other) {
            (Number::Whole(a), Number::Whole(b)) => Some(a.cmp(&b)),
            _ => self.real().partial_cmp(&other.real()),
        }
    }
}

pub fn canonical(text: &str) -> String {
    match numeric(text) {
        Some(Number::Whole(value)) => value.to_string(),
        Some(Number::Real(value)) => value.to_string(),
        None => text.to_ascii_lowercase(),
    }
}

fn compare(value: &str, wanted: &str) -> Option<std::cmp::Ordering> {
    match (numeric(value), numeric(wanted)) {
        (Some(left), Some(right)) => left.order(right),
        (None, Some(_)) => None,
        _ => Some(value.to_ascii_lowercase().as_str().cmp(&wanted.to_ascii_lowercase())),
    }
}

fn glob_matches(pieces: &[String], value: &str) -> bool {
    let (Some(first), Some(last)) = (pieces.first(), pieces.last()) else { return true };
    let Some(mut rest) = value.strip_prefix(first.as_str()) else { return false };
    for piece in &pieces[1..pieces.len() - 1] {
        match rest.find(piece.as_str()) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.ends_with(last.as_str())
}

impl Expr {
    pub fn parse(text: &str, clock: Clock) -> Result<Expr, QueryError> {
        if text.len() > MAX_QUERY_BYTES {
            let message = format!("the query is longer than {MAX_QUERY_BYTES} bytes");
            return Err(QueryError::new(message, 0, 0));
        }
        let tokens = tokenize(text)?;
        let mut parser = Parser { tokens, pos: 0, end: text.len(), clock, depth: 0 };
        if parser.tokens.is_empty() {
            return Ok(Expr::All);
        }
        let expr = parser.any_of()?;
        match parser.peek() {
            None => Ok(expr),
            Some(token) => {
                Err(QueryError::new("this ')' has no matching '('", token.start, token.end))
            }
        }
    }

    pub fn needs_text(&self) -> bool {
        match self {
            Expr::All | Expr::Levels(_) | Expr::Time(_) | Expr::File(_) | Expr::Line(_) => false,
            Expr::And(items) | Expr::Or(items) => items.iter().any(Expr::needs_text),
            Expr::Not(inner) => inner.needs_text(),
            Expr::Text(_) | Expr::Pattern(_) | Expr::Field(..) => true,
        }
    }

    pub fn time_bounds(&self) -> (i64, i64) {
        match self {
            Expr::Time(TimeTest::Within(from, to)) => (*from, *to),
            Expr::And(items) => items
                .iter()
                .map(Expr::time_bounds)
                .fold((i64::MIN, i64::MAX), |(from, to), (next_from, next_to)| {
                    (from.max(next_from), to.min(next_to))
                }),
            _ => (i64::MIN, i64::MAX),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Open,
    Close,
    And,
    Or,
    Not,
    Word { text: String, quoted: bool },
    Compare { field: String, op: Op, value: String, quoted: bool, value_start: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    NotEqual,
    Contains,
    Order(Order),
}

#[derive(Debug, Clone, PartialEq)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
}

struct Lexer<'a> {
    text: &'a str,
    pos: usize,
}

fn tokenize(text: &str) -> Result<Vec<Token>, QueryError> {
    let mut lexer = Lexer { text, pos: 0 };
    let mut tokens = Vec::new();
    while let Some(token) = lexer.next_token()? {
        tokens.push(token);
    }
    Ok(tokens)
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn next_token(&mut self) -> Result<Option<Token>, QueryError> {
        self.pos = self.text.len() - self.rest().trim_start().len();
        let start = self.pos;
        let Some(first) = self.rest().chars().next() else { return Ok(None) };
        let kind = match first {
            '(' => self.single(Kind::Open),
            ')' => self.single(Kind::Close),
            '-' | '!' if self.negates() => self.single(Kind::Not),
            '"' => {
                let text = self.quoted()?;
                match self.operator() {
                    Some(op) => self.comparison(text, op, start)?,
                    None => Kind::Word { text, quoted: true },
                }
            }
            _ => self.bare(start)?,
        };
        Ok(Some(Token { kind, start, end: self.pos }))
    }

    fn single(&mut self, kind: Kind) -> Kind {
        self.pos += 1;
        kind
    }

    fn negates(&self) -> bool {
        self.rest()[1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != ')')
    }

    fn quoted(&mut self) -> Result<String, QueryError> {
        let start = self.pos;
        let mut out = String::new();
        let mut chars = self.rest().char_indices().skip(1).peekable();
        while let Some((offset, current)) = chars.next() {
            match current {
                '"' => {
                    self.pos = start + offset + 1;
                    return Ok(out);
                }
                '\\' => match chars.next_if(|(_, next)| matches!(next, '"' | '\\')) {
                    Some((_, next)) => out.push(next),
                    None => out.push('\\'),
                },
                other => out.push(other),
            }
        }
        Err(QueryError::new("this quote is never closed", start, self.text.len()))
    }

    fn operator(&mut self) -> Option<Op> {
        let rest = self.rest();
        let table = [
            ("!=", Op::NotEqual),
            (">=", Op::Order(Order::GreaterOrEqual)),
            ("<=", Op::Order(Order::LessOrEqual)),
            (">", Op::Order(Order::Greater)),
            ("<", Op::Order(Order::Less)),
            (":", Op::Equal),
            ("=", Op::Equal),
            ("~", Op::Contains),
        ];
        let (symbol, op) = table.into_iter().find(|(symbol, _)| rest.starts_with(symbol))?;
        self.pos += symbol.len();
        Some(op)
    }

    fn comparison(&mut self, field: String, op: Op, start: usize) -> Result<Kind, QueryError> {
        let value_start = self.pos;
        let quoted = self.rest().starts_with('"');
        let value = if quoted { self.quoted()? } else { self.word_text() };
        if value.is_empty() && !quoted {
            let message = format!("'{field}' needs a value after the operator");
            return Err(QueryError::new(message, start, self.pos));
        }
        Ok(Kind::Compare { field, op, value, quoted, value_start })
    }

    fn word_text(&mut self) -> String {
        let rest = self.rest();
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '"'))
            .unwrap_or(rest.len());
        self.pos += end;
        rest[..end].to_owned()
    }

    fn bare(&mut self, start: usize) -> Result<Kind, QueryError> {
        let rest = self.rest();
        let name_end = rest.find(|c: char| !is_name_char(c)).unwrap_or(rest.len());
        let tail = &rest[name_end..];
        let looks_like_address = tail.starts_with("::") || tail.starts_with("://");
        let named = rest.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '@' | '$'));
        if named && !looks_like_address {
            self.pos += name_end;
            if let Some(op) = self.operator() {
                return self.comparison(rest[..name_end].to_owned(), op, start);
            }
            self.pos = start;
        }
        if self.operator().is_some() {
            return Err(QueryError::new(
                "an operator needs a field name before it",
                start,
                self.pos,
            ));
        }
        let text = self.word_text();
        Ok(match text.as_str() {
            "AND" => Kind::And,
            "OR" => Kind::Or,
            "NOT" => Kind::Not,
            _ => Kind::Word { text, quoted: false },
        })
    }
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '@' | '$' | '.' | '-' | '/')
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    end: usize,
    clock: Clock,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next_is(&self, kind: &Kind) -> bool {
        self.peek().is_some_and(|token| token.kind == *kind)
    }

    fn any_of(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.all_of()?];
        while self.next_is(&Kind::Or) {
            self.pos += 1;
            items.push(self.all_of()?);
        }
        Ok(collapse(items, Expr::Or))
    }

    fn all_of(&mut self) -> Result<Expr, QueryError> {
        let mut items = vec![self.unary()?];
        loop {
            if self.next_is(&Kind::And) {
                self.pos += 1;
            } else if self.peek().is_none() || self.next_is(&Kind::Or) || self.next_is(&Kind::Close)
            {
                return Ok(collapse(items, Expr::And));
            }
            items.push(self.unary()?);
        }
    }

    fn unary(&mut self) -> Result<Expr, QueryError> {
        let Some(token) = self.peek().cloned() else {
            let message =
                if self.pos == 0 { "a term is missing" } else { "a term is missing after this" };
            let start = self.tokens.last().map_or(0, |last| last.start);
            return Err(QueryError::new(message, start, self.end));
        };
        self.pos += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(QueryError::new("the query is nested too deeply", token.start, token.end));
        }
        let expr = match token.kind {
            Kind::Not => Expr::Not(Box::new(self.unary()?)),
            Kind::Open => self.group(token.start, token.end)?,
            Kind::Word { ref text, quoted } => {
                if text == "*" && !quoted {
                    Expr::All
                } else if text.is_empty() {
                    return Err(QueryError::new(
                        "empty text matches nothing useful",
                        token.start,
                        token.end,
                    ));
                } else {
                    Expr::Text(Needle::new(text))
                }
            }
            Kind::Compare { .. } => comparison(&token, self.clock)?,
            Kind::And | Kind::Or | Kind::Close => {
                return Err(QueryError::new(
                    "a term is missing before this",
                    token.start,
                    token.end,
                ));
            }
        };
        self.depth -= 1;
        Ok(expr)
    }

    fn group(&mut self, start: usize, end: usize) -> Result<Expr, QueryError> {
        if self.peek().is_none() {
            return Err(QueryError::new("this '(' is never closed", start, end));
        }
        let inner = self.any_of()?;
        if !self.next_is(&Kind::Close) {
            return Err(QueryError::new("this '(' is never closed", start, end));
        }
        self.pos += 1;
        Ok(inner)
    }
}

fn collapse(mut items: Vec<Expr>, wrap: fn(Vec<Expr>) -> Expr) -> Expr {
    if items.len() == 1 { items.remove(0) } else { wrap(items) }
}

fn comparison(token: &Token, clock: Clock) -> Result<Expr, QueryError> {
    let Kind::Compare { field, op, value, quoted, value_start } = &token.kind else {
        return Ok(Expr::All);
    };
    let fail = |message: String| QueryError::new(message, *value_start, token.end);
    let exists = value == "*" && !quoted && matches!(op, Op::Equal);
    let test = || general_test(*op, value, *quoted);
    match field.to_ascii_lowercase().as_str() {
        "level" if exists => Ok(Expr::Levels(!Level::None.bit() & 0x7f)),
        "level" => level_test(*op, value).map_err(fail),
        "time" if exists => Ok(Expr::Time(TimeTest::Known)),
        "time" => time_test(*op, value, clock).map_err(fail),
        "re" => {
            if !matches!(op, Op::Equal) {
                return Err(QueryError::new(
                    "write a pattern as re:\"...\"",
                    token.start,
                    token.end,
                ));
            }
            let built = RegexBuilder::new(value).case_insensitive(true).size_limit(4 << 20).build();
            built.map(Expr::Pattern).map_err(|error| fail(regex_message(&error)))
        }
        "@file" => Ok(Expr::File(test())),
        "@line" => match numeric(value) {
            Some(Number::Whole(_)) if !matches!(op, Op::Contains) => Ok(Expr::Line(test())),
            _ => Err(fail("@line compares with a whole number".into())),
        },
        name => Ok(Expr::Field(name.to_owned(), test())),
    }
}

fn regex_message(error: &regex::Error) -> String {
    let shown = error.to_string();
    let last = shown.lines().last().unwrap_or_default();
    format!("bad pattern: {}", last.trim_start_matches("error: "))
}

fn general_test(op: Op, value: &str, quoted: bool) -> Test {
    match op {
        Op::Equal if !quoted && value == "*" => Test::Exists,
        Op::Equal if !quoted && value.contains('*') => {
            Test::Glob(value.to_ascii_lowercase().split('*').map(str::to_owned).collect())
        }
        Op::Equal => Test::Equal(canonical(value)),
        Op::NotEqual => Test::NotEqual(canonical(value)),
        Op::Contains => Test::Contains(Needle::new(value)),
        Op::Order(order) => Test::Compare(order, value.to_owned()),
    }
}

fn level_test(op: Op, value: &str) -> Result<Expr, String> {
    let wanted = Level::from_field(value).ok_or_else(|| {
        format!("'{value}' is not a level; use trace, debug, info, warn, error or fatal")
    })?;
    let accepts = |level: Level| match op {
        Op::Equal | Op::Contains => level == wanted,
        Op::NotEqual => level != wanted,
        Op::Order(order) => order.accepts(level.cmp(&wanted)),
    };
    let mask = ALL_LEVELS
        .into_iter()
        .filter(|level| *level != Level::None && accepts(*level))
        .fold(0, |mask, level| mask | level.bit());
    Ok(Expr::Levels(mask))
}

fn time_test(op: Op, value: &str, clock: Clock) -> Result<Expr, String> {
    let (from, to) = time_range(value, clock)?;
    Ok(Expr::Time(match op {
        Op::Equal => TimeTest::Within(from, to),
        Op::NotEqual => TimeTest::Outside(from, to),
        Op::Order(Order::Less) => TimeTest::Within(i64::MIN, from),
        Op::Order(Order::LessOrEqual) => TimeTest::Within(i64::MIN, to),
        Op::Order(Order::Greater) => TimeTest::Within(to, i64::MAX),
        Op::Order(Order::GreaterOrEqual) => TimeTest::Within(from, i64::MAX),
        Op::Contains => return Err("time does not support '~'; use :, <, <=, > or >=".into()),
    }))
}

fn time_range(value: &str, clock: Clock) -> Result<(i64, i64), String> {
    let anchors = [("now", Some(clock.now)), ("end", clock.end)];
    for (name, anchor) in anchors {
        let Some(rest) = value.strip_prefix(name) else { continue };
        let Some(anchor) = anchor else { return Ok((i64::MIN, i64::MIN)) };
        if rest.is_empty() {
            return Ok((anchor, anchor + 1));
        }
        let shift = rest.strip_prefix('-').and_then(timestamp::parse_duration);
        let shift = shift.ok_or_else(|| {
            format!("'{value}' is not a time; after '{name}' write a duration such as {name}-15m")
        })?;
        let point = anchor.saturating_sub(shift);
        return Ok((point, point + 1));
    }
    timestamp::partial_range(value).ok_or_else(|| {
        format!("'{value}' is not a time; use 2026-01-31, 2026-01-31T10:30, now-15m or end-15m")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Expr, QueryError> {
        Expr::parse(text, Clock { now: 1_000_000, end: Some(2_000_000) })
    }

    fn outline(expr: &Expr) -> String {
        let join = |items: &[Expr], word: &str| {
            format!("({})", items.iter().map(outline).collect::<Vec<_>>().join(word))
        };
        match expr {
            Expr::And(items) => join(items, " & "),
            Expr::Or(items) => join(items, " | "),
            Expr::Not(inner) => format!("!{}", outline(inner)),
            Expr::Text(needle) => needle.lower.clone(),
            Expr::Field(name, _) => format!("{name}?"),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn precedence_and_grouping() {
        let cases = [
            ("a b OR c", "((a & b) | c)"),
            ("a (b OR c)", "(a & (b | c))"),
            ("a AND NOT b", "(a & !b)"),
            ("-a !b", "(!a & !b)"),
            ("NOT (a b)", "!(a & b)"),
            ("\"Hello \\\"World\\\"\"", "hello \"world\""),
            ("x:1 y>=2", "(x? & y?)"),
            ("\"odd name\":1", "odd name?"),
            ("std::io http://x 12:30", "(std::io & http://x & 12:30)"),
            ("a - b", "(a & - & b)"),
            ("and or not", "(and & or & not)"),
        ];
        for (text, expected) in cases {
            assert_eq!(outline(&parse(text).unwrap()), expected, "{text}");
        }
        assert!(matches!(parse("").unwrap(), Expr::All));
        assert!(matches!(parse(" * ").unwrap(), Expr::All));
    }

    #[test]
    fn errors_point_at_the_problem() {
        let cases = [
            ("a (b", 2, 3),
            ("a b)", 3, 4),
            ("a OR", 2, 4),
            ("OR a", 0, 2),
            ("a \"bc", 2, 5),
            ("status:", 0, 7),
            ("x level:loud", 8, 12),
            ("time>soon", 5, 9),
            ("time>now-5x", 5, 11),
            ("é >5", 3, 4),
            ("re:\"(\"", 3, 6),
            ("@line:x", 6, 7),
            ("()", 1, 2),
            ("time~2026", 5, 9),
            ("\"\"", 0, 2),
        ];
        for (text, start, end) in cases {
            let error = parse(text).unwrap_err();
            assert_eq!((error.start, error.end), (start, end), "{text}: {error}");
        }
    }

    #[test]
    fn pointer_counts_characters_not_bytes() {
        let query = "éé (x";
        let error = parse(query).unwrap_err();
        assert_eq!(error.pointer(query), "  éé (x\n     ^");
        assert_eq!(error.utf16_span(query), (3, 4));
    }

    #[test]
    fn deep_and_long_queries_are_refused() {
        assert!(parse(&"(".repeat(5000)).unwrap_err().message.contains("deeply"));
        assert!(parse(&"NOT ".repeat(1000)).unwrap_err().message.contains("deeply"));
        assert!(parse(&"a".repeat(9000)).unwrap_err().message.contains("longer"));
    }

    #[test]
    fn value_tests() {
        let accepts = |query: &str, value: &str| match parse(query).unwrap() {
            Expr::Field(_, test) => test.accepts(value),
            other => panic!("{other:?}"),
        };
        assert!(accepts("n:500", "500.0"));
        assert!(accepts("n:5e2", "500"));
        assert!(!accepts("n:12345678901234567", "12345678901234568"));
        assert!(accepts("n>9", "10"));
        assert!(!accepts("n>9", "abc"));
        assert!(accepts("n>=b", "Beta"));
        assert!(accepts("p:/api/*/items", "/API/v1/items"));
        assert!(!accepts("p:/api/*/items", "/api/items"));
        assert!(!accepts("p:ab*b", "ab"));
        assert!(accepts("p:*x*", "axb"));
        assert!(accepts("p:\"a*\"", "A*"));
        assert!(!accepts("p:\"a*\"", "ab"));
        assert!(accepts("p~LL", "hello"));
        assert!(accepts("p!=x", "y"));
        assert!(!accepts("p!=x", "X"));
        assert!(!accepts("p:nan", "inf"));
    }

    #[test]
    fn time_and_level_terms() {
        let time = |text: &str| match parse(text).unwrap() {
            Expr::Time(test) => test,
            other => panic!("{other:?}"),
        };
        let day = 86_400_000_000;
        assert_eq!(time("time:1970-01-02"), TimeTest::Within(day, 2 * day));
        assert_eq!(time("time>1970-01-02"), TimeTest::Within(2 * day, i64::MAX));
        assert_eq!(time("time<1970-01-02"), TimeTest::Within(i64::MIN, day));
        assert_eq!(time("time>=end-1s"), TimeTest::Within(1_000_000, i64::MAX));
        let levels = |text: &str| match parse(text).unwrap() {
            Expr::Levels(mask) => mask,
            other => panic!("{other:?}"),
        };
        assert_eq!(levels("level>=error"), Level::Error.bit() | Level::Fatal.bit());
        assert_eq!(levels("level:warning"), Level::Warn.bit());
        assert_eq!(levels("level!=info") & (Level::Info.bit() | Level::None.bit()), 0);
        let bounds = parse("x time>=1970-01-02 time<1970-01-03").unwrap().time_bounds();
        assert_eq!(bounds, (day, 2 * day));
    }

    #[test]
    fn random_queries_never_panic() {
        let mut rng = fastrand::Rng::with_seed(5);
        let pieces = [
            "a", "é", "\"", "\\", "(", ")", "-", "!", " ", ":", "=", "~", "<", ">", "*", "AND",
            "OR", "NOT", "time", "level", "re", "now-", "end", "5m", "2026-01", "@line", "::",
            "//", "🪵",
        ];
        for _ in 0..80_000 {
            let text: String =
                (0..rng.usize(0..12)).map(|_| *rng.choice(&pieces).unwrap()).collect();
            if let Err(error) = parse(&text) {
                assert!(error.start <= error.end && error.end <= text.len());
                let _ = error.pointer(&text);
                let _ = error.utf16_span(&text);
            }
        }
    }
}
