//! What a transaction says besides its payments, in plain words for the card a paired site's request shows
//! (crate::sitesign): an Arcade ledger message, an Omni payload (Litecoin, Bitcoin), a Dunes message, an ARCADE item, or
//! data in an OP_RETURN that this arcade can't read.
//!
//! The Arcade ledger and Omni go by *address*: a message counts as sent by the transaction's first input (or its largest
//! payer). So messages are read here with the ledger's own parsers, said in red when they give something away, and one of
//! this wallet's that can't be read is refused.

use crate::node::Node;
use crate::psbt::Psbt;
use arcade_chain::params::ChainParams;
use arcade_chain::Tx;
use arcade_ledger::aproto::AOp;
use arcade_ledger::engine::{self, Leg};
use arcade_ledger::extract::{self, Prevout};
use arcade_ledger::payload::{decode, Msg};
use arcade_ledger::repos::RepoOp;
use arcade_ledger::says::{card, note, plain, record, red, yellow, Said};
use arcade_ledger::script::{classify, op_return_data, pushes, ScriptKind};
use arcade_ledger::tags::{ExpiryOp, TagOp};
use arcade_msg::{envelope, public};
use serde_json::{json, Value};

/// How the address that signs stands to a message in the transaction.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// Its sender.
    Sender,
    /// Its sender, depending on the final order of the inputs (the signature leaves them open).
    Maybe,
    /// Another input's address is.
    Other,
}

/// What `ps` says besides its payments, for the address whose script is `mine`, as card lines [{level, text}]. `open`: a
/// signature of this wallet's leaves the inputs open (ANYONECANPAY), so who sends it isn't settled. Err: a message
/// this wallet would send that can't be read, so it isn't signed.
pub fn read(node: &Node, p: &'static ChainParams, ps: &Psbt, mine: &[u8], open: bool) -> Result<Vec<Value>, String> {
    let me = arcade_ledger::address::address_of(mine, p).ok_or("a broken pairing")?;
    let mut said = ledger(node, p, ps, &me, open)?;
    said.extend(omni(p, ps, mine, open)?);
    said.extend(dunes(node, p, &ps.tx));
    said.extend(other_data(p, &ps.tx));
    Ok(said.into_iter().map(|s| json!({"level": s.level, "text": s.text})).collect())
}

// ---------------- the Arcade ledger ----------------

fn role(p: &ChainParams, ps: &Psbt, me: &str, open: bool) -> Role {
    if open {
        return Role::Maybe;
    }
    let coins: Vec<Option<Prevout>> = (0..ps.inputs.len()).map(|i| ps.input(i).coin.map(|(value, script)| Prevout { value, script })).collect();
    let marker = extract::class_b_marker(p);
    let known: Option<Vec<Prevout>> = match extract::detect_class(&ps.tx, &marker, p) {
        // Its sender is the first input: the others needn't be known. The coin as the site names it will do: one of this
        // wallet's there would have to be signed too, on a card of its own. (Not for class B, whose sender is the largest
        // payer.)
        Some(extract::Class::C) => coins.first().cloned().flatten().or_else(|| ps.named_coin(0).map(|(value, script)| Prevout { value, script })).map(|first| std::iter::once(Some(first)).chain(coins.into_iter().skip(1)).map(|c| c.unwrap_or(Prevout { value: 0, script: vec![] })).collect()),
        _ => coins.into_iter().collect(),
    };
    match known.as_deref().and_then(|prev| extract::extract(&ps.tx, prev, p)) {
        Some(Ok(a)) if a.sender == me => Role::Sender,
        Some(Ok(_)) => Role::Other,
        // Unreadable, or an input whose coin the site didn't show: taken as this wallet's, and read as such.
        _ => Role::Maybe,
    }
}

fn ledger(node: &Node, p: &'static ChainParams, ps: &Psbt, me: &str, open: bool) -> Result<Vec<Said>, String> {
    let Some(as_mine) = extract::extract_as(&ps.tx, me, p) else { return Ok(vec![]) };
    let role = role(p, ps, me, open);
    let refuse = |why: String| format!("this transaction carries an Arcade ledger message from your address that this arcade can't read ({why}): not signed, as it can't say what the message does");
    let x = Words { node, p, me };
    if role == Role::Other {
        // Someone else's message. A swap and a bundle move things of whoever else signs, too.
        let d = decode(&arcade_ledger::extract::class_c_payload(&ps.tx)).ok();
        return Ok(match d.map(|d| d.msg) {
            Some(Msg::AnyData(d)) if d.len() >= 6 && &d[..4] == b"INSC" && matches!(d[5], 5 | 8) => x.insc(&d, None, role).map_err(refuse)?,
            _ => vec![others("an Arcade ledger message", ps)],
        });
    }
    let a = as_mine.map_err(|e| refuse(e.0.into()))?;
    let d = decode(&a.payload).map_err(|e| refuse(e.0))?;
    let to = a.reference.as_deref();
    let mut said = x.message(&d.msg, &a.payload, to, role).map_err(refuse)?;
    if role == Role::Maybe {
        said.insert(0, note("Carries an Arcade ledger message that can count as sent by your address:"));
    } else {
        said.insert(0, note("Carries an Arcade ledger message sent by your address:"));
    }
    Ok(said)
}

