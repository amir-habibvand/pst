//! Filtering and ranking of the history.
use crate::store::{Item, Kind};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};

/// Words like `kind:image`, `app:safari`, `in:work` and `is:pinned` filter;
/// `/pattern/` is a regular expression; anything else is searched as text.
#[derive(Default, Debug)]
struct Query {
    kind: Option<String>,
    app: Option<String>,
    collection: Option<String>,
    pinned: bool,
    text: String,
}

fn parse(q: &str) -> Query {
    let mut out = Query::default();
    // A regular expression can contain spaces and colons, so it is taken whole.
    if q.trim().starts_with('/') {
        out.text = q.trim().into();
        return out;
    }
    let mut rest = vec![];
    for w in q.split_whitespace() {
        match w.split_once(':') {
            Some(("kind", v)) if !v.is_empty() => out.kind = Some(v.to_lowercase()),
            Some(("app", v)) if !v.is_empty() => out.app = Some(v.to_lowercase()),
            Some(("in", v)) if !v.is_empty() => out.collection = Some(v.to_lowercase()),
            Some(("is", "pinned")) => out.pinned = true,
            _ => rest.push(w),
        }
    }
    out.text = rest.join(" ");
    out
}

/// Text that may be searched. Secrets are only found by filters.
fn haystack(i: &Item) -> String {
    if i.sensitive {
        return String::new();
    }
    match &i.ocr {
        Some(o) => format!("{}\n{o}", i.text),
        None => i.text.clone(),
    }
}

/// Returns indexes into `items`, best first. `items` must be ordered newest first.
pub fn search(items: &[Item], query: &str) -> Vec<usize> {
    let q = parse(query);
    let base = items.iter().enumerate().filter(|(_, i)| {
        q.kind.as_ref().is_none_or(|k| i.kind.name().starts_with(k.as_str()))
            && q.app.as_ref().is_none_or(|a| i.app_name.as_deref().unwrap_or("").to_lowercase().contains(a.as_str()))
            && q.collection.as_ref().is_none_or(|c| i.collection.as_deref().unwrap_or("").to_lowercase().starts_with(c.as_str()))
            && (!q.pinned || i.pinned)
    });
    if q.text.is_empty() {
        let mut v: Vec<usize> = base.map(|(n, _)| n).collect();
        v.sort_by_key(|n| !items[*n].pinned);
        return v;
    }
    if let Some(p) = q.text.strip_prefix('/') {
        let p = p.strip_suffix('/').unwrap_or(p);
        // An unfinished pattern matches nothing while it is being typed.
        let Ok(re) = regex::RegexBuilder::new(p).case_insensitive(true).build() else { return vec![] };
        return base.filter(|(_, i)| !i.sensitive && re.is_match(&haystack(i))).map(|(n, _)| n).collect();
    }
    let needle = q.text.to_lowercase();
    let words: Vec<&str> = needle.split_whitespace().collect();
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::parse(&q.text, CaseMatching::Ignore, Normalization::Smart);
    let mut buf = vec![];
    let mut hits: Vec<(u32, u32, usize)> = base
        .filter_map(|(n, i)| {
            let full = haystack(i);
            let low = full.to_lowercase();
            if low.contains(&needle) {
                return Some((3, 0, n));
            }
            if words.iter().all(|w| low.contains(w)) {
                return Some((2, 0, n));
            }
            // Fuzzy matching over long text finds everything, so only the start counts.
            let head: String = full.chars().take(200).collect();
            let score = pattern.score(Utf32Str::new(&head, &mut buf), &mut matcher)?;
            (score >= 14 * needle.chars().count() as u32).then_some((1, score, n))
        })
        .collect();
    hits.sort_by_key(|(tier, score, n)| (std::cmp::Reverse((*tier, *score)), *n));
    hits.into_iter().map(|h| h.2).collect()
}

/// One line for lists. Secrets are masked.
pub fn title(i: &Item, max: usize) -> String {
    if i.sensitive {
        return "•••••••• (secret)".into();
    }
    let t = match i.kind {
        Kind::Image => match i.ocr.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
            Some(o) => format!("Image: {o}"),
            None => i.text.clone(),
        },
        Kind::File => i.text.lines().map(|p| p.rsplit('/').next().unwrap_or(p)).collect::<Vec<_>>().join(", "),
        _ => i.text.clone(),
    };
    let mut line = String::new();
    for (n, w) in t.chars().take(max * 4).collect::<String>().split_whitespace().enumerate() {
        if n > 0 {
            line.push(' ');
        }
        line.push_str(w);
    }
    // Control characters could rewrite the terminal when printed.
    line.retain(|c| !c.is_control());
    if line.chars().count() > max { line.chars().take(max - 1).chain(['…']).collect() } else { line }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, text: &str) -> Item {
        Item { id, text: text.into(), ..Item::blank() }
    }

    #[test]
    fn ranks_exact_then_words_then_fuzzy() {
        let items = [item(1, "clip_board"), item(2, "board of clip"), item(3, "my clip board"), item(4, "unrelated")];
        assert_eq!(search(&items, "clip board")[..2], [2, 0][..]);
        assert!(!search(&items, "clip board").contains(&3));
        let mut fuzzy = search(&items, "clpbrd");
        fuzzy.sort();
        assert_eq!(fuzzy, [0, 2]);
    }

    #[test]
    fn filters_regex_and_pins() {
        let mut items = vec![item(1, "a1"), item(2, "b2"), item(3, "c")];
        items[2].pinned = true;
        items[1].app_name = Some("Safari".into());
        assert_eq!(search(&items, ""), [2, 0, 1]);
        assert_eq!(search(&items, "is:pinned"), [2]);
        assert_eq!(search(&items, "app:saf"), [1]);
        assert_eq!(search(&items, "/^[ab]\\d$/"), [0, 1]);
        assert!(search(&items, "/(/").is_empty());
    }

    #[test]
    fn secrets_are_hidden() {
        let mut i = item(1, "hunter2");
        i.sensitive = true;
        assert!(search(std::slice::from_ref(&i), "hunter").is_empty());
        assert!(search(std::slice::from_ref(&i), "/hunter/").is_empty());
        assert!(search(std::slice::from_ref(&i), "/.*/").is_empty());
        assert!(!title(&i, 50).contains("hunter"));
    }

    #[test]
    fn titles_are_one_clean_line() {
        assert_eq!(title(&item(1, "a\n\n b\x1b[31m"), 50), "a b[31m");
        assert_eq!(title(&item(1, "abcdef"), 4), "abc…");
    }
}
