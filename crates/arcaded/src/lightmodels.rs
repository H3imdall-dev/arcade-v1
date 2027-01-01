//! Models for light clients: a browser linked to this arcade (lightsvc.rs) asks a model through it, so Kiko can answer in
//! the Arcade Browser and on phones, which run no models helper of their own.
//!
//! Off until the owner turns it on (`light.models {on: true}`): the answers are bought by this arcade's own models
//! helper (the Models app's, `chat_at`), from the credit its owner holds at the sellers, or are its owner's own model's.
//! Each browser is known by its proven @name (handlegate.rs), and the owner's limits hold: answers a day for one @name,
//! ARCADE a day for all of them together, and the longest answer. An answer counts from its start, and the most it may
//! cost is held from the day's ARCADE until its cost is known: only a model that fits in what is left is asked, so with 0
//! a day only free ones. Only Qwen4 35B and models of about that size or bigger answer ([`big`]), as in the window, unless
//! the owner allows smaller ones (`small: true`; not recommended). Nothing asked or answered is logged, or kept past [`KEEP`]; whoever runs the model reads it, as
//! with any ask.
//!
//! A model takes longer than a light question may, so an ask is a job: it is started, then looked at. Questions, as
//! `x` reads (`lc q {do: "x", cmd, req}`), so browsers of today can ask them:
//!
//!   model.list   {}                           {models: [{id, arcade, tag, state, small}], left, per_day, max_out}
//!   model.ask    {messages, model?, arcade?}  {job}: one at a time for a client; model absent: the ready, cheapest one
//!                                             (model and arcade: of model.list's). Or {error}: why not
//!   model.answer {job}                        {wait: seconds, so_far} while it is made (so_far: what is written of it, when the
//!                                             model's helper sends it in pieces), then {content, model, by, left} or {error},
//!                                             again for two minutes (a link may drop as it is sent)
//!   model.stop   {job}                        {stopped}: the client doesn't want it any more and may ask again
//!
//! A refusal is an error only when another of the browser's arcades should be asked instead: this one doesn't let browsers
//! ask, or has no such job. Any other is an answer ({error}), so a question isn't handed to one arcade after another.

use crate::node::Node;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// What a light client may ask as an `x` read beside the Explorer's.
pub const READS: &[&str] = &["model.list", "model.ask", "model.answer", "model.stop"];

const SETTING: &str = "light_models";
const USED: &str = "light_models_used";

/// The most a question may hold (its messages together, in bytes) and how many messages.
const MAX_TEXT: usize = 48 << 10;
const MAX_MESSAGES: usize = 40;
/// Answers being made for light clients at once.
const AT_ONCE: usize = 4;
/// Answers one @name may have running, whatever keys it asks with: stopped ones that are still winding down count.
const FOR_ONE: usize = 2;
/// How long one answer may take, how long it is kept for a client that hasn't fetched it, and for one that has.
const ANSWER_TIME: u64 = 240;
const KEEP: Duration = Duration::from_secs(600);
const AGAIN: Duration = Duration::from_secs(120);

struct Job {
    peer: String,
    tag: String,
    at: Instant,
    /// When its client was first given the finished answer.
    given: Option<Instant>,
    /// What is written of it so far.
    so_far: String,
    stopped: bool,
    done: Option<Result<Value, String>>,
}

/// The jobs, those past their time dropped.
fn jobs() -> MutexGuard<'static, HashMap<String, Job>> {
    static J: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    let mut j = J.get_or_init(Default::default).lock().unwrap();
    j.retain(|_, x| x.at.elapsed() < KEEP && x.given.is_none_or(|t| t.elapsed() < AGAIN));
    j
}

fn meta_get(node: &Node, k: &str) -> Value {
    node.app.store.read(|r| r.get(arcade_app::META, k.as_bytes())).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null)
}

fn meta_put(node: &Node, k: &str, v: &Value) -> Result<(), String> {
    node.app.store.write(|w| w.put(arcade_app::META, k.as_bytes(), v.to_string().as_bytes())).map_err(|e| e.to_string())
}

/// The owner's settings, each within its bounds whatever was stored.
#[derive(Debug, Clone, PartialEq)]
struct Rules {
    on: bool,
    /// Which model answers (empty: the ready, cheapest one on offer), and at which arcade.
    model: String,
    /// Whether models smaller than [`big`] ones may answer.
    small: bool,
    per_day: u64,
    arc_day: f64,
    max_out: u64,
}

impl Rules {
    fn of(v: &Value) -> Rules {
        Rules {
            on: v["on"] == true,
            model: v["model"].as_str().unwrap_or("").chars().take(200).collect(),
            small: v["small"] == true,
            per_day: v["per_day"].as_u64().unwrap_or(30).min(10_000),
            arc_day: v["arc_day"].as_f64().filter(|x| x.is_finite()).unwrap_or(1.0).clamp(0.0, 10_000.0),
            max_out: v["max_out"].as_u64().unwrap_or(700).clamp(50, 8_000),
        }
    }
    fn json(&self) -> Value {
        json!({"on": self.on, "model": self.model, "small": self.small, "per_day": self.per_day, "arc_day": self.arc_day, "max_out": self.max_out})
    }
}

