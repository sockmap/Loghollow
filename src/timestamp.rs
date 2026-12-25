pub const SECOND: i64 = 1_000_000;
pub const MINUTE: i64 = 60 * SECOND;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

const MONTHS: [&[u8; 3]; 12] = [
    b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov", b"dec",
];
const WEEKDAYS: [&[u8; 3]; 7] = [b"mon", b"tue", b"wed", b"thu", b"fri", b"sat", b"sun"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub micros: i64,
    pub end: usize,
    pub yearless: bool,
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted.rem_euclid(400);
    let month_index = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

pub fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub fn format_micros(micros: i64) -> String {
    let (year, month, day) = civil_from_days(micros.div_euclid(DAY));
    let rest = micros.rem_euclid(DAY);
    let (hour, minute, second) = (rest / HOUR, rest % HOUR / MINUTE, rest % MINUTE / SECOND);
    let fraction = rest % SECOND;
    let head = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}");
    if fraction % 1000 == 0 {
        format!("{head}.{:03}Z", fraction / 1000)
    } else {
        format!("{head}.{fraction:06}Z")
    }
}

pub fn from_epoch_number(text: &str) -> Option<i64> {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    if !(9..=19).contains(&whole.len()) || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: i64 = whole.parse().ok()?;
    match whole.len() {
        9..=11 => {
            let extra = match fraction {
                Some(digits) => fraction_micros(digits.as_bytes())?,
                None => 0,
            };
            Some(value * SECOND + extra)
        }
        12..=14 => Some(value * 1000),
        15..=16 => Some(value),
        18..=19 => Some(value / 1000),
        _ => None,
    }
}

fn fraction_micros(digits: &[u8]) -> Option<i64> {
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0;
    for position in 0..6 {
        let digit = digits.get(position).map_or(0, |d| i64::from(d - b'0'));
        value = value * 10 + digit;
    }
    Some(value)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str, pos: usize) -> Self {
        Self { bytes: text.as_bytes(), pos }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self, wanted: u8) -> Option<()> {
        self.take_any(&[wanted]).map(|_| ())
    }

    fn take_any(&mut self, wanted: &[u8]) -> Option<u8> {
        let byte = self.peek()?;
        wanted.contains(&byte).then(|| {
            self.pos += 1;
            byte
        })
    }

    fn digits(&mut self, count: usize) -> Option<i64> {
        let slice = self.bytes.get(self.pos..self.pos + count)?;
        let mut value = 0;
        for byte in slice {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(byte - b'0');
        }
        self.pos += count;
        Some(value)
    }

    fn padded_day(&mut self) -> Option<i64> {
        if self.peek() == Some(b' ') {
            self.pos += 1;
            return self.digits(1);
        }
        let first = self.digits(1)?;
        match self.peek() {
            Some(b) if b.is_ascii_digit() => {
                self.pos += 1;
                Some(first * 10 + i64::from(b - b'0'))
            }
            _ => Some(first),
        }
    }

    fn word(&mut self, table: &[&[u8; 3]]) -> Option<u32> {
        let slice = self.bytes.get(self.pos..self.pos + 3)?;
        let index = table.iter().position(|name| slice.eq_ignore_ascii_case(&name[..]))?;
        self.pos += 3;
        Some(index as u32 + 1)
    }

    fn fraction(&mut self) -> Option<i64> {
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        fraction_micros(&self.bytes[start..self.pos])
    }

    fn seconds_and_fraction(&mut self) -> Option<i64> {
        let seconds = self.digits(2)?;
        if seconds > 60 {
            return None;
        }
        let has_fraction = matches!(self.peek(), Some(b'.' | b','))
            && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit);
        let extra = if has_fraction {
            self.pos += 1;
            self.fraction()?
        } else {
            0
        };
        Some(seconds * SECOND + extra)
    }

    fn clock(&mut self) -> Option<i64> {
        let hour = self.digits(2)?;
        self.take(b':')?;
        let minute = self.digits(2)?;
        self.take(b':')?;
        if hour > 23 || minute > 59 {
            return None;
        }
        Some(hour * HOUR + minute * MINUTE + self.seconds_and_fraction()?)
    }

    fn zone(&mut self) -> i64 {
        let start = self.pos;
        if self.peek() == Some(b' ') {
            self.pos += 1;
        }
        let found = self.zone_body();
        let closed = !self.peek().is_some_and(|b| b.is_ascii_alphanumeric());
        match found {
            Some(offset) if closed => offset,
            _ => {
                self.pos = start;
                0
            }
        }
    }

    fn zone_body(&mut self) -> Option<i64> {
        if self.bytes[self.pos..].starts_with(b"UTC") {
            self.pos += 3;
            return Some(0);
        }
        match self.take_any(b"Zz+-")? {
            sign @ (b'+' | b'-') => {
                let hours = self.digits(2)?;
                let _ = self.take(b':');
                let minutes = self.digits(2)?;
                if hours > 18 || minutes > 59 {
                    return None;
                }
                let offset = hours * HOUR + minutes * MINUTE;
                Some(if sign == b'-' { -offset } else { offset })
            }
            _ => Some(0),
        }
    }
}

