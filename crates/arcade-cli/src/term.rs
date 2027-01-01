//! Every command by name, from the command table (rpc.help): `arcade help`, `arcade call <cmd> ...`, `arcade <cmd> ...`,
//! `arcade run <file>` and `arcade terminal`. The window's Terminal (crates/arcade-desktop/dist/terminal.js) types
//! commands the same way:
//!
//!   wallet.send to=@frog amount=1.5PEP chain=pep     named arguments (key=value)
//!   wallet.send pep @frog 1.5PEP                      or bare, in the order help lists them (a chain key first goes to chain)
//!
//! Values are read by each parameter's type (rpc.help's schema): an amount the schema marks `coin` (the chain's own coin
//! in satoshis) may be written in coins with that chain's ticker (1.5PEP on pep, 2arcade on arctest: 8 decimals); booleans as true/false/yes/no/on/off; lists as JSON or
//! a,b,c. Before a command that spends, signs, drops something or shows secrets (rpc.help's confirm) it asks:
//! a send is built and shown first (send: false), then signed only after `yes` (--yes in a script).

use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};

/// Chain keys: a bare first value that is one goes to `chain`; an amount may end in one (or arcade/arcadetest).
pub const CHAIN_KEYS: &[&str] = &[
    "arc", "arctest", "pep", "peptest", "doge", "dogetest", "dgb", "dgbtest", "ltc", "ltctest", "btc", "btctest", "bel", "lky", "shic",
    "jkc", "kot", "flop", "wjk", "bch", "bchtest", "bchchip",
];

/// The order help lists areas in (arcaded's commands::AREAS); an area not here comes last.
pub const AREA_ORDER: &[&str] = &[
    "Wallet & sends", "Inscriptions & tokens", "Swaps & trade", "Multisig", "Borrow & DigiDollar", "Chains & indexes", "Earn & mining",
    "ARCADE chain", "Web3: sites, names, feeds", "Apps & services", "People & messages", "Accounts & sign-in", "Explorer",
    "Mesh & network", "Options & API",
];
/// Columns a table shows first when an answer has them.
const FIRST_COLS: &[&str] = &["key", "name", "method", "id", "tag", "chain", "title", "address", "txid", "height", "state", "amount", "balance"];

#[derive(Default, Clone, Copy)]
pub struct Opts {
    pub json: bool,
    pub yes: bool,
}

/// One line into words: spaces part them, "..." and '...' keep spaces, \ escapes the next character inside "...".
pub fn tokenize(line: &str) -> Result<Vec<String>, String> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None::<char>, false);
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            (_, c) => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    if any {
        out.push(cur);
    }
    Ok(out)
}

/// The units a coin amount on `chain` may be written in: its key, its ticker (the key without "test"; ARCADE for arc).
fn units_of(chain: &str) -> Vec<String> {
    let mut v = vec![chain.to_string(), chain.trim_end_matches("test").to_string()];
    if chain.starts_with("arc") {
        v.extend(["arcade".to_string(), "arcadetest".to_string()]);
    }
    v
}

/// "1.5PEP", "2 arcade", "0.001doge" as satoshis (8 decimals, exact); None when it isn't a coin amount.
pub fn coin_amount(s: &str) -> Option<u64> {
    let s = s.trim();
    let i = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = (s[..i].trim(), s[i..].trim().to_ascii_lowercase());
    if !(CHAIN_KEYS.contains(&unit.as_str()) || matches!(unit.as_str(), "arcade" | "arcadetest")) {
        return None;
    }
    let (whole, frac) = num.split_once('.').unwrap_or((num, ""));
    if whole.is_empty() && frac.is_empty() || !whole.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) || frac.len() > 8 {
        return None;
    }
    let w: u64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let f: u64 = format!("{frac:0<8}").parse().ok()?;
    w.checked_mul(100_000_000)?.checked_add(f)
}

