//! A small syntax highlighter for the preview. It does not know any one language.
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Style {
    Comment,
    Text,
    Number,
    Keyword,
}

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?m)(?P<c>//[^\n]*|^\s*#[^\n]*|/\*(?s:.*?)\*/|<!--(?s:.*?)-->)"#,
        r#"|(?P<s>"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)"#,
        r"|(?P<n>\b(?:0x[0-9a-fA-F]+|\d+(?:\.\d+)?)\b)",
        r"|(?P<k>\b(?:as|async|await|break|case|catch|class|const|continue|def|default|do|elif|else|enum|except|export|extends|",
        r"false|finally|fn|for|from|func|function|if|impl|import|in|interface|let|loop|match|mod|mut|new|nil|None|null|package|",
        r"private|protected|pub|public|raise|return|self|static|struct|super|switch|this|throw|trait|true|True|False|try|type|",
        r"undefined|use|var|void|where|while|with|yield|SELECT|FROM|WHERE|INSERT|INTO|UPDATE|SET|DELETE|JOIN|ON|AND|OR|NOT|",
        r"ORDER|GROUP|BY|LIMIT|CREATE|TABLE|VALUES)\b)"
    ))
    .unwrap()
});

/// Styled spans as `(start, length)` in UTF-16 units, which is what AppKit counts in.
pub fn spans(text: &str) -> Vec<(usize, usize, Style)> {
    let (mut out, mut byte, mut unit) = (vec![], 0, 0);
    for c in TOKENS.captures_iter(text) {
        let m = c.get(0).unwrap();
        let style = match () {
            _ if c.name("c").is_some() => Style::Comment,
            _ if c.name("s").is_some() => Style::Text,
            _ if c.name("n").is_some() => Style::Number,
            _ => Style::Keyword,
        };
        unit += text[byte..m.start()].encode_utf16().count();
        let len = m.as_str().encode_utf16().count();
        out.push((unit, len, style));
        unit += len;
        byte = m.end();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_in_utf16() {
        assert_eq!(
            spans("😀 let x = \"é//\"; // 1"),
            [(3, 3, Style::Keyword), (11, 5, Style::Text), (18, 4, Style::Comment)]
        );
    }
}
