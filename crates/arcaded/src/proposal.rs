//! Page proposals: a site page in the Browser can't pay or sign (it runs sandboxed). It posts a proposal to the
//! Browser (the site kit's docs/PARTS.md "Proposals"), and the Browser shows a review card in its own side panel.
//! This module builds that card from the chain, never from the page:
//!
//!   proposal.review {chain, kind, launch? | to + amount?, site?, site_chain?}  what would be sent, output by output,
//!                   in plain words, with the fee, what you get, checks as trust colours and a `digest` of it all.
//!                   Nothing is sent.
//!   proposal.send   {the same, digest, client_ref?}                            builds it again, checks again, and
//!                   sends only when what it built has the digest the review gave.
//!
//! kind "mint": one item of a launch, on ARCADE testnet (crate::arcnamesvc::mint_build: pays the launch's price to its
//! payee, the item coin first) and on the coin testnets arcade_ledger::ordlaunch reads, where the mint goes up through
//! the chain's inscriber (crate::doginals): a free one anywhere, a priced one on the Doginals chains (the last reveal
//! pays the price; not built for Litecoin's taproot inscriptions yet). kind "pay": an amount to an address
//! (crate::coinsend: coins carrying an inscription stay out).
//!
//! **Test chains only, for now** ([`test_chain`]; review of PRs 108-116, 2026-12-07): a page a person merely opened
//! could put up a card paying any address on any chain the wallet sends on, with one click between it and real
//! coins. Both commands refuse a chain with real coins before anything is read or built.
//!
//! **Send is bound to the review** ([`digest_of`]): the digest covers the chain, the kind, the launch, the payee, the
//! amount or price, every output and the fee. proposal.send builds again and refuses when its digest differs from
//! the one it was handed: a launch whose terms changed, a fee that rose, a different payee. It is exact: a fee that
//! fell is a mismatch too (the change output differs with it), and the answer is to review again.
//!
//! Checks, as trust colours: green (checked), yellow (can't check, or the page names something its site's record
//! doesn't), red (would pay but not count: sold out, more mints waiting than left, window shut, at the per-address
//! limit, underpaid, or a coin carrying an item or inscription spent). proposal.send refuses red, and anything it
//! can't build.
use crate::node::Node;
use arcade_chain::params::ChainParams;
use serde_json::{json, Value};

/// Whether `p` is a test chain: its coins are worth nothing. Decided as the wallet's key paths decide it
/// (ChainParams::bip44_coin_type: "1 on every test chain", the ARCADE testnet and the regtests included), not by how
/// the key is spelled.
pub fn test_chain(p: &ChainParams) -> bool {
    p.bip44_coin_type == 1
}

/// Proposals are on test chains only for now: the refusal for any other, said so a person can act on it.
fn test_chains_only(p: &ChainParams) -> Result<(), String> {
    if test_chain(p) {
        return Ok(());
    }
    Err(format!("a page can ask to mint or pay on test chains only for now, and {} holds real coins: nothing was built or sent. To pay there yourself, use the Wallet tab's Send.", p.name))
}

/// What a review binds a send to: sha256 (hex) over the chain, kind, launch, payee, amount or price, every output
/// (value and address, in order) and the fee, as the review shows them. Exact on purpose: any difference, a lower fee
/// included, is a new thing to look at.
pub fn digest_of(v: &Value) -> String {
    let outs: Vec<Value> = v["outputs"].as_array().into_iter().flatten().map(|o| json!([o["n"], o["value"], o["address"]])).collect();
    // An array, so the order of the fields is fixed whatever serde_json's map keeps.
    let what = json!(["arcade proposal v1", v["chain"], v["kind"], v["launch"], v["to"], v["amount"], v["pay"], v["price"], outs, v["fee"]]);
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(what.to_string().as_bytes()))
}

/// proposal.send's check that what it built now (`v`) is what the person reviewed (`req.digest`).
fn same_as_reviewed(req: &Value, v: &Value) -> Result<(), String> {
    let Some(seen) = req["digest"].as_str().map(str::trim).filter(|d| !d.is_empty()) else {
        return Err("not sent: digest required (the one proposal.review answered for exactly this). Review it first, then send with its digest.".into());
    };
    if !seen.eq_ignore_ascii_case(&digest_of(v)) {
        return Err("not sent: what would be sent is no longer what you reviewed (the fee, an output, the payee or the price changed since). Review it again.".into());
    }
    Ok(())
}

fn check(level: &str, text: impl Into<String>) -> Value {
    json!({"level": level, "text": text.into()})
}

