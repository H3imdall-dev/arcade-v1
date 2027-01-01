//! The desktop app's window in a browser: arcaded serves the app's own files
//! (crates/arcade-desktop/dist, built in) at /ui/. The window's calls go to /rpc with the cookie,
//! the commands the app sends over the socket (common.js `webInvoke`), so app and browser are one.
//!
//! For a computer without a screen, or one reached from another computer through an SSH tunnel
//! (`ssh -L 8420:127.0.0.1:8420 you@host`, then the link from `arcade web`). Like /rpc, /ui/
//! answers only this computer (a loopback peer asking for this port by a loopback name, no proxy).

use crate::node::Node;
use serde_json::{json, Value};

include!(concat!(env!("OUT_DIR"), "/webui_files.rs"));

/// The window's own rules, as the desktop app sets them (tauri.conf.json), and never inside
/// another page's frame.
pub(crate) const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob: http://127.0.0.1:* http://localhost:*; media-src 'self' blob: mediastream: http://127.0.0.1:* http://localhost:*; \
    frame-src 'self' http://127.0.0.1:* http://localhost:*; connect-src 'self'; worker-src 'self' blob:; \
    frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// A file of the window by its path under /ui/ ("" is index.html).
pub(crate) fn file(rest: &str) -> Option<(&'static str, &'static [u8])> {
    let name = if rest.is_empty() { "index.html" } else { rest };
    FILES.iter().find(|(n, _)| *n == name).map(|(n, b)| (ctype(n), *b))
}

fn ctype(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "md" => "text/markdown; charset=utf-8",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// The key in the link: the cookie's secret (after "__cookie__:"), new at each start.
pub(crate) fn key(node: &Node) -> Option<String> {
    node.rpc_cookie.get().and_then(|c| c.strip_prefix("__cookie__:")).filter(|k| !k.is_empty()).map(String::from)
}

/// The link that opens the window in a browser on this computer (or through a tunnel to it),
/// with the tunnel command for another computer: this computer's user and LAN address.
pub(crate) fn link(node: &Node, port: u16) -> Result<Value, String> {
    let k = key(node).ok_or("the arcade's key isn't ready yet; try again in a moment")?;
    let user = std::env::var("USER").ok().filter(|u| !u.is_empty() && u.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)));
    let host = std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
    let ip = lan_ip();
    let at = format!("{}@{}", user.as_deref().unwrap_or("<you>"), ip.clone().or_else(|| host.clone()).unwrap_or_else(|| "<this computer>".into()));
    Ok(json!({
        "url": format!("http://127.0.0.1:{port}/ui/#k={k}"),
        "port": port,
        "tunnel": format!("ssh -N -L {port}:127.0.0.1:{port} {at}"),
        "user": user, "host": host, "ip": ip,
        "note": "Open the url in a browser on this computer, or on another one through the tunnel (the same port on both ends). The key changes each time the arcade starts.",
    }))
}

