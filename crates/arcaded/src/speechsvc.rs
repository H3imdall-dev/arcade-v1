//! Speech to text for Kiko (the window's helper): the person talks, and what they said comes back as text for them to
//! read and send themselves. Off until the person switches it on (dist/kiko-voice.js).
//!
//! The arcade has no speech model of its own. The operator can name a program of theirs that has one, by the address of
//! its OpenAI-style API (`POST <url>/audio/transcriptions`: whisper.cpp's server, faster-whisper servers, LocalAI,
//! vLLM). A recording goes to that address and nowhere else: not to the mesh, not to a chain, and neither it nor the
//! text is kept or logged here. Outside this computer and the home network the address must be https.
//!
//! These are the window's commands (Perm::Local; the address: Perm::Admin). No page, app or API key records anything.

use crate::node::Node;
use base64::Engine as _;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Duration;

const KEY: &[u8] = b"speech:cfg";
/// A minute of what the window records (16 kHz, one channel, 16 bits: 1.92 MB) with room to spare.
const MAX_AUDIO: usize = 2_200_000;
/// What Kiko's box takes.
const MAX_TEXT: usize = 2000;
/// One recording at a time: the program behind the address is one computer's.
static ONE: Mutex<()> = Mutex::new(());

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Cfg {
    url: String,
    model: String,
    key: String,
}

fn load(node: &Node) -> Cfg {
    node.app.store.read(|r| r.get(arcade_app::META, KEY)).ok().flatten().and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()
}

/// The host of an http(s) address, lower case, without its port.
fn host_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"))?;
    let auth = rest.split(['/', '?', '#']).next()?;
    if auth.contains('@') {
        return None;
    }
    let host = match auth.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => auth.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// This computer or the home network.
fn near(host: &str) -> bool {
    use std::net::IpAddr;
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".lan") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Ok(IpAddr::V6(a)) => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80,
        Err(_) => false,
    }
}

fn check(url: &str) -> Result<(), String> {
    let host = host_of(url).ok_or("url: your speech program's OpenAI-style address, e.g. http://127.0.0.1:8080/v1")?;
    if url.starts_with("http://") && !near(&host) {
        return Err(format!("{host} isn't on this computer or your home network: use an https address, so nobody on the way hears you"));
    }
    Ok(())
}

fn status(node: &Node) -> Value {
    let c = load(node);
    json!({"set": !c.url.is_empty(), "url": c.url, "model": c.model, "has_key": !c.key.is_empty(),
           "near": host_of(&c.url).is_some_and(|h| near(&h))})
}

fn set(node: &Node, req: &Value) -> Result<Value, String> {
    let mut c = load(node);
    if let Some(u) = req["url"].as_str() {
        let u = u.trim().trim_end_matches('/');
        if !u.is_empty() {
            check(u)?;
        }
        // The key was given for the program it was set with: another address starts without one.
        if c.url != u {
            c.key.clear();
        }
        c.url = u.to_string();
    }
    if let Some(m) = req["model"].as_str() {
        c.model = m.trim().chars().filter(|x| !x.is_control()).take(200).collect();
    }
    if let Some(k) = req["key"].as_str() {
        c.key = k.trim().chars().filter(|x| !x.is_control()).take(500).collect();
    }
    let v = serde_json::to_vec(&c).map_err(|e| e.to_string())?;
    node.app.store.write(|w| w.put(arcade_app::META, KEY, &v)).map_err(|e| e.to_string())?;
    Ok(status(node))
}

/// The two-letter language of a tag such as "en-US"; "" when it is none.
fn lang_of(tag: &str) -> String {
    let l: String = tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    if (2..=3).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_lowercase()) { l } else { String::new() }
}

/// The recording and its fields as multipart/form-data: (content type, body).
fn form(audio: &[u8], model: &str, lang: &str) -> (String, Vec<u8>) {
    let mut n = 0u32;
    let edge = loop {
        let e = format!("arcade-speech-{n}-{:016x}", audio.len() as u64 ^ 0x9e37_79b9_7f4a_7c15);
        if !audio.windows(e.len()).any(|w| w == e.as_bytes()) {
            break e;
        }
        n += 1;
    };
    let mut b = Vec::with_capacity(audio.len() + 600);
    let mut field = |name: &str, v: &str| b.extend_from_slice(format!("--{edge}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{v}\r\n").as_bytes());
    field("model", if model.is_empty() { "whisper-1" } else { model });
    field("response_format", "json");
    if !lang.is_empty() {
        field("language", lang);
    }
    b.extend_from_slice(format!("--{edge}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    b.extend_from_slice(audio);
    b.extend_from_slice(format!("\r\n--{edge}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={edge}"), b)
}

/// What was heard as one line of plain text.
fn tidy(t: &str) -> String {
    let t: String = t.chars().map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c }).collect();
    t.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().take(MAX_TEXT).collect()
}