/// The worst level among `checks`: red, yellow, else green.
pub fn worst(checks: &[Value]) -> &'static str {
    let has = |l: &str| checks.iter().any(|c| c["level"] == l);
    if has("red") {
        "red"
    } else if has("yellow") {
        "yellow"
    } else {
        "green"
    }
}

/// Coins as words: 150000000 -> "1.5".
pub fn coins(v: u64) -> String {
    let s = format!("{}.{:08}", v / 100_000_000, v % 100_000_000);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Who asks: the site's name, chain and holder, read here (crate::namesites), and the launch its record names.
fn asker(node: &Node, req: &Value) -> (Value, Vec<Value>) {
    let Some(name) = req["site"].as_str().filter(|s| !s.is_empty()) else {
        return (json!(null), vec![check("yellow", "No site is named: who asks can't be shown.")]);
    };
    let mut q = json!({"address": name});
    if let Some(c) = req["site_chain"].as_str().filter(|c| !c.is_empty()) {
        q["chain"] = json!(c);
    }
    match crate::namesites::browse(node, "explorer.browse", &q) {
        Ok(r) if r["holder"].is_string() => {
            let lent = !r["looked_up_by"].is_null();
            let site = json!({"name": r["name"], "chain": r["chain_key"], "holder": r["holder"], "record": r["page"], "launch": r["launch"], "collections": r["collections"], "looked_up_by": r["looked_up_by"]});
            (site, if lent { vec![check("yellow", "Who holds this name is another arcade's word: this arcade doesn't read that chain's names.")] } else { vec![] })
        }
        _ => (json!({"name": name}), vec![check("yellow", format!("{name}'s holder can't be read here."))]),
    }
}

/// One output in plain words.
fn out_row(n: usize, value: u64, address: Option<String>, what: &str) -> Value {
    json!({"n": n, "value": value, "coins": coins(value), "address": address, "what": what})
}

/// The review: {kind, chain, unit, site, outputs, fee, gets, checks, level, can_send, why?}, plus the built
/// transaction (not in the answer) for [`send`].
enum Built {
    Arc(arcade_chain::Tx, Value),
    Pay,
    /// A coin-chain mint: its body, and the price its last reveal pays (payee, amount) when the launch asks one.
    Inscribe(Vec<u8>, Option<(String, u64)>),
    None,
}

fn review_of(node: &Node, req: &Value) -> Result<(Value, Built), String> {
    let kind = req["kind"].as_str().unwrap_or("");
    let key = req["chain"].as_str().filter(|c| !c.is_empty()).ok_or("chain required")?;
    let p = crate::chains::find(key).ok_or_else(|| format!("unknown chain {key}"))?;
    if !matches!(kind, "mint" | "pay") {
        return Err("kind is mint or pay".into());
    }
    // Before anything is read or built (proposal.send comes through here too).
    test_chains_only(p)?;
    let (site, mut checks) = asker(node, req);
    let mut v = json!({"kind": kind, "chain": p.key, "chain_name": p.name, "unit": crate::explorer::unit(p), "site": site, "outputs": [], "can_send": false});
    if crate::borrow::is_borrowed(p.key) {
        checks.push(check("yellow", format!("{} is borrowed here: coins and fees come from another arcade's copy, not checked here.", p.name)));
    }
    let built = match kind {
        "mint" if Some(p.key) == crate::namesites::arc_names_chain().map(|c| c.key) => mint_arc(node, req, p, &mut v, &mut checks)?,
        "mint" if arcade_ledger::ordlaunch::runs_on(p) => mint_coin(node, req, p, &mut v, &mut checks)?,
        "mint" => return Err(format!("launches are minted on ARCADE testnet and on {} (not {key})", arcade_ledger::ordlaunch::CHAINS.join(", "))),
        "pay" => pay(node, req, p, &mut v, &mut checks)?,
        _ => return Err("kind is mint or pay".into()),
    };
    v["level"] = json!(worst(&checks));
    v["checks"] = json!(checks);
    if matches!(built, Built::None) {
        v["can_send"] = json!(false);
    } else {
        v["digest"] = json!(digest_of(&v));
    }
    Ok((v, built))
}

/// Whose launch the page asks for. A record names one launch ("launch") but may list several collections, by their
/// items tables ("collections"); a launch of one of those is the site's too, so a market with a stall per
/// collection reads green on every stall. Only a launch that counts gets here (the first of its collection, made by
/// the collection's maker), so a stranger can't launch a listed collection and borrow the site's green.
fn launch_named(site: &Value, lid: &str, terms: &Value, checks: &mut Vec<Value>) {
    let listed = |id: &str| site["collections"].as_array().is_some_and(|cs| cs.iter().any(|c| c.as_str().is_some_and(|c| c.eq_ignore_ascii_case(id))));
    match site["launch"].as_str() {
        Some(l) if l.eq_ignore_ascii_case(lid) => checks.push(check("green", "The site's record names this launch.")),
        _ if terms["items"].as_str().is_some_and(listed) => checks.push(check("green", "The site's record lists this launch's collection.")),
        _ if site["name"].is_string() => checks.push(check("yellow", "The site's record doesn't name this launch: the page asks for someone else's.")),
        _ => {}
    }
}

/// A collection's title, from its manifest ({"p":"matrix","title"}), when it can be read here.
fn title_of(node: &Node, manifest: Option<&str>) -> Option<String> {
    let (_, raw, _) = crate::namesites::content(node, manifest?, false)?;
    let m: Value = serde_json::from_slice(&raw).ok()?;
    m["title"].as_str().map(|t| t.chars().take(80).collect())
}

/// Window, sold out, waiting and per-address checks shared by both mint kinds. `waiting` None: can't be seen here.
fn launch_checks(t: &Value, next: u64, waiting: Option<u64>, mine: Option<u64>, checks: &mut Vec<Value>) {
    let (minted, supply) = (t["minted"].as_u64().unwrap_or(0), t["supply"].as_u64().unwrap_or(0));
    let left = supply.saturating_sub(minted);
    if let Some(s) = t["start"].as_u64().filter(|s| next < *s) {
        checks.push(check("red", format!("Minting opens at block {s}; the next block is {next}: a mint now wouldn't count.")));
    } else if let Some(e) = t["end"].as_u64().filter(|e| next > *e) {
        checks.push(check("red", format!("Minting closed at block {e}: a mint now wouldn't count.")));
    }
    let slots = t["slots"].is_string();
    match waiting {
        _ if left == 0 => checks.push(check("red", format!("Sold out: all {supply} are minted."))),
        Some(w) if w >= left && !slots => checks.push(check("red", format!("{w} mints are waiting for a block and {left} are left: you may pay and get nothing."))),
        Some(w) if w > 0 => checks.push(check("yellow", format!("{left} left, and {w} {} waiting for a block.", if w == 1 { "mint is" } else { "mints are" }))),
        Some(_) => checks.push(check("green", format!("{left} of {supply} left."))),
        None => checks.push(check("yellow", format!("{left} of {supply} left; mints waiting for a block can't be seen on this chain here."))),
    }
    if let Some(per) = t["per"].as_u64() {
        match mine {
            Some(m) if m >= per => checks.push(check("red", format!("At most {per} per address, and this wallet has {m} (held or waiting): another wouldn't count."))),
            Some(m) => checks.push(check("green", format!("Under the limit: this wallet has {m} (held or waiting) of at most {per}."))),
            None => checks.push(check("yellow", format!("At most {per} per address: not checked here."))),
        }
    }
}

fn mint_arc(node: &Node, req: &Value, p: &'static ChainParams, v: &mut Value, checks: &mut Vec<Value>) -> Result<Built, String> {
    let lid = req["launch"].as_str().ok_or("launch required (a launch id)")?.trim().to_lowercase();
    let t = arcade_ledger::arcnames::launch_info(&node.chain, p.chain_no, &lid).ok_or_else(|| format!("{lid} isn't a launch that counts (in a block yet?)"))?;
    launch_named(&v["site"], &lid, &t, checks);
    let next = node.chain.tip(p.chain_no).ok().flatten().map(|t| t.height as u64 + 1).unwrap_or(0);
    let waiting = crate::arcnamesvc::waiting_mints(&lid, &t);
    let me = crate::arcledger::sender(node, p).ok().map(|x| x.0);
    // Minted by this address (wherever held now), plus this wallet's own mints still waiting (each counts toward the limit once a block takes it).
    let mine = me.as_ref().map(|a| crate::arcnamesvc::arc_mints_mine(node, p, &lid, a));
    launch_checks(&t, next, Some(waiting), mine, checks);
    let (price, pay) = (t["price"].as_u64().unwrap_or(0), t["pay"].as_str().unwrap_or("").to_string());
    let title = title_of(node, t["c"].as_str());
    let left = arcade_ledger::launchpad::left(&t);
    v["launch"] = json!(lid);
    v["collection"] = json!(title);
    v["gets"] = json!(gets(left, title.as_deref()));
    v["price"] = json!(price);
    v["pay"] = json!(pay);
    if worst(checks) == "red" {
        v["why"] = json!("Not built: it would pay but not count.");
        return Ok(Built::None);
    }
    let (tx, out) = match crate::arcnamesvc::mint_build(node, &lid) {
        Ok(x) => x,
        Err(e) => {
            checks.push(check("red", e.clone()));
            v["why"] = json!(e);
            return Ok(Built::None);
        }
    };
    // Each output in plain words; the price must reach the payee.
    let pay_script = arcade_ledger::address::script_for_address(p, &pay).unwrap_or_default();
    let own = arcade_ledger::address::script_for_address(p, me.as_deref().unwrap_or("")).unwrap_or_default();
    let mut paid = 0u64;
    let slotted = out["slot"].as_u64().is_some();
    let rows: Vec<Value> = tx.outputs.iter().enumerate().map(|(n, o)| {
        let addr = arcade_ledger::address::wallet_address_of(&o.script_pubkey, p);
        let what = if arcade_ledger::arcnames::inline(&o.script_pubkey).is_some() {
            "the mint itself (data on the chain, carries no coins)".to_string()
        } else if n == 0 && o.script_pubkey == own {
            "your new item's coin, to this wallet".to_string()
        } else if o.script_pubkey == pay_script && (paid < price || o.script_pubkey != own) {
            paid += o.value;
            // A slot mint passes the slot coin's own value on with the price (the slot pays it, not this wallet).
            if slotted && o.value > price {
                format!("the price plus the slot coin's own {} (the slot pays that), to the launch's payee", coins(o.value - price))
            } else {
                "the price, to the launch's payee".to_string()
            }
        } else if o.script_pubkey == own {
            "change, back to this wallet".to_string()
        } else {
            "to an address this card doesn't know".to_string()
        };
        out_row(n, o.value, addr, &what)
    }).collect();
    if rows.iter().any(|r| r["what"] == "to an address this card doesn't know") {
        checks.push(check("yellow", "An output goes to an address that is neither this wallet nor the launch's payee."));
    }
    if price > 0 && paid < price {
        checks.push(check("red", format!("Underpaid: {} of the {} price reaches the payee, so the mint wouldn't count.", coins(paid), coins(price))));
    } else if price > 0 {
        checks.push(check("green", format!("Pays the launch's price, {} {}, to its payee.", coins(price), crate::explorer::unit(p))));
    } else {
        checks.push(check("green", "A free mint: it pays only the network fee."));
    }
    inscribed_checks(node, p, &tx, out["slot"].as_u64().map(|_| 1usize), checks);
    v["outputs"] = json!(rows);
    v["fee"] = json!(crate::arcnamesvc::fee_of(&tx));
    v["left"] = out["left"].clone();
    v["waiting"] = out["waiting"].clone();
    v["slot"] = out["slot"].clone();
    v["can_send"] = json!(true);
    Ok(Built::Arc(tx, out))
}

/// The coins a transaction spends: red when one carries a .arcade item or inscription, yellow when not checked.
/// `skip`: an input that isn't this wallet's (a launch's slot).
fn inscribed_checks(node: &Node, p: &ChainParams, tx: &arcade_chain::Tx, skip: Option<usize>, checks: &mut Vec<Value>) {
    let spent: Vec<arcade_chain::OutPoint> = tx.inputs.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, i)| i.prevout).collect();
    if arcade_ledger::arcnames::runs_on(p) {
        let v = crate::ordsafe::item_verdicts(node, p, &spent);
        if v.contains(&crate::ordsafe::Held::Yes) {
            checks.push(check("red", "It would spend a coin carrying a .arcade item."));
            return;
        }
        if v.contains(&crate::ordsafe::Held::Unknown) {
            checks.push(check("yellow", "Some coins it spends couldn't be checked for .arcade items here."));
            return;
        }
    }
    match crate::ordsafe::caution(node, p, &spent) {
        Some(c) if c["level"] == "red" => checks.push(check("red", c["note"].as_str().unwrap_or("A coin it spends may carry an inscription."))),
        Some(c) => checks.push(check("yellow", c["note"].as_str().unwrap_or("Coins not checked for inscriptions."))),
        None => checks.push(check("green", "Spends no coin carrying an item or inscription.")),
    }
}