/// A coin amount for `chain`: its unit must be that chain's (1.5PEP on pep or peptest), never another coin's.
pub fn coin_amount_on(s: &str, chain: Option<&str>) -> Result<u64, String> {
    let chain = chain.ok_or_else(|| format!("a coin amount ({s}) needs chain= (or the chain key first)"))?;
    let n = coin_amount(s).ok_or_else(|| format!("{s} is not an amount (satoshis, or coins with the ticker: 1.5PEP)"))?;
    let i = s.trim().find(|c: char| c.is_ascii_alphabetic()).unwrap_or(0);
    let unit = s.trim()[i..].trim().to_ascii_lowercase();
    if !units_of(chain).contains(&unit) {
        return Err(format!("{s} is not {chain}'s coin"));
    }
    Ok(n)
}

/// A typed value for a parameter of JSON type `ty` (rpc.help's schema "type").
pub fn value_of(s: &str, ty: &str) -> Result<Value, String> {
    let json_like = |s: &str| serde_json::from_str::<Value>(s).ok();
    let bool_of = |s: &str| match s.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    };
    let int_of = |s: &str| s.parse::<i64>().ok().map(Value::from);
    let types: Vec<&str> = ty.split('|').collect();
    if types.contains(&"boolean") {
        if let Some(b) = bool_of(s) {
            return Ok(json!(b));
        }
    }
    if types.contains(&"integer") {
        if let Some(v) = int_of(s) {
            return Ok(v);
        }
    }
    if types.contains(&"number") {
        if let Ok(n) = s.parse::<f64>() {
            return Ok(json!(n));
        }
    }
    if types.contains(&"array") || types.contains(&"object") {
        if s.starts_with('[') || s.starts_with('{') {
            return json_like(s).ok_or_else(|| format!("{s} is not valid JSON"));
        }
        if types.contains(&"array") && !types.contains(&"string") {
            return Ok(json!(s.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>()));
        }
    }
    if types.contains(&"string") {
        return Ok(json!(s));
    }
    if types.iter().any(|t| matches!(*t, "integer" | "number" | "boolean")) {
        return Err(format!("{s} is not a {ty}"));
    }
    Ok(json_like(s).filter(|v| !v.is_string()).unwrap_or_else(|| json!(s)))
}

/// The parameters a bare value may fill, in order: required ones first, then optional ones (never send or client_ref).
fn bare_order(schema: &[Value]) -> Vec<&Value> {
    let skip = |p: &&Value| matches!(p["name"].as_str(), Some("send" | "client_ref"));
    // "a | b": only the first of the group takes a bare value.
    let first_of = |p: &&Value| p["one_of"].as_array().is_none_or(|g| g.first() == Some(&p["name"]));
    let req = schema.iter().filter(|p| (p["required"] == true || p["one_of_required"] == true) && first_of(p) && !skip(p));
    let opt = schema.iter().filter(|p| !(p["required"] == true || p["one_of_required"] == true) && first_of(p) && !skip(p));
    req.chain(opt).collect()
}

