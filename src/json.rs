use std::borrow::Cow;

const MAX_NESTING: usize = 96;
const MAX_FLATTEN: usize = 12;
pub const MAX_FIELDS: usize = 1000;

pub type Field<'a> = (Cow<'a, str>, Cow<'a, str>);

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

pub fn flatten_object(text: &str) -> Option<Vec<Field<'_>>> {
    let trimmed = text.trim();
    let mut scanner = Scanner { text: trimmed, bytes: trimmed.as_bytes(), pos: 0 };
    let mut fields = Vec::new();
    scanner.object_into("", 0, &mut fields)?;
    (scanner.pos == trimmed.len()).then_some(fields)
}

impl<'a> Scanner<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.pos += 1)
    }

    fn object_into(&mut self, prefix: &str, depth: usize, out: &mut Vec<Field<'a>>) -> Option<()> {
        self.expect(b'{')?;
        self.skip_space();
        if self.expect(b'}').is_some() {
            return Some(());
        }
        loop {
            self.skip_space();
            let key = self.string()?;
            self.skip_space();
            self.expect(b':')?;
            self.skip_space();
            let name = if prefix.is_empty() { key } else { Cow::Owned(format!("{prefix}.{key}")) };
            self.member(name, depth, out)?;
            self.skip_space();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn member(&mut self, name: Cow<'a, str>, depth: usize, out: &mut Vec<Field<'a>>) -> Option<()> {
        if self.peek()? == b'{' && depth < MAX_FLATTEN && !self.object_is_empty() {
            return self.object_into(&name, depth + 1, out);
        }
        let value = self.value(depth)?;
        if let Some(existing) = out.iter_mut().find(|(key, _)| *key == name) {
            existing.1 = value;
        } else if out.len() < MAX_FIELDS {
            out.push((name, value));
        }
        Some(())
    }

    fn object_is_empty(&self) -> bool {
        let rest = &self.bytes[self.pos + 1..];
        rest.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'}')
    }

    fn value(&mut self, depth: usize) -> Option<Cow<'a, str>> {
        if self.peek()? == b'"' {
            return self.string();
        }
        let start = self.pos;
        self.skip_value(depth)?;
        Some(Cow::Borrowed(&self.text[start..self.pos]))
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_NESTING {
            return None;
        }
        match self.peek()? {
            b'"' => self.skip_string().map(|_| ()),
            b'{' => self.skip_container(b'}', true, depth),
            b'[' => self.skip_container(b']', false, depth),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            _ => self.number(),
        }
    }

    fn skip_container(&mut self, close: u8, keyed: bool, depth: usize) -> Option<()> {
        self.pos += 1;
        self.skip_space();
        if self.expect(close).is_some() {
            return Some(());
        }
        loop {
            self.skip_space();
            if keyed {
                self.skip_string()?;
                self.skip_space();
                self.expect(b':')?;
                self.skip_space();
            }
            self.skip_value(depth + 1)?;
            self.skip_space();
            if self.expect(close).is_some() {
                return Some(());
            }
            self.expect(b',')?;
        }
    }

    fn literal(&mut self, word: &str) -> Option<()> {
        self.bytes[self.pos..].starts_with(word.as_bytes()).then(|| self.pos += word.len())
    }

    fn digit_run(&mut self) -> Option<()> {
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        (self.pos > start).then_some(())
    }

    fn number(&mut self) -> Option<()> {
        let _ = self.expect(b'-');
        if self.expect(b'0').is_none() {
            self.digit_run()?;
        }
        if self.expect(b'.').is_some() {
            self.digit_run()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digit_run()?;
        }
        Some(())
    }

    fn skip_string(&mut self) -> Option<(usize, usize, bool)> {
        self.expect(b'"')?;
        let start = self.pos;
        let mut escaped = false;
        loop {
            let offset = memchr::memchr2(b'"', b'\\', &self.bytes[self.pos..])?;
            self.pos += offset;
            if self.bytes[self.pos] == b'"' {
                self.pos += 1;
                return Some((start, self.pos - 1, escaped));
            }
            escaped = true;
            let kind = *self.bytes.get(self.pos + 1)?;
            match kind {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.pos += 2,
                b'u' => {
                    hex4(self.bytes, self.pos + 2)?;
                    self.pos += 6;
                }
                _ => return None,
            }
        }
    }

    fn string(&mut self) -> Option<Cow<'a, str>> {
        let (start, end, escaped) = self.skip_string()?;
        let raw = &self.text[start..end];
        Some(if escaped { Cow::Owned(unescape(raw)) } else { Cow::Borrowed(raw) })
    }
}

fn hex4(bytes: &[u8], start: usize) -> Option<u32> {
    let digits = bytes.get(start..start + 4)?;
    digits.iter().try_fold(0, |value, byte| Some(value * 16 + (*byte as char).to_digit(16)?))
}

fn unescape(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0;
    while let Some(offset) = memchr::memchr(b'\\', &bytes[pos..]) {
        out.push_str(&raw[pos..pos + offset]);
        pos += offset + 2;
        match bytes[pos - 1] {
            b'b' => out.push('\u{8}'),
            b'f' => out.push('\u{c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let (decoded, used) = unicode_escape(bytes, pos);
                out.push(decoded);
                pos += used;
            }
            other => out.push(char::from(other)),
        }
    }
    out.push_str(&raw[pos..]);
    out
}