/// The line for a message that is another input's: in yellow where only the site says whose coin that input is.
fn others(what: &str, ps: &Psbt) -> Said {
    match ps.input(0).coin {
        Some(_) => note(format!("Carries {what} sent by another input's address, not by yours.")),
        None => yellow(format!("Carries {what} of the other side's, not yours: the site says the first coin is theirs (this arcade can't check that).")),
    }
}

/// Whether this arcade's own ledger of `p` is read up to its last block, so that finding nothing there means there is
/// nothing. (The tip first: a block that comes in between is no gap.) Nor does it while the chain itself is behind: right
/// after a start, or with newer headers here than blocks. (The ARCADE chain's blocks come whole: it has no best header,
/// and is current when it is as far as the arcades it is linked to.)
fn ledger_read(node: &Node, p: &ChainParams) -> bool {
    let arcade = crate::arcsvc::defined().is_some_and(|d| d.chain_no == p.chain_no);
    ledger_read_as(node, p, arcade.then(crate::arcsvc::ready))
}

/// [`ledger_read`], the ARCADE chain with whether it is as far as the others (None: a coin's chain).
pub(crate) fn ledger_read_as(node: &Node, p: &ChainParams, ready: Option<bool>) -> bool {
    let at_tip = node.chain.tip(p.chain_no).ok().flatten();
    let current = at_tip.as_ref().is_some_and(|t| {
        let last = node.chain.header(p.chain_no, &t.hash).ok().flatten();
        node.chain.best_header(p.chain_no).is_ok_and(|b| b.is_none_or(|b| b == t.hash))
            && last.is_some_and(|r| !arcade_chaindb::sync::days_old(r.header.time, 1))
    });
    let tip = at_tip.map(|t| t.height);
    let at = node.chain.indexed_to(p.chain_no, "ledger.v1").ok().flatten();
    current && ready != Some(false) && crate::pagechain::keeps_ledger(node, p) && at >= tip && !node.chain.index_redo(p.chain_no, "ledger.v1").unwrap_or(true)
}

struct Words<'a> {
    node: &'a Node,
    p: &'static ChainParams,
    me: &'a str,
}

type Lines = Result<Vec<Said>, String>;

