use std::collections::HashMap;

use crate::level::{LEVEL_COUNT, Level};
use crate::search::Hit;
use crate::timestamp::{DAY, HOUR, MINUTE, SECOND};

const STEPS: [i64; 22] = [
    1000,
    10_000,
    100_000,
    SECOND,
    5 * SECOND,
    10 * SECOND,
    30 * SECOND,
    MINUTE,
    5 * MINUTE,
    10 * MINUTE,
    30 * MINUTE,
    HOUR,
    3 * HOUR,
    6 * HOUR,
    12 * HOUR,
    DAY,
    7 * DAY,
    30 * DAY,
    90 * DAY,
    365 * DAY,
    3650 * DAY,
    36_500 * DAY,
];
const MAX_PATTERNS: usize = 50_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Histogram {
    pub step: i64,
    pub buckets: Vec<(i64, [u64; LEVEL_COUNT])>,
    pub undated: u64,
}

pub fn histogram(hits: &[Hit], wanted: usize) -> Histogram {
    let times = || hits.iter().filter_map(|hit| hit.time);
    let undated = hits.iter().filter(|hit| hit.time.is_none()).count() as u64;
    let (Some(first), Some(last)) = (times().min(), times().max()) else {
        return Histogram { undated, ..Histogram::default() };
    };
    let count_for = |step: i64| (last.div_euclid(step) - first.div_euclid(step) + 1) as usize;
    let largest = STEPS[STEPS.len() - 1];
    let mut step = STEPS.into_iter().find(|step| count_for(*step) <= wanted).unwrap_or(largest);
    while count_for(step) > wanted.max(2) {
        step *= 2;
    }
    let origin = first.div_euclid(step);
    let mut buckets: Vec<_> = (0..count_for(step))
        .map(|index| ((origin + index as i64) * step, [0; LEVEL_COUNT]))
        .collect();
    for hit in hits {
        if let Some(time) = hit.time {
            buckets[(time.div_euclid(step) - origin) as usize].1[hit.level as usize] += 1;
        }
    }
    Histogram { step, buckets, undated }
}

pub fn template(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !is_word(c)).unwrap_or(rest.len());
        if end > 0 {
            out.push_str(mask(&rest[..end]));
            rest = &rest[end..];
        }
        if let Some(separator) = rest.chars().next() {
            out.push(if separator.is_whitespace() { ' ' } else { separator });
            rest = &rest[separator.len_utf8()..];
        }
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn mask(word: &str) -> &str {
    if word.bytes().any(|b| b.is_ascii_digit()) { "<*>" } else { word }
}

#[derive(Debug, Default)]
pub struct Patterns {
    groups: HashMap<String, Pattern>,
    pub skipped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub template: String,
    pub count: u64,
    pub level: Level,
    pub first_line: u64,
}

impl Patterns {
    pub fn add(&mut self, message: &str, hit: &Hit) {
        let template = template(message);
        if let Some(known) = self.groups.get_mut(&template) {
            known.count += 1;
            known.level = known.level.max(hit.level);
        } else if self.groups.len() < MAX_PATTERNS {
            let pattern = Pattern {
                template: template.clone(),
                count: 1,
                level: hit.level,
                first_line: hit.line,
            };
            self.groups.insert(template, pattern);
        } else {
            self.skipped += 1;
        }
    }

    pub fn ranked(self) -> Vec<Pattern> {
        let mut found: Vec<Pattern> = self.groups.into_values().collect();
        found.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.template.cmp(&b.template)));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(time: Option<i64>, level: Level) -> Hit {
        Hit { entry: 0, line: 1, time, level }
    }

    #[test]
    fn histogram_counts_every_dated_hit() {
        let mut rng = fastrand::Rng::with_seed(4);
        for spread in [1, SECOND, DAY, 4000 * DAY, i64::MAX / 4] {
            let hits: Vec<Hit> = (0..500)
                .map(|_| hit(Some(rng.i64(-spread..=spread)), Level::from_index(rng.u8(0..7))))
                .chain([hit(None, Level::None)])
                .collect();
            let made = histogram(&hits, 40);
            assert!(made.buckets.len() <= 40, "{spread}");
            assert_eq!(made.buckets.iter().flat_map(|b| b.1).sum::<u64>(), 500);
            assert_eq!(made.undated, 1);
        }
        assert!(histogram(&[], 10).buckets.is_empty());
    }

    #[test]
    fn similar_messages_share_a_template() {
        assert_eq!(template("user 42 took 1.5ms at 10.0.0.1"), "user <*> took <*> at <*>");
        assert_eq!(template("id=3f2a-99 é\n"), "id=<*> é ");
        let mut patterns = Patterns::default();
        for number in 0..5 {
            patterns.add(&format!("retry {number}"), &hit(None, Level::Warn));
        }
        patterns.add("done", &hit(None, Level::Info));
        let ranked = patterns.ranked();
        assert_eq!((ranked[0].template.as_str(), ranked[0].count), ("retry <*>", 5));
        assert_eq!(ranked.len(), 2);
    }
}
