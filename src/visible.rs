use std::fmt::Write;

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

pub fn for_terminal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for current in text.chars() {
        match current {
            '\t' => out.push(' '),
            hidden if is_hidden(hidden) => out.extend(hidden.escape_unicode()),
            shown => out.push(shown),
        }
    }
    out
}

pub fn for_json(serialized: &str) -> String {
    let mut out = String::with_capacity(serialized.len());
    for current in serialized.chars() {
        if is_hidden(current) {
            let _ = write!(out, "\\u{:04x}", u32::from(current));
        } else {
            out.push(current);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_reaches_the_terminal_raw() {
        let hostile = "a\u{1b}[2J\u{7}\u{9b}31m\r\u{202e}x\ty";
        let shown = for_terminal(hostile);
        assert_eq!(shown, r"a\u{1b}[2J\u{7}\u{9b}31m\u{d}\u{202e}x y");
        let json = for_json(&serde_json::to_string(hostile).unwrap());
        assert!(!json.chars().any(is_hidden));
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), hostile);
    }
}