impl Words<'_> {
    fn coins(&self, units: u64) -> String {
        format!("{} {}", arcade_ledger::amount::trimmed8(units), crate::explorer::unit(self.p))
    }

    /// `units` of token `pid`, by its name and number where this arcade keeps the ledger, else in base units.
    fn tokens(&self, pid: u32, units: u64) -> String {
        if pid == 0 {
            return self.coins(units);
        }
        match engine::property(&self.node.chain, self.p.chain_no, pid) {
            Ok(Some(pr)) => format!("{} {} (token #{pid})", arcade_ledger::amount::token_plain(engine::divisible(&pr), units), plain(pr["name"].as_str().unwrap_or("tokens"), 40)),
            _ => format!("{units} base units of token #{pid}"),
        }
    }

    fn token(&self, pid: u32) -> String {
        match engine::property(&self.node.chain, self.p.chain_no, pid) {
            Ok(Some(pr)) => format!("{} (token #{pid})", plain(pr["name"].as_str().unwrap_or("the token"), 40)),
            _ => format!("token #{pid}"),
        }
    }

    fn leg(&self, l: &Leg) -> String {
        match l.kind {
            1 => format!("inscription {}", l.txid),
            2 => self.tokens(l.pid, l.amount),
            _ => self.coins(l.amount),
        }
    }

    fn legs(&self, l: &[Leg]) -> String {
        l.iter().map(|l| self.leg(l)).collect::<Vec<_>>().join(", ")
    }

    fn to(&self, to: Option<&str>) -> String {
        match to {
            Some(a) if a == self.me => "this same address".into(),
            Some(a) => a.into(),
            None => "no address (it names none)".into(),
        }
    }

    fn message(&self, m: &Msg, payload: &[u8], to: Option<&str>, role: Role) -> Lines {
        // Something of this address's going to its own address gives nothing away.
        let gives = |text: String| if to == Some(self.me) { yellow(text) } else { red(text) };
        let to_ = self.to(to);
        Ok(vec![match m {
            Msg::SimpleSend { prop, amount } => gives(format!("Sends {} from your address to {to_}.", self.tokens(*prop, *amount))),
            Msg::SendAll { .. } => gives(format!("Sends ALL the tokens your address holds to {to_}.")),
            Msg::Trade { sale, sale_amount, want, want_amount } => red(format!("Puts {} of yours up for sale, for {} in all: anyone can take that price.", self.tokens(*sale, *sale_amount), self.tokens(*want, *want_amount))),
            Msg::CancelPrice { sale, want, .. } | Msg::CancelPair { sale, want } => yellow(format!("Cancels your orders selling {} for {}.", self.token(*sale), if *want == 0 { "coins".into() } else { self.token(*want) })),
            Msg::CancelEcosystem { .. } => yellow("Cancels your open orders."),
            Msg::Take { prop, amount, order } => yellow(format!("Takes {} from the order {}: you then owe its price.", self.tokens(*prop, *amount), hex::encode(order))),
            Msg::Issuance { name, managed, amount, ptype, .. } => yellow(format!("Creates a token named {}{}, issued by your address.", plain(name, 40), if *managed { String::new() } else { format!(" ({} of it)", arcade_ledger::amount::token_plain(*ptype == 2, *amount)) })),
            Msg::Grant { prop, amount } => gives(format!("Makes {} new and gives them to {}.", self.tokens(*prop, *amount), if to.is_none() { "you".into() } else { to_ })),
            Msg::Revoke { prop, amount } => red(format!("Destroys {} of yours for good.", self.tokens(*prop, *amount))),
            Msg::ChangeIssuer { prop } => gives(format!("Hands control of {} to {to_}: from then on they can make and destroy it.", self.token(*prop))),
            Msg::Activate { feature, .. } => yellow(format!("Switches a ledger feature ({feature}) on, if your address is the ledger's keeper.")),
            Msg::Deactivate { feature } => yellow(format!("Switches a ledger feature ({feature}) off, if your address is the ledger's keeper.")),
            Msg::Alert => yellow("Sends a ledger alert in your name."),
            Msg::NotImplemented => return Err("a kind of message it has no rule for".into()),
            Msg::AnyData(d) => return self.any_data(d, payload, to, role),
        }])
    }

    fn any_data(&self, d: &[u8], payload: &[u8], to: Option<&str>, role: Role) -> Lines {
        if let Some(op) = arcade_ledger::aproto::parse(payload) {
            return Ok(vec![self.aproto(op?)]);
        }
        if let Some(op) = arcade_ledger::repos::parse(payload) {
            return Ok(vec![repo(op?)]);
        }
        if let Some(op) = arcade_ledger::tags::parse(payload) {
            return Ok(vec![self.tag(op?, to)]);
        }
        if let Some(op) = arcade_ledger::tags::parse_expiry_op(payload) {
            return Ok(vec![match op? {
                ExpiryOp::CheckIn(t) => note(format!("Checks in for the name @{t}, which keeps it.")),
                ExpiryOp::Commit(_) => note("Makes a sealed commitment to claim an @name."),
            }]);
        }
        if d.starts_with(b"INSC") {
            return self.insc(d, to, role);
        }
        if d.starts_with(envelope::MAGIC) {
            return arcm(d).map(|s| vec![s]);
        }
        // The ledger reads any other data as nothing at all: another app's own record.
        Ok(vec![yellow(format!("A data record this arcade doesn't know ({}). The Arcade ledger does nothing with it.", shown(d)))])
    }

    fn tag(&self, op: TagOp, to: Option<&str>) -> Said {
        match op {
            TagOp::Transfer(t) if to == Some(self.me) => yellow(format!("Sends the name @{t} to this same address.")),
            TagOp::Transfer(t) => red(format!("Gives the name @{t} away to {}, for good. Payments to @{t} go there from then on.", self.to(to))),
            // An address holds one name: a claim lets go of the one it has.
            TagOp::Claim(t) => match crate::hometag::of_address_on(self.node, self.p, self.me) {
                Some(old) if old != t => red(format!("Claims the name @{t}, and gives up your name @{old} for good: anyone can claim it then.")),
                _ if ledger_read(self.node, self.p) => note(format!("Claims the name @{t} for your address.")),
                _ => yellow(format!("Claims the name @{t} for your address. A @name the address already holds on {} is given up by it.", self.p.name)),
            },
        }
    }

    fn aproto(&self, op: AOp) -> Said {
        let on = |t: &arcade_ledger::aproto::Target| format!("{} on {}", t.txid_hex(), t.chain);
        match op {
            AOp::Profile(v) => {
                let at: Vec<String> = v["a"].as_object().into_iter().flatten().map(|(c, a)| format!("{} {}", plain(c, 12), plain(a.as_str().unwrap_or(""), 100))).collect();
                let name = plain(v["n"].as_str().unwrap_or(""), 64);
                if at.is_empty() { yellow(format!("Replaces your public profile (name: {name}).")) } else { red(format!("Replaces your public profile (name: {name}) and names these addresses as yours, where people may pay you: {}.", at.join(", "))) }
            }
            AOp::Wallets { proofs, .. } if proofs.is_empty() => yellow("Clears the addresses on other coins proven as yours."),
            AOp::Wallets { proofs, .. } => red(format!("Proves these addresses on other coins as yours, so payments to your @name there go to them: {}. Check that each is yours.", proofs.iter().map(|w| format!("{} {}", w.coin, w.address)).collect::<Vec<_>>().join(", "))),
            AOp::Follow(t) => note(format!("Follows {}.", who(&t))),
            AOp::Unfollow(t) => note(format!("Unfollows {}.", who(&t))),
            AOp::Contact(..) => note("Keeps an address book entry of yours (sealed)."),
            AOp::ContactDel(_) => note("Removes an address book entry of yours."),
            AOp::Post(t) => note(format!("Posts in your name: “{}”", plain(&t, 300))),
            AOp::React(t, _) => note(format!("Likes or dislikes {} in your name.", on(&t))),
            AOp::Reply(t, x) => note(format!("Replies to {} in your name: “{}”", on(&t), plain(&x, 300))),
            AOp::Tip(t, _) => note(format!("Tips {}: every payment here to an address other than yours is the tip.", on(&t))),
            AOp::App { app, kind, .. } => note(format!("Writes a record of the app {app} ({kind}) in your name.")),
        }
    }

    /// The INSC kinds other than the names' (crate::tags reads those).
    fn insc(&self, d: &[u8], to: Option<&str>, role: Role) -> Lines {
        if d.len() < 6 || d[4] != 1 {
            return Err("an inscription record of another version".into());
        }
        let id = |at: usize| d.get(at..at + 32).map(hex::encode).ok_or("an inscription record cut short");
        match d[5] {
            1 => self.chunk(d),
            2 => {
                let text = format!("Gives your inscription {} to {}.", id(6)?, self.to(to));
                Ok(vec![if to == Some(self.me) { yellow(text) } else { red(text) }])
            }
            5 => {
                let (give, take, _) = engine::decode_swap(d)?;
                let (give, take) = (self.leg(&give), self.leg(&take));
                let mut v = Vec::new();
                if role != Role::Other {
                    v.push(red(format!("A swap: you give {give} and get {take}.")));
                }
                // The buyer is the first input that isn't the seller's.
                if role != Role::Sender {
                    v.push(red(format!("{}you give {take} and get {give}.", if role == Role::Other { "A swap: " } else { "Or, if the site's own coin goes first: " })));
                }
                Ok(v)
            }
            6 => {
                let (l, at) = engine::decode_leg(d, 38)?;
                if at != d.len() {
                    return Err("an offer with something after its price".into());
                }
                Ok(vec![yellow(format!("Offers {} of yours for the inscription {}.", self.leg(&l), id(6)?))])
            }
            7 if d.len() == 39 && d[38] == 0 => Ok(vec![yellow(format!("Takes your inscription {} off sale.", id(6)?))]),
            7 => {
                let (l, at) = engine::decode_leg(d, 38)?;
                if at != d.len() {
                    return Err("an ask with something after its price".into());
                }
                Ok(vec![red(format!("Puts your inscription {} up for sale at {}.", id(6)?, self.leg(&l)))])
            }
            8 => {
                let (a, b, give, take) = engine::decode_bundle(d)?;
                Ok(vec![if a == self.me {
                    red(format!("A trade: you give {} and get {}.", self.legs(&give), self.legs(&take)))
                } else if b == self.me {
                    red(format!("A trade: you give {} and get {}.", self.legs(&take), self.legs(&give)))
                } else {
                    note("A trade between two other addresses.")
                }])
            }
            n => Err(format!("an inscription record of kind {n}")),
        }
    }

    /// A piece of an inscription this address makes.
    fn chunk(&self, d: &[u8]) -> Lines {
        let more = d.get(14..16).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or("an inscription cut short")?;
        let len = d.get(16..18).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize).ok_or("an inscription cut short")?;
        let body = d.get(18..18 + len).ok_or("an inscription shorter than its own length field")?;
        let m = match engine::manifest(body) {
            Ok(m) if m.content.len() >= m.total as usize || more > 0 => m,
            // A later piece of a longer one, which can finish something this card can't show.
            _ => return Ok(vec![red("Adds a piece to an inscription in your name, and what the whole says can't be read from this piece. Only go on if you are inscribing something with this site.")]),
        };
        let whole = m.content.len() >= m.total as usize;
        let mut v = vec![note(format!("Inscribes {} bytes of {} in your name, for good{}.", m.total, plain(&m.ctype, 60), if whole { String::new() } else { format!(" (the first of {} pieces)", more as u32 + 1) }))];
        v.extend(card(&m.json));
        let content = &m.content[..m.content.len().min(m.total as usize)];
        match record(&m.ctype, content) {
            Some(s) => v.push(s),
            None if !whole => v.push(yellow("Only its beginning is in this transaction, so the rest isn't shown here.")),
            None => {}
        }
        if let Some(t) = text_of(content) {
            v.push(note(format!("It says: “{}”", plain(&t, 300))));
        }
        if !m.json.trim().is_empty() {
            v.push(note(format!("With this beside it: {}", plain(&m.json, 300))));
        }
        Ok(v)
    }
}