/// A command's arguments from its words (after the name), by its rpc.help row.
pub fn build_args(entry: &Value, words: &[String]) -> Result<Map<String, Value>, String> {
    let name = entry["method"].as_str().unwrap_or("");
    let schema: Vec<Value> = entry["schema"].as_array().cloned().unwrap_or_default();
    let of = |k: &str| schema.iter().find(|p| p["name"] == k);
    let mut args = Map::new();
    let mut bare = Vec::new();
    for w in words {
        match w.split_once('=') {
            Some((k, v)) if of(k).is_some() => {
                let ty = of(k).and_then(|p| p["type"].as_str()).unwrap_or("string");
                args.insert(k.to_string(), value_of(v, ty).map_err(|e| format!("{k}: {e}"))?);
            }
            Some((k, _)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '_') => {
                let names: Vec<&str> = schema.iter().filter_map(|p| p["name"].as_str()).collect();
                return Err(format!("{name} has no parameter {k} (it takes: {})", if names.is_empty() { "nothing".into() } else { names.join(", ") }));
            }
            _ => bare.push(w.as_str()),
        }
    }
    let mut order = bare_order(&schema).into_iter().filter(|p| !args.contains_key(p["name"].as_str().unwrap_or(""))).collect::<Vec<_>>();
    // A chain key said first, when the command takes a chain: it is the chain, whatever else comes first.
    if let (Some(first), Some(_)) = (bare.first(), of("chain")) {
        if CHAIN_KEYS.contains(first) && !args.contains_key("chain") {
            args.insert("chain".into(), json!(first));
            bare.remove(0);
            order.retain(|p| p["name"] != "chain");
        }
    }
    if bare.len() > order.len() {
        return Err(format!("{name} takes {} bare value{} here, not {} (help {name})", order.len(), if order.len() == 1 { "" } else { "s" }, bare.len()));
    }
    for (p, v) in order.iter().zip(bare) {
        let k = p["name"].as_str().unwrap_or("");
        let ty = p["type"].as_str().unwrap_or("string");
        args.insert(k.to_string(), value_of(v, ty).map_err(|e| format!("{k}: {e}"))?);
    }
    // A coin amount (schema coin: the chain's own coin in satoshis), once the chain is known.
    for p in schema.iter().filter(|p| p["coin"] == true) {
        let k = p["name"].as_str().unwrap_or("");
        if let Some(Value::String(v)) = args.get(k).cloned() {
            let n = coin_amount_on(&v, args.get("chain").and_then(Value::as_str)).map_err(|e| format!("{k}: {e}"))?;
            args.insert(k.to_string(), json!(n));
        }
    }
    let missing: Vec<&str> = schema.iter().filter(|p| p["required"] == true).filter_map(|p| p["name"].as_str()).filter(|k| !args.contains_key(*k)).collect();
    if !missing.is_empty() {
        return Err(format!("{name} needs {} (help {name})", missing.join(", ")));
    }
    Ok(args)
}

/// What `help` shows: no topic, the areas; an area's name (or a word of it), its commands; a command, all of it;
/// a prefix (wallet. or wallet), the commands starting with it; "all", every command by area.
pub fn help_text(all: &[Value], topic: Option<&str>) -> String {
    let mut out = String::new();
    let areas: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        for c in all {
            let a = c["area"].as_str().unwrap_or("Other").to_string();
            if !v.contains(&a) {
                v.push(a);
            }
        }
        v.sort_by_key(|a| AREA_ORDER.iter().position(|o| o == a).unwrap_or(usize::MAX));
        v
    };
    let line = |c: &Value| {
        let name = c["method"].as_str().unwrap_or("");
        let mark = match c["confirm"].as_str() {
            Some("quote") | Some("sign") => " $",
            Some("danger") => " !",
            Some("secret") => " *",
            _ => "",
        };
        let sum = c["summary"].as_str().unwrap_or("");
        let first = sum.split(". ").next().unwrap_or(sum);
        let first: String = first.chars().take(96).collect();
        format!("  {:<30} {}\n", format!("{name}{mark}"), first)
    };
    let list_area = |out: &mut String, a: &str| {
        out.push_str(&format!("{a}\n"));
        for c in all.iter().filter(|c| c["area"] == a) {
            out.push_str(&line(c));
        }
    };
    let legend = "\n$ spends or signs (shown first, asked)   ! changes something not easily undone (asked)   * secrets (asked)\n";
    match topic.map(str::trim).filter(|t| !t.is_empty()) {
        None => {
            out.push_str("Every command the arcade answers, by area. help <area>, help <command>, help <prefix>, help all.\n\n");
            for a in &areas {
                let n = all.iter().filter(|c| c["area"] == a.as_str()).count();
                out.push_str(&format!("  {a:<28} {n:>3} commands\n"));
            }
            out.push_str("\nType a command with its arguments: wallet.send to=@frog amount=1.5PEP chain=pep (or bare, in order).\nAdd --json for the raw answer.\n");
        }
        Some("all") => {
            for a in &areas {
                list_area(&mut out, a);
                out.push('\n');
            }
            out.push_str(legend);
        }
        Some(t) => {
            if let Some(c) = all.iter().find(|c| c["method"] == t) {
                out.push_str(&command_help(c));
                return out;
            }
            let tl = t.to_ascii_lowercase();
            let hit: Vec<&String> = areas.iter().filter(|a| a.to_ascii_lowercase() == tl || a.to_ascii_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w == tl)).collect();
            if !hit.is_empty() && all.iter().all(|c| !c["method"].as_str().unwrap_or("").starts_with(&format!("{t}."))) {
                for a in hit {
                    list_area(&mut out, a);
                }
                out.push_str(legend);
                return out;
            }
            let p = if t.ends_with('.') { t.to_string() } else { format!("{t}.") };
            let cs: Vec<&Value> = all.iter().filter(|c| c["method"].as_str().unwrap_or("").starts_with(&p) || c["method"] == t.trim_end_matches('.')).collect();
            if cs.is_empty() {
                out.push_str(&format!("No command, area or prefix {t}. Try help, or help all.\n"));
            } else {
                for c in cs {
                    out.push_str(&line(c));
                }
                out.push_str(legend);
            }
        }
    }
    out
}

