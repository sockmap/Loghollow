use xxhash_rust::xxh3::xxh3_64;

const ID_BITS: u32 = 22;
const BITS_PER_ITEM: usize = 6;
pub const GRAM: usize = 4;

pub struct Collector {
    seen: Vec<u64>,
    ids: Vec<u32>,
}

impl Default for Collector {
    fn default() -> Self {
        Self { seen: vec![0; 1 << (ID_BITS - 6)], ids: Vec::new() }
    }
}

impl Collector {
    pub fn add(&mut self, id: u32) {
        let word = &mut self.seen[(id >> 6) as usize];
        let bit = 1 << (id & 63);
        if *word & bit == 0 {
            *word |= bit;
            self.ids.push(id);
        }
    }

    pub fn add_text(&mut self, lower: &[u8]) {
        for id in gram_ids(lower) {
            self.add(id);
        }
    }

    pub fn finish(self) -> Vec<u8> {
        let words = (self.ids.len() * BITS_PER_ITEM).div_ceil(64).max(1);
        let mut filter = vec![0_u8; words * 8];
        let bits = filter.len() as u64 * 8;
        for id in self.ids {
            for position in positions(id, bits) {
                filter[position / 8] |= 1 << (position % 8);
            }
        }
        filter
    }
}

pub fn gram_ids(lower: &[u8]) -> impl Iterator<Item = u32> + '_ {
    lower.windows(GRAM).map(|window| {
        let value = u32::from_le_bytes([window[0], window[1], window[2], window[3]]);
        value.wrapping_mul(0x9E37_79B1) >> (32 - ID_BITS)
    })
}

pub fn field_id(lower_name: &str) -> u32 {
    text_id(&[lower_name, "\u{1}"])
}

pub fn pair_id(lower_name: &str, canonical_value: &str) -> u32 {
    text_id(&[lower_name, "\u{2}", canonical_value])
}

fn text_id(parts: &[&str]) -> u32 {
    (xxh3_64(parts.concat().as_bytes()) >> (64 - ID_BITS)) as u32
}

fn positions(id: u32, bits: u64) -> [usize; 2] {
    let mix = |seed: u64| {
        let spread = (u64::from(id) + 1).wrapping_mul(seed);
        ((spread >> 32) * bits) >> 32
    };
    [mix(0x9E37_79B9_7F4A_7C15) as usize, mix(0xC2B2_AE3D_27D4_EB4F) as usize]
}

pub fn contains(filter: &[u8], id: u32) -> bool {
    let bits = filter.len() as u64 * 8;
    positions(id, bits)
        .into_iter()
        .all(|position| filter[position / 8] & (1 << (position % 8)) != 0)
}

pub fn may_contain_text(filter: &[u8], lower: &str) -> bool {
    gram_ids(lower.as_bytes()).all(|id| contains(filter, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_forgets_and_rarely_invents() {
        let mut rng = fastrand::Rng::with_seed(1);
        let mut word = || -> String { (0..12).map(|_| rng.alphanumeric()).collect() };
        let present: Vec<String> = (0..2000).map(|_| word().to_lowercase()).collect();
        let absent: Vec<String> = (0..2000).map(|_| word().to_lowercase()).collect();
        let mut collector = Collector::default();
        for text in &present {
            collector.add_text(text.as_bytes());
            collector.add(pair_id("user", text));
        }
        let filter = collector.finish();
        assert!(present.iter().all(|text| may_contain_text(&filter, text)));
        assert!(present.iter().all(|text| contains(&filter, pair_id("user", text))));
        let invented = absent.iter().filter(|text| may_contain_text(&filter, text)).count();
        assert!(invented < 20, "{invented}");
    }

    #[test]
    fn short_text_is_never_ruled_out() {
        let filter = Collector::default().finish();
        assert!(may_contain_text(&filter, "abc"));
        assert!(!may_contain_text(&filter, "abcd"));
    }
}