fn hear(node: &Node, req: &Value) -> Result<Value, String> {
    let c = load(node);
    if c.url.is_empty() {
        return Err("no speech program is set: Options, Kiko, Talk to her".into());
    }
    let b64 = req["audio"].as_str().ok_or("audio required (a WAV recording in base64)")?;
    if b64.len() > MAX_AUDIO / 3 * 4 + 8 {
        return Err("that recording is too long: at most a minute at a time".into());
    }
    let audio = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| "audio: not base64")?;
    if audio.len() < 44 || &audio[..4] != b"RIFF" || &audio[8..12] != b"WAVE" {
        return Err("audio: not a WAV recording".into());
    }
    let _one = ONE.try_lock().map_err(|_| "it is still writing down the last recording: try again in a moment")?;
    let (kind, body) = form(&audio, &c.model, &lang_of(req["lang"].as_str().unwrap_or("")));
    // No redirects: the recording goes to the address that was set and to no other.
    let agent = ureq::AgentBuilder::new().redirects(0).timeout_connect(Duration::from_secs(5)).timeout(Duration::from_secs(90)).build();
    let mut r = agent.post(&format!("{}/audio/transcriptions", c.url)).set("Content-Type", &kind);
    if !c.key.is_empty() {
        r = r.set("Authorization", &format!("Bearer {}", c.key));
    }
    let v: Value = match r.send_bytes(&body) {
        Ok(a) if a.status() == 200 => a.into_json().map_err(|_| "the speech program's answer couldn't be read")?,
        Ok(a) => return Err(format!("the speech program answered {}", a.status())),
        Err(ureq::Error::Status(code, _)) => return Err(format!("the speech program answered {code}")),
        Err(e) => return Err(format!("the speech program can't be reached: {}", e.kind())),
    };
    Ok(json!({"text": tidy(v["text"].as_str().ok_or("the speech program gave no text")?)}))
}

pub fn command(node: &Node, cmd: &str, req: &Value) -> Result<Value, String> {
    match cmd {
        "kiko.speech" => Ok(status(node)),
        "kiko.speech_set" => set(node, req),
        "kiko.hear" => hear(node, req),
        _ => Err("unknown command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn addresses() {
        for ok in ["http://127.0.0.1:8080/v1", "http://localhost:9000", "http://192.168.0.10:8110/v1", "http://[::1]:80/v1", "http://box.lan/v1", "https://speech.example.com/v1"] {
            assert!(check(ok).is_ok(), "{ok}");
        }
        for no in ["", "ftp://127.0.0.1", "127.0.0.1:80", "http://", "http://speech.example.com/v1", "http://8.8.8.8/v1", "http://127.0.0.1@evil.example/v1", "http://127.0.0.1.evil.example/v1"] {
            assert!(check(no).is_err(), "{no}");
        }
    }

    #[test]
    fn words_and_languages() {
        assert_eq!(tidy("  send 5\n doge\tto  @kale \u{7}"), "send 5 doge to @kale");
        assert_eq!(tidy(&"é".repeat(5000)).chars().count(), MAX_TEXT);
        assert_eq!((lang_of("en-US"), lang_of("DE"), lang_of("x\r\ny"), lang_of("")), ("en".into(), "de".into(), String::new(), String::new()));
    }

    fn wav(n: usize) -> Vec<u8> {
        let mut w = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        w.resize(44 + n, 1);
        w
    }

    #[test]
    fn a_recording_is_sent_whole_to_the_address_set_and_nowhere_else() {
        let (_one, t) = crate::http::tests::node();
        let audio = base64::engine::general_purpose::STANDARD.encode(wav(5000));
        let say = |a: &str| command(&t.node, "kiko.hear", &json!({"audio": a, "lang": "en-US"}));
        assert!(say(&audio).unwrap_err().contains("no speech program"));
        let serve = |answer: String| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let at = format!("http://{}/v1", l.local_addr().unwrap());
            let h = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                loop {
                    let n = s.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                    if n == 0 || got.ends_with(b"--\r\n") {
                        break;
                    }
                }
                s.write_all(answer.as_bytes()).unwrap();
                got
            });
            (at, h)
        };
        let http = |status: &str, more: &str, body: &str| format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let (at, h) = serve(http("200 OK", "", "{\"text\":\" Send 5 doge\\n to Kale. \"}"));
        command(&t.node, "kiko.speech_set", &json!({"url": format!("{at}/"), "model": "small", "key": "k1"})).unwrap();
        assert_eq!(say(&audio).unwrap()["text"], "Send 5 doge to Kale.");
        let got = h.join().unwrap();
        let text = String::from_utf8_lossy(&got).into_owned();
        assert!(text.starts_with("POST /v1/audio/transcriptions "), "{}", &text[..80]);
        assert!(text.contains("Bearer k1") && text.contains("name=\"language\"\r\n\r\nen\r\n") && text.contains("name=\"model\"\r\n\r\nsmall\r\n"));
        assert!(got.windows(5044).any(|w| w == wav(5000)), "every byte of it");
        // Sent on elsewhere: not followed. Another address: the old one's key is not given to it.
        let (at, h) = serve(http("307 Temporary Redirect", "Location: http://127.0.0.1:9/x\r\n", ""));
        let s = command(&t.node, "kiko.speech_set", &json!({"url": at})).unwrap();
        assert_eq!((s["has_key"].as_bool(), s["set"].as_bool(), s["near"].as_bool()), (Some(false), Some(true), Some(true)));
        assert!(s.get("key").is_none(), "the key is never told");
        assert!(say(&audio).unwrap_err().contains("307"));
        assert!(!String::from_utf8_lossy(&h.join().unwrap()).contains("Bearer"));
        // What isn't a recording of ours goes nowhere.
        assert!(say("!!").unwrap_err().contains("base64"));
        assert!(say(&base64::engine::general_purpose::STANDARD.encode([7u8; 100])).unwrap_err().contains("WAV"));
        assert!(say(&base64::engine::general_purpose::STANDARD.encode(wav(MAX_AUDIO))).unwrap_err().contains("too long"));
        assert_eq!(command(&t.node, "kiko.speech_set", &json!({"url": ""})).unwrap()["set"], false);
    }
}