/// One command's help: what it does, its parameters (type, required, default, allowed values), what it answers, needs.
pub fn command_help(c: &Value) -> String {
    let mut out = String::new();
    let name = c["method"].as_str().unwrap_or("");
    out.push_str(&format!("{name}   ({}; needs {})\n\n{}\n\n", c["area"].as_str().unwrap_or(""), c["needs"].as_str().unwrap_or(""), c["summary"].as_str().unwrap_or("")));
    let schema = c["schema"].as_array().cloned().unwrap_or_default();
    if schema.is_empty() {
        out.push_str("No arguments.\n");
    } else {
        out.push_str("Arguments:\n");
        for p in &schema {
            let mut bits = vec![p["type"].as_str().unwrap_or("").to_string()];
            if p["required"] == true {
                bits.push("required".into());
            } else if let Some(g) = p["one_of"].as_array() {
                bits.push(format!("one of {}", g.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" | ")));
            }
            if !p["default"].is_null() {
                bits.push(format!("default {}", p["default"]));
            }
            if let Some(e) = p["enum"].as_array() {
                bits.push(format!("{}", e.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if let Some(m) = p["maximum"].as_u64() {
                bits.push(format!("at most {m}"));
            }
            out.push_str(&format!("  {:<16} {}  {}\n", p["name"].as_str().unwrap_or(""), bits.join(", "), p["description"].as_str().unwrap_or("")));
        }
    }
    if let Some(r) = c["result"]["shape"].as_str() {
        out.push_str(&format!("\nAnswers: {r}\n"));
    }
    out.push_str(match c["confirm"].as_str() {
        Some("quote") => "\nA send: it is built and shown first (nothing signed), then sent only when you say yes.\n",
        Some("sign") => "\nIt signs and broadcasts: you are asked first, with its arguments shown.\n",
        Some("danger") => "\nIt changes something not easily undone: you are asked first.\n",
        Some("secret") => "\nIts arguments or answer hold secrets: you are asked first, and the Terminal keeps it out of its history.\n",
        _ => "",
    });
    out
}

/// An answer as readable text: an object as key: value lines, a list of objects as a table.
pub fn readable(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, 0);
    out
}

fn cell(v: &Value) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) if a.is_empty() => "(none)".into(),
        Value::Array(a) if a.iter().all(|x| !x.is_object() && !x.is_array()) => a.iter().map(cell).collect::<Vec<_>>().join(","),
        Value::Array(a) => format!("[{} items]", a.len()),
        Value::Object(_) => "{…}".into(),
        v => v.to_string(),
    };
    if s.chars().count() > 44 {
        format!("{}…", s.chars().take(43).collect::<String>())
    } else {
        s
    }
}