/// Today's use: {day, arc, by: {tag: answers}}; another day's counts as none.
fn used_today(v: Value, day: u64) -> Value {
    if v["day"].as_u64() == Some(day) { v } else { json!({"day": day, "arc": 0.0, "by": {}}) }
}

fn today(node: &Node) -> Value {
    used_today(meta_get(node, USED), arcade_app::now() / 86_400)
}

/// Whether `tag` may have another answer: how many are left it today, or why not.
fn allowed(r: &Rules, used: &Value, tag: &str) -> Result<u64, String> {
    let had = used["by"][tag].as_u64().unwrap_or(0);
    if had >= r.per_day {
        return Err(format!("today's {} answers through this arcade are used: ask again tomorrow", r.per_day));
    }
    Ok(r.per_day - had)
}

/// ARCADE left of the day's for all browsers.
fn arc_left(r: &Rules, used: &Value) -> f64 {
    (r.arc_day - used["arc"].as_f64().unwrap_or(0.0)).max(0.0)
}

/// The messages as they go to the model: only role and text, within the limits.
fn clean(messages: &Value) -> Result<Vec<Value>, String> {
    let list = messages.as_array().filter(|a| !a.is_empty()).ok_or("messages required")?;
    if list.len() > MAX_MESSAGES {
        return Err(format!("at most {MAX_MESSAGES} messages"));
    }
    let mut size = 0;
    let mut out = Vec::new();
    for m in list {
        let role = m["role"].as_str().filter(|r| matches!(*r, "system" | "user" | "assistant")).ok_or("a message's role is system, user or assistant")?;
        let text = m["content"].as_str().ok_or("a message's content is text")?;
        size += text.len();
        if size > MAX_TEXT {
            return Err("the question is too long".into());
        }
        out.push(json!({"role": role, "content": text}));
    }
    Ok(out)
}

/// Whether a model is one Kiko answers with: of about Qwen4 35B's size or bigger, read from the name its seller gives it
/// (the smallest size named, "70b-distill-8b" is 8; a name that tells none counts as smaller). The window's rule too: kiko.js.
fn big(id: &str) -> bool {
    let id = id.split(['@', '+']).next().unwrap_or("").to_ascii_lowercase();
    let b = id.as_bytes();
    // "35b" standing alone: digits (and a dot within them) before a b, with no letter or digit on either side.
    let sizes = (0..b.len()).filter(|&i| b[i] == b'b' && !b.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)).filter_map(|i| {
        let from = b[..i].iter().rposition(|c| !c.is_ascii_digit() && *c != b'.').map_or(0, |p| p + 1);
        let alone = from == 0 || !b[from - 1].is_ascii_alphanumeric();
        (alone && from < i && b[from] != b'.' && b[i - 1] != b'.').then(|| id[from..i].parse::<f64>().ok())?
    });
    sizes.reduce(f64::min).is_some_and(|n| n >= 27.0)
}

/// A chat model on offer: its id, whose, its state, and its prices in ARCADE per million tokens in and out.
#[derive(Debug, Clone, PartialEq)]
struct Offer {
    id: String,
    arcade: String,
    tag: String,
    state: String,
    price: (f64, f64),
}

impl Offer {
    /// Whether the owner's `name` means it: a model, or a model@arcade (its @tag or its id, or that id's start).
    fn is(&self, name: &str) -> bool {
        name.strip_prefix(self.id.as_str()).is_some_and(|rest| {
            rest.is_empty() || rest.strip_prefix('@').is_some_and(|a| a == self.tag || a.len() >= 8 && self.arcade.starts_with(a))
        })
    }
    /// The most an answer may cost, in ARCADE: `size` tokens in, the longest answer out.
    fn most(&self, size: usize, max_out: u64) -> f64 {
        (self.price.0 * size as f64 + self.price.1 * max_out as f64) / 1e6
    }
}

/// The chat models on offer that may answer, ready ones first, then the bigger, then the cheapest. This arcade's own cost nothing here.
fn offers(node: &Node) -> Vec<Offer> {
    let list = crate::svcmesh::list_offers(node, &json!({"service": "models"})).unwrap_or(Value::Null);
    let arc = |v: &Value| v.as_f64().unwrap_or(0.0).max(0.0) / arcade_arc::params::COIN as f64;
    let mut out = Vec::new();
    for o in list.as_array().into_iter().flatten() {
        for m in o["offer"]["models"].as_array().into_iter().flatten() {
            let id = m["id"].as_str().unwrap_or("");
            if id.is_empty() || m["kind"].as_str().unwrap_or("chat") != "chat" || id.to_lowercase().contains("screen") {
                continue;
            }
            let one = |id: String, p: &Value| Offer {
                id,
                arcade: o["arcade"].as_str().unwrap_or("").into(),
                tag: o["tag"].as_str().unwrap_or("").into(),
                state: m["state"].as_str().unwrap_or("ready").into(),
                price: if o["here"] == true { (0.0, 0.0) } else { (arc(&p["in"]), arc(&p["out"])) },
            };
            out.push(one(id.into(), m));
            // (A layer on it is a model of its own to the helper, `model+layer`, at its own price.)
            out.extend(m["layers"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(|n| one(format!("{id}+{n}"), l))));
        }
    }
    out.sort_by(|a, b| (a.state != "ready").cmp(&(b.state != "ready")).then(big(&b.id).cmp(&big(&a.id))).then((a.price.0 + a.price.1).total_cmp(&(b.price.0 + b.price.1))));
    out
}