fn day_start(year: i64, month: i64, day: i64) -> Option<i64> {
    let month = u32::try_from(month).ok()?;
    let day = u32::try_from(day).ok()?;
    let valid = (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month);
    valid.then(|| days_from_civil(year, month, day) * DAY)
}

fn numeric_date(cursor: &mut Cursor) -> Option<i64> {
    let year = cursor.digits(4)?;
    let separator = cursor.take_any(b"-/")?;
    let month = cursor.digits(2)?;
    cursor.take(separator)?;
    let day = cursor.digits(2)?;
    day_start(year, month, day)
}

fn iso(cursor: &mut Cursor) -> Option<i64> {
    let date = numeric_date(cursor)?;
    cursor.take_any(b"T t")?;
    let clock = cursor.clock()?;
    Some(date + clock - cursor.zone())
}

fn common_log(cursor: &mut Cursor) -> Option<i64> {
    let day = cursor.digits(2)?;
    cursor.take(b'/')?;
    let month = cursor.word(&MONTHS)?;
    cursor.take(b'/')?;
    let year = cursor.digits(4)?;
    cursor.take_any(b": ")?;
    let clock = cursor.clock()?;
    Some(day_start(year, i64::from(month), day)? + clock - cursor.zone())
}

fn month_first(cursor: &mut Cursor, reference: i64) -> Option<(i64, bool)> {
    let with_weekday = cursor.word(&WEEKDAYS).is_some();
    if with_weekday {
        cursor.take(b' ')?;
    }
    let month = i64::from(cursor.word(&MONTHS)?);
    cursor.take(b' ')?;
    let day = cursor.padded_day()?;
    cursor.take(b' ')?;
    let before_year = cursor.pos;
    if let Some(year) = cursor.digits(4)
        && cursor.take(b' ').is_some()
    {
        let clock = cursor.clock()?;
        return Some((day_start(year, month, day)? + clock, false));
    }
    cursor.pos = before_year;
    let clock = cursor.clock()?;
    let before_trailing_year = cursor.pos;
    if with_weekday
        && cursor.take(b' ').is_some()
        && let Some(year) = cursor.digits(4)
    {
        return Some((day_start(year, month, day)? + clock, false));
    }
    cursor.pos = before_trailing_year;
    infer_year(month, day, clock, reference).map(|micros| (micros, true))
}

fn infer_year(month: i64, day: i64, clock: i64, reference: i64) -> Option<i64> {
    let (reference_year, _, _) = civil_from_days(reference.div_euclid(DAY));
    (0..=4)
        .filter_map(|back| day_start(reference_year - back, month, day))
        .map(|date| date + clock)
        .find(|micros| *micros <= reference + DAY)
}