fn write_value(out: &mut String, v: &Value, depth: usize) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Object(m) if m.is_empty() => out.push_str(&format!("{pad}(empty)\n")),
        Value::Object(m) => {
            let w = m.keys().map(|k| k.len()).max().unwrap_or(0).min(24);
            for (k, x) in m {
                match x {
                    Value::Object(o) if !o.is_empty() && depth < 3 => {
                        out.push_str(&format!("{pad}{k}:\n"));
                        write_value(out, x, depth + 1);
                    }
                    Value::Array(a) if a.iter().any(|y| y.is_object()) && depth < 3 => {
                        out.push_str(&format!("{pad}{k}: ({})\n", a.len()));
                        write_value(out, x, depth + 1);
                    }
                    _ => out.push_str(&format!("{pad}{k:<w$}  {}\n", match x {
                        Value::String(s) => s.clone(),
                        _ => cell(x),
                    })),
                }
            }
        }
        Value::Array(a) if a.is_empty() => out.push_str(&format!("{pad}(none)\n")),
        Value::Array(a) if a.iter().all(|x| x.is_object()) => {
            let mut cols: Vec<String> = FIRST_COLS.iter().filter(|k| a.iter().any(|x| x.get(**k).is_some_and(|y| !y.is_object()))).map(|k| k.to_string()).collect();
            for x in a {
                for (k, y) in x.as_object().unwrap() {
                    if !cols.contains(k) && !y.is_object() && cols.len() < 8 {
                        cols.push(k.clone());
                    }
                }
            }
            let shown = a.iter().take(200).collect::<Vec<_>>();
            let widths: Vec<usize> = cols.iter().map(|c| shown.iter().map(|x| cell(&x[c]).chars().count()).max().unwrap_or(0).max(c.len())).collect();
            let row = |cells: Vec<String>| {
                let mut s = pad.clone();
                for (i, c) in cells.iter().enumerate() {
                    s.push_str(&format!("{c:<w$}  ", w = widths[i]));
                }
                s.trim_end().to_string() + "\n"
            };
            out.push_str(&row(cols.iter().map(|c| c.to_uppercase()).collect()));
            for x in &shown {
                out.push_str(&row(cols.iter().map(|c| cell(&x[c])).collect()));
            }
            if a.len() > shown.len() {
                out.push_str(&format!("{pad}… {} more (--json for all)\n", a.len() - shown.len()));
            }
        }
        Value::Array(a) => {
            for x in a {
                out.push_str(&format!("{pad}{}\n", match x {
                    Value::String(s) => s.clone(),
                    _ => x.to_string(),
                }));
            }
        }
        Value::String(s) => out.push_str(&format!("{pad}{s}\n")),
        v => out.push_str(&format!("{pad}{v}\n")),
    }
}

/// A new idempotency key for a send typed here: a retry with it never signs twice.
fn client_ref() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("term-{t:x}-{:x}", std::process::id())
}

/// Ask before going on: "yes" goes on. Not at a terminal (a script), only --yes goes on.
fn agree(opts: Opts, what: &str) -> Result<(), String> {
    use std::io::IsTerminal;
    if opts.yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err(format!("{what}: not asked in a script; add --yes to go on without asking"));
    }
    print!("{what}. Type yes to go on: ");
    std::io::stdout().flush().ok();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).ok();
    if s.trim().eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err("not done (you didn't type yes)".into())
    }
}

/// Run one typed command (its words, the name first) through `call`, asking first when its row says so.
pub fn run_words(call: &dyn Fn(Value) -> Result<Value, String>, words: &[String], opts: Opts) -> Result<Value, String> {
    let (name, rest) = words.split_first().ok_or("no command")?;
    let row = call(json!({"cmd": "rpc.help", "method": name}))?;
    let Some(entry) = row.as_array().and_then(|a| a.first()).cloned() else {
        return Err(format!("no command {name} (arcade help lists them)"));
    };
    let mut args = build_args(&entry, rest)?;
    let shown = |a: &Map<String, Value>| a.iter().map(|(k, v)| format!("{k}={}", match v { Value::String(s) => s.clone(), v => v.to_string() })).collect::<Vec<_>>().join(" ");
    let req = |a: &Map<String, Value>| {
        let mut r = Value::Object(a.clone());
        r["cmd"] = json!(name);
        r
    };
    let takes = |k: &str| entry["schema"].as_array().is_some_and(|s| s.iter().any(|p| p["name"] == k));
    let confirm = entry["confirm"].as_str().unwrap_or("");
    match confirm {
        "quote" => {
            args.insert("send".into(), json!(false));
            let quote = call(req(&args))?;
            println!("{}", if opts.json { serde_json::to_string_pretty(&quote).unwrap_or_default() } else { readable(&quote) });
            agree(opts, &format!("Sign and send this ({name})"))?;
            args.insert("send".into(), json!(true));
            if takes("client_ref") && !args.contains_key("client_ref") {
                args.insert("client_ref".into(), json!(client_ref()));
            }
        }
        "sign" => {
            agree(opts, &format!("{name} {} signs and broadcasts", shown(&args)))?;
            if takes("client_ref") && !args.contains_key("client_ref") {
                args.insert("client_ref".into(), json!(client_ref()));
            }
        }
        "danger" => agree(opts, &format!("{name} {} changes something not easily undone", shown(&args)))?,
        "secret" => agree(opts, &format!("{name} shows or takes secrets (12 words, keys)"))?,
        _ => {}
    }
    // A send's client_ref, said before it goes: if no answer comes, the same ref tells whether it went.
    let cref = matches!(confirm, "quote" | "sign").then(|| args.get("client_ref").and_then(Value::as_str).map(str::to_string)).flatten();
    if let Some(r) = &cref {
        eprintln!("client_ref {r} (if no answer comes: arcade tx.status client_ref={r}; the same line again makes a new one)");
    }
    call(req(&args)).map_err(|e| match &cref {
        Some(r) => format!("{e}\nIt may still have gone through: arcade tx.status client_ref={r} (or run it again with client_ref={r}: it never pays twice)"),
        None => e,
    })
}