/// The offers that may answer a question of `size` tokens with `left` ARCADE left today, in their order. None though the
/// owner named a model: nobody offers it, and only their own helper may have it.
fn choice<'a>(r: &Rules, on: &'a [Offer], size: usize, left: f64) -> Result<Vec<&'a Offer>, String> {
    if !r.small && !r.model.is_empty() && !big(&r.model) {
        return Err("this arcade's owner chose a smaller model and hasn't allowed those: ask them to pick another in Options, Kiko".into());
    }
    let on: Vec<&Offer> = on.iter().filter(|o| r.small || big(&o.id)).collect();
    let named: Vec<&Offer> = on.iter().copied().filter(|o| r.model.is_empty() || o.is(&r.model)).collect();
    let fit: Vec<&Offer> = named.iter().copied().filter(|o| o.most(size, r.max_out) <= left).collect();
    if !fit.is_empty() || named.is_empty() {
        return Ok(fit);
    }
    Err(if r.arc_day == 0.0 {
        "this arcade's owner lets only free models answer, and there is none just now".into()
    } else {
        "this arcade's owner pays for only so many answers a day, and today's are used: ask again tomorrow".into()
    })
}

/// The owner's credit at each seller, as their models helper has it (None: it doesn't say).
fn credit(node: &Node) -> Option<HashMap<String, f64>> {
    let ask = json!({"to": "self", "service": "models", "body": {"what": "offers"}, "timeout": 5});
    let v = crate::svcmesh::ask_cmd(node, &ask, None).ok()?;
    Some(v["last"].as_array()?.iter().filter_map(|o| Some((o["seller"].as_str()?.to_string(), o["credit"].as_f64().unwrap_or(0.0)))).collect())
}

/// `light.models {on?, model?, small?, per_day?, arc_day?, max_out?}`: the owner's settings, and today's use.
pub fn api(node: &Node, req: &Value) -> Result<Value, String> {
    let mut v = Rules::of(&meta_get(node, SETTING)).json();
    let mut set = false;
    for k in ["on", "model", "small", "per_day", "arc_day", "max_out"] {
        if !req[k].is_null() {
            v[k] = req[k].clone();
            set = true;
        }
    }
    let r = Rules::of(&v);
    if set {
        meta_put(node, SETTING, &r.json())?;
    }
    let mut out = r.json();
    let used = today(node);
    out["today"] = json!({"arc": used["arc"], "answers": used["by"].as_object().map_or(0, |b| b.values().filter_map(|x| x.as_u64()).sum::<u64>()), "names": used["by"].as_object().map_or(0, |b| b.len())});
    Ok(out)
}

/// One question of light client `peer` ([`READS`]); its @name was proven (lightsvc::ask_once).
pub fn read(node: &Node, peer: &str, cmd: &str, req: &Value) -> Result<Value, String> {
    let r = Rules::of(&meta_get(node, SETTING));
    let tag = crate::handlegate::proven(peer).ok_or(crate::handlegate::NEED)?.to_lowercase();
    if !r.on {
        // (An error, so the browser asks its next arcade.)
        return Err("this arcade doesn't let browsers ask a model".into());
    }
    match cmd {
        "model.list" => {
            let (used, on) = (today(node), offers(node));
            let may = allowed(&r, &used, &tag).and_then(|n| Ok((n, choice(&r, &on, 0, arc_left(&r, &used))?)));
            let (left, fit, why) = may.map_or_else(|e| (0, Vec::new(), Some(e)), |(n, fit)| (n, fit, None));
            let models: Vec<Value> = fit.into_iter().take(40).map(|o| json!({"id": o.id, "arcade": o.arcade, "tag": o.tag, "state": o.state, "small": !big(&o.id)})).collect();
            Ok(json!({"models": models, "left": left, "why": why, "per_day": r.per_day, "max_out": r.max_out, "experimental": true}))
        }
        "model.ask" => Ok(ask(node, peer, &tag, &r, req).unwrap_or_else(|e| json!({"error": e}))),
        "model.answer" => {
            let id = req["job"].as_str().unwrap_or("");
            let mut j = jobs();
            // (Another client's job is as good as none: its answer is that client's.)
            let Some(x) = j.get_mut(id).filter(|x| x.peer == peer && !x.stopped) else { return Err("no such question here: ask again".into()) };
            let Some(done) = &x.done else { return Ok(json!({"wait": x.at.elapsed().as_secs(), "so_far": x.so_far})) };
            x.given.get_or_insert_with(Instant::now);
            Ok(done.clone().unwrap_or_else(|e| json!({"error": e})))
        }
        "model.stop" => {
            let id = req["job"].as_str().unwrap_or("");
            let mut j = jobs();
            // (An error: another of its arcades may be the one answering it.)
            let Some(x) = j.get_mut(id).filter(|x| x.peer == peer) else { return Err("no such question here".into()) };
            x.stopped = true;
            if x.done.is_some() {
                j.remove(id);
            }
            Ok(json!({"stopped": true}))
        }
        _ => Err("not a question about models".into()),
    }
}