/// A launch on a coin testnet: a free mint goes up through the chain's inscriber, to this wallet's address.
fn mint_coin(node: &Node, req: &Value, p: &'static ChainParams, v: &mut Value, checks: &mut Vec<Value>) -> Result<Built, String> {
    let lid = req["launch"].as_str().ok_or("launch required (a launch id)")?.trim().to_lowercase();
    // From this arcade's own copy, or (the chain only borrowed here) from an arcade on the mesh that keeps it.
    let (t, next, mine, by) = crate::arcnamesvc::coin_terms(node, p, &lid)?;
    launch_named(&v["site"], &lid, &t, checks);
    if !by.is_null() {
        let who = by["tag"].as_str().map(|t| format!("@{t}")).or_else(|| by["node"].as_str().map(|n| format!("arcade {n}"))).unwrap_or_else(|| "another arcade".into());
        checks.push(check("yellow", format!("This arcade doesn't read {}'s launches: its price and payee were checked against the launch inscription, but whether the launch counts and how many are minted are {who}'s word.", p.name)));
    }
    let own: Vec<String> = crate::coinsend::own_scripts(node, p).map(|x| x.into_iter().map(|(a, _)| a).collect()).unwrap_or_default();
    launch_checks(&t, next, None, mine, checks);
    let price = t["price"].as_u64().unwrap_or(0);
    let title = title_of(node, t["c"].as_str());
    let left = arcade_ledger::launchpad::left(&t);
    v["launch"] = json!(lid);
    v["collection"] = json!(title);
    v["gets"] = json!(gets(left, title.as_deref()));
    v["price"] = json!(price);
    v["pay"] = t["pay"].clone();
    let pay = t["pay"].as_str().unwrap_or("").to_string();
    if price > 0 && crate::doginals::taproot(p) {
        checks.push(check("yellow", format!("This launch asks {} {}, and minting with a price isn't built for {} here yet: use the site's own way, or another arcade.", coins(price), crate::explorer::unit(p), p.name)));
        v["why"] = json!(format!("A priced mint can't be built on {} here yet.", p.name));
        return Ok(Built::None);
    }
    if price > 0 && arcade_ledger::address::script_for_address(p, &pay).is_none() {
        checks.push(check("red", format!("The launch's payee {pay} isn't a {} address.", p.name)));
    }
    if worst(checks) == "red" {
        v["why"] = json!("Not built: it would pay but not count.");
        return Ok(Built::None);
    }
    if price > 0 {
        checks.push(check("green", format!("Pays the launch's price, {} {}, to its payee in the transaction that finishes the mint.", coins(price), crate::explorer::unit(p))));
    } else {
        checks.push(check("green", "A free mint: it pays only the network fee."));
    }
    checks.push(check("green", "The inscriber never spends a coin carrying an inscription."));
    // "r" tells this mint from the wallet's earlier ones (the inscriber takes the same bytes to the same address as a
    // retry of the first and answers it again). From client_ref, so a retry of this send is still the same job.
    let seed = req["client_ref"].as_str().map(String::from).unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).to_string()
    });
    let r = hex::encode(&<sha2::Sha256 as sha2::Digest>::digest(format!("{lid}\n{seed}").as_bytes())[..4]);
    let body = json!({"p": "mint", "l": lid, "r": r}).to_string().into_bytes();
    let x = crate::doginals::Extra::of(&json!({})).paying(&pay, price);
    let q = crate::doginals::estimate(node, p.key, "application/json", &body, &x)?;
    let postage = q["postage"].as_u64().unwrap_or(0);
    let txs = q["transactions"].as_u64().unwrap_or(2);
    v["outputs"] = json!([
        out_row(0, postage, own.first().cloned(), "the mint inscription's coin, to this wallet (your new item)"),
        if price > 0 { out_row(1, price, Some(pay.clone()), "the price, to the launch's payee (in the last reveal)") } else { Value::Null },
        json!({"n": null, "value": 0, "coins": "0", "address": null, "what": format!("{txs} transactions: a commit from this wallet's coins, then the reveal; change comes back")}),
    ].into_iter().filter(|o| !o.is_null()).collect::<Vec<_>>());
    v["fee"] = q["fee"].clone();
    v["can_send"] = json!(true);
    Ok(Built::Inscribe(body, (price > 0).then_some((pay, price))))
}