/// "@shoe", or a key hash as aproto writes one ("#<hex>").
fn who(t: &str) -> String {
    if t.starts_with('#') { t.to_string() } else { format!("@{t}") }
}

fn repo(op: RepoOp) -> Said {
    match op {
        RepoOp::Push { name, manifest } | RepoOp::PushOnto { name, manifest, .. } => red(format!("Puts other code in the repository {}, in your name (manifest {}).", plain(&name, 60), hex::encode(manifest))),
        RepoOp::Maintainer { name, add: true, tag } => red(format!("Lets @{} change the repository {}.", plain(&tag, 40), plain(&name, 60))),
        RepoOp::Maintainer { name, tag, .. } => yellow(format!("Takes @{} off the repository {}'s maintainers.", plain(&tag, 40), plain(&name, 60))),
        RepoOp::Fork { name, from } => note(format!("Forks the repository {} as {}.", plain(&from, 80), plain(&name, 60))),
        RepoOp::Open { name, .. } => note(format!("Opens an issue or a pull in {} in your name.", plain(&name, 60))),
        RepoOp::Comment { name, number, .. } => note(format!("Comments on #{number} of {} in your name.", plain(&name, 60))),
        RepoOp::State { name, number, state, .. } if state == arcade_ledger::repos::STATE_MERGED => red(format!("Merges #{number} into the repository {}: its code changes.", plain(&name, 60))),
        RepoOp::State { name, number, .. } => yellow(format!("Opens or closes #{number} of {}.", plain(&name, 60))),
    }
}