fn unicode_escape(bytes: &[u8], pos: usize) -> (char, usize) {
    let first = hex4(bytes, pos).unwrap_or(0xFFFD);
    if (0xD800..0xDC00).contains(&first) && bytes.get(pos + 4..pos + 6) == Some(b"\\u") {
        let second = hex4(bytes, pos + 6).unwrap_or(0);
        if (0xDC00..0xE000).contains(&second) {
            let combined = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
            return (char::from_u32(combined).unwrap_or('\u{FFFD}'), 10);
        }
    }
    (char::from_u32(first).unwrap_or('\u{FFFD}'), 4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn pairs(text: &str) -> Option<Vec<(String, String)>> {
        flatten_object(text).map(|fields| {
            fields.into_iter().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
        })
    }

    #[test]
    fn flattens_nested_objects_and_keeps_arrays_verbatim() {
        let found = pairs(r#"{"a":1,"b":{"c":"x","d":{}},"e":[1, {"z":2}],"f":null,"g":-1.50e3}"#);
        let expected = [
            ("a", "1"),
            ("b.c", "x"),
            ("b.d", "{}"),
            ("e", r#"[1, {"z":2}]"#),
            ("f", "null"),
            ("g", "-1.50e3"),
        ];
        let expected: Vec<_> =
            expected.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(found, Some(expected));
    }

    #[test]
    fn decodes_escapes_and_surrogates() {
        let found = pairs(r#"{"k":"a\"b\\\/\n\u00e9\ud83e\udeb5\ud800x"}"#).unwrap();
        assert_eq!(found[0].1, "a\"b\\/\né🪵\u{FFFD}x");
    }

    #[test]
    fn last_duplicate_wins() {
        assert_eq!(pairs(r#"{"a":1,"a":2}"#), Some(vec![("a".into(), "2".into())]));
    }

    #[test]
    fn rejects_malformed_input() {
        for text in [
            "",
            "{",
            "[]",
            "{}x",
            r#"{"a"}"#,
            r#"{"a":}"#,
            r#"{"a":1,}"#,
            r#"{"a":01}"#,
            r#"{"a":"\x"}"#,
            r#"{"a":"\u12g4"}"#,
            r#"{"a":"unterminated}"#,
            r#"{a:1}"#,
            r#"{"a":tru}"#,
            r#"{"a":[1,]}"#,
            r#"{"a":1.}"#,
            r#"{"é":"\"#,
        ] {
            assert_eq!(pairs(text), None, "{text}");
        }
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let arrays = format!("{{\"a\":{}{}}}", "[".repeat(200_000), "]".repeat(200_000));
        assert_eq!(pairs(&arrays), None);
        let objects = format!("{}1{}", "{\"a\":".repeat(60), "}".repeat(60));
        let found = pairs(&objects).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].1.starts_with("{\"a\":"));
    }

    fn random_value(rng: &mut fastrand::Rng, depth: usize) -> Value {
        match rng.u8(0..if depth > 4 { 5 } else { 7 }) {
            0 => Value::Null,
            1 => Value::Bool(rng.bool()),
            2 => Value::from(rng.i64(..)),
            3 => Value::from(rng.f64() * 1e6),
            4 => Value::from((0..rng.usize(0..8)).map(|_| rng.char(' '..)).collect::<String>()),
            5 => (0..rng.usize(0..4)).map(|_| random_value(rng, depth + 1)).collect(),
            _ => random_object(rng, depth + 1),
        }
    }

    fn random_object(rng: &mut fastrand::Rng, depth: usize) -> Value {
        let entries = (0..rng.usize(0..5)).map(|i| {
            let key = format!("{}{}", rng.char('a'..='é'), i);
            (key.replace('.', "_"), random_value(rng, depth))
        });
        Value::Object(entries.collect())
    }

    fn reference(prefix: &str, value: &Value, out: &mut Vec<(String, String)>) {
        for (key, item) in value.as_object().unwrap() {
            let name = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
            match item {
                Value::Object(map) if !map.is_empty() => reference(&name, item, out),
                Value::String(text) => out.push((name, text.clone())),
                other => out.push((name, other.to_string())),
            }
        }
    }

    #[test]
    fn agrees_with_serde_json_on_random_documents() {
        let mut rng = fastrand::Rng::with_seed(7);
        for _ in 0..3000 {
            let document = random_object(&mut rng, 0);
            let text = document.to_string();
            let mut expected = Vec::new();
            reference("", &document, &mut expected);
            assert_eq!(pairs(&text), Some(expected), "{text}");
        }
    }

    #[test]
    fn accepts_and_rejects_the_same_mutations_as_serde_json() {
        let mut rng = fastrand::Rng::with_seed(11);
        for _ in 0..20_000 {
            let mut bytes = random_object(&mut rng, 0).to_string().into_bytes();
            let at = rng.usize(0..bytes.len());
            bytes[at] = *rng.choice(b"{}[]\",:\\0a1 -.eu").unwrap();
            let Ok(text) = String::from_utf8(bytes) else { continue };
            let theirs = serde_json::from_str::<Value>(&text);
            let lone_surrogate_or_range = theirs.as_ref().is_err_and(|error| {
                let shown = error.to_string();
                shown.contains("surrogate")
                    || shown.contains("hex escape")
                    || shown.contains("range")
            });
            if !lone_surrogate_or_range {
                assert_eq!(pairs(&text).is_some(), theirs.is_ok_and(|v| v.is_object()), "{text}");
            }
        }
    }
}
