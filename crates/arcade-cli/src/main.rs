//! `arcade`: command line for a running arcaded (whiteboard step 12).

use arcade_local::UnixStream;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};

const HELP: &str = "arcade — Arcade V1.0

  arcade help [area|cmd|prefix]  every command the arcade answers, by area (help all: the whole list)
  arcade <cmd> [args] [--json]   run any command by its name: arcade wallet.send to=@frog amount=1.5PEP chain=pep
  arcade call <cmd> [args]       the same; sends are shown first and signed only after yes (--yes in scripts)
  arcade run <file>              one command a line (# comments), stops at the first error
  arcade terminal                a prompt: type commands one after another (exit to leave)
  arcade setup                   first-run setup (mesh, chain, wallet, handle)
  arcade status                  sync, tag index, mesh links
  arcade web                     the link that opens the app's window in a browser (here, or through an SSH tunnel)
  arcade peers                   mesh links
  arcade peers dials             the last mesh dials, and whether this network refuses bare IPs
  arcade stop                    stop arcaded cleanly (writes its caches first)
  arcade wallet create [--paths shared|standard]    new wallet; shows the 12-word recovery phrase ONCE (standard paths unless said)
  arcade wallet restore [--paths shared|standard]   restore from a recovery phrase (typed at a prompt, not shown)
                     --paths: where the words' addresses are. The arcade finds out from the chains when it can; when it
                     can't, it asks (it never picks one by itself):
                       shared    words made in an arcade before this release
                       standard  words from Trust/Coinomi/Exodus, or made new here
  arcade wallet phrase           show the recovery phrase
  arcade wallet keys             tag keys, addresses, balances
  arcade tag check <tag>         is @tag free?
  arcade tag claim <tag>         claim @tag (asks the mesh for test coins if needed)
  arcade tag list                your claims and their status
  arcade faucet                  ask the mesh for test coins
  arcade faucet arc <address>    top a website user's ARCADE address up to 0.05 (once a day)
  arcade faucet arc status       ARCADE top-ups and node-faucet gifts: asks and what this arcade paid
  arcade events                  recent activity
  arcade mempool                 unconfirmed transactions and pending tag claims
  arcade chain list                         chains you can install, and their state (queued ones with their place)
  arcade chain add <key> [--mode full|chain|light] [--with <index>,<index>,...] [--drive <mount>] [--init|--no-init] [--core <datadir>] [--init --chunks <dir>: test only]
                     init (headers first, blocks stored, then built in bulk) is the default where the chain allows it,
                     except plain on a slow spinning disk for a large chain whose coin set won't fit in memory (chain probe);
                     --core: you already run this chain's Core here: its folder is read in place instead (stop that Core first)
                     every index is opt-in (--mode chain: addresses only; light: none):
                       addresses, ledger, profiles     any chain
                       ord                             chains with inscriptions: pep, peptest, doge, dogetest, dgb, dgbtest, ltc, ltctest, btc, btctest, shic, flop, wjk, bel, lky, jkc
                       names, maps, collections        need ord (added with them)
                       tokens                          need ord; pep, peptest, doge, dgb, ltc, ltctest, shic, wjk
                       dogefeed                        doge, dgb, dgbtest, pep, peptest, flop, wjk, shic (DogeFeed, DigiFeed, PepeFeed, FlopFeed, WojakFeed, ShibaFeed)
                       messages                        Pepecoin testnet only (always on there)
                       dunes (Dogecoin), runes (Bitcoin)  coming
                     while another chain is still being installed, the add waits in the queue (checked first)
  arcade chain queue                        chains waiting to be installed, next first
  arcade chain unqueue <key>                take a chain out of the install queue
  arcade chain drives                       drives a chain's file can go on (free space, whether the arcade can write there)
  arcade chain probe [mount|home] [--fresh] a quick look at a drive (spins? random reads/s, MB/s): what picks init or plain for a new install
  arcade chain move <key> <mount|home>      move an installed chain's file to another drive (in the background)
  arcade chain status <key>                 staged progress (headers, blocks, coins, indexes)
  arcade chain offers                       which arcades on the mesh offer which chains
  arcade chain sizes                        measure this arcade's chains now; sizes other arcades report
  arcade chain copy status [key]             Core-data copies (cb) offered, fetches in progress, trusted/verified coin sets
  arcade chain copy start <key> [coins|all]  bootstrap from the best copy (coins: coin set only, the default)
  arcade chain copy start <key> --from-dir <path>   bootstrap once from a Core datadir on this computer (stop that Core first)
  arcade chain copy cancel|verify <key>      stop a fetch (sync it myself) | re-check a copied coin set now
  arcade chain refill <key> [from to [sources]]  fetch back lost block bodies (2+ independent sources must agree)
  arcade chain refill status [key] | cancel <key>   a refill's progress | stop it
  arcade chain index copy status [key]       index copies old arcades offer, fetches, votes, copied indexes
  arcade chain index copy start <key> ledger|ord [--from NODE]   take a copy now (2+ other arcades must agree)
  arcade chain index copy cancel <key> ledger|ord                stop fetching it
  arcade chain pause|resume|remove <key>
  arcade chain index add|remove <key> <index>
  arcade chain index init <key> ord                              build it in bulk from the stored blocks now (docs/INDEXINIT.md)
  arcade ledger [height]         ledger fingerprints vs. other arcades; a block's digest rows
  arcade profile <@tag|address>  a handle's address, balance, published profile and linked wallets
  arcade profile publish-addresses [--send]  list your own coin addresses on your @tag's profile
                                 (shows the fee; --send publishes it)
  arcade ord [id|number] [--chain k]       an inscription (or the ord index's state)
  arcade ord chunks [from] [n] [--chain k] dx chunk hashes, as other arcades compare
  arcade name <name> [--chain k]           who holds a name (spec, json, doge2023 readings)
  arcade map [<n>.<namespace>] [--chain k] a block map claim (or claims per namespace)
  arcade token [tick] [--chain k]          a PRC-20/DRC-20 token
  arcade tokens <address> [--chain k]      token balances of an address
  arcade cpu                     how much of this computer the arcade takes (level, cap, use now)
  arcade cpu <low|balanced|unthrottled>  set it: balanced caps the arcade at half the CPU (the default);
                                 unthrottled is recommended only for machines dedicated to running an arcade
  arcade upload                  the upload cap and what the arcade sends now (Mbit/s)
  arcade upload <mbit>           set the cap (8 by default; about half your connection's upload; 0 = no cap)
  arcade traffic                 who takes the bandwidth: per linked arcade and frame kind, the last minute
  arcade mine start [threads]    mine Pepecoin testnet on this PC (pays your wallet)
  arcade mine stop | status

  --home DIR   arcade data folder (default: $ARCADE_HOME, else %LOCALAPPDATA%\\arcade on Windows, ~/.local/share/arcade on Linux)";

fn home(args: &[String]) -> std::path::PathBuf {
    if let Some(i) = args.iter().position(|a| a == "--home") {
        return args[i + 1].clone().into();
    }
    arcade_local::default_home()
}

fn call(sock: &std::path::Path, req: Value) -> Result<Value, String> {
    let mut s = UnixStream::connect(sock).map_err(|e| format!("arcaded is not running ({}: {e})", sock.display()))?;
    writeln!(s, "{req}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&line).map_err(|_| "bad reply".to_string())?;
    if v["ok"] == true {
        Ok(v["result"].clone())
    } else {
        Err(v["error"].as_str().unwrap_or("unknown error").to_string())
    }
}

/// The two address path schemes, one line each: shown whenever restored words' scheme has to be said.
const PATHS_CHOICES: &str = "shared    words made in an arcade before this release\nstandard  words from Trust/Coinomi/Exodus, or made new here";

/// A `--paths` value or a typed answer: "shared" or "standard", nothing else (no default, no guess).
fn paths_word(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "shared" => Some("shared"),
        "standard" => Some("standard"),
        _ => None,
    }
}

/// Whether an answer is the arcade's "I can't tell which path scheme these words use: say which" (code paths_unknown).
fn paths_unknown(error: &str) -> bool {
    error.starts_with("paths_unknown")
}

/// Restore a wallet from its words (`wallet.create` with a phrase). With `paths` it is sent as said. Without, the arcade
/// finds the scheme from the chains; when it can't tell (paths_unknown) the owner is asked (`ask`, given the arcade's
/// reason) and it is sent again with the answer. Never sent with a scheme nobody chose: with no answer (no terminal
/// to ask at) it fails, saying how to say it.
fn restore_wallet(mut send: impl FnMut(Value) -> Result<Value, String>, phrase: &str, paths: Option<&str>, ask: impl FnOnce(&str) -> Option<&'static str>) -> Result<Value, String> {
    let mut req = json!({"cmd": "wallet.create", "phrase": phrase});
    if let Some(p) = paths {
        req["paths"] = json!(p);
        return send(req);
    }
    match send(req.clone()) {
        Err(e) if paths_unknown(&e) => {
            let why = e.trim_start_matches("paths_unknown:").trim();
            let Some(p) = ask(why) else {
                return Err(format!("{why}\nNothing was restored. Run it again and say which with --paths:\n{PATHS_CHOICES}"));
            };
            req["paths"] = json!(p);
            send(req)
        }
        r => r,
    }
}

/// Ask at the terminal which path scheme restored words use, until "shared" or "standard" is typed. None when there
/// is nobody to ask (input ended).
fn ask_paths(why: &str, indent: &str) -> Option<&'static str> {
    println!("{indent}{why}");
    println!("{indent}Which are these words? (the same words give other addresses on most coins under the other one)");
    for line in PATHS_CHOICES.lines() {
        println!("{indent}  {line}");
    }
    loop {
        print!("{indent}Type shared or standard: ");
        std::io::stdout().flush().ok();
        let mut s = String::new();
        match std::io::stdin().read_line(&mut s) {
            Ok(n) if n > 0 => {}
            _ => return None,
        }
        if let Some(p) = paths_word(&s) {
            return Some(p);
        }
    }
}

fn ask(prompt: &str) -> String {
    print!("{prompt}");
    std::io::stdout().flush().ok();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).ok();
    s.trim().to_string()
}

fn step(n: u32, title: &str) {
    println!("\n[{n}/12] {title}");
}

/// A list of names, comma separated.
fn names(v: &Value) -> String {
    v.as_array().map(|x| x.iter().filter_map(|i| i.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

/// `chain list`: a row's state, mode and indexes; a queued chain shows its place and what it asked for.
fn list_row(c: &Value) -> (String, String, String) {
    if c["installed"] == true {
        let st = if c["home"] == true { "home".to_string() } else { format!("{:.0}% {}", c["overall"].as_f64().unwrap_or(0.0), c["state"].as_str().unwrap_or("")) };
        return (st, c["mode"].as_str().unwrap_or("").into(), names(&c["indexes"]));
    }
    if let Some(n) = c["queued"].as_u64() {
        return (format!("queued #{n}"), c["queued_mode"].as_str().unwrap_or("").into(), names(&c["queued_with"]));
    }
    ("available".into(), String::new(), String::new())
}

/// The best height known: the arcade's own figure (headers, mesh, lenders), else what linked arcades report.
fn best_known(s: &Value) -> u64 {
    let mesh = s["mesh"]["tips"].as_array().map(|t| t.iter().filter_map(|t| t["height"].as_u64()).max().unwrap_or(0)).unwrap_or(0);
    s["best_known"].as_u64().unwrap_or(0).max(mesh)
}

/// Setup step 4 is done when the arcade is synced with a coin peer and within 10 blocks of the best height
/// known ("synced" alone also shows while a peer that is itself behind is followed).
fn sync_done(s: &Value) -> bool {
    let tip = s["tip"]["height"].as_u64().unwrap_or(0);
    s["sync"].as_str().unwrap_or("").starts_with("synced") && tip > 0 && tip + 10 >= best_known(s)
}

fn sync_line(s: &Value) -> String {
    let tip = s["tip"]["height"].as_u64().unwrap_or(0);
    match best_known(s) {
        0 => s["sync"].as_str().unwrap_or("").to_string(),
        best => format!("block {tip} of {best} ({:.1}%)", tip.min(best) as f64 * 100.0 / best as f64),
    }
}

fn index_line(s: &Value) -> String {
    match (s["tags"]["indexed_to"].as_u64(), s["tip"]["height"].as_u64()) {
        (None, _) => "not started yet (it starts as blocks come in)".into(),
        (Some(i), Some(t)) if t > 0 => format!("indexed to {i} of {t} ({:.1}%), {} tags", i.min(t) as f64 * 100.0 / t as f64, s["tags"]["count"]),
        (Some(i), _) => format!("indexed to {i}, {} tags", s["tags"]["count"]),
    }
}

/// Whether the arcade runs as the .deb's system service (data in /var/lib/arcade) or as this user's.
#[cfg(not(windows))]
fn system_service(sock: &std::path::Path) -> bool {
    sock.starts_with("/var/lib/arcade")
}

/// How to start the service again: the system one, the user one, or (installed without a systemd user
/// session) the installer's start script.
fn start_hint(sock: &std::path::Path) -> String {
    #[cfg(windows)]
    {
        let _ = sock;
        "start it from the Arcade V1.0 login task, or run arcaded".into()
    }
    #[cfg(not(windows))]
    {
        let script = sock.with_file_name("start-arcaded.sh");
        if system_service(sock) {
            "sudo systemctl enable --now arcaded".into()
        } else if script.exists() {
            format!("sh {}", script.display())
        } else {
            "systemctl --user enable --now arcaded".into()
        }
    }
}

/// Wait until `done(status)` holds, redrawing one progress line.
fn wait_status(sock: &std::path::Path, what: &str, done: impl Fn(&Value) -> bool, line: impl Fn(&Value) -> String) -> Value {
    loop {
        if let Ok(st) = call(sock, json!({"cmd": "status"})) {
            if done(&st) {
                println!("\r      {:<70}", line(&st));
                return st;
            }
            print!("\r      {:<70}", line(&st));
            std::io::stdout().flush().ok();
        } else {
            print!("\r      waiting for the arcade service ({what})…{:<20}", "");
            std::io::stdout().flush().ok();
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

/// First-run setup: the whiteboard steps, in order, on the command line.
fn setup(sock: &std::path::Path) {
    println!("Arcade V1.0 setup — Pepecoin testnet");
    println!("Arcade V1.0 is in beta: testing is happening now, and things can change or break (test coins have no value).");
    println!("Thank you for trying it out! Questions, problems or ideas: team@arcade-nodes.com\n");

    step(1, "Install arcade");
    match call(sock, json!({"cmd": "status"})) {
        Ok(_) => println!("      the arcade service is running"),
        Err(e) => {
            #[cfg(windows)]
            println!("      {e}\n      start it from the Arcade V1.0 login task, or run arcaded, then run  arcade setup  again");
            #[cfg(not(windows))]
            println!("      {e}\n      start it with:  {}   then run  arcade setup  again", start_hint(sock));
            std::process::exit(2);
        }
    }

    step(2, "Connect to the mesh");
    wait_status(sock, "mesh", |s| s["mesh"]["links"].as_u64().unwrap_or(0) > 0, |s| format!("{} arcade(s) linked", s["mesh"]["links"]));

    step(3, "Pepecoin testnet");
    let st = call(sock, json!({"cmd": "status"})).unwrap_or_default();
    println!("      chain: {}", st["chain"].as_str().unwrap_or("?"));

    step(4, "Get the Pepecoin testnet blockchain (mesh first, Pepecoin P2P as fallback)");
    println!("      a full sync takes hours; it's safe to close setup (Ctrl-C) and run  arcade setup  again later: the arcade keeps going");
    wait_status(sock, "sync", sync_done, sync_line);

    step(5, "Build the tag index");
    let st = wait_status(
        sock,
        "index",
        |s| s["tip"]["height"].as_u64().map(|t| s["tags"]["indexed_to"].as_u64().unwrap_or(0) >= t).unwrap_or(false),
        index_line,
    );
    let ours = st["tags"]["names_digest"].as_str().unwrap_or("");
    let tips = st["mesh"]["tips"].as_array().cloned().unwrap_or_default();
    let told: Vec<_> = tips.iter().filter(|t| t["names_digest"].is_string()).collect();
    let same = told.iter().filter(|t| t["names_digest"] == ours).count();
    println!("      matches {same} of {} arcades that reported", told.len());

    step(6, "Your wallet");
    if st["wallet"] == true {
        println!("      a wallet already exists on this arcade");
    } else {
        loop {
            match ask("      (n)ew wallet or (r)estore from 12 words? ").as_str() {
                "n" | "N" => {
                    let r = call(sock, json!({"cmd": "wallet.create"})).unwrap_or_else(|e| { eprintln!("      {e}"); std::process::exit(1) });
                    println!("\n      Your recovery phrase — write it down now, it is shown only once:\n\n        {}\n", r["phrase"].as_str().unwrap_or(""));
                    while ask("      Type  yes  when you have written it down: ") != "yes" {}
                    print!("\x1b[2J\x1b[H"); // clear the screen so the phrase does not stay visible
                    println!("Arcade V1.0 setup — continuing");
                    break;
                }
                "r" | "R" => {
                    let words = read_hidden("      your 12 words (not shown): ").unwrap_or_else(|_| ask("      your 12 words: "));
                    // The arcade finds the words' path scheme from the chains; when it can't, the owner says: asked
                    // here, never picked for them.
                    match restore_wallet(|req| call(sock, req), &words, None, |why| ask_paths(why, "      ")) {
                        Ok(r) => { println!("      wallet restored ({} paths)", r["paths"].as_str().unwrap_or("?")); break; }
                        Err(e) => println!("      {e}"),
                    }
                }
                _ => {}
            }
        }
    }

    step(7, "Ask for a handle");
    let keys = call(sock, json!({"cmd": "wallet.keys"})).unwrap_or_default();
    if let Some(t) = keys.as_array().and_then(|k| k.iter().find_map(|k| k["tag"].as_str().map(String::from))) {
        println!("      you already hold @{t}");
    } else {
        let tag = loop {
            let t = ask("      which @tag would you like? ");
            step(8, "Check the handle");
            match call(sock, json!({"cmd": "tag.check", "tag": t})) {
                Ok(r) if r["available"] == true => { println!("      @{} is free", r["tag"].as_str().unwrap_or("")); break t; }
                Ok(r) => println!("      @{} is not available: {}", r["tag"].as_str().unwrap_or(""), r["reason"].as_str().unwrap_or("")),
                Err(e) => println!("      {e}"),
            }
        };
        step(9, "Get test coins and claim the handle");
        // A new wallet's claim waits for its wallet proofs (they need a little ARCADE, then a block): the arcade says
        // which with code proofs_wait. Said once per reason, and asked again by itself; any other refusal ends it.
        let mut waiting_for = String::new();
        let claimed = loop {
            match call(sock, json!({"cmd": "tag.claim", "tag": tag})) {
                Err(e) if e.starts_with("proofs_wait") => {
                    let why = e.trim_start_matches("proofs_wait:").trim().to_string();
                    if why != waiting_for {
                        println!("      {why}");
                        println!("      (asking again every 15 s; Ctrl-C to stop: run  arcade tag claim {tag}  later)");
                        waiting_for = why;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(15));
                }
                r => break r,
            }
        };
        match claimed {
            Err(e) => println!("      {e}"),
            Ok(c) => {
                let id = c["id"].as_str().unwrap_or("").to_string();
                let mut last = String::new();
                loop {
                    let list = call(sock, json!({"cmd": "tag.list"})).unwrap_or_default();
                    if let Some(c) = list.as_array().and_then(|l| l.iter().find(|c| c["id"] == id.as_str())) {
                        let line = format!("{}: {}", c["status"].as_str().unwrap_or(""), c["note"].as_str().unwrap_or(""));
                        if line != last { println!("      {line}"); last = line; }
                        if c["status"] == "confirmed" || c["status"] == "failed" { break; }
                    }
                    std::thread::sleep(std::time::Duration::from_secs(5));
                }
            }
        }
    }

    step(10, "Start at boot");
    #[cfg(windows)]
    {
        let enabled = std::process::Command::new("schtasks")
            .args(["/Query", "/TN", "Arcade V1.0"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        println!(
            "      {}",
            if enabled { "arcaded starts at login (Task Scheduler: Arcade V1.0)" } else { "not enabled: run scripts\\install.ps1" }
        );
    }
    #[cfg(not(windows))]
    {
        let system = system_service(sock);
        let mut is_enabled = std::process::Command::new("systemctl");
        if !system {
            is_enabled.arg("--user");
        }
        let enabled = is_enabled.args(["is-enabled", "arcaded"]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "enabled").unwrap_or(false);
        let user = std::env::var("USER").unwrap_or_default();
        let linger = system || std::process::Command::new("loginctl").args(["show-user", &user, "-p", "Linger", "--value"]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes").unwrap_or(false);
        println!("      {}", match (enabled, linger) {
            (true, true) => "arcaded starts at boot".to_string(),
            (true, false) => format!("arcaded starts when you log in; to start it at boot:  sudo loginctl enable-linger {user}"),
            (false, _) if system => "not enabled: sudo systemctl enable arcaded".to_string(),
            (false, _) => format!("not started at boot: after a reboot start it with  {}", start_hint(sock)),
        });
    }

    step(11, "Share bootstraps");
    println!("      your arcade serves its chain to other arcades on the mesh (always on)");

    step(12, "Command line");
    println!("      run  arcade  for every command; the desktop app shows the same arcade.\n\nSetup complete.");
}

/// The phrase for `wallet restore`: typed at a prompt that doesn't show it, or (with a warning:
/// it stays in the shell's history and shows in the process list) given on the command line.
fn restore_phrase(words: &[&str], typed: impl FnOnce() -> std::io::Result<String>) -> Result<String, String> {
    if !words.is_empty() {
        eprintln!("warning: words on the command line stay in your shell's history and show in the process list; next time run `arcade wallet restore` and type them at the prompt");
        return Ok(words.join(" "));
    }
    let phrase = typed().map_err(|e| format!("could not read the words: {e}"))?.split_whitespace().collect::<Vec<_>>().join(" ");
    if phrase.is_empty() {
        return Err("no words given".into());
    }
    Ok(phrase)
}

#[cfg(not(windows))]
fn stty(tty: &std::fs::File, arg: &str) -> std::io::Result<()> {
    let ok = std::process::Command::new("stty").arg(arg).stdin(tty.try_clone()?).status()?.success();
    if ok { Ok(()) } else { Err(std::io::Error::other("stty failed")) }
}

/// A line typed at the console without showing it (echo off on the console input handle);
/// from standard input when there is no console (`arcade wallet restore < file`).
#[cfg(windows)]
fn read_hidden(prompt: &str) -> std::io::Result<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn GetConsoleMode(h: *mut std::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut std::ffi::c_void, mode: u32) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    let mut line = String::new();
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut mode = 0u32;
    if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
        std::io::stdin().read_line(&mut line)?;
        return Ok(line.trim().to_string());
    }
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) };
    let got = std::io::stdin().read_line(&mut line);
    unsafe { SetConsoleMode(h, mode) };
    eprintln!();
    got.map(|_| line.trim().to_string())
}

/// A line typed at the terminal without showing it; from standard input when there is no
/// terminal (`arcade wallet restore < file`).
#[cfg(not(windows))]
fn read_hidden(prompt: &str) -> std::io::Result<String> {
    let mut line = String::new();
    let Ok(mut tty) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        std::io::stdin().read_line(&mut line)?;
        return Ok(line.trim().to_string());
    };
    write!(tty, "{prompt}")?;
    tty.flush()?;
    stty(&tty, "-echo")?;
    let got = BufReader::new(tty.try_clone()?).read_line(&mut line);
    let _ = stty(&tty, "echo");
    let _ = writeln!(tty);
    got.map(|_| line.trim().to_string())
}

/// The signer window's link, printed only on the operator's own terminal. The session is in the
/// fragment, which the arcade service never sees. A terminal the service opened gets nothing.
fn signer_link(home: &std::path::Path) {
    use std::io::IsTerminal;
    if !arcade_signer::grant_may_be_shown(arcade_signer::running_under_arcaded(), std::io::stdout().is_terminal()) {
        println!("The signer window's link is shown only in your own terminal, not to the arcade service. Run `arcade web` there to approve a send from the browser.");
        return;
    }
    let token = arcade_signer::new_session_token();
    let Some(hash) = arcade_signer::session_hash_hex(&token) else { return };
    let mut client = match arcade_signer::Client::connect(home) {
        Ok(c) => c,
        Err(_) => {
            println!("The signer is not running, so a send from the browser stays locked until it is.");
            return;
        }
    };
    if let Err(e) = client.bind_grant(&hash) {
        println!("The signer did not accept a browser session ({e}).");
        return;
    }
    let port = client.status().ok().and_then(|v| v["confirm_port"].as_u64()).unwrap_or(0);
    if port == 0 {
        println!("The signer has no confirmation window.");
        return;
    }
    println!("\nTo approve a send from the browser, open this once. It holds a session the arcade service never sees:\n\n  http://127.0.0.1:{port}/approve#s={token}\n");
    println!("From another computer, forward that port as well (the same number on both ends):\n\n  -L {port}:127.0.0.1:{port}\n");
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let home_dir = home(&args);
    let sock = arcade_local::socket_path(&home_dir);
    if let Some(i) = args.iter().position(|a| a == "--home") {
        args.drain(i..i + 2);
    }
    let mut chain: Option<String> = None;
    if let Some(i) = args.iter().position(|a| a == "--chain") {
        chain = args.get(i + 1).cloned();
        args.drain(i..(i + 2).min(args.len()));
    }
    // `--paths shared|standard` (wallet create, wallet restore): the address path scheme, said by the owner.
    let mut paths: Option<&'static str> = None;
    if args.first().map(String::as_str) == Some("wallet") {
        if let Some(i) = args.iter().position(|a| a == "--paths") {
            match args.get(i + 1).and_then(|v| paths_word(v)) {
                Some(p) => paths = Some(p),
                None => {
                    eprintln!("error: --paths is shared or standard:\n{PATHS_CHOICES}");
                    std::process::exit(1);
                }
            }
            args.drain(i..i + 2);
        }
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    // Every command by its name (term.rs): help, call, run, terminal, and a command's own name below (the last arm).
    let mut words: Vec<String> = args.clone();
    let opts = term::take_flags(&mut words);
    if let Some(k) = &chain {
        if !words.iter().any(|w| w.starts_with("chain=")) && words.len() > 1 {
            words.push(format!("chain={k}"));
        }
    }
    let tcall = |req: Value| call(&sock, req);
    let fail = |e: String| -> ! {
        eprintln!("error: {e}");
        std::process::exit(if e.starts_with("arcaded is not running") { 2 } else { 1 });
    };
    match words.first().map(String::as_str) {
        Some("help") => {
            if words.len() == 1 {
                println!("{HELP}");
            }
            match tcall(json!({"cmd": "rpc.help"})) {
                Ok(all) => print!("{}", term::help_text(all.as_array().map(Vec::as_slice).unwrap_or(&[]), words.get(1).map(String::as_str))),
                Err(e) => fail(e),
            }
            return;
        }
        Some("call") => {
            match term::run_words(&tcall, &words[1..], opts) {
                Ok(v) => term::print(&v, opts),
                Err(e) => fail(e),
            }
            return;
        }
        Some("run") => {
            let Some(f) = words.get(1) else { fail("arcade run <file>".into()) };
            let file = std::fs::File::open(f).unwrap_or_else(|e| fail(format!("{f}: {e}")));
            if let Err(e) = term::run_lines(&tcall, std::io::BufReader::new(file), opts, false) {
                fail(e);
            }
            return;
        }
        Some("terminal") => {
            println!("Arcade terminal: help lists every command, exit leaves.");
            let _ = term::run_lines(&tcall, std::io::stdin().lock(), opts, true);
            return;
        }
        _ => {}
    }
    if a.as_slice() == ["setup"] {
        setup(&sock);
        return;
    }
    if let ["wallet", "restore", words @ ..] = a.as_slice() {
        use std::io::IsTerminal;
        let done = restore_phrase(words, || read_hidden("Your recovery phrase (not shown as you type): ")).and_then(|phrase| {
            // Asked only where somebody can answer; words piped in get the refusal and how to say it.
            restore_wallet(|req| call(&sock, req), &phrase, paths, |why| if std::io::stdin().is_terminal() { ask_paths(why, "") } else { None })
        });
        match done {
            Ok(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(if e.starts_with("arcaded is not running") { 2 } else { 1 });
            }
        }
        return;
    }
    let req = match a.as_slice() {
        ["status"] => json!({"cmd": "status"}),
        ["web"] => json!({"cmd": "ui.link"}),
        ["peers"] => json!({"cmd": "peers"}),
        ["peers", "dials"] => json!({"cmd": "mesh.dials"}),
        ["stop"] => json!({"cmd": "service.stop"}),
        ["wallet", "create"] => match paths {
            Some(p) => json!({"cmd": "wallet.create", "paths": p}),
            None => json!({"cmd": "wallet.create"}),
        },
        ["wallet", "phrase"] => json!({"cmd": "wallet.phrase"}),
        ["wallet", "keys"] => json!({"cmd": "wallet.keys"}),
        ["tag", "check", t] => json!({"cmd": "tag.check", "tag": t}),
        ["tag", "claim", t] => json!({"cmd": "tag.claim", "tag": t}),
        ["tag", "list"] => json!({"cmd": "tag.list"}),
        ["faucet"] => json!({"cmd": "faucet.ask"}),
        ["faucet", "arc"] => json!({"cmd": "faucet.arc"}),
        ["faucet", "arc", "status"] => json!({"cmd": "faucet.arc_status"}),
        ["faucet", "arc", a] => json!({"cmd": "faucet.arc", "address": a}),
        ["events"] => json!({"cmd": "events"}),
        ["mempool"] => json!({"cmd": "mempool"}),
        ["profile", "publish-addresses"] => json!({"cmd": "profile.publish_addresses"}),
        ["profile", "publish-addresses", "--send"] => json!({"cmd": "profile.publish_addresses", "send": true}),
        ["profile", who] => json!({"cmd": "profile", "who": who}),
        ["ord"] => json!({"cmd": "ord"}),
        ["ord", "chunks"] => json!({"cmd": "ord.chunks"}),
        ["ord", "chunks", f] => json!({"cmd": "ord.chunks", "from": f.parse::<u64>().unwrap_or(0)}),
        ["ord", "chunks", f, n] => json!({"cmd": "ord.chunks", "from": f.parse::<u64>().unwrap_or(0), "n": n.parse::<u64>().unwrap_or(10)}),
        ["ord", id] => json!({"cmd": "ord", "id": id}),
        ["name", n] => json!({"cmd": "name", "name": n}),
        ["map"] => json!({"cmd": "map"}),
        ["map", m] => json!({"cmd": "map", "claim": m}),
        ["token"] => json!({"cmd": "token"}),
        ["token", t] => json!({"cmd": "token", "tick": t}),
        ["tokens", a] => json!({"cmd": "tokens", "owner": a}),
        ["chain", "list"] | ["chains"] => json!({"cmd": "chains.list"}),
        ["chain", "sizes"] => json!({"cmd": "chains.sizes"}),
        ["chain", "offers"] => json!({"cmd": "chains.offers"}),
        ["chain", "status", k] => json!({"cmd": "chains.status", "key": k}),
        ["chain", "pause", k] => json!({"cmd": "chains.pause", "key": k}),
        ["chain", "resume", k] => json!({"cmd": "chains.resume", "key": k}),
        ["chain", "remove", k] => json!({"cmd": "chains.remove", "key": k}),
        ["chain", "queue"] => json!({"cmd": "chains.queue"}),
        ["chain", "unqueue", k] => json!({"cmd": "chains.unqueue", "key": k}),
        ["chain", "drives"] => json!({"cmd": "chains.drives"}),
        ["chain", "probe"] => json!({"cmd": "chains.probe"}),
        ["chain", "probe", "--fresh"] => json!({"cmd": "chains.probe", "fresh": true}),
        ["chain", "probe", d] => json!({"cmd": "chains.probe", "drive": d}),
        ["chain", "probe", d, "--fresh"] => json!({"cmd": "chains.probe", "drive": d, "fresh": true}),
        ["chain", "move", k, d] => json!({"cmd": "chains.move", "key": k, "drive": d}),
        ["chain", "copy", "status"] => json!({"cmd": "chains.copy_status"}),
        ["chain", "copy", "status", k] => json!({"cmd": "chains.copy_status", "key": k}),
        ["chain", "copy", "start", k] => json!({"cmd": "chains.copy_start", "key": k}),
        ["chain", "copy", "start", k, "--from-dir", d] | ["chain", "copy", "start", k, "all", "--from-dir", d] => json!({"cmd": "chains.copy_from_dir", "key": k, "dir": d}),
        ["chain", "copy", "start", k, w] => json!({"cmd": "chains.copy_start", "key": k, "what": w}),
        ["chain", "copy", "cancel", k] => json!({"cmd": "chains.copy_cancel", "key": k}),
        ["chain", "check-rules", "status"] => json!({"cmd": "chains.check_rules_status"}),
        ["chain", "check-rules", "status", k] => json!({"cmd": "chains.check_rules_status", "key": k}),
        ["chain", "check-rules", "cancel", k] => json!({"cmd": "chains.check_rules_cancel", "key": k}),
        ["chain", "check-rules", k] => json!({"cmd": "chains.check_rules", "key": k}),
        ["chain", "check-rules", k, from, to] => json!({"cmd": "chains.check_rules", "key": k, "from": from.parse::<u64>().ok(), "to": to.parse::<u64>().ok()}),
        ["chain", "check-rules", k, from, to, n] => json!({"cmd": "chains.check_rules", "key": k, "from": from.parse::<u64>().ok(), "to": to.parse::<u64>().ok(), "threads": n.parse::<u64>().ok()}),
        ["chain", "refill", "status"] => json!({"cmd": "chains.refill_status"}),
        ["chain", "refill", "status", k] => json!({"cmd": "chains.refill_status", "key": k}),
        ["chain", "refill", "cancel", k] => json!({"cmd": "chains.refill_cancel", "key": k}),
        ["chain", "refill", k] => json!({"cmd": "chains.refill", "key": k}),
        ["chain", "refill", k, from, to] => json!({"cmd": "chains.refill", "key": k, "from": from.parse::<u64>().ok(), "to": to.parse::<u64>().ok()}),
        ["chain", "refill", k, from, to, n] => json!({"cmd": "chains.refill", "key": k, "from": from.parse::<u64>().ok(), "to": to.parse::<u64>().ok(), "sources": n.parse::<u64>().ok()}),
        ["chain", "copy", "verify", k] => json!({"cmd": "chains.copy_verify", "key": k}),
        ["chain", "share", "offers", k] => json!({"cmd": "share.offers", "key": k}),
        ["chain", "share", "fetch", k, f] => json!({"cmd": "share.fetch", "key": k, "fam": f}),
        ["chain", "share", "fetch", k, f, id] => json!({"cmd": "share.fetch", "key": k, "fam": f, "id": id}),
        ["chain", "share", "cancel", k, f] => json!({"cmd": "share.cancel", "key": k, "fam": f}),
        ["chain", "share", "install", k] => json!({"cmd": "share.install", "key": k}),
        ["chain", "share", "install", k, "cancel"] => json!({"cmd": "share.install_cancel", "key": k}),
        ["chain", "share", "serve", k, "on"] => json!({"cmd": "share.serve", "key": k, "on": true}),
        ["chain", "share", "serve", k, "off"] => json!({"cmd": "share.serve", "key": k, "on": false}),
        ["chain", "share", "held"] => json!({"cmd": "share.held"}),
        ["chain", "share", "make", k, f] => json!({"cmd": "share.make", "key": k, "fam": f}),
        ["chain", "index", "copy", "status"] => json!({"cmd": "chains.index_copy_status"}),
        ["chain", "index", "copy", "status", k] => json!({"cmd": "chains.index_copy_status", "key": k}),
        ["chain", "index", "copy", "start", k, ix] => json!({"cmd": "chains.index_copy_start", "key": k, "index": ix}),
        ["chain", "index", "copy", "start", k, ix, "--from", node] => json!({"cmd": "chains.index_copy_start", "key": k, "index": ix, "from": node}),
        ["chain", "index", "copy", "cancel", k, ix] => json!({"cmd": "chains.index_copy_cancel", "key": k, "index": ix}),
        ["chain", "index", "init", k, ix] => json!({"cmd": "chains.index_init", "key": k, "index": ix}),
        ["chain", "index", "add", k, ix] => json!({"cmd": "chains.index_add", "key": k, "index": ix}),
        ["chain", "index", "remove", k, ix] => json!({"cmd": "chains.index_remove", "key": k, "index": ix}),
        ["chain", "add", k, rest @ ..] => {
            let mut mode = "full".to_string();
            let mut with: Vec<String> = vec![];
            let mut drive = String::new();
            let mut init: Option<bool> = None;
            let mut core = String::new();
            let mut chunks = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--mode" if i + 1 < rest.len() => { mode = rest[i + 1].to_string(); i += 1; }
                    "--with" if i + 1 < rest.len() => { with = rest[i + 1].split(',').map(String::from).collect(); i += 1; }
                    "--drive" if i + 1 < rest.len() => { drive = rest[i + 1].to_string(); i += 1; }
                    "--init" => init = Some(true),
                    "--no-init" => init = Some(false),
                    "--core" if i + 1 < rest.len() => { core = rest[i + 1].to_string(); i += 1; }
                    "--chunks" if i + 1 < rest.len() => { chunks = rest[i + 1].to_string(); i += 1; }
                    _ => {}
                }
                i += 1;
            }
            let mut v = json!({"cmd": "chains.add", "key": k, "mode": mode, "with": with, "drive": drive});
            if let Some(on) = init {
                v["init"] = json!(on);
            }
            if !core.is_empty() {
                v["core_dir"] = json!(core);
            }
            if !chunks.is_empty() {
                v["chunks"] = json!(chunks);
            }
            v
        }
        ["ledger"] => json!({"cmd": "ledger"}),
        ["ledger", h] => json!({"cmd": "ledger", "height": h}),
        ["cpu"] => json!({"cmd": "cpu.status"}),
        ["cpu", level] => json!({"cmd": "cpu.set", "level": level}),
        ["upload"] => json!({"cmd": "mesh.upload"}),
        ["upload", mbit] => json!({"cmd": "mesh.upload_set", "mbit": mbit}),
        ["traffic"] => json!({"cmd": "mesh.traffic"}),
        ["mine", "start"] => json!({"cmd": "mine.start"}),
        ["mine", "start", n] => json!({"cmd": "mine.start", "threads": n}),
        ["mine", "stop"] => json!({"cmd": "mine.stop"}),
        ["mine"] | ["mine", "status"] => json!({"cmd": "mine.status"}),
        _ => {
            // Any command by its own name: arcade wallet.keys chain=pep, arcade status --json.
            if words.is_empty() {
                println!("{HELP}");
                return;
            }
            match term::run_words(&tcall, &words, opts) {
                Ok(v) => term::print(&v, opts),
                Err(e) if e.starts_with("no command") => {
                    println!("{HELP}");
                    fail(e)
                }
                Err(e) => fail(e),
            }
            return;
        }
    };
    let mut req = req;
    if let Some(k) = &chain {
        req["chain"] = json!(k);
    }
    let mut s = match UnixStream::connect(&sock) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("arcaded is not running ({}: {e})", sock.display());
            std::process::exit(2);
        }
    };
    writeln!(s, "{req}").unwrap();
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap_or(json!({"ok": false, "error": "bad reply"}));
    if v["ok"] == true {
        if a.as_slice() == ["web"] {
            if let Some(u) = v["result"]["url"].as_str() {
                println!("Open in a browser on this computer:\n\n  {u}\n");
                println!("From another computer, first open a tunnel (the same port on both ends):\n\n  {}\n", v["result"]["tunnel"].as_str().unwrap_or(""));
                println!("The link holds this arcade's key: anyone with it and a way in can use the arcade as you. It changes each time the arcade starts.");
                signer_link(&home_dir);
                return;
            }
        }
        if a.first() == Some(&"wallet") && a.get(1) == Some(&"create") {
            if let Some(p) = v["result"]["phrase"].as_str() {
                println!("Your recovery phrase (write it down, it is shown only now):\n\n  {p}\n");
                return;
            }
        }
        if (a.first() == Some(&"chain") && matches!(a.get(1).copied(), Some("status") | Some("add") | Some("pause") | Some("resume"))) && v["result"]["stages"].is_array() {
            let r = &v["result"];
            println!("{} — {} · {} · {}", r["name"].as_str().unwrap_or(""), r["mode"].as_str().unwrap_or(""), r["state"].as_str().unwrap_or(""), r["indexes"].as_array().map(|x| x.iter().filter_map(|i| i.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default());
            for st in r["stages"].as_array().unwrap().iter().filter(|s| s["quiet"] != true) {
                let p = st["pct"].as_f64().unwrap_or(0.0);
                let bar: String = "█".repeat((p / 5.0).round() as usize);
                let per = if st["unit"] == "rows" { "rows/s" } else { "blk/s" };
                let rate = match st["rate"].as_f64() {
                    Some(r) if r >= 10.0 => format!("{r:.0} {per}"),
                    Some(r) => format!("{r:.1} {per}"),
                    None if st["info"] == true => String::new(),
                    None => "measuring".into(),
                };
                let rate = match (st["state"].as_str(), st["waiting_for"].as_str()) {
                    (Some("waiting"), Some(w)) => format!("waits: {w}"),
                    (Some("waiting"), None) => "waiting".into(),
                    (Some("done"), _) => "done".into(),
                    _ => rate,
                };
                println!("  {:<34} {:<20} {:>5.1}% {:>13}  {}", st["name"].as_str().unwrap_or(""), format!("{bar:░<20}"), p, rate, st["detail"].as_str().unwrap_or(""));
            }
            match r["overall"].as_f64() {
                Some(o) => println!("  overall {o:.1}%"),
                None => println!("  overall unknown (no peer has told its height yet)"),
            }
            return;
        }
        if a.first() == Some(&"chain") && a.get(1) == Some(&"list") || a.first() == Some(&"chains") {
            println!("{:<9} {:<20} {:<14} {:<6} INDEXES", "KEY", "CHAIN", "STATE", "MODE");
            for c in v["result"].as_array().unwrap() {
                let (st, mode, ix) = list_row(c);
                println!("{:<9} {:<20} {:<14} {:<6} {}", c["key"].as_str().unwrap_or(""), c["name"].as_str().unwrap_or(""), st.chars().take(14).collect::<String>(), mode, ix);
            }
            return;
        }
        if a.as_slice() == ["chain", "queue"] {
            let r = &v["result"];
            let q = r["queue"].as_array().cloned().unwrap_or_default();
            if q.is_empty() {
                println!("No chains are waiting to be installed.");
                return;
            }
            println!("Waiting behind {} (one install at a time; the next starts when it has caught up):", r["installing"].as_str().unwrap_or("nothing: the next starts within 20 s"));
            println!("{:<3} {:<9} {:<20} {:<6} INDEXES", "#", "KEY", "CHAIN", "MODE");
            for e in q {
                println!("{:<3} {:<9} {:<20} {:<6} {}", e["position"], e["key"].as_str().unwrap_or(""), e["name"].as_str().unwrap_or(""), e["mode"].as_str().unwrap_or(""), names(&e["with"]));
            }
            return;
        }
        println!("{}", serde_json::to_string_pretty(&v["result"]).unwrap());
    } else {
        eprintln!("error: {}", v["error"].as_str().unwrap_or("unknown"));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_asks_for_the_words_when_none_are_given() {
        let mut asked = false;
        let p = restore_phrase(&[], || {
            asked = true;
            Ok("  one two\tthree \n".into())
        });
        assert_eq!(p.unwrap(), "one two three");
        assert!(asked);
        assert!(restore_phrase(&[], || Ok("\n".into())).is_err(), "nothing typed");
        assert!(restore_phrase(&[], || Err(std::io::Error::other("no terminal"))).is_err());
    }

    #[test]
    fn a_queued_chain_shows_its_place_mode_and_indexes() {
        let row = json!({"key": "shic", "installed": false, "queued": 1, "queued_mode": "full", "queued_with": ["addresses", "ord", "names"]});
        assert_eq!(list_row(&row), ("queued #1".into(), "full".into(), "addresses, ord, names".into()));
        let free = json!({"key": "kot", "installed": false, "queued": null});
        assert_eq!(list_row(&free).0, "available");
        let home = json!({"installed": true, "home": true, "mode": "full", "indexes": ["ledger"], "queued": null});
        assert_eq!(list_row(&home), ("home".into(), "full".into(), "ledger".into()));
    }

    #[test]
    fn setup_waits_for_the_best_height_not_any_synced() {
        // The report: "synced at 2000" with the network near 1,569,400.
        let early = json!({"sync": "synced at 2000", "tip": {"height": 2000}, "best_known": 1_569_400, "mesh": {"tips": []}});
        assert!(!sync_done(&early));
        assert_eq!(sync_line(&early), "block 2000 of 1569400 (0.1%)");
        // An older arcade without best_known: the heights linked arcades report.
        let old = json!({"sync": "synced at 56000", "tip": {"height": 56000}, "mesh": {"tips": [{"height": 1_569_400}]}});
        assert!(!sync_done(&old));
        let there = json!({"sync": "synced at 1569395", "tip": {"height": 1_569_395}, "best_known": 1_569_400});
        assert!(sync_done(&there));
        let alone = json!({"sync": "synced at 10", "tip": {"height": 10}});
        assert!(sync_done(&alone), "nobody tells a better height");
        assert_eq!(sync_line(&alone), "synced at 10");
    }

    #[test]
    fn an_index_not_started_says_so() {
        let s = json!({"tip": {"height": 100}, "tags": {"indexed_to": null, "count": 0}});
        assert!(index_line(&s).starts_with("not started yet"));
        let s = json!({"tip": {"height": 200}, "tags": {"indexed_to": 50, "count": 3}});
        assert_eq!(index_line(&s), "indexed to 50 of 200 (25.0%), 3 tags");
    }

    #[test]
    #[cfg(not(windows))]
    fn the_start_hint_matches_how_the_arcade_was_installed() {
        assert_eq!(start_hint(std::path::Path::new("/var/lib/arcade/arcaded.sock")), "sudo systemctl enable --now arcaded");
        let dir = std::env::temp_dir().join(format!("arcade-cli-hint-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("arcaded.sock");
        assert_eq!(start_hint(&sock), "systemctl --user enable --now arcaded");
        std::fs::write(dir.join("start-arcaded.sh"), "").unwrap();
        assert_eq!(start_hint(&sock), format!("sh {}", dir.join("start-arcaded.sh").display()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn the_start_hint_on_windows_points_at_the_login_task() {
        assert_eq!(
            start_hint(std::path::Path::new(r"C:\Users\x\AppData\Local\arcade\arcaded.sock")),
            "start it from the Arcade V1.0 login task, or run arcaded"
        );
    }

    /// Restored words whose path scheme the arcade can't tell: the owner is asked and the answer is sent; with nobody
    /// to ask it fails, saying how; a scheme is never sent that nobody chose. `--paths` is sent as said, unasked.
    #[test]
    fn restore_asks_which_paths_and_never_picks() {
        const UNKNOWN: &str = "paths_unknown: this arcade can't tell yet whether these words come from ARCADE or from another wallet. Say which (no chain read here yet can tell)";
        // The arcade as it answers: refused until the request says paths.
        fn arcade(sent: &std::cell::RefCell<Vec<Value>>) -> impl FnMut(Value) -> Result<Value, String> + '_ {
            move |req: Value| {
                sent.borrow_mut().push(req.clone());
                match req["paths"].as_str() {
                    Some(p) => Ok(json!({"restored": true, "paths": p})),
                    None => Err(UNKNOWN.to_string()),
                }
            }
        }
        // Asked, answered "shared": sent again with it.
        let sent = std::cell::RefCell::new(Vec::new());
        let r = restore_wallet(arcade(&sent), "one two", None, |why| {
            assert!(why.starts_with("this arcade can't tell yet"), "the reason, without its code: {why}");
            Some("shared")
        });
        assert_eq!(r.unwrap()["paths"], "shared");
        assert_eq!(sent.take(), vec![json!({"cmd": "wallet.create", "phrase": "one two"}), json!({"cmd": "wallet.create", "phrase": "one two", "paths": "shared"})]);
        // Nobody to ask: an error that names both choices, and no second request.
        let e = restore_wallet(arcade(&sent), "one two", None, |_| None).unwrap_err();
        assert!(e.contains("--paths") && e.contains("shared    words made in an arcade before this release") && e.contains("standard  words from Trust/Coinomi/Exodus, or made new here"), "{e}");
        assert_eq!(sent.take().len(), 1, "nothing was sent with a scheme nobody chose");
        // --paths: sent as said, nobody asked.
        let r = restore_wallet(arcade(&sent), "one two", Some("standard"), |_| panic!("not asked when --paths says"));
        assert_eq!((r.unwrap()["paths"].as_str(), sent.take().len()), (Some("standard"), 1));
        // The arcade could tell by itself: nobody asked, its answer returned.
        let r = restore_wallet(|_| Ok(json!({"restored": true, "paths": "shared"})), "one two", None, |_| panic!("not asked when the chains tell"));
        assert_eq!(r.unwrap()["paths"], "shared");
        // Another refusal is passed on as it is.
        assert_eq!(restore_wallet(|_| Err("a wallet already exists".into()), "one two", None, |_| panic!("not a paths question")).unwrap_err(), "a wallet already exists");
    }

    #[test]
    fn the_paths_flag_takes_two_words_only() {
        assert_eq!((paths_word("shared"), paths_word(" Standard\n")), (Some("shared"), Some("standard")));
        for other in ["", "y", "s", "arcade", "other", "1", "default"] {
            assert_eq!(paths_word(other), None, "{other:?} picks nothing");
        }
        assert_eq!(PATHS_CHOICES.lines().count(), 2, "one line each");
    }

    #[test]
    fn restore_still_takes_words_on_the_command_line() {
        let p = restore_phrase(&["one", "two", "three"], || panic!("no prompt when the words are given"));
        assert_eq!(p.unwrap(), "one two three");
    }
}

#[cfg(test)]
mod install_warning;
mod term;