/// A message or feed record (arcm), written in this address's name.
fn arcm(d: &[u8]) -> Result<Said, String> {
    let (h, _) = envelope::Header::parse(d).ok_or("a message record of another version")?;
    let cut = || "a message record that doesn't read".to_string();
    Ok(match h.kind {
        envelope::SINGLE | envelope::CHUNK => yellow("Sends a private message in your name. It is sealed, so what it says can't be shown here."),
        envelope::API => yellow("Sends a sealed app message in your name. What it says can't be shown here."),
        envelope::KEY_ANNOUNCE => {
            let a = public::Announce::parse(d).ok_or_else(cut)?;
            red(format!("Replaces the key your private messages are sealed to ({}) and your messages name ({}): whoever holds that key reads what people write you from then on.", hex::encode(a.key), plain(&a.name, 64)))
        }
        envelope::GROUP => {
            let p = public::Post::parse(d).ok_or_else(cut)?;
            note(format!("Posts in your name in {}: “{}”{}", plain(&p.channel, 40), plain(&p.text, 300), if p.file.is_some() { " with a file" } else { "" }))
        }
        envelope::GROUP_CHUNK => yellow("Posts part of a longer post in your name; the whole isn't in this transaction."),
        envelope::FEED_ACT => {
            use public::Act;
            let a = public::FeedAct::parse(d).ok_or_else(cut)?;
            let of = a.target;
            let text = plain(&a.text, 300);
            match a.act {
                Act::Like | Act::Unlike | Act::Dislike | Act::Undislike => note(format!("Likes or dislikes the post {of} in your name.")),
                Act::Reply => note(format!("Replies to the post {of} in your name: “{text}”")),
                Act::Share => note(format!("Shares the post {of} in your name: “{text}”")),
                Act::Edit => yellow(format!("Changes your post {of} to: “{text}”")),
                Act::Delete => yellow(format!("Deletes your post {of}.")),
                Act::Tip | Act::TipToken => note(format!("Tips the post {of}.")),
                Act::Follow | Act::Unfollow => note("Follows or unfollows an account in your name."),
            }
        }
        envelope::RELEASE | envelope::INSTANCE | envelope::MESH => yellow("Announces an arcade server or a release in your name."),
        envelope::GAMESTATE | envelope::BROADCAST => note(format!("Writes an app's record in your name: {}", shown(&d[6..]))),
        n => return Err(format!("a message record of kind {n}")),
    })
}

// ---------------- Omni (Litecoin, Bitcoin) ----------------

const OMNI: &[u8] = b"omni";

/// The Exodus address, where Omni's older forms (class A and B) pay.
fn exodus(p: &ChainParams) -> Option<&'static str> {
    match p.key {
        "ltc" => Some("LTceXoduS2cetpWJSe47M25i5oKjEccN1h"),
        "btc" => Some("1EXoDusjGwvnjZUyKkxZ4UHEf77z6A5S4P"),
        _ => None,
    }
}