/// Start an answer for `peer`, who proved @`tag`: {job}.
fn ask(node: &Node, peer: &str, tag: &str, r: &Rules, req: &Value) -> Result<Value, String> {
    let messages = clean(&req["messages"])?;
    let n = node.me.get().and_then(|w| w.upgrade()).ok_or("this arcade is still starting")?;
    allowed(r, &today(node), tag)?;
    let job = place(peer, tag)?;
    let (body, held) = begin(node, tag, r, req, messages).inspect_err(|_| {
        jobs().remove(&job);
    })?;
    let (id, name) = (job.clone(), tag.to_string());
    let started = std::thread::Builder::new().name("light model".into()).spawn(move || {
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(&n, &name, held, body, &id))).unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
        let mut j = jobs();
        if j.get(&id).is_some_and(|x| x.stopped) {
            j.remove(&id);
        } else if let Some(x) = j.get_mut(&id) {
            x.done = Some(ran);
        }
    });
    if started.is_err() {
        jobs().remove(&job);
        settle(node, tag, held, None)?;
        return Err("this arcade is too busy just now".into());
    }
    Ok(json!({"job": job}))
}

/// A place for an answer to `peer`, who proved @`tag`: the new job's id.
fn place(peer: &str, tag: &str) -> Result<String, String> {
    let mut j = jobs();
    let mine = j.values().filter(|x| x.done.is_none() && (x.tag == tag || x.peer == peer));
    if mine.clone().any(|x| x.peer == peer && !x.stopped) || mine.count() >= FOR_ONE {
        return Err("one question at a time: the last one is still being answered".into());
    }
    if j.values().filter(|x| x.done.is_none()).count() >= AT_ONCE {
        return Err("this arcade is busy with other browsers' questions: ask again in a minute".into());
    }
    // (Its stopped one still counts until it has ended.)
    j.retain(|_, x| x.peer != peer || x.done.is_none());
    let mut b = [0u8; 12];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut b);
    let id = hex::encode(b);
    j.insert(id.clone(), Job { peer: peer.into(), tag: tag.into(), at: Instant::now(), given: None, so_far: String::new(), stopped: false, done: None });
    Ok(id)
}

/// What is held of a day's ARCADE for an answer under way.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    day: u64,
    arc: f64,
}

/// One change of today's use at a time.
fn counting() -> MutexGuard<'static, ()> {
    static COUNT: Mutex<()> = Mutex::new(());
    COUNT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Choose the model for a question, count the answer for `tag` and hold the most it may cost: what to ask the models
/// helper, and what is held.
fn begin(node: &Node, tag: &str, r: &Rules, req: &Value, messages: Vec<Value>) -> Result<(Value, Held), String> {
    // (A token is at least a byte, and each message has a few around it.)
    let size = messages.iter().map(|m| m["content"].as_str().unwrap_or("").len() + 16).sum();
    let on = offers(node);
    let credit = if on.iter().any(|o| o.price != (0.0, 0.0)) { credit(node) } else { None };
    let _one = counting();
    let mut used = today(node);
    let had = r.per_day - allowed(r, &used, tag)?;
    let fit = choice(r, &on, size, arc_left(r, &used))?;
    let (model, seller, arc) = if fit.is_empty() && !r.model.is_empty() {
        // Nobody offers it: the owner's own server may still have it, for nothing.
        (r.model.clone(), node.id_hex(), 0.0)
    } else {
        // (Only from those model.list gives: a browser may not send the owner's credit to a dearer one.)
        let ask = |k: &str| req[k].as_str().filter(|x| r.model.is_empty() && !x.is_empty());
        let (want, at) = (ask("model"), ask("arcade"));
        // One the owner has credit at (or that needs none) before one that would only refuse.
        let paid = |o: &Offer| o.price == (0.0, 0.0) || credit.as_ref().is_none_or(|c| c.get(&o.arcade).is_some_and(|x| *x > 0.0));
        let o = fit.into_iter().filter(|o| want.is_none_or(|w| o.id == w) && at.is_none_or(|a| o.arcade == a)).min_by_key(|o| (o.state != "ready", !paid(o)))
            .ok_or(if want.is_some() || at.is_some() { "this arcade doesn't offer that model to browsers just now" } else { "no arcade offers a model good enough for this just now" })?;
        (o.id.clone(), o.arcade.clone(), o.most(size, r.max_out))
    };
    used["arc"] = json!(used["arc"].as_f64().unwrap_or(0.0) + arc);
    used["by"][tag] = json!(had + 1);
    meta_put(node, USED, &used)?;
    let body = json!({"what": "chat_at", "messages": messages, "max_tokens": r.max_out, "temperature": 0.3,
        "chat_template_kwargs": {"enable_thinking": false}, "model": model, "seller": seller});
    Ok((body, Held { day: used["day"].as_u64().unwrap_or(0), arc }))
}

