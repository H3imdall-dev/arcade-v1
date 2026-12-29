//! What an inscription does beyond showing its content, in plain words for an approval card: a name's site record, a
//! deploy, a deploy key, a claim or a launch in the content; an app's transfer or withdrawal in the JSON beside it.
//! Read by the ledger's and the names' own readers; it only describes, so nothing here changes what counts.

use crate::{cards, inscnames, launchpad, names};
use serde_json::Value;

/// One line of a card. Levels as the cards' colours: "red" gives something away or lets someone else in, "yellow" is
/// worth a look, "note" is plain information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub level: &'static str,
    pub text: String,
}

pub fn red(text: impl Into<String>) -> Said {
    Said { level: "red", text: text.into() }
}

pub fn yellow(text: impl Into<String>) -> Said {
    Said { level: "yellow", text: text.into() }
}

pub fn note(text: impl Into<String>) -> Said {
    Said { level: "note", text: text.into() }
}

/// A character that hides text or turns it around.
fn hides(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// `s` on one line, at most `most` characters, without the characters that hide or turn text around.
pub fn plain(s: &str, most: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control() && !hides(*c)).collect();
    if one.chars().count() <= most {
        return one;
    }
    one.chars().take(most).collect::<String>() + "…"
}

/// What the content `body` (of type `ct`) is, when a name's or a collection's index reads it. None: only content.
pub fn record(ct: &str, body: &[u8]) -> Option<Said> {
    if let Some((kind, name)) = names::name_claim(ct, body) {
        // The text form takes any word with a dot in it for a name: said only of one that could be a name.
        return (kind == "json" || names::normalise("spec", kind, &name).is_some()).then(|| note(format!("Claims the name {}.", plain(&name, 80))));
    }
    let v: Value = serde_json::from_slice(body).ok()?;
    let name = plain(&v["name"].as_str().map_or_else(|| v["name"].to_string(), String::from).trim().to_lowercase(), 80);
    match v["p"].as_str()? {
        "mesh" => Some(yellow(format!("A site record: it puts another page on the name {name}, if this wallet holds it."))),
        "deploy" if v["adopt"].as_str().is_some_and(|a| !a.trim().is_empty()) => {
            Some(yellow(format!("Brings back the site the name {name} had with its earlier holder ({}), as yours.", plain(v["adopt"].as_str().unwrap_or(""), 80))))
        }
        "deploy" => Some(yellow(format!("A deploy: it puts another site on the name {name}, if this wallet holds it."))),
        "deploy-key" => {
            let key = plain(v["key"].as_str().unwrap_or(""), 128);
            Some(if v["op"] == "remove" {
                yellow(format!("Removes a deploy key of the name {name}: {key} may no longer publish its site."))
            } else {
                red(format!("Adds a deploy key to the name {name}: whoever holds {key} may put any site on that name from then on, without asking you, until you remove the key."))
            })
        }
        "launch" => launchpad::terms(&v).map(|t| yellow(format!("Opens a launch of {} items at {} each (smallest units), paid to {}.", t.supply, t.price, plain(&t.pay, 100)))),
        "mint" => launchpad::mint_of_body(&v).map(|l| note(format!("Mints an item of the launch {}.", inscnames::norm(&l)))),
        _ => None,
    }
}

/// What the JSON beside an inscription does with an app. None: no app card.
pub fn card(json: &str) -> Option<Said> {
    let c = cards::parse(json)?;
    let name = plain(&c.name, 60);
    Some(if !c.transfer_to.is_empty() {
        red(format!("Gives the app {name} away for good: {} becomes its publisher, and its next versions come from there.", plain(&c.transfer_to, 80)))
    } else if let Some(w) = &c.withdraw {
        red(if w.versions.is_empty() { format!("Withdraws the app {name} from the App Store.") } else { format!("Withdraws {} versions of the app {name}.", w.versions.len()) })
    } else {
        yellow(format!("Publishes a version of the app {name} (as yours: people who have it get this one next)."))
    })
}

/// Whether inscribing this gives rights away for good: an app's transfer, or a deploy key added to a name.
pub fn gives_rights(ct: &str, body: &[u8], json: &str) -> bool {
    let transfer = cards::parse(json).is_some_and(|c| !c.transfer_to.is_empty());
    transfer || (record(ct, body).is_some_and(|s| s.level == "red"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_cards_are_said_in_words() {
        let say = |b: &str| record("application/json", b.as_bytes()).unwrap();
        let k = say(r#"{"p":"deploy-key","name":"Frog.doge","key":"DStranger","op":"add"}"#);
        assert_eq!(k.level, "red");
        assert!(k.text.contains("frog.doge") && k.text.contains("DStranger"), "{}", k.text);
        // On ARCADE any op but "remove" adds a key.
        assert_eq!(say(r#"{"p":"deploy-key","name":"frog.arcade","key":"A1"}"#).level, "red");
        assert_eq!(say(r#"{"p":"deploy-key","name":"frog.arcade","key":"A1","op":"remove"}"#).level, "yellow");
        for b in [r#"{"p":"mesh","name":"frog.doge","pages":{"/":"hi"}}"#, r#"{"p":"deploy","v":2,"name":"frog.doge"}"#, r#"{"p":"deploy","v":2,"name":"frog.doge","adopt":"ab"}"#] {
            let s = say(b);
            assert!(s.level == "yellow" && s.text.contains("frog.doge"), "{}", s.text);
        }
        // The content type doesn't matter to the records' readers, so not here either.
        assert_eq!(record("image/png", br#"{"p":"deploy-key","name":"frog.doge","key":"D","op":"add"}"#).unwrap().level, "red");
        assert_eq!(record("text/plain", b"frog.doge").unwrap().level, "note");
        assert_eq!(record("text/plain", b"gm everyone"), None);
        assert_eq!(record("application/json", br#"{"score":5}"#), None);
        let t = card(r#"{"app":{"name":"Pond","transfer_to":"DStranger"}}"#).unwrap();
        assert!(t.level == "red" && t.text.contains("Pond") && t.text.contains("DStranger"), "{}", t.text);
        assert_eq!(card(r#"{"app":{"name":"Pond"}}"#).unwrap().level, "yellow");
        assert_eq!(card(r#"{"score":5}"#), None);
        assert!(gives_rights("text/html", b"x", r#"{"game":{"name":"Pond","transfer_to":"D"}}"#));
        assert!(gives_rights("text/plain", br#"{"p":"deploy-key","name":"a.doge","key":"D","op":"add"}"#, ""));
        assert!(!gives_rights("text/html", b"<p>hi</p>", r#"{"app":{"name":"Pond"}}"#));
        assert_eq!(plain("a\u{202e}b\n c", 10), "ab c");
        assert_eq!(plain("abcdef", 3), "abc…");
    }
}