pub fn leading(text: &str, reference: i64) -> Option<Found> {
    let bytes = text.as_bytes();
    let bracketed = bytes.first() == Some(&b'[');
    let start = usize::from(bracketed);
    let first = *bytes.get(start)?;
    let mut cursor = Cursor::new(text, start);
    let (micros, yearless) = if first.is_ascii_digit() {
        if bytes.get(start + 2) == Some(&b'/') {
            (common_log(&mut cursor)?, false)
        } else {
            (iso(&mut cursor)?, false)
        }
    } else if first.is_ascii_alphabetic() {
        month_first(&mut cursor, reference)?
    } else {
        return None;
    };
    if bracketed {
        cursor.take(b']')?;
    }
    Some(Found { micros, end: cursor.pos, yearless })
}

pub fn from_field(text: &str) -> Option<i64> {
    from_epoch_number(text).or_else(|| leading(text, 0).filter(|f| !f.yearless).map(|f| f.micros))
}

pub fn partial_range(text: &str) -> Option<(i64, i64)> {
    let mut cursor = Cursor::new(text, 0);
    let year = cursor.digits(4)?;
    let at_end = |cursor: &Cursor| cursor.pos == text.len();
    if at_end(&cursor) {
        return Some((day_start(year, 1, 1)?, day_start(year + 1, 1, 1)?));
    }
    let separator = cursor.take_any(b"-/")?;
    let month = cursor.digits(2)?;
    if at_end(&cursor) {
        let (next_year, next_month) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        return Some((day_start(year, month, 1)?, day_start(next_year, next_month, 1)?));
    }
    cursor.take(separator)?;
    let day = cursor.digits(2)?;
    let date = day_start(year, month, day)?;
    if at_end(&cursor) {
        return Some((date, date + DAY));
    }
    cursor.take_any(b"T t")?;
    let (clock, width) = partial_clock(&mut cursor)?;
    let zone = cursor.zone();
    let start = date + clock - zone;
    at_end(&cursor).then_some((start, start + width))
}

fn partial_clock(cursor: &mut Cursor) -> Option<(i64, i64)> {
    let hour = cursor.digits(2)?;
    if hour > 23 {
        return None;
    }
    if cursor.take(b':').is_none() {
        return Some((hour * HOUR, HOUR));
    }
    let minute = cursor.digits(2)?;
    if minute > 59 {
        return None;
    }
    let base = hour * HOUR + minute * MINUTE;
    if cursor.take(b':').is_none() {
        return Some((base, MINUTE));
    }
    let before = cursor.pos;
    let seconds = cursor.seconds_and_fraction()?;
    let digits = (cursor.pos - before).saturating_sub(3).min(6) as u32;
    Some((base + seconds, 10_i64.pow(6 - digits)))
}