/// An answer ended: what it cost in place of what was held for it, or, when there is none to pay for (`cost` None), both
/// given back. How many answers `tag` has left today.
fn settle(node: &Node, tag: &str, held: Held, cost: Option<f64>) -> Result<u64, String> {
    let _one = counting();
    let mut used = today(node);
    let same = used["day"].as_u64() == Some(held.day);
    let back = if same { held.arc } else { 0.0 };
    let arc = used["arc"].as_f64().unwrap_or(0.0) - back + cost.unwrap_or(0.0);
    // (In whole base units, so taking away what was added leaves nothing over.)
    used["arc"] = json!((arc.max(0.0) * 1e8).round() / 1e8);
    if same && cost.is_none() {
        used["by"][tag] = json!(used["by"][tag].as_u64().unwrap_or(0).saturating_sub(1));
    }
    meta_put(node, USED, &used)?;
    Ok(allowed(&Rules::of(&meta_get(node, SETTING)), &used, tag).unwrap_or(0))
}

/// A piece of the answer of `job`: added to what its client may read so far. Err once the client stopped it, which hangs
/// up on the helper.
fn piece(job: &str, ev: &Value) -> Result<(), String> {
    let mut j = jobs();
    let Some(x) = j.get_mut(job).filter(|x| !x.stopped) else { return Err("the browser stopped it".into()) };
    if let Some(d) = ev["delta"].as_str().filter(|d| x.so_far.len() + d.len() <= MAX_TEXT) {
        x.so_far.push_str(d);
    }
    Ok(())
}

/// Whether an ask ended without the seller's word on it: it may have been charged all the same.
fn no_word(e: &str) -> bool {
    e.contains("in time") || e.contains("the service stopped")
}

/// A helper's error as the browser is told it. (The seller's credit is between the owner and the seller.)
fn told(e: &str) -> String {
    if e.contains("credit") { "this arcade has no credit left at the arcade that runs the model".into() } else { cut(e, 300).into() }
}