/// An Omni message (OmniLite's reading: every push of each OP_RETURN that starts with "omni", joined). Its sender is the
/// first input, as the Arcade ledger's.
fn omni(p: &'static ChainParams, ps: &Psbt, mine: &[u8], open: bool) -> Result<Vec<Said>, String> {
    if !matches!(p.key, "ltc" | "ltctest" | "ltcregtest" | "btc" | "btctest") {
        return Ok(vec![]);
    }
    let first = ps.inputs.first().and_then(|_| ps.input(0).coin.or_else(|| ps.named_coin(0)));
    let from_me = open || first.is_none_or(|(_, s)| s == mine);
    let addr = |s: &[u8]| arcade_ledger::address::wallet_address_of(s, p);
    let mut data: Option<Vec<u8>> = None;
    for o in &ps.tx.outputs {
        if let Some(d) = omni_data(&o.script_pubkey) {
            data.get_or_insert_with(Vec::new).extend_from_slice(&d);
        }
    }
    let ex = exodus(p);
    let to_exodus = ex.is_some() && ps.tx.outputs.iter().any(|o| addr(&o.script_pubkey).as_deref() == ex);
    let refuse = |why: &str| Err(format!("this transaction carries an Omni message from your address that this arcade can't read ({why}): not signed, as it can't say what the message does"));
    let Some(data) = data else {
        // Its older forms go by the largest payer, or carry the message in the amounts.
        if to_exodus && ps.tx.outputs.iter().any(|o| matches!(classify(&o.script_pubkey), ScriptKind::Multisig { .. })) {
            return refuse("one of its older forms");
        }
        return Ok(if to_exodus { vec![red("Pays Omni's Exodus address: Omni can read such a payment as sending tokens your address holds. Only go on if this is an Omni purchase you asked for.")] } else { vec![] });
    };
    if !from_me {
        return Ok(vec![others("an Omni message", ps)]);
    }
    // The recipient: the last output that isn't the sender's, one change output of the sender's left out.
    let me = addr(mine);
    let mut change = false;
    let mut to = None;
    for a in ps.tx.outputs.iter().rev().filter_map(|o| addr(&o.script_pubkey)).filter(|a| Some(a.as_str()) != ex) {
        if Some(&a) == me.as_ref() && !change {
            change = true;
            continue;
        }
        to = Some(a);
        break;
    }
    let to = to.or_else(|| me.clone()).unwrap_or_else(|| "no address".into());
    let gives = |t: String| if Some(&to) == me.as_ref() { yellow(t) } else { red(t) };
    let u = |at: usize, n: usize| data.get(at..at + n).map(|b| b.iter().fold(0u64, |v, x| v << 8 | *x as u64));
    let (Some(kind), prop, amount) = (u(2, 2), u(4, 4), u(8, 8)) else { return refuse("cut short") };
    // A token's amount is in its smallest units: this arcade doesn't know its decimals.
    let some = || prop.zip(amount).map(|(p, a)| format!("{a} base units of Omni token #{p}"));
    let token = || prop.map(|p| format!("Omni token #{p}"));
    let line = match kind {
        0 => some().map(|s| gives(format!("Sends {s} from your address to {to}."))),
        3 => some().map(|s| red(format!("Hands out {s} of yours to other holders."))),
        4 => u(4, 1).map(|_| gives(format!("Sends ALL the Omni tokens your address holds to {to}."))),
        5 => prop.zip(u(8, 8)).zip(u(16, 8)).map(|((p, a), b)| gives(format!("Sends your items {a} to {b} of Omni collection #{p} to {to}."))),
        20 => some().map(|s| red(format!("Puts {s} of yours up for sale."))),
        22 => some().map(|s| yellow(format!("Accepts an offer for {s}: you then owe its price."))),
        25 => some().map(|s| red(format!("Trades {s} of yours for another Omni token."))),
        26..=28 => Some(yellow("Cancels Omni trades of yours.")),
        50 | 51 | 54 => Some(yellow("Creates an Omni token issued by your address.")),
        53 => token().map(|t| yellow(format!("Closes the sale of {t}."))),
        55 => some().map(|s| gives(format!("Makes {s} new and gives them to {to}."))),
        56 => some().map(|s| red(format!("Destroys {s} of yours."))),
        70 => token().map(|t| gives(format!("Hands control of {t} to {to}."))),
        71 | 72 | 185 | 186 => token().map(|t| yellow(format!("Changes freezing for {t}."))),
        200 | 201 => Some(yellow("Writes data with Omni in your name.")),
        _ => return refuse(&format!("kind {kind}")),
    };
    match line {
        Some(l) => Ok(vec![note(if open { "Carries an Omni message that can count as sent by your address:" } else { "Carries an Omni message sent by your address:" }), l]),
        None => refuse("cut short"),
    }
}

/// An output's Omni bytes, when it is one.
fn omni_data(script: &[u8]) -> Option<Vec<u8>> {
    let all: Vec<u8> = (script.first() == Some(&0x6a)).then(|| pushes(&script[1..]).concat())?;
    all.strip_prefix(OMNI).map(<[u8]>::to_vec)
}

// ---------------- Dunes, and everything else ----------------