pub fn parse_duration(text: &str) -> Option<i64> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let amount: i64 = text[..split].parse().ok()?;
    let unit = match &text[split..] {
        "ms" => 1000,
        "s" => SECOND,
        "m" => MINUTE,
        "h" => HOUR,
        "d" => DAY,
        "w" => 7 * DAY,
        _ => return None,
    };
    amount.checked_mul(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFERENCE: i64 = 1_767_225_600 * SECOND;

    fn shown(text: &str) -> Option<String> {
        leading(text, REFERENCE).map(|found| format_micros(found.micros))
    }

    #[test]
    fn civil_round_trip_covers_leap_years() {
        for days in -800_000..800_000 {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }

    #[test]
    fn reads_common_layouts() {
        let cases = [
            ("2025-03-04T05:06:07Z x", "2025-03-04T05:06:07.000Z"),
            ("2025-03-04 05:06:07,123 x", "2025-03-04T05:06:07.123Z"),
            ("2025-03-04T05:06:07.123456+02:00", "2025-03-04T03:06:07.123456Z"),
            ("2025-03-04T05:06:07-0530", "2025-03-04T10:36:07.000Z"),
            ("[2025-03-04 05:06:07 UTC] x", "2025-03-04T05:06:07.000Z"),
            ("2025/03/04 05:06:07 [error]", "2025-03-04T05:06:07.000Z"),
            ("04/Mar/2025:05:06:07 +0100", "2025-03-04T04:06:07.000Z"),
            ("[Tue Mar  4 05:06:07.5 2025] x", "2025-03-04T05:06:07.500Z"),
            ("Mar  4 05:06:07 host", "2025-03-04T05:06:07.000Z"),
            ("Mar 4 2024 05:06:07", "2024-03-04T05:06:07.000Z"),
        ];
        for (input, expected) in cases {
            assert_eq!(shown(input).as_deref(), Some(expected), "{input}");
        }
    }

    #[test]
    fn rejects_impossible_or_partial_values() {
        for input in [
            "",
            "[",
            "2025-13-01T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "2025-01-01T24:00:00Z",
            "2025-01-01",
            "2025-01/01 00:00:00",
            "Foo 12 10:00:00",
            "99/Mar/2025:05:06:07 +0100",
            "é2025",
            "Mar é",
            "2025-01-01T00:00",
        ] {
            assert_eq!(shown(input), None, "{input}");
        }
    }

    #[test]
    fn a_word_after_a_space_is_not_a_zone() {
        let found = leading("2025-03-04 05:06:07 Zebra", 0).unwrap();
        assert_eq!(found.end, 19);
        let found = leading("2025-03-04 05:06:07 -1234x", 0).unwrap();
        assert_eq!(found.end, 19);
    }

    #[test]
    fn yearless_dates_never_land_in_the_future() {
        assert_eq!(shown("Dec 31 23:59:59 h").as_deref(), Some("2025-12-31T23:59:59.000Z"));
        assert_eq!(shown("Jan  1 10:00:00 h").as_deref(), Some("2026-01-01T10:00:00.000Z"));
        assert_eq!(shown("Feb 29 10:00:00 h").as_deref(), Some("2024-02-29T10:00:00.000Z"));
    }

    #[test]
    fn epoch_units_follow_magnitude() {
        for text in ["1741064767", "1741064767000", "1741064767000000", "1741064767000000000"] {
            assert_eq!(from_epoch_number(text), Some(1_741_064_767 * SECOND));
        }
        assert_eq!(from_epoch_number("1741064767.25"), Some(1_741_064_767 * SECOND + 250_000));
        assert_eq!(from_epoch_number("42"), None);
        assert_eq!(from_epoch_number("1741064767x"), None);
    }

    #[test]
    fn partial_values_become_ranges() {
        let width = |text: &str| partial_range(text).map(|(from, to)| to - from);
        assert_eq!(width("2024"), Some(366 * DAY));
        assert_eq!(width("2024-02"), Some(29 * DAY));
        assert_eq!(width("2024-12"), Some(31 * DAY));
        assert_eq!(width("2024-02-01"), Some(DAY));
        assert_eq!(width("2024-02-01T10"), Some(HOUR));
        assert_eq!(width("2024-02-01 10:30"), Some(MINUTE));
        assert_eq!(width("2024-02-01T10:30:01Z"), Some(SECOND));
        assert_eq!(width("2024-02-01T10:30:01.5"), Some(100_000));
        assert_eq!(width("2024-02-01T10:30:01.123456"), Some(1));
        assert_eq!(width("2024-02-01T25"), None);
        assert_eq!(width("2024-02-01T10:30junk"), None);
        assert_eq!(width("soon"), None);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15m"), Some(15 * MINUTE));
        assert_eq!(parse_duration("250ms"), Some(250_000));
        assert_eq!(parse_duration("m"), None);
        assert_eq!(parse_duration("5"), None);
        assert_eq!(parse_duration("99999999999999999d"), None);
    }
}