/// Print an answer as text, or JSON with --json.
pub fn print(v: &Value, opts: Opts) {
    if opts.json {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    } else {
        print!("{}", readable(v));
    }
}

/// --json and --yes out of the words.
pub fn take_flags(words: &mut Vec<String>) -> Opts {
    let mut o = Opts::default();
    words.retain(|w| match w.as_str() {
        "--json" => {
            o.json = true;
            false
        }
        "--yes" | "-y" => {
            o.yes = true;
            false
        }
        _ => true,
    });
    o
}

/// One line of a script or the prompt: blank and # lines skipped. Ok(false) when it asked to stop (exit, quit).
/// `line_yes`: a --yes on the line itself counts (typed at the prompt by the person); in a file only `arcade run --yes`
/// does, so a script can't approve its own sends.
pub fn run_line(call: &dyn Fn(Value) -> Result<Value, String>, line: &str, base: Opts, line_yes: bool) -> Result<bool, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(true);
    }
    let mut words = tokenize(line)?;
    let o = take_flags(&mut words);
    if o.yes && !line_yes && !base.yes {
        return Err("--yes on a line of a file doesn't count: give it to arcade run (arcade run --yes <file>) to go on without asking".into());
    }
    let opts = Opts { json: base.json || o.json, yes: base.yes || (o.yes && line_yes) };
    match words.first().map(String::as_str) {
        Some("exit" | "quit") => return Ok(false),
        Some("help") => {
            let all = call(json!({"cmd": "rpc.help"}))?;
            print!("{}", help_text(all.as_array().map(Vec::as_slice).unwrap_or(&[]), words.get(1).map(String::as_str)));
        }
        Some("sleep") => std::thread::sleep(std::time::Duration::from_secs_f64(words.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.0f64).min(3600.0))),
        Some(_) => print(&run_words(call, &words, opts)?, opts),
        None => {}
    }
    Ok(true)
}

/// `arcade run <file>`: one command a line, # comments; stops at the first error.
pub fn run_lines(call: &dyn Fn(Value) -> Result<Value, String>, input: impl BufRead, opts: Opts) -> Result<(), String> {
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        match run_line(call, &line, opts, false) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => return Err(format!("{}: {e}", line.trim())),
        }
    }
    Ok(())
}

