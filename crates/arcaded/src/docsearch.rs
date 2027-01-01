//! `docs.search`: the arcade's own documentation (docs/*.md, as this version was built with), searched offline.
//!
//! The documents are cut into passages at their headings and, where a part is long, at its paragraphs; a passage is found
//! by the words it shares with the question, rare words counting more (BM25), its headings twice. Nothing is asked of
//! anybody and nothing about the question is kept. Kiko (the window's helper) reads the best few before she answers, the
//! Terminal and scripts may ask the same.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

macro_rules! docs {
    ($($name:literal),* $(,)?) => { &[$(($name, include_str!(concat!("../../../docs/", $name)))),*] };
}

/// What people and developers ask about; plans and storage formats are left out.
const DOCS: &[(&str, &str)] = docs![
    "API.md", "ARCADECHAIN.md", "ARCADENAMES.md", "COMPAT-PROGRAMS.md", "DEV-ANSWERS.md", "DOGINALS.md", "DUNES.md", "EARN.md", "HDPLAY.md",
    "INITSWARM.md", "LIGHT.md", "LLM.md", "MARKET.md", "MULTISIG.md", "MWEB.md", "ORDPACKS.md", "SCREENING.md", "SVC.md",
    "TERMINAL.md", "THEMES.md", "WALLET.md", "WEB3-SITES.md", "compat/APPS.md", "compat/APP_API.md", "compat/LEDGER.md",
    "compat/ORD.md",
];

/// A passage ends at the first empty line after this many letters, and anywhere after the second number.
const SOFT: usize = 700;
const HARD: usize = 1300;
const MOST: usize = 10;

struct Passage {
    doc: &'static str,
    line: usize,
    head: String,
    text: String,
    count: HashMap<String, usize>,
    len: usize,
}

struct Index {
    passages: Vec<Passage>,
    /// In how many passages a word is.
    df: HashMap<String, usize>,
    mean: f64,
}

/// Words that say nothing about what a question is about.
const LITTLE: &str = " the a an and or of to in on for with is are was it its this that i my me you your how do does did can what when where which who why if then so but not no from by at as be have has had get got one any all there here them they he she we us our just need want would could should will also only into out up same each other than more very really please ";

fn words(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 1).map(str::to_lowercase).filter(|w| !LITTLE.contains(&format!(" {w} "))).map(stem)
}

fn stem(w: String) -> String {
    if w.is_ascii() && w.len() > 4 {
        for end in ["ing", "ed", "es", "s"] {
            if let Some(x) = w.strip_suffix(end) {
                return x.to_string();
            }
        }
    }
    w
}

fn cut(doc: &'static str, body: &'static str, out: &mut Vec<Passage>) {
    let mut heads: Vec<(usize, &str)> = Vec::new();
    let (mut buf, mut start) = (String::new(), 1);
    let mut put = |heads: &[(usize, &str)], buf: &mut String, start: usize| {
        let text = std::mem::take(buf).trim().to_string();
        if text.len() < 60 {
            return;
        }
        let head = heads.iter().map(|(_, h)| *h).collect::<Vec<_>>().join(" > ");
        let (mut count, mut len) = (HashMap::new(), 0);
        for w in words(&head).chain(words(&head)).chain(words(doc.trim_end_matches(".md"))).chain(words(&text)) {
            *count.entry(w).or_insert(0) += 1;
            len += 1;
        }
        out.push(Passage { doc, line: start, head, text, count, len });
    };
    let mut fence = false;
    for (n, l) in body.lines().enumerate() {
        fence ^= l.trim_start().starts_with("```");
        let depth = l.bytes().take_while(|b| *b == b'#').count();
        if !fence && depth > 0 && l[depth..].starts_with(' ') {
            put(&heads, &mut buf, start);
            heads.retain(|(d, _)| *d < depth);
            heads.push((depth, l[depth..].trim()));
            start = n + 1;
            continue;
        }
        if (l.trim().is_empty() && buf.len() > SOFT) || buf.len() > HARD {
            put(&heads, &mut buf, start);
            start = n + 1;
        }
        buf.push_str(l.trim_end());
        buf.push('\n');
    }
    put(&heads, &mut buf, start);
}

fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut passages = Vec::new();
        for (doc, body) in DOCS {
            cut(doc, body, &mut passages);
        }
        let mut df = HashMap::new();
        for w in passages.iter().flat_map(|p| p.count.keys()) {
            *df.entry(w.clone()).or_insert(0) += 1;
        }
        let mean = passages.iter().map(|p| p.len).sum::<usize>() as f64 / passages.len().max(1) as f64;
        Index { passages, df, mean }
    })
}

/// The passages that share the most with `q`, the best first: [{doc, line, head, text, score}].
pub fn search(q: &str, limit: Option<u64>) -> Result<Value, String> {
    let q: String = q.chars().take(2_000).collect();
    let asked: HashSet<String> = words(&q).collect();
    if asked.is_empty() {
        return Err("q needs a word to look for".into());
    }
    let ix = index();
    let n = ix.passages.len() as f64;
    let mut found: Vec<(f64, &Passage)> = ix.passages.iter().filter_map(|p| {
        let s: f64 = asked.iter().filter_map(|w| {
            let c = *p.count.get(w)? as f64;
            let df = ix.df[w] as f64;
            Some((1.0 + (n - df + 0.5) / (df + 0.5)).ln() * c * 2.2 / (c + 1.2 * (0.4 + 0.6 * p.len as f64 / ix.mean)))
        }).sum();
        (s > 0.0).then_some((s, p))
    }).collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.truncate(limit.unwrap_or(5).clamp(1, MOST as u64) as usize);
    Ok(found.iter().map(|(s, p)| json!({"doc": p.doc, "line": p.line, "head": p.head, "text": p.text, "score": (s * 10.0).round() / 10.0})).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Questions in people's own words find the passage that answers them among the first few.
    #[test]
    fn a_question_finds_its_passage() {
        for (q, doc, says) in [
            ("arcaded is eating 2 cores nonstop. i only care about storage pay", "EARN.md", "race"),
            ("send a dune to 150 addresses in one tx, dunes.send recipients list", "DUNES.md", "83"),
            ("my arcade run payouts.txt stops at the first send and never asks me, i put --yes on the line", "TERMINAL.md", "--yes"),
            ("can my website on another server call the API of my arcade, --http-bind 0.0.0.0", "API.md", "this computer"),
        ] {
            let r = search(q, Some(4)).unwrap();
            assert!(r.as_array().unwrap().iter().any(|p| p["doc"] == doc && p["text"].as_str().unwrap().contains(says)), "{q}: {r}");
        }
        assert!(search("the and of", None).is_err());
        assert_eq!(search("xqzzyv", None).unwrap(), json!([]));
        assert_eq!(search("wallet", Some(500)).unwrap().as_array().unwrap().len(), MOST);
    }

    /// Every document is in, cut into pieces a small model can read several of.
    #[test]
    fn passages_are_short_and_cover_every_document() {
        let ix = index();
        for (doc, _) in DOCS {
            assert!(ix.passages.iter().any(|p| p.doc == *doc), "{doc}");
        }
        let long = ix.passages.iter().max_by_key(|p| p.text.len()).unwrap();
        assert!(long.text.len() < 6_000, "{} line {}: {} letters", long.doc, long.line, long.text.len());
    }
}