/// `s`, at most `n` bytes of it.
fn cut(s: &str, mut n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// The answer, and its cost settled. An error costs nothing and isn't counted; one stopped halfway, or that ended with no
/// word from the seller, keeps what was held for it (asking and stopping over and over is no way round the day's limits).
fn answer(node: &Node, tag: &str, held: Held, body: Value, job: &str) -> Result<Value, String> {
    let model = body["model"].clone();
    let ask = json!({"to": "self", "service": "models", "body": body, "timeout": ANSWER_TIME});
    let ran = crate::svcmesh::ask_cmd(node, &ask, Some(&mut |v: Value| piece(job, &v["ev"])));
    let last = match ran {
        Ok(v) => v["last"].clone(),
        Err(e) => {
            if !no_word(&e) && !jobs().get(job).is_some_and(|x| x.stopped) {
                settle(node, tag, held, None)?;
            }
            return Err(told(&e));
        }
    };
    if let Some(e) = last["error"].as_str() {
        settle(node, tag, held, None)?;
        return Err(told(e));
    }
    let cost = last["cost"].as_f64().or_else(|| last["cost"].as_str().and_then(|s| s.parse().ok())).filter(|c| c.is_finite() && *c > 0.0).unwrap_or(0.0);
    let left = settle(node, tag, held, Some(cost))?;
    let by = last["seller"].as_str().and_then(|s| offers(node).into_iter().find(|o| o.arcade == s)).map(|o| o.tag).unwrap_or_default();
    let model = last["model"].as_str().map_or(model, |m| json!(cut(m, 200)));
    Ok(json!({"content": cut(last["content"].as_str().unwrap_or(""), MAX_TEXT).trim(), "model": model, "by": by, "left": left}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test with jobs at a time: they share the places.
    fn one() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn it_is_off_until_turned_on_and_every_limit_has_a_bound() {
        let r = Rules::of(&Value::Null);
        assert!(!r.on);
        assert_eq!((r.per_day, r.arc_day, r.max_out), (30, 1.0, 700));
        let r = Rules::of(&json!({"on": true, "per_day": 1u64 << 40, "arc_day": -3.0, "max_out": 1}));
        assert_eq!((r.on, r.per_day, r.arc_day, r.max_out), (true, 10_000, 0.0, 50));
        assert_eq!(Rules::of(&r.json()), r);
    }

    /// The same names as in tests/kiko_models.js: the window and the arcade must agree.
    #[test]
    fn only_models_of_qwen4s_size_or_bigger_count_as_big() {
        for id in ["qwen4-35b-a3b", "qwen4-35b-a3b-heretic", "Qwen4-35B-A3B-Q4_K_M", "gemma3:27b", "llama-3.3-70b-instruct", "gpt-oss-120b", "qwen4-35b-a3b+layer-3b", "qwen4-35b-a3b@f1", "gemma-3-27b.gguf"] {
            assert!(big(id), "{id}");
        }
        for id in ["", "qwen3-0.6b", "jev-style-0.8b-decision", "qwen3.5-9b", "gpt-oss-20b", "llama-70b-distill-8b", "a35b", "x7b", "fair-model", "35", "qwen4", "b", "infb", "nanb", "1e3b", ".35b", "1.2.35b", "35bit"] {
            assert!(!big(id), "{id}");
        }
        assert!(!Rules::of(&json!({"on": true})).small, "smaller ones are off until allowed");
    }

    #[test]
    fn a_name_and_the_whole_day_have_their_limits() {
        let r = Rules::of(&json!({"on": true, "per_day": 2, "arc_day": 0.5}));
        let day = |arc: f64, n: u64| json!({"day": 7, "arc": arc, "by": {"beet": n}});
        assert_eq!(allowed(&r, &day(0.0, 0), "beet"), Ok(2));
        assert_eq!(allowed(&r, &day(0.4, 1), "beet"), Ok(1));
        assert!(allowed(&r, &day(0.0, 2), "beet").unwrap_err().contains("2 answers"));
        assert_eq!(allowed(&r, &day(0.0, 2), "leek"), Ok(2));
        assert_eq!((arc_left(&r, &day(0.4, 1)) * 10.0).round(), 1.0);
        assert_eq!(arc_left(&r, &day(0.7, 1)), 0.0);
        // Another day starts again.
        assert_eq!(allowed(&r, &used_today(day(0.5, 2), 8), "beet"), Ok(2));
    }

    #[test]
    fn only_a_model_that_fits_in_what_is_left_is_asked() {
        let offer = |id: &str, tag: &str, price: (f64, f64)| Offer { id: id.into(), arcade: tag.repeat(8), tag: tag.into(), state: "ready".into(), price };
        let on = [offer("free", "leek", (0.0, 0.0)), offer("m", "beet", (1.0, 2.0)), offer("m", "kale", (1000.0, 1000.0))];
        let ids = |r: &Rules, size: usize, left: f64| choice(r, &on, size, left).map(|v| v.iter().map(|o| o.tag.clone()).collect::<Vec<_>>());
        let r = Rules::of(&json!({"on": true, "small": true, "arc_day": 1.0, "max_out": 1000}));
        // 1000 tokens out at 2 a million, and the question at 1 a million.
        assert!((on[1].most(3000, 1000) - 0.005).abs() < 1e-12);
        assert_eq!(ids(&r, 0, 2.0).unwrap(), ["leek", "beet", "kale"]);
        assert_eq!(ids(&r, 0, 0.5).unwrap(), ["leek", "beet"]);
        assert_eq!(ids(&r, 3000, 0.004).unwrap(), ["leek"], "the question's size counts");
        assert_eq!(ids(&r, 0, 0.0).unwrap(), ["leek"], "a free one still answers when the day's ARCADE is used");
        // The one the owner named, at any arcade or at one.
        let named = |m: &str| Rules { model: m.into(), ..r.clone() };
        assert_eq!(ids(&named("m"), 0, 0.5).unwrap(), ["beet"]);
        assert_eq!(ids(&named("m@kale"), 0, 2.0).unwrap(), ["kale"]);
        assert_eq!(ids(&named(&format!("m@{}", "beet".repeat(8))), 0, 2.0).unwrap(), ["beet"]);
        assert!(ids(&named("m"), 0, 0.0).unwrap_err().contains("are used"));
        assert!(ids(&Rules { arc_day: 0.0, ..named("m") }, 0, 0.0).unwrap_err().contains("only free models"));
        assert!(ids(&named("mine"), 0, 0.0).unwrap().is_empty(), "only the owner's own helper may have it");
        // Smaller ones only when the owner allows them, also one they named.
        let on = [offer("qwen3-0.6b", "leek", (0.0, 0.0)), offer("qwen4-35b-a3b", "beet", (1.0, 2.0))];
        let ids = |r: &Rules| choice(r, &on, 0, 1.0).map(|v| v.iter().map(|o| o.tag.clone()).collect::<Vec<_>>());
        let not = Rules { small: false, ..r.clone() };
        assert_eq!(ids(&not).unwrap(), ["beet"]);
        assert_eq!(ids(&r).unwrap(), ["leek", "beet"]);
        assert_eq!(ids(&Rules { model: "qwen4-35b-a3b".into(), ..not.clone() }).unwrap(), ["beet"]);
        assert!(ids(&Rules { model: "qwen3-0.6b@leek".into(), ..not.clone() }).unwrap_err().contains("smaller model"));
        assert!(ids(&Rules { model: "mine".into(), ..not }).is_err(), "a name that doesn't tell its size");
    }

    /// Questions through a made-up models helper, as light clients ask them.
    #[test]
    fn answers_are_bought_within_the_owners_limits() {
        use std::sync::mpsc;
        let _one = one();
        let node = &crate::sitesvc::tests::shared().node;
        let wait = Duration::from_secs(20);
        let (tx, rx) = mpsc::channel();
        let gen = crate::svcmesh::test_attach("models", tx);
        let (dear, fair) = ("d1".repeat(32), "f1".repeat(32));
        let coin = arcade_arc::params::COIN;
        let sell = |who: &str, tag: &str, model: &str, price: u64| crate::svcmesh::test_offer("models", who, tag, json!({"models": [{"id": model, "in": price, "out": price, "state": "ready"}]}));
        sell(&dear, "dear", "dear-model", 100_000 * coin);
        sell(&fair, "fair", "fair-model", 100 * coin);
        api(node, &json!({"on": true, "model": "", "small": true, "per_day": 30, "arc_day": 1.0, "max_out": 1000})).unwrap();
        for (peer, tag) in [("lm-a", "Beet"), ("lm-b", "beet"), ("lm-c", "beet"), ("lm-d", "leek")] {
            crate::handlegate::set_proven(peer, tag);
        }
        let q = |peer: &str, cmd: &str, req: Value| read(node, peer, cmd, &req);
        let hi = json!({"messages": [{"role": "user", "content": "hi"}]});
        let out = |id: u64, line: Value| {
            let mut l = line;
            l["id"] = json!(id);
            crate::svcmesh::test_out("models", gen, &l)
        };
        // The helper's next chat: its id and body (asked for its offers on the way, it says what credit there is).
        let next = |rx: &mpsc::Receiver<Value>| loop {
            let v = rx.recv_timeout(wait).expect("asked in time")["in"].clone();
            let id = v["id"].as_u64().unwrap();
            if v["body"]["what"] == "offers" {
                out(id, json!({"end": true, "ev": [{"seller": fair, "credit": 5.0}, {"seller": dear, "credit": 5.0}]})).unwrap();
                continue;
            }
            return (id, v["body"].clone());
        };
        let ask = |peer: &str, req: &Value| {
            std::thread::scope(|sc| {
                let h = sc.spawn(|| q(peer, "model.ask", req.clone()).unwrap());
                let got = next(&rx);
                (h.join().unwrap()["job"].as_str().expect("a job").to_string(), got)
            })
        };
        let refused = |peer: &str, req: &Value| {
            std::thread::scope(|sc| {
                let h = sc.spawn(|| q(peer, "model.ask", req.clone()).unwrap());
                while !h.is_finished() {
                    if let Ok(v) = rx.recv_timeout(Duration::from_millis(20)) {
                        assert_eq!(v["in"]["body"]["what"], "offers", "no model is asked");
                        out(v["in"]["id"].as_u64().unwrap(), json!({"end": true, "ev": []})).unwrap();
                    }
                }
                h.join().unwrap()["error"].as_str().expect("refused as an answer").to_string()
            })
        };
        let answered = |peer: &str, job: &str| {
            let end = Instant::now() + wait;
            loop {
                let a = q(peer, "model.answer", json!({"job": job})).unwrap();
                if a["wait"].is_null() {
                    return a;
                }
                assert!(Instant::now() < end, "answered in time");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let arc = || api(node, &json!({})).unwrap()["today"]["arc"].as_f64().unwrap();
        let had = |tag: &str| today(node)["by"][tag].as_u64().unwrap_or(0);
        let ended = |job: &str| {
            let end = Instant::now() + wait;
            while jobs().contains_key(job) {
                assert!(Instant::now() < end, "ended in time");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        // The dear one is neither listed nor sold, whatever a browser asks for.
        let list = q("lm-a", "model.list", json!({})).unwrap();
        assert_eq!(list["models"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect::<Vec<_>>(), ["fair-model"]);
        let mut want = hi.clone();
        want["model"] = json!("dear-model");
        assert!(refused("lm-a", &want).contains("doesn't offer that model"));
        assert_eq!((had("beet"), arc()), (0, 0.0));

        // The most it may cost is held as it starts (18 tokens in, 1000 out at 100 a million), and what it cost at its end.
        let (job, (id, body)) = ask("lm-a", &hi);
        assert_eq!((body["model"].as_str(), body["seller"].as_str(), body["max_tokens"].as_u64()), (Some("fair-model"), Some(fair.as_str()), Some(1000)));
        assert!((arc() - 0.1018).abs() < 1e-9, "{}", arc());
        assert_eq!(had("beet"), 1, "counted as it starts");
        assert!(q("lm-a", "model.ask", hi.clone()).unwrap()["error"].as_str().unwrap().contains("one question at a time"));
        let long = "\u{e9}".repeat(MAX_TEXT);
        out(id, json!({"end": true, "ev": {"content": long, "model": "fair-model", "seller": fair, "cost": 0.02}})).unwrap();
        let a = answered("lm-a", &job);
        assert_eq!((a["by"].as_str(), a["left"].as_u64()), (Some("fair"), Some(29)));
        assert_eq!(a["content"].as_str().unwrap().len(), MAX_TEXT, "never more than a question may hold");
        assert_eq!(arc(), 0.02);
        // Again, for a link that dropped as it was sent; to nobody else, and not for long.
        assert_eq!(answered("lm-a", &job), a);
        assert!(q("lm-b", "model.answer", json!({"job": job})).is_err());
        if let Some(t) = Instant::now().checked_sub(AGAIN) {
            jobs().get_mut(&job).unwrap().given = Some(t);
            assert!(q("lm-a", "model.answer", json!({"job": job})).is_err());
        }

        // Stopped: what was held stays, and it stays counted. One @name has two places, whatever keys it comes with.
        let (one, (first, _)) = ask("lm-a", &hi);
        assert_eq!(q("lm-a", "model.stop", json!({"job": one})).unwrap()["stopped"], true);
        let (two, (second, _)) = ask("lm-b", &hi);
        assert!(refused("lm-c", &hi).contains("one question at a time"));
        assert!(q("lm-d", "model.stop", json!({"job": two})).is_err(), "not its own: its browser asks its other arcades");
        let _ = out(first, json!({"ev": {"delta": "On"}}));
        ended(&one);
        assert!((arc() - 0.2236).abs() < 1e-9, "{}", arc());
        // An error costs nothing and isn't counted.
        out(second, json!({"err": "not enough credit: 0.00001 ARCADE left here"})).unwrap();
        let e = answered("lm-b", &two);
        assert!(e["error"].as_str().unwrap().contains("no credit left") && !e["error"].as_str().unwrap().contains("0.00001"));
        assert!((arc() - 0.1218).abs() < 1e-9, "{}", arc());
        assert_eq!(had("beet"), 2);

        // Asking and stopping over and over ends at the day's ARCADE.
        let mut asked = 0;
        while arc() < 0.9 {
            let (job, (id, _)) = ask("lm-d", &hi);
            q("lm-d", "model.stop", json!({"job": job})).unwrap();
            let _ = out(id, json!({"ev": {"delta": "x"}}));
            ended(&job);
            asked += 1;
            assert!(asked < 12, "the day's ARCADE rises");
        }
        assert!(refused("lm-d", &hi).contains("are used"));
        // With 0 a day only a free one is asked.
        api(node, &json!({"arc_day": 0.0})).unwrap();
        assert!(refused("lm-d", &hi).contains("only free models"));
        let kind = "e1".repeat(32);
        sell(&kind, "kind", "free-model", 0);
        let (job, (id, body)) = ask("lm-d", &hi);
        assert_eq!(body["seller"], json!(kind));
        out(id, json!({"end": true, "ev": {"content": " Hi. ", "seller": kind, "cost": 0}})).unwrap();
        assert_eq!(answered("lm-d", &job)["content"], "Hi.");
        // Off: an error, so its browser asks its next arcade.
        api(node, &json!({"on": false})).unwrap();
        assert!(q("lm-d", "model.ask", hi.clone()).unwrap_err().contains("doesn't let browsers"));
        for who in [&dear, &fair, &kind] {
            crate::svcmesh::test_offer("models", who, "", Value::Null);
        }
        crate::svcmesh::test_detach("models", gen);
    }

    #[test]
    fn an_answer_grows_until_its_client_stops_it() {
        let _one = one();
        let job = |peer: &str| Job { peer: peer.into(), tag: "t".into(), at: Instant::now(), given: None, so_far: String::new(), stopped: false, done: None };
        jobs().insert("t-grow".into(), job("t-peer"));
        piece("t-grow", &json!({"delta": "Open "})).unwrap();
        piece("t-grow", &json!({"queued": 1})).unwrap();
        piece("t-grow", &json!({"delta": "the wallet"})).unwrap();
        assert_eq!(jobs()["t-grow"].so_far, "Open the wallet");
        // Never more than a question may hold, however much a helper sends.
        piece("t-grow", &json!({"delta": "x".repeat(MAX_TEXT)})).unwrap();
        assert_eq!(jobs()["t-grow"].so_far, "Open the wallet");
        jobs().get_mut("t-grow").unwrap().stopped = true;
        assert!(piece("t-grow", &json!({"delta": "."})).is_err());
        jobs().remove("t-grow");
        assert!(piece("t-grow", &json!({"delta": "."})).is_err());
    }

    #[test]
    fn only_roles_and_text_go_to_the_model() {
        let ok = clean(&json!([{"role": "system", "content": "a", "tools": 1}, {"role": "user", "content": "b"}])).unwrap();
        assert_eq!(ok, vec![json!({"role": "system", "content": "a"}), json!({"role": "user", "content": "b"})]);
        assert!(clean(&json!([])).is_err());
        assert!(clean(&json!([{"role": "tool", "content": "x"}])).is_err());
        assert!(clean(&json!([{"role": "user", "content": [{"type": "image_url"}]}])).is_err());
        assert!(clean(&json!([{"role": "user", "content": "x".repeat(MAX_TEXT + 1)}])).is_err());
        assert!(clean(&Value::Array(vec![json!({"role": "user", "content": "x"}); MAX_MESSAGES + 1])).is_err());
    }
}