/// This computer's address on its local network (the one its default route leaves by), if any.
/// A UDP "connect" only picks the route; nothing is sent.
fn lan_ip() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_built_in() {
        let (ct, b) = file("").expect("index.html");
        assert!(ct.starts_with("text/html") && !b.is_empty());
        assert!(file("common.js").is_some_and(|(ct, _)| ct.starts_with("text/javascript")));
        assert!(file("appwindow.html").is_some());
        assert!(file("coins/doge.png").is_some_and(|(ct, _)| ct == "image/png"));
        for bad in ["../Cargo.toml", "nope.js", "/index.html", "coins/../index.html"] {
            assert!(file(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_browser_shim_is_in_the_window() {
        let (_, b) = file("common.js").unwrap();
        let s = String::from_utf8_lossy(b);
        assert!(s.contains("window.__TAURI__ ?") && s.contains("\"/rpc\""), "common.js falls back to /rpc outside the app");
    }

    /// Messages' "Send a tip" (2026-12-12) is in the window the app and /ui/ both show: the box under the
    /// conversation's head, a quote first (the Wallet's own wallet.send with send: false, its fee shown), and
    /// the tip sent only from "Send tip", with one client_ref so a retry never pays twice. No new kind of message:
    /// the note to them is left in the message box for an ordinary Send.
    #[test]
    fn messages_tip_quotes_then_sends_through_the_wallet() {
        let html = String::from_utf8_lossy(file("index.html").unwrap().1).into_owned();
        let js = String::from_utf8_lossy(file("messages.js").unwrap().1).into_owned();
        let head = html.find("id=\"mx-head\"").expect("conversation head");
        let tip = html.find("id=\"mx-tip\"").expect("tip box in the window");
        assert!(head < tip && tip < html.find("id=\"mx-thread\"").unwrap(), "the tip box sits under the conversation's head");
        assert!(js.contains("\"Send a tip\"") && js.contains("openTip(peer, w)"), "a Send a tip button in the conversation");
        let quote = js.find("api(\"wallet.send\", { ...args, send: false })").expect("quoted first, nothing signed");
        let send = js.find("api(\"wallet.send\", { ...q.args, send: true })").expect("sent from Send tip");
        assert!(quote < send);
        assert!(js.contains("client_ref: `ui-tip-"), "one client_ref per tip");
        assert!(!js.contains("\"msg.tip\""), "no new message kind");
        for cmd in ["wallet.send", "chains.list"] {
            assert!(crate::commands::find(cmd).is_some(), "{cmd} is on /rpc too");
        }
    }

    /// Every command the window names is one /rpc takes (crate::commands), or the browser would
    /// lack what the app has. A name like "a.b" in the window's scripts that arcaded answers on
    /// its socket must be listed.
    #[test]
    fn every_command_the_window_sends_is_on_rpc() {
        let api = include_str!("api.rs");
        let mut missing = Vec::new();
        for (name, bytes) in FILES.iter().filter(|(n, _)| n.ends_with(".js")) {
            let js = String::from_utf8_lossy(bytes);
            for q in ['"', '\'', '`'] {
                for piece in js.split(q).skip(1).step_by(2) {
                    let looks = piece.contains('.') && piece.split('.').all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
                    if looks && api.contains(&format!("\"{piece}\"")) && crate::commands::find(piece).is_none() {
                        missing.push(format!("{piece} ({name})"));
                    }
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "add to commands.rs: {missing:?}");
    }

    /// The Terminal (2026-12-19) is in the window the app and /ui/ both show, opened from the View menu (a theme's
    /// menu bar), Options and Ctrl+`, never from the tab bar; it reads every command from rpc.help, quotes a send
    /// first (send: false) and signs only after yes, with one client_ref, and asks before sign, danger and secret.
    #[test]
    fn terminal_runs_every_command_and_asks_before_spending() {
        let html = String::from_utf8_lossy(file("index.html").unwrap().1).into_owned();
        let js = String::from_utf8_lossy(file("terminal.js").expect("terminal.js is served").1).into_owned();
        let theme = String::from_utf8_lossy(file("theme.js").unwrap().1).into_owned();
        assert!(html.contains("<script src=\"terminal.js\"></script>") && html.contains("<section id=\"terminal\" class=\"tab\">"));
        assert!(html.contains("<button data-tab=\"terminal\" hidden>"), "a screen, but not on the tab bar");
        assert!(html.contains("id=\"o-terminal\""), "Options opens it in the default look (no menu bar there)");
        assert!(theme.contains("VIEW_ONLY = new Set([\"terminal\"])") && theme.contains("[\"Terminal\", () =>"), "in the View menu, not Go or the toolbar");
        assert!(js.contains("api(\"rpc.help\")"), "the commands come from the one table");
        let quote = js.find("api(c.method, { ...args, send: false })").expect("a send is built and shown first");
        let asked = js.find("ask(`Sign and send this").expect("then asked");
        let sent = js.find("const a = { ...args, send: true }").expect("then sent");
        assert!(quote < asked && asked < sent);
        assert!(js.contains("a.client_ref = clientRef()"), "one client_ref per send: a retry never signs twice");
        assert!(js.contains("c.confirm === \"sign\" || c.confirm === \"danger\" || c.confirm === \"secret\""));
        assert!(js.contains("(c.confirm === \"secret\" || (c.schema || []).some((p) => p.secret))) || SECRET_WORDS.test(line)) return false;"), "secrets never kept in the history");
        // Recovery words and private keys neither, whatever they were typed after (tests/terminal_history.js).
        assert!(js.contains("return !secretLine(line,") && js.contains("if (!mayKeep(line)) return;"));
        assert!(!js.contains("function secretLine"), "the Terminal has none of its own, which would hide secretline.js's");
        let (words, term) = (html.find("<script src=\"secretline.js\">").expect("secretline.js is loaded"), html.find("<script src=\"terminal.js\">").unwrap());
        assert!(words < term && file("secretline.js").is_some(), "before the Terminal");
        assert!(js.contains("for (const p of schema) if (p.coin &&"), "coin amounts only where the schema says the chain's coin");
        assert!(js.contains("// Every click asks"), "view click always asks");
        // what the window's Terminal asks is what the table says
        for (n, c) in [("wallet.send", "quote"), ("a.tip", "sign"), ("chains.remove", "danger"), ("wallet.phrase", "secret")] {
            assert_eq!(crate::commands::confirm_of(crate::commands::find(n).unwrap()), c, "{n}");
        }
    }

    /// Kiko is in the window the app and /ui/ both show. She is an experiment: her button is there for everybody, and she
    /// does nothing until the person has read the notice and said yes. She asks a model through this computer's Models helper (chat_at, credit at the seller, a daily cap), with her skills pack, and has
    /// no way to sign or send: no wallet, inscribe or swap command is in her script.
    #[test]
    fn kiko_asks_nothing_before_a_yes_and_never_signs() {
        let html = String::from_utf8_lossy(file("index.html").unwrap().1).into_owned();
        let js = String::from_utf8_lossy(file("kiko.js").expect("kiko.js is served").1).into_owned();
        let (ct, pack) = file("kiko-skills.md").expect("her skills pack is served");
        assert!(ct.starts_with("text/markdown"));
        let pack = String::from_utf8_lossy(pack);
        assert!(pack.contains("## About Kiko") && pack.contains("## Models on the mesh"), "the pack's parts");
        assert!(html.contains("<script src=\"kiko.js\"></script>") && html.contains("id=\"o-kiko-on\""), "loaded, switched in Options");
        // Her website maker: the phone browser's own three files, loaded before her.
        for f in ["kiko-site.js", "kiko-live.js", "kiko-check.js", "kiko-memory.js", "kiko-base.css", "kiko-page.css"] {
            assert!(file(f).is_some(), "{f} is served");
        }
        // Talking to her and her window: off until switched on, and what was heard is never sent by itself.
        for f in ["kiko-voice.js", "kiko-window.js"] {
            assert!(file(f).is_some() && html.find(&format!("src=\"{f}\"")).expect("loaded") < html.find("src=\"kiko.js\"").unwrap(), "{f}");
        }
        let voice = String::from_utf8_lossy(file("kiko-voice.js").unwrap().1).into_owned();
        assert!(voice.contains("({ on: false, by: \"\"") || voice.contains("{ on: false, by: \"\""), "no microphone unless switched on");
        assert!(!voice.contains("ask(") && voice.matches("api(\"").count() == voice.matches("api(\"kiko.").count(), "words go into her box and nowhere else");
        assert!(html.find("src=\"kiko-site.js\"").expect("loaded") < html.find("src=\"kiko.js\"").unwrap());
        // What she fills in stops at the page: the person reviews, presses and approves there.
        for (f, from, to) in [("app.js", "async function fillSend(", "\n}\n"), ("inscribe.js", "  async function fill(", "\n  }\n")] {
            let t = String::from_utf8_lossy(file(f).unwrap().1).into_owned();
            let t = &t[t.find(from).expect(from)..];
            let t = &t[..t.find(to).unwrap()];
            for no in ["\"wallet.send", "\"ord.inscribe\"", "\"tag.claim", "sendJob(", "w-review", "w-sendnow", "send: true"] {
                assert!(!t.contains(no), "{f}: {no}");
            }
        }
        // Nobody has said yes until they press the notice's button, and both ways to a model stop without it.
        assert!(js.contains("({ on: true, ok: 0,") && js.contains("const agreed = () => conf().ok >= NOTICE;"), "no yes by default");
        assert_eq!(js.matches("ok: NOTICE").count(), 1, "one button gives it");
        for (from, first) in [("async function ask(tapped) {", "if (!agreed()) {"), ("async function think(messages, c) {", "if (!agreed()) throw")] {
            let t = &js[js.find(from).expect(from) + from.len()..];
            assert!(t.trim_start().starts_with(first), "{from} asks for the yes first");
        }
        for says in ["Kiko is an experiment", "She gets things wrong.", "Check every payment yourself.", "Others can read your questions.", "Never write your 12 words"] {
            assert!(js.contains(says), "the notice: {says}");
        }
        assert!(js.contains("class: \"kiko-exp\"") && html.contains("class=\"kiko-exp\">Experimental"), "said on her window and in Options");
        assert!(js.contains("what: \"chat_at\"") && js.contains("to: \"self\", service: \"models\""), "through this computer's Models helper");
        assert!(js.contains("spentToday() >= c.cap"), "a daily cap");
        assert!(js.contains("if (recent(q))") && js.contains("abandon ability able"), "wallet words are never sent, checked against their list");
        assert!(js.contains("if (c.term && !c.model.includes(\"@\")) return say(\"kiko\", CHOOSE"), "no stranger's model is picked while the terminal is hers");
        for no in ["wallet.", "ord.inscribe", "inscribe.", "swap.", "trade.", "tag.claim", "a.tip"] {
            assert!(!js.contains(&format!("\"{no}")), "Kiko can't sign or send ({no})");
        }
        // With "Use the terminal" (off unless turned on) she types lines into the Terminal, whose asks only the person's
        // typed yes answers: she never calls the arcade with a command of her own choosing, and the Terminal asks before
        // all but plain reads and refuses her secret commands, --yes, and reading or filling fields.
        let term = String::from_utf8_lossy(file("terminal.js").unwrap().1).into_owned();
        assert!(js.contains("term: false") && js.contains("await T.line(line)"), "the terminal is hers only when turned on, a line at a time");
        assert!(!js.contains("answer(") && !js.contains("api(line") && !js.contains("api(m"), "she can't answer the Terminal's asks or call commands herself");
        // Her memory: only the kiko.memory commands keep or read it, a note is kept from a button alone, none goes along
        // while the terminal is hers, and what is filled in is read before any note is looked at.
        let mem = String::from_utf8_lossy(file("kiko-memory.js").unwrap().1).into_owned();
        assert!(html.find("src=\"kiko-memory.js\"").expect("loaded") < html.find("src=\"kiko.js\"").unwrap() && html.contains("id=\"o-kiko-mem\""));
        assert!(mem.matches("api(\"").count() == mem.matches("api(\"kiko.memory").count(), "her memory calls nothing else");
        assert!(js.contains("if (!memoryOn() || c.term) return { text: \"\", n: 0 };"), "no note goes along with the terminal");
        assert!(js.find("const pays = readPays(q, got);").unwrap() < js.find("await background(q, c)").unwrap() && js.matches("background(q, c)").count() == 2, "a payment is read without the notes");
        assert!(js.matches("keptAs(\"note\"").count() == 1, "one place keeps a note: the button");
        // Her live checks read this arcade by a closed list of commands, each of which asks nothing and changes nothing.
        let live = String::from_utf8_lossy(file("kiko-live.js").unwrap().1).into_owned();
        assert!(js.contains("window.kikoLive.READS.has(name) ? api(name, args)") && js.matches("api(name").count() == 1 && !live.contains("api("), "live checks go through the list alone");
        let list = live.split("const READS = new Set([").nth(1).unwrap().split(']').next().unwrap();
        let list: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        assert!(list.len() > 5, "{list:?}");
        for n in &list {
            let c = crate::commands::find(n).unwrap_or_else(|| panic!("{n} is no command"));
            assert!(matches!(c.perm, crate::commands::Perm::Public | crate::commands::Perm::Read) && crate::commands::confirm_of(c).is_empty(), "{n} is no plain read");
            assert!(crate::commands::params_of(c).iter().all(|p| p["secret"].is_null()), "{n} takes a secret");
            // (wallet.keys tells addresses and balances; no other command of the wallet, the messages or the account.)
            assert!(*n == "wallet.keys" || !["msg", "group", "contacts", "vault", "account", "wallet", "folder"].contains(&n.split('.').next().unwrap()), "{n} isn't hers to read");
        }
        let kl = &term[term.find("async function kikoLine").expect("the Terminal's Kiko line")..];
        let kl = &kl[..kl.find("\n  }\n").unwrap()];
        assert!(kl.contains("const may = words.length ? kikoRule(words)") && kl.contains("await run(line, { words, json, asked: may.ask })"), "decided on the words that run");
        assert!(kl.contains("may.swap ? offerIs(words) : `Kiko wants to run: ${lineShown(words)}") && kl.contains("if (!(await ask(what)))") && !kl.contains("answer("), "asked whole, and she can't answer");
        assert!(kl.contains("window.arcadeKiko.secretIn(text)"), "what it printed is checked before a model gets it");
        let rule = &term[term.find("function kikoRule").expect("what becomes of her line")..];
        let rule = &rule[..rule.find("\n  }\n").unwrap()];
        assert!(rule.contains("(?:key|payout|payout_dd|maker_fee)=") && rule.contains("apps\\.(?:install|launch|open)"), "an offer takes no key, and an app is never one by a transaction id alone");
        assert!(rule.contains("c.confirm === \"secret\"") && rule.contains("SECRET_WORDS.test(told.join(\" \"))") && rule.contains("--yes"), "no secrets, no --yes");
        assert!(rule.contains("const told = w.filter((x) => !(/^key=[a-z0-9]{2,12}$/.test(x) && Object.hasOwn(TICKERS, x.slice(4))));"), "only key=<a chain's own short name> passes as no secret");
        assert!(rule.contains("sub === \"fields\" || sub === \"fill\"") && rule.contains("wordsShown()"), "no fields, no screen with the words on it");
        // Only plain reads run unasked: each is a command, asks nothing of anyone and holds no secret, and none tells of
        // the person's messages, people, groups, folders or addresses.
        let reads = term.split("const KIKO_READS = new Set([").nth(1).unwrap().split(']').next().unwrap();
        let reads: Vec<&str> = reads.split('"').skip(1).step_by(2).collect();
        assert!(reads.len() > 20 && ["status", "chains.list", "tx.status", "market.holdings"].iter().all(|n| reads.contains(n)), "{reads:?}");
        for n in &reads {
            let c = crate::commands::find(n).unwrap_or_else(|| panic!("{n} is no command"));
            assert!(matches!(c.perm, crate::commands::Perm::Public | crate::commands::Perm::Read) && crate::commands::confirm_of(c).is_empty(), "{n} is no plain read");
            assert!(crate::commands::params_of(c).iter().all(|p| p["secret"].is_null()), "{n} takes a secret");
            assert!(!["msg", "group", "contacts", "mute", "folder", "vault", "account", "wallet", "events", "apps", "id"].contains(&n.split('.').next().unwrap()), "{n} is asked");
        }
        for n in ["arc.parent", "light.models", "apps.install", "apps.perms", "apps.folder_set", "folder.read", "msg.thread", "group.say", "contacts.list", "wallet.keys", "borrow.set", "chains.pause"] {
            assert!(crate::commands::find(n).is_some() && !reads.contains(&n), "{n} is asked");
        }
        assert!(pack.contains("## Using the terminal") && html.contains("id=\"o-kiko-term\""), "her terminal part and switch");
    }

    /// No other page (a site, an inscription, an app: every frame) is in the window while it has a box for something
    /// private: common.js puts them away for password boxes and whatever is marked data-private. So each box whose own
    /// words ask for recovery words, a private key or a password must be one of the two.
    #[test]
    fn every_private_box_puts_other_pages_away() {
        let text = |n: &str| String::from_utf8_lossy(file(n).unwrap().1).into_owned();
        let common = text("common.js");
        assert!(common.contains("const PRIVATE_SEL = 'input[type=\"password\"], [data-private]';"));
        assert!(common.contains("if (isPrivate(e.target)) putFramesAway();") && common.contains("for (const f of document.querySelectorAll(\"iframe\"))"));
        let asks = ["words", "private key", "password", "passphrase", "recovery", "mnemonic", "(wif)", "seed phrase"];
        let marked = |b: &str| b.contains("data-private") || b.contains("type=\"password\"") || b.contains("type: \"password\"");
        let (mut seen, mut bad) = (0, Vec::new());
        for (name, bytes) in FILES.iter().filter(|(n, _)| (n.ends_with(".js") || n.ends_with(".html")) && !n.starts_with("locales/")) {
            let src = String::from_utf8_lossy(bytes);
            for (open, close) in [("<input", ">"), ("<textarea", ">"), ("(\"input\", {", "})"), ("(\"textarea\", {", "})")] {
                for b in src.split(open).skip(1).map(|r| r.split(close).next().unwrap_or("")) {
                    if asks.iter().any(|a| b.to_lowercase().contains(a)) {
                        seen += 1;
                        if !marked(b) {
                            bad.push(format!("{name}: {}", b.chars().take(120).collect::<String>()));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "mark these data-private: {bad:?}");
        assert!(seen >= 6, "the boxes this looks for are found ({seen})");
        // What shows the words, and the Terminal's line (any command may take them), too.
        let html = text("index.html");
        for id in ["id=\"w-phrase\"", "id=\"o-backup\"", "id=\"t-in\""] {
            assert!(html.contains(&format!("{id} data-private")), "{id}");
        }
    }

    /// The key question is the browser's own box: the open page is left alone.
    #[test]
    fn the_key_question_leaves_the_open_page_alone() {
        let common = String::from_utf8_lossy(file("common.js").unwrap().1).into_owned();
        let ask = common.split("function webKey(ask) {").nth(1).unwrap().split("\n}").next().unwrap();
        assert!(ask.contains("prompt(") && !ask.contains("putFramesAway"));
    }

    /// A page that only takes the focus as it loads keeps its site's name; one used while it loads, with a new entry in
    /// the window's history (a link followed), or where that can't be told, doesn't.
    #[test]
    fn a_page_that_takes_the_focus_keeps_its_name() {
        let browse = String::from_utf8_lossy(file("browse.js").unwrap().1).into_owned();
        let flat = browse.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("if (used && (history.length !== before || before >= FULL)) unnamed();"));
        assert!(flat.contains("if (loading === f) { usedYet(); loading = null; }"), "asked once more as the load ends");
        assert!(flat.contains("window.addEventListener(\"popstate\", () => { before = FULL; clean = -1; usedYet(); });"));
        assert!(flat.contains("if (history.length !== clean) {"), "cleared at the first page, then only after new entries");
        assert_eq!(browse.matches("firstLoad(f);").count(), 2, "a new page, and one that comes back");
    }
}