/// kind pay: `amount` (smallest unit) to `to` on chain `p` from this wallet; quoted (or sent) by crate::coinsend.
fn pay(node: &Node, req: &Value, p: &'static ChainParams, v: &mut Value, checks: &mut Vec<Value>) -> Result<Built, String> {
    let to = req["to"].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or("to required (an address)")?;
    let amount = req["amount"].as_u64().or_else(|| req["amount"].as_str().and_then(|a| a.trim().parse().ok())).filter(|a| *a > 0).ok_or("amount required (a whole number of the smallest unit)")?;
    let to_script = crate::coinsend::pay_script(p, to)?;
    // Is the payee one the site names? Its holder (on the same chain), or the payee of the launch its record names.
    let site = v["site"].clone();
    let holder = site["holder"].as_str().filter(|_| site["chain"].as_str() == Some(p.key));
    let launch_pay = site["launch"].as_str().and_then(|l| crate::namesites::arc_names_chain().filter(|c| c.key == p.key)
        .and_then(|c| arcade_ledger::arcnames::launch_info(&node.chain, c.chain_no, l))).and_then(|t| t["pay"].as_str().map(String::from));
    if holder == Some(to) {
        // Yellow at most (review 2026-12-07): whoever made the site holds its name, so a site paying its own holder
        // says who is paid, not that paying them is safe.
        checks.push(check("yellow", "Pays the address that holds this site's name: the site pays itself. That says who gets it, not whether to trust them."));
    } else if launch_pay.as_deref() == Some(to) {
        // Yellow too: the site's own record names the launch, so this says who is paid, as above.
        checks.push(check("yellow", "Pays the payee of the launch this site's record names. That says who gets it, not whether to trust them."));
    } else if site["name"].is_string() {
        checks.push(check("yellow", "The site's record doesn't name this address: it isn't the name's holder or its launch's payee."));
    }
    if let Some(w) = crate::coinsend::warning(p, to) {
        checks.push(check("yellow", w));
    }
    v["to"] = json!(to);
    v["amount"] = json!(amount);
    v["gets"] = json!("Nothing comes back: this is a payment.");
    let q = crate::coinsend::send(node, Some(p.key), to, amount, None, None, false, false, &[])?;
    let raw = hex::decode(q["hex"].as_str().unwrap_or("")).unwrap_or_default();
    let tx = arcade_chain::Tx::parse_with(&raw, &p.format).map_err(|e| format!("built a payment that doesn't parse: {e}"))?;
    let own: Vec<Vec<u8>> = crate::coinsend::own_scripts(node, p).map(|x| x.into_iter().map(|(_, s)| s).collect()).unwrap_or_default();
    let mut paid = 0;
    let rows: Vec<Value> = tx.outputs.iter().enumerate().map(|(n, o)| {
        let what = if o.script_pubkey == to_script && (paid < amount || !own.contains(&o.script_pubkey)) {
            paid += o.value;
            "the payment"
        } else if own.contains(&o.script_pubkey) {
            "change, back to this wallet"
        } else {
            "to an address this card doesn't know"
        };
        out_row(n, o.value, arcade_ledger::address::wallet_address_of(&o.script_pubkey, p), what)
    }).collect();
    if paid < amount {
        checks.push(check("red", "The payment output is short of the amount asked."));
    }
    if rows.iter().any(|r| r["what"] == "to an address this card doesn't know") {
        checks.push(check("yellow", "An output goes to an address that is neither the payee nor this wallet."));
    }
    // Coins carrying an inscription stay out of coinsend (crate::ordsafe::keep_free); how well that is known.
    match &q["caution"] {
        Value::Object(c) if c.get("level").and_then(Value::as_str) == Some("red") => checks.push(check("red", c.get("note").and_then(Value::as_str).unwrap_or("A coin it spends may carry an inscription."))),
        Value::Object(c) => checks.push(check("yellow", c.get("note").and_then(Value::as_str).unwrap_or("Coins not checked for inscriptions."))),
        _ => checks.push(check("green", "Spends no coin carrying an inscription (the wallet keeps those back).")),
    }
    v["outputs"] = json!(rows);
    v["fee"] = q["fee"].clone();
    v["from"] = q["from"].clone();
    v["can_send"] = json!(true);
    Ok(Built::Pay)
}