/// `arcade terminal`: a prompt. Each line is read on its own (no lock held on stdin), so a question a command asks
/// (`agree`) reads its answer from the same terminal (2026-12-20: holding the lock hung at the first question).
pub fn run_prompt(call: &dyn Fn(Value) -> Result<Value, String>, opts: Opts) {
    loop {
        print!("arcade> ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        match run_line(call, &line, opts, true) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => eprintln!("error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_row() -> Value {
        json!({"method": "wallet.send", "confirm": "quote", "area": "Wallet & sends", "schema": [
            {"name": "chain", "type": "string", "required": false},
            {"name": "to", "type": "string|array", "required": true},
            {"name": "amount", "type": "integer|string", "required": true, "coin": true},
            {"name": "from", "type": "string", "required": false},
            {"name": "coins", "type": "array", "required": false},
            {"name": "send", "type": "boolean", "required": false, "default": false},
            {"name": "client_ref", "type": "string", "required": false}]})
    }

    #[test]
    fn words_and_quotes() {
        assert_eq!(tokenize(r#"a.post text="hello world" x='y z' "q\"t""#).unwrap(), vec!["a.post", "text=hello world", "x=y z", "q\"t"]);
        assert_eq!(tokenize("  a   b ").unwrap(), vec!["a", "b"]);
        assert_eq!(tokenize(r#"x """#).unwrap(), vec!["x", ""]);
        assert!(tokenize("a \"b").is_err());
    }

    #[test]
    fn coin_amounts_are_exact() {
        assert_eq!(coin_amount("1.5PEP"), Some(150_000_000));
        assert_eq!(coin_amount("0.00000001doge"), Some(1));
        assert_eq!(coin_amount("2 arcade"), Some(200_000_000));
        assert_eq!(coin_amount(".1ltc"), Some(10_000_000));
        assert_eq!(coin_amount("0.123456789pep"), None, "more than 8 decimals");
        assert_eq!(coin_amount("1.5xyz"), None);
        assert_eq!(coin_amount("150000"), None);
        assert_eq!(coin_amount("PEP"), None);
        assert_eq!(coin_amount("5coins"), None, "no coin/coins unit");
    }

    #[test]
    fn a_coin_amount_must_be_the_chains_coin() {
        assert_eq!(coin_amount_on("1.5PEP", Some("pep")), Ok(150_000_000));
        assert_eq!(coin_amount_on("1.5PEP", Some("peptest")), Ok(150_000_000));
        assert_eq!(coin_amount_on("2arcade", Some("arctest")), Ok(200_000_000));
        assert!(coin_amount_on("1DOGE", Some("pep")).unwrap_err().contains("not pep's coin"));
        assert!(coin_amount_on("1PEP", None).unwrap_err().contains("needs chain"));
        let r = send_row();
        assert!(build_args(&r, &["chain=pep".into(), "to=@frog".into(), "amount=1DOGE".into()]).unwrap_err().contains("not pep's coin"));
        assert!(build_args(&r, &["@frog".into(), "1PEP".into()]).unwrap_err().contains("needs chain"));
        // only a parameter the schema marks coin: a token's amount stays as typed (the server refuses "5DOGE")
        let tok = json!({"method": "token20.send", "schema": [{"name": "chain", "type": "string"}, {"name": "amount", "type": "integer|string", "required": true}]});
        assert_eq!(build_args(&tok, &["chain=doge".into(), "amount=5DOGE".into()]).unwrap()["amount"], "5DOGE");
    }

    #[test]
    fn a_files_own_yes_does_not_count() {
        let call = |req: Value| -> Result<Value, String> {
            if req["cmd"] == "rpc.help" {
                return Ok(json!([send_row()]));
            }
            Ok(json!({"txid": "ab"}))
        };
        assert!(run_line(&call, "wallet.send pep @frog 1PEP --yes", Opts::default(), false).unwrap_err().contains("doesn't count"));
    }

    #[test]
    fn named_bare_and_chain_first() {
        let r = send_row();
        let a = build_args(&r, &["to=@frog".into(), "amount=1.5PEP".into(), "chain=pep".into()]).unwrap();
        assert_eq!(Value::Object(a), json!({"to": "@frog", "amount": 150000000, "chain": "pep"}));
        let a = build_args(&r, &["pep".into(), "@frog".into(), "1000".into()]).unwrap();
        assert_eq!(Value::Object(a), json!({"chain": "pep", "to": "@frog", "amount": 1000}));
        let a = build_args(&r, &["@frog".into(), "1000".into(), "coins=[\"t:0\"]".into()]).unwrap();
        assert_eq!(a["coins"], json!(["t:0"]));
        assert!(build_args(&r, &["@frog".into()]).unwrap_err().contains("needs amount"));
        assert!(build_args(&r, &["tox=@frog".into()]).unwrap_err().contains("no parameter tox"));
        // a bare value never fills send or client_ref: five places (to, amount, chain, from, coins), not six
        let six: Vec<String> = ["@a", "1", "c", "Pfrom", "[]", "true"].iter().map(|s| s.to_string()).collect();
        assert!(build_args(&r, &six).unwrap_err().contains("takes 5 bare values"));
        // a value with = that isn't a parameter name stays bare (base64)
        let a = build_args(&r, &["QUJD==".into(), "5".into()]).unwrap();
        assert_eq!(a["to"], "QUJD==");
    }

    #[test]
    fn values_by_type() {
        assert_eq!(value_of("yes", "boolean").unwrap(), json!(true));
        assert_eq!(value_of("off", "boolean").unwrap(), json!(false));
        assert!(value_of("maybe", "boolean").is_err());
        assert_eq!(value_of("read,post", "array").unwrap(), json!(["read", "post"]));
        assert_eq!(value_of("12", "string").unwrap(), json!("12"));
        assert_eq!(value_of("12", "integer|string").unwrap(), json!(12));
        assert_eq!(value_of("abc", "integer|string").unwrap(), json!("abc"));
        assert_eq!(value_of("{\"a\":1}", "object").unwrap(), json!({"a": 1}));
    }

    #[test]
    fn help_groups_by_area() {
        let all = vec![
            json!({"method": "wallet.send", "area": "Wallet & sends", "confirm": "quote", "summary": "Send coins. More.", "needs": "local", "schema": []}),
            json!({"method": "chains.remove", "area": "Chains & indexes", "confirm": "danger", "summary": "Remove a chain.", "needs": "admin", "schema": []}),
        ];
        let top = help_text(&all, None);
        assert!(top.contains("Wallet & sends") && top.contains("Chains & indexes"));
        let w = help_text(&all, Some("wallet"));
        assert!(w.contains("wallet.send $") && !w.contains("chains.remove"));
        assert!(help_text(&all, Some("chains")).contains("chains.remove !"));
        assert!(help_text(&all, Some("wallet.send")).contains("built and shown first"));
        assert!(help_text(&all, Some("nope")).contains("No command"));
    }

    #[test]
    fn a_send_is_quoted_then_sent_only_when_agreed() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let call = |req: Value| -> Result<Value, String> {
            seen.borrow_mut().push(req.clone());
            if req["cmd"] == "rpc.help" {
                return Ok(json!([send_row()]));
            }
            Ok(json!({"txid": "ab", "fee": 1}))
        };
        let words: Vec<String> = ["wallet.send", "pep", "@frog", "1PEP"].iter().map(|s| s.to_string()).collect();
        // a script without --yes: the quote, then no send
        assert!(run_words(&call, &words, Opts::default()).unwrap_err().contains("--yes"));
        assert_eq!(seen.borrow().len(), 2);
        assert_eq!(seen.borrow()[1]["send"], false);
        seen.borrow_mut().clear();
        run_words(&call, &words, Opts { yes: true, json: false }).unwrap();
        let s = seen.borrow();
        assert_eq!((s[1]["send"].clone(), s[2]["send"].clone()), (json!(false), json!(true)));
        assert!(s[2]["client_ref"].as_str().unwrap().starts_with("term-"));
        assert_eq!(s[2]["amount"], 100_000_000);
    }

    #[test]
    fn readable_tables() {
        let t = readable(&json!([{"key": "pep", "height": 5}, {"key": "doge", "height": 12}]));
        // (serde_json keeps an object's keys in order of name)
        assert!(t.starts_with("KEY   HEIGHT"), "names first: {t}");
        assert!(t.contains("doge  12"), "{t}");
        assert!(readable(&json!({"peers": []})).contains("(none)"));
        let o = readable(&json!({"txid": "ab", "fee": 10, "inner": {"a": 1}}));
        assert!(o.contains("txid") && o.contains("inner:\n  a  1"));
    }
}