/// A Dunes message on Dogecoin moves dunes on the coins it spends (the card says in red which of those hold some).
fn dunes(node: &Node, p: &ChainParams, tx: &Tx) -> Vec<Said> {
    use arcade_ledger::dunes as d;
    if p.net != "doge" {
        return vec![];
    }
    let Some(s) = d::Dunestone::from_tx(tx) else { return vec![] };
    let name = |id: u128| d::entry(&node.chain, p.chain_no, id).map(|e| plain(&d::spaced_name(e.dune, e.spacers), 60)).unwrap_or_else(|| format!("dune {}", d::id_text(id)));
    let mut v = Vec::new();
    if s.cenotaph {
        v.push(red("Carries a broken Dunes message: every dune on the coins it spends is destroyed."));
    }
    if s.etching.is_some() {
        v.push(yellow("Creates a new dune."));
    }
    for e in s.edicts.iter().filter(|e| e.id != 0).take(20) {
        v.push(match d::claim(e.id) {
            Some(id) => note(format!("Mints {} (smallest units) of {} to output #{}.", e.amount, name(id), e.output)),
            None => yellow(format!("Moves {} (smallest units) of {} from the coins it spends to output #{}.", if e.amount == 0 { "all".to_string() } else { e.amount.to_string() }, name(e.id), e.output)),
        });
    }
    if s.edicts.len() > 20 {
        v.push(yellow(format!("… and {} more Dunes moves.", s.edicts.len() - 20)));
    }
    v
}

/// The data outputs nothing above reads: their text, or that they can't be read.
fn other_data(p: &ChainParams, tx: &Tx) -> Vec<Said> {
    let arcade = arcade_chain::params::ARCADE_CHAINS.iter().any(|(n, _)| *n == p.chain_no);
    let mut v = Vec::new();
    // Keys of a bare multisig can hold data. (The Arcade ledger's own form of that is read above.)
    let bare: Vec<String> = tx.outputs.iter().enumerate().filter(|(_, o)| matches!(classify(&o.script_pubkey), ScriptKind::Multisig { .. })).map(|(n, _)| format!("#{n}")).collect();
    if !bare.is_empty() && !(engine::runs_on(p) && extract::detect_class(tx, &extract::class_b_marker(p), p) == Some(extract::Class::B)) {
        v.push(yellow(format!("Pays a bare multisig (output {}{}): its keys may hold data this arcade can't read. Some token protocols move tokens that way.", bare[..bare.len().min(5)].join(", "), if bare.len() > 5 { ", …" } else { "" })));
    }
    for (n, o) in tx.outputs.iter().enumerate() {
        let s = &o.script_pubkey;
        if s.first() != Some(&0x6a) || s.len() == 1 {
            continue;
        }
        let first = op_return_data(s).unwrap_or(&[]);
        let omni = omni_data(s).is_some() && matches!(p.key, "ltc" | "ltctest" | "ltcregtest" | "btc" | "btctest");
        if first.starts_with(extract::MARKER) || omni {
            continue;
        }
        if p.net == "doge" && first == b"D" {
            if arcade_ledger::dunes::Dunestone::from_tx(tx).is_none() {
                v.push(yellow(format!("Output #{n} looks like a Dunes message, but this arcade can't read it.")));
            }
            continue;
        }
        if arcade {
            if let Some((ct, body)) = arcade_ledger::arcnames::inline(s) {
                v.push(record(&ct, &body).unwrap_or_else(|| note(format!("Output #{n} makes an item of {} in your name.", plain(&ct, 60)))));
                continue;
            }
            if first.starts_with(b"ablb") || first.starts_with(arcade_arc::blob::UPGRADE_MARKER) {
                v.push(note(format!("Output #{n} pays to store a file on the ARCADE chain.")));
                continue;
            }
        }
        if s.get(1) == Some(&0x5d) {
            v.push(yellow(format!("Output #{n} is a Runes message, which this arcade doesn't read: it moves runes on the coins being spent.")));
            continue;
        }
        let all = pushes(&s[1..]).concat();
        v.push(match text_of(&all) {
            Some(t) => note(format!("Output #{n} holds the text “{}”.", plain(&t, 300))),
            None => yellow(format!("Output #{n} holds data this arcade can't read ({}). Some token protocols move tokens that way.", shown(if all.is_empty() { &s[1..] } else { &all }))),
        });
    }
    v
}

/// Bytes as text, when they are readable text.
fn text_of(b: &[u8]) -> Option<String> {
    let t = std::str::from_utf8(b).ok()?.trim_end_matches('\0');
    (!t.is_empty() && !t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))).then(|| t.to_string())
}

/// Bytes as text, else as hex, cut to a line.
fn shown(b: &[u8]) -> String {
    match text_of(b) {
        Some(t) => format!("“{}”", plain(&t, 80)),
        None => format!("{}{}", hex::encode(&b[..b.len().min(40)]), if b.len() > 40 { "…" } else { "" }),
    }
}

// ---------------- where an inscription goes ----------------