pub fn review(node: &Node, req: &Value) -> Result<Value, String> {
    review_of(node, req).map(|x| x.0)
}

/// What a mint gets, in words: nothing once none are left.
fn gets(left: u64, title: Option<&str>) -> String {
    let of = title.map(|t| format!(" of {t}")).unwrap_or_default();
    if left == 0 { format!("Nothing: none are left{of}.") } else { format!("One of {left} left{of}, picked by the block that takes it.") }
}

/// Build again, check again, and send: refused when anything is red, when it can't be built, or when what it built
/// isn't what the review's `digest` covers ([`same_as_reviewed`]).
pub fn send(node: &Node, req: &Value) -> Result<Value, String> {
    let (v, built) = review_of(node, req)?;
    if v["level"] == "red" {
        let why: Vec<&str> = v["checks"].as_array().into_iter().flatten().filter(|c| c["level"] == "red").filter_map(|c| c["text"].as_str()).collect();
        return Err(format!("not sent: {}", why.join(" ")));
    }
    if matches!(built, Built::None) {
        return Err(format!("not sent: {}", v["why"].as_str().unwrap_or("it can't be built here")));
    }
    same_as_reviewed(req, &v)?;
    let p = crate::chains::find(v["chain"].as_str().unwrap_or("")).ok_or("unknown chain")?;
    let sent = match built {
        Built::Arc(tx, out) => crate::arcnamesvc::finish(node, tx, true, out)?,
        Built::Pay => crate::coinsend::send(node, Some(p.key), v["to"].as_str().unwrap_or(""), v["amount"].as_u64().unwrap_or(0), None, None, false, true, &[])?,
        Built::Inscribe(body, pay) => {
            let x = crate::doginals::Extra::of(&json!({}));
            let x = match pay { Some((to, v)) => x.paying(&to, v), None => x };
            crate::doginals::inscribe(node, p.key, "application/json", &body, None, None, &x)?
        }
        Built::None => return Err(format!("not sent: {}", v["why"].as_str().unwrap_or("it can't be built here"))),
    };
    // A mint's txid is its item's (an inscription's reveal, not its commit).
    let txid = sent["id"].as_str().and_then(|i| i.split('i').next()).filter(|t| t.len() == 64).map(String::from)
        .or_else(|| sent["txid"].as_str().map(String::from))
        .or_else(|| sent["txids"][0].as_str().map(String::from));
    Ok(json!({"sent": true, "chain": p.key, "kind": v["kind"], "txid": txid, "id": sent["id"], "fee": sent["fee"], "review": v}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worst_colour_wins_and_coins_read_plainly() {
        assert_eq!(worst(&[check("green", "a"), check("yellow", "b")]), "yellow");
        assert_eq!(worst(&[check("yellow", "a"), check("red", "b"), check("green", "c")]), "red");
        assert_eq!(worst(&[]), "green");
        assert_eq!(coins(150_000_000), "1.5");
        assert_eq!(coins(1), "0.00000001");
        assert_eq!(coins(200_000_000), "2");
    }

    #[test]
    fn a_proposal_on_a_chain_with_real_coins_is_refused_in_review_and_in_send() {
        use arcade_chain::params::*;
        for p in [&PEPECOIN_TEST, &DIGIBYTE_TEST, &LITECOIN_TEST, &PEPECOIN_REGTEST, &LITECOIN_REGTEST] {
            assert!(test_chain(p) && test_chains_only(p).is_ok(), "{}", p.key);
        }
        for p in [&PEPECOIN_MAIN, &DOGECOIN_MAIN, &DIGIBYTE_MAIN, &LITECOIN_MAIN, &BITCOIN_MAIN] {
            assert!(!test_chain(p), "{}", p.key);
            assert!(test_chains_only(p).unwrap_err().contains("test chains only"), "{}", p.key);
        }
        // The ARCADE chain: its testnet is a test chain, its main network is not.
        let arc = |test| arcade_arc::store::chain_params(if test { &arcade_arc::params::TESTNET } else { &arcade_arc::params::MAINNET }, &arcade_chain::Hash256::default());
        assert!(test_chain(arc(true)) && !test_chain(arc(false)));
        // Through the commands themselves, before anything is read or built: both kinds, review and send.
        let t = crate::sitesvc::tests::setup();
        for req in [
            json!({"chain": "pep", "kind": "pay", "to": "PbvihBLgz6cFJnhYscevB4n3o85faXPG7D", "amount": 100_000_000u64, "digest": "00"}),
            json!({"chain": "doge", "kind": "mint", "launch": format!("{}i0", "ab".repeat(32)), "digest": "00"}),
        ] {
            let e = review(&t.node, &req).unwrap_err();
            assert!(e.contains("test chains only") && e.contains("real coins"), "{e}");
            assert_eq!(send(&t.node, &req).unwrap_err(), e);
        }
    }

    #[test]
    fn a_launch_of_a_collection_the_record_lists_is_the_sites_own() {
        let l1 = format!("{}i0", "11".repeat(32));
        let l2 = format!("{}i0", "22".repeat(32));
        let items_a = format!("{}i0", "aa".repeat(32));
        let items_b = format!("{}i0", "bb".repeat(32));
        let items_x = format!("{}i0", "cc".repeat(32));
        let site = json!({"name": "nightmarket.dgb", "launch": l1, "collections": [items_a, items_b.to_uppercase()]});
        let said = |lid: &str, items: &str| {
            let mut c = vec![];
            launch_named(&site, lid, &json!({"items": items}), &mut c);
            c.iter().map(|x| format!("{} {}", x["level"].as_str().unwrap(), x["text"].as_str().unwrap())).collect::<Vec<_>>()
        };
        // The one launch the record names: as before.
        assert_eq!(said(&l1, &items_x), ["green The site's record names this launch."]);
        // Another launch, of a collection the record lists (case doesn't matter): the site's own too.
        assert_eq!(said(&l2, &items_a), ["green The site's record lists this launch's collection."]);
        assert_eq!(said(&l2, &items_b), ["green The site's record lists this launch's collection."]);
        // A launch of a collection the record doesn't list, or terms with no items table: someone else's.
        assert_eq!(said(&l2, &items_x), ["yellow The site's record doesn't name this launch: the page asks for someone else's."]);
        let mut c = vec![];
        launch_named(&site, &l2, &json!({}), &mut c);
        assert_eq!(c[0]["level"], "yellow");
        // A record with no collections (older records) and no launch: someone else's, as before.
        let mut c = vec![];
        launch_named(&json!({"name": "digi.dgb", "launch": null, "collections": null}), &l2, &json!({"items": items_a}), &mut c);
        assert_eq!(c[0]["level"], "yellow");
        // No site named at all: nothing said here (asker already says it).
        let mut c = vec![];
        launch_named(&json!(null), &l2, &json!({"items": items_a}), &mut c);
        assert!(c.is_empty());
    }

    #[test]
    fn send_refuses_what_differs_from_the_review_even_a_lower_fee() {
        let reviewed = json!({"chain": "peptest", "kind": "pay", "to": "nPayee", "amount": 500, "fee": 100,
            "outputs": [{"n": 0, "value": 500, "address": "nPayee", "what": "the payment"}, {"n": 1, "value": 400, "address": "nMine", "what": "change, back to this wallet"}]});
        let d = digest_of(&reviewed);
        assert_eq!(d.len(), 64);
        let req = |d: &str| json!({"chain": "peptest", "kind": "pay", "to": "nPayee", "amount": 500, "digest": d});
        assert!(same_as_reviewed(&req(&d), &reviewed).is_ok());
        assert!(same_as_reviewed(&req(&d.to_uppercase()), &reviewed).is_ok());
        // Words on the card aren't in it (they may be reworded); what is paid to whom is.
        let mut reworded = reviewed.clone();
        reworded["outputs"][0]["what"] = json!("the payment, in other words");
        reworded["checks"] = json!([check("green", "x")]);
        assert_eq!(digest_of(&reworded), d);
        // No digest: review first.
        assert!(same_as_reviewed(&json!({"chain": "peptest"}), &reviewed).unwrap_err().contains("digest required"));
        assert!(same_as_reviewed(&req(" "), &reviewed).unwrap_err().contains("digest required"));
        // Built again and different: a fee that rose, a fee that fell, another payee, amount, output, launch or price.
        let differs = |edit: &dyn Fn(&mut Value)| {
            let mut now = reviewed.clone();
            edit(&mut now);
            let e = same_as_reviewed(&req(&d), &now).unwrap_err();
            assert!(e.contains("Review it again"), "{e}");
        };
        differs(&|v| v["fee"] = json!(101));
        differs(&|v| v["fee"] = json!(99));
        differs(&|v| v["to"] = json!("nOther"));
        differs(&|v| v["amount"] = json!(501));
        differs(&|v| v["chain"] = json!("dgbtest"));
        differs(&|v| v["kind"] = json!("mint"));
        differs(&|v| v["outputs"][0]["address"] = json!("nOther"));
        differs(&|v| v["outputs"][1]["value"] = json!(399));
        differs(&|v| { v["outputs"].as_array_mut().unwrap().pop(); });
        differs(&|v| v["launch"] = json!("abi0"));
        differs(&|v| v["price"] = json!(7));
        differs(&|v| v["pay"] = json!("nOther"));
    }

    #[test]
    fn a_launch_says_red_when_a_mint_would_pay_and_not_count() {
        let t = json!({"supply": 10, "minted": 7, "per": 2, "start": 5, "end": 100});
        let level = |next, waiting, mine| {
            let mut c = Vec::new();
            launch_checks(&t, next, waiting, mine, &mut c);
            worst(&c)
        };
        assert_eq!(level(50, Some(0), Some(0)), "green");
        assert_eq!(level(50, Some(1), Some(1)), "yellow"); // some waiting, fewer than left
        assert_eq!(level(50, Some(3), Some(0)), "red"); // waiting >= left
        assert_eq!(level(4, Some(0), Some(0)), "red"); // not open yet
        assert_eq!(level(101, Some(0), Some(0)), "red"); // closed
        assert_eq!(level(50, Some(0), Some(2)), "red"); // at the per-address limit
        assert_eq!(level(50, None, None), "yellow"); // can't see the pool or count
        let sold = json!({"supply": 3, "minted": 3});
        let mut c = Vec::new();
        launch_checks(&sold, 1, Some(0), None, &mut c);
        assert_eq!(worst(&c), "red");
        // A launch with slots: waiting mints are double spends that never pay, so not red.
        let slots = json!({"supply": 10, "minted": 7, "slots": "ab"});
        let mut c = Vec::new();
        launch_checks(&slots, 1, Some(5), None, &mut c);
        assert_eq!(worst(&c), "yellow");
    }
}
