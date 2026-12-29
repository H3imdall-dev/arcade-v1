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