/// Where the inscriptions on the coins signed here (`signed`: input numbers) go: the output that holds their place in the
/// transaction's value, counted from the first input as ord does. `open`: the site can add coins of its own (every input
/// signed ALL|ANYONECANPAY), so neither that nor the fee is settled. Not for a listing, whose one output is all it holds.
pub fn landing(node: &Node, p: &'static ChainParams, ps: &Psbt, signed: &[usize], mine: &[u8], open: bool) -> Vec<Value> {
    use arcade_wallet::tx::Utxo;
    let coins: Vec<(usize, Utxo)> = signed.iter().filter_map(|i| ps.input(*i).coin.map(|(value, script)| (*i, Utxo { outpoint: ps.input(*i).prevout, value, script }))).collect();
    let views = crate::ordsafe::views(node, p, &coins.iter().map(|c| c.1.clone()).collect::<Vec<_>>());
    let mut v = Vec::new();
    for ((i, coin), view) in coins.iter().zip(views) {
        let here = arcade_ledger::ord::on_coin_at(&node.chain, p, &coin.outpoint);
        // Only of what is known to carry one: the card's own line already warns of a coin nobody could tell about.
        if here.is_empty() && view.ord != crate::ordsafe::Held::Yes {
            continue;
        }
        // Known from another arcade only: at the coin's start, where nearly all of them sit.
        let places: Vec<(String, u64)> = if here.is_empty() { vec![("The inscription".into(), 0)] } else { here.iter().take(10).map(|(id, off, _)| (format!("Inscription {id}"), *off)).collect() };
        let before: Option<u64> = (0..*i).try_fold(0u64, |sum, j| sum.checked_add(ps.input(j).coin?.0));
        for (what, off) in places {
            let what = format!("{what} on input #{i}");
            v.push(match before {
                _ if open => yellow(format!("{what}: where it goes isn't settled. The site can add coins of its own before yours, and then another output gets it, or the fee takes it.")),
                None => yellow(format!("{what}: this arcade can't tell which output gets it, since the site didn't show every coin before yours.")),
                Some(b) => match output_at(&ps.tx, b.saturating_add(off)) {
                    Some(n) if ps.tx.outputs[n].script_pubkey == mine => note(format!("{what} goes to output #{n}, your own address.")),
                    Some(n) => red(format!("{what} goes to output #{n}, {}.", arcade_ledger::address::wallet_address_of(&ps.tx.outputs[n].script_pubkey, p).unwrap_or_else(|| "which isn't yours".into()))),
                    None => red(format!("{what} goes to no output: the fee takes it, and it is lost to you.")),
                },
            });
        }
        if here.len() > 10 {
            v.push(yellow(format!("… and {} more inscriptions on input #{i}.", here.len() - 10)));
        }
    }
    if open {
        v.push(note("The site can still add coins of its own to this transaction, so the fee can change. The outputs shown can't."));
    }
    v.into_iter().map(|s| json!({"level": s.level, "text": s.text})).collect()
}

/// The output that holds place `at` of a transaction's value (None: past them all, in the fee).
fn output_at(tx: &Tx, at: u64) -> Option<usize> {
    let mut end = 0u64;
    tx.outputs.iter().position(|o| {
        end = end.saturating_add(o.value);
        at < end
    })
}

// ---------------- what else a listing's address holds ----------------

/// A SINGLE|ANYONECANPAY signature covers one input and one output, not what else the address holds. Said in red when the
/// address is known to hold more (a name, tokens, ledger inscriptions), in yellow when that can't be told here.
pub fn listing(node: &Node, p: &'static ChainParams, mine: &[u8]) -> Option<Value> {
    let me = arcade_ledger::address::address_of(mine, p)?;
    let known = |what: String| red(format!("This address also holds {what}. This listing doesn't protect that, and you could lose it too. Move it to another address before you list."));
    let unsure = |what: &str| yellow(format!("If this address also holds {what}, this listing doesn't protect that, and you could lose it too (this arcade can't tell whether it does). Move it to another address before you list."));
    let s = if !engine::runs_on(p) {
        exodus(p)?;
        match crate::omnisvc::address_balances(node, p.key, &me) {
            Some(b) if b.is_empty() => return None,
            Some(_) => known("Omni tokens".into()),
            None => unsure("Omni tokens"),
        }
    } else {
        let c = p.chain_no;
        let mut held: Vec<String> = crate::hometag::of_address_on(node, p, &me).map(|t| format!("the name @{t}")).into_iter().collect();
        // (A ledger still being read, or behind, says nothing about what the address doesn't hold.)
        let kept = ledger_read(node, p);
        let rows = Some(()).filter(|_| crate::pagechain::keeps_ledger(node, p)).and_then(|_| node.chain.store(c).read(|r| r.scan_prefix(engine::INSCRIPTION, &arcade_store::KeyBuf::new().u16(c).done())).ok());
        let kept = kept && rows.is_some();
        if let Some(rows) = rows {
            if !engine::holdings(&node.chain, c, &me).is_empty() {
                held.push("ledger tokens".into());
            }
            if rows.iter().any(|(_, v)| serde_json::from_slice::<Value>(v).is_ok_and(|v| v["owner"] == me.as_str())) {
                held.push("ledger inscriptions".into());
            }
        }
        match (held.is_empty(), kept) {
            (false, _) => known(held.join(" and ")),
            (true, true) => return None,
            (true, false) => unsure(&format!("a @name, tokens or inscriptions on {}'s Arcade ledger", p.name)),
        }
    };
    Some(json!({"level": s.level, "text": s.text}))
}
