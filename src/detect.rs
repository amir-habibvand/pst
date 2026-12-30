//! Recognizes what a piece of text is: a link, a color, code, or a secret.
use regex::{Regex, RegexSet};
use std::sync::LazyLock;

static SECRETS: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        r"\bgh[pousr]_[A-Za-z0-9]{36,}",
        r"\bgithub_pat_[A-Za-z0-9_]{40,}",
        r"\bglpat-[A-Za-z0-9_-]{20,}",
        r"\bsk-[A-Za-z0-9_-]{20,}",
        r"\b[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
        r"\bxox[abeoprs]-[A-Za-z0-9-]{10,}",
        r"\bAIza[0-9A-Za-z_-]{35}",
        r"\bnpm_[A-Za-z0-9]{36}",
        r"\bpypi-[A-Za-z0-9_-]{50,}",
        r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        r"\b[a-z][a-z0-9+.-]*://[^\s/:@]+:[^\s/@]{4,}@",
    ])
    .unwrap()
});
static CARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[2-6]\d(?:[ -]?\d){11,17}\b").unwrap());
static HEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$").unwrap());
static RGB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^rgba?\(\s*(\d{1,3})\s*[, ]\s*(\d{1,3})\s*[, ]\s*(\d{1,3})\s*(?:[,/]\s*[\d.]+%?\s*)?\)$").unwrap()
});
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?|ftp|mailto):\S+$").unwrap());

fn luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| if i % 2 == 1 { let x = d * 2; if x > 9 { x - 9 } else { x } } else { d })
        .sum();
    sum % 10 == 0
}

pub fn is_secret(text: &str) -> bool {
    SECRETS.is_match(text)
        || CARD.find_iter(text).any(|m| {
            let d: Vec<u32> = m.as_str().chars().filter_map(|c| c.to_digit(10)).collect();
            (13..=19).contains(&d.len()) && d.iter().any(|x| *x != d[0]) && luhn(&d)
        })
}

pub fn is_link(text: &str) -> bool {
    LINK.is_match(text.trim())
}

/// Parses `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()` and `rgba()`.
pub fn color(text: &str) -> Option<(u8, u8, u8)> {
    let t = text.trim();
    if HEX.is_match(t) {
        let h = &t[1..];
        let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
        if h.len() == 3 {
            let n = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|x| x * 17);
            return Some((n(0)?, n(1)?, n(2)?));
        }
        return Some((byte(0)?, byte(2)?, byte(4)?));
    }
    let c = RGB.captures(t)?;
    Some((c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?))
}

/// A rough guess, used only to choose the preview style.
pub fn looks_like_code(text: &str) -> bool {
    if serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| v.is_object() || v.is_array()) {
        return true;
    }
    static HINT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)(?:[;{}]\s*$|^\s*(?:def |class |fn |func |function |import |from \S+ import|#include|",
            r"const |let |var |public |private |return |package |use )|^\s*</?\w+[^>]*>|=>|->|\)\s*\{|^\s*(?:SELECT|INSERT|UPDATE)\b)"
        ))
        .unwrap()
    });
    let lines = text.lines().filter(|l| !l.trim().is_empty()).count();
    let hits = HINT.find_iter(text).count();
    hits >= 2 && hits * 4 >= lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_secrets() {
        // Assembled at run time so that scanners don't flag this file.
        for s in [
            format!("AKIA{}", "ABCDEFGHIJKLMNOP"),
            format!("token ghp_{}", "a1".repeat(18)),
            format!("-----BEGIN RSA {} KEY-----", "PRIVATE"),
            "card 4242 4242 4242 4242".into(),
            "postgres://bob:hunter22@db/x".into(),
        ] {
            assert!(is_secret(&s), "{s}");
        }
    }

    #[test]
    fn leaves_normal_text_alone() {
        for s in ["hello", "4242 4242 4242 4241", "0000000000000000", "https://example.com/a:b@c", "call 555-0100", "1767052800000"] {
            assert!(!is_secret(s), "{s}");
        }
    }

    #[test]
    fn colors() {
        assert_eq!(color("#fff"), Some((255, 255, 255)));
        assert_eq!(color(" #FF8000 "), Some((255, 128, 0)));
        assert_eq!(color("rgba(1, 2, 3, 0.5)"), Some((1, 2, 3)));
        assert_eq!(color("rgb(300,0,0)"), None);
        assert_eq!(color("#ggg"), None);
    }

    #[test]
    fn code_and_links() {
        assert!(looks_like_code("fn main() {\n  let x = 1;\n}"));
        assert!(looks_like_code("{\"a\": 1}"));
        assert!(!looks_like_code("Dear team,\nsee you tomorrow.\nBest"));
        assert!(is_link("https://example.com/x?y=1"));
        assert!(!is_link("see https://example.com"));
    }
}
