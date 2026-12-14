//! Friends: our identity (a key pair per install, saved with the settings), its friend code, and
//! the connection to the server that says which friends are online and carries friend requests
//! (server.js). Online status only goes between mutual friends; the server stores nothing.
//!
//! The friend code is the start of a hash of the two public keys (Ed25519 to prove the code is
//! ours, X25519 for the private room each friendship gets), so nobody can take someone's code.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Our keys: the secrets, as saved (settings.json "identity").
#[derive(Clone)]
pub struct Identity {
    sign: SigningKey,
    x: x25519_dalek::StaticSecret,
}

/// Someone (a friend, or who sent a request): their code, name and public keys.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub code: String,
    pub name: String,
    pub ed: [u8; 32],
    pub x: [u8; 32],
}

impl Identity {
    pub fn generate() -> Identity {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        getrandom::fill(&mut a).expect("the system's random numbers");
        getrandom::fill(&mut b).expect("the system's random numbers");
        Identity { sign: SigningKey::from_bytes(&a), x: x25519_dalek::StaticSecret::from(b) }
    }

    /// From settings.json: { "ed": "<secret>", "x": "<secret>" } (base64url).
    pub fn from_json(v: &Value) -> Option<Identity> {
        let key = |k: &str| -> Option<[u8; 32]> { B64.decode(v[k].as_str()?).ok()?.try_into().ok() };
        Some(Identity { sign: SigningKey::from_bytes(&key("ed")?), x: x25519_dalek::StaticSecret::from(key("x")?) })
    }

    pub fn to_json(&self) -> Value {
        json!({ "ed": B64.encode(self.sign.to_bytes()), "x": B64.encode(self.x.to_bytes()) })
    }

    fn ed_public(&self) -> [u8; 32] {
        self.sign.verifying_key().to_bytes()
    }

    fn x_public(&self) -> [u8; 32] {
        x25519_dalek::PublicKey::from(&self.x).to_bytes()
    }

    /// Our friend code ("7KQ2-M9XA-P3RT-W8NE").
    pub fn code(&self) -> String {
        friend_code(&self.ed_public(), &self.x_public())
    }

    /// The room a friendship has (its link's part after the #): from an X25519 secret only our
    /// two keys make, so it's the same on both sides and nobody else can work it out. The website
    /// makes it the same way (friendRoom).
    pub fn friend_room(&self, their_x: &[u8; 32]) -> String {
        let shared = self.x.diffie_hellman(&x25519_dalek::PublicKey::from(*their_x));
        let hash = Sha256::new().chain_update(b"hotaru-friend-room-v1").chain_update(shared.as_bytes()).finalize();
        format!("friends.{}", B64.encode(&hash[..16]))
    }
}

/// The first 80 bits of SHA-256(ed ‖ x), in base32 (A–Z, 2–7), 4 by 4. The server works it out
/// the same way.
pub fn friend_code(ed: &[u8; 32], x: &[u8; 32]) -> String {
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let hash = Sha256::new().chain_update(ed).chain_update(x).finalize();
    let (mut bits, mut value, mut out) = (0u32, 0u32, String::new());
    for &byte in &hash[..10] {
        value = (value << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            out.push(B32[((value >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        value &= (1 << bits) - 1;
    }
    out.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

/// A friend code as someone may type or paste it: "hotaru-7kq2 m9xa…" → "7KQ2-M9XA-P3RT-W8NE".
pub fn normalize_code(text: &str) -> Option<String> {
    let text = text.trim();
    let text = text.strip_prefix("hotaru-").or_else(|| text.strip_prefix("HOTARU-")).unwrap_or(text);
    let chars: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
    if chars.len() != 16 || !chars.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)) {
        return None;
    }
    Some(chars.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-"))
}

impl Card {
    /// settings.json "friends": { code, name, ed, x } (the keys base64url); its keys must hash to its code
    pub fn from_json(v: &Value) -> Option<Card> {
        card(v)
    }

    pub fn to_json(&self) -> Value {
        json!({ "code": self.code, "name": self.name, "ed": B64.encode(self.ed), "x": B64.encode(self.x) })
    }
}

/// A card from the server: its keys must hash to its code (or the server lied about them).
fn card(v: &Value) -> Option<Card> {
    let key = |k: &str| -> Option<[u8; 32]> { B64.decode(v[k].as_str()?).ok()?.try_into().ok() };
    let (ed, x) = (key("ed")?, key("x")?);
    let code = v["code"].as_str()?.to_string();
    (friend_code(&ed, &x) == code).then(|| Card { code, name: v["name"].as_str().unwrap_or("").chars().take(32).collect(), ed, x })
}

/// What the window tells the connection.
#[derive(Debug)]
pub enum Ask {
    /// our friends (their codes) and our name: whom to see online, and to be seen by
    Friends(Vec<String>, String),
    Request(String),
    Accept(String),
    Decline(String),
    /// ring a friend; stop ringing them (hung up before an answer); answer their ring
    Call(String),
    CallEnd(String),
    CallAnswer(String, bool),
}

/// What the connection tells the window.
#[derive(Debug, Clone)]
pub enum Heard {
    /// connected (true) or not (false)
    Connected(bool),
    Online { code: String, online: bool, name: String },
    Request(Card),
    Accepted(Card),
    Declined(String),
    /// a friend rings us; stopped ringing; answered ours (yes or no)
    Call(String),
    CallEnd(String),
    CallAnswer(String, bool),
}

/// The connection: kept up while the app runs (again after a drop, waiting longer each time).
/// `friends`/`name`: what to send each time it's up.
pub async fn run(server: String, me: Identity, mut asks: mpsc::UnboundedReceiver<Ask>, heard: impl Fn(Heard) + Send + 'static) {
    let mut wait = Duration::from_secs(2);
    let mut last_friends: Option<Ask> = None;
    let mut outgoing: Vec<String> = Vec::new();
    loop {
        match session(&server, &me, &mut asks, &heard, &mut last_friends, &mut outgoing).await {
            Ok(()) => return, // the window is gone
            Err(e) => {
                heard(Heard::Connected(false));
                eprintln!("[friends] {e:#}; again in {}s", wait.as_secs());
            }
        }
        // meanwhile, keep what the window asks for the next connection
        let deadline = tokio::time::sleep(wait);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                ask = asks.recv() => match ask {
                    None => return,
                    Some(a @ Ask::Friends(..)) => last_friends = Some(a),
                    Some(Ask::Request(code)) => outgoing.push(code),
                    Some(_) => {}
                },
            }
        }
        wait = (wait * 2).min(Duration::from_secs(60));
    }
}

async fn session(
    server: &str,
    me: &Identity,
    asks: &mut mpsc::UnboundedReceiver<Ask>,
    heard: &impl Fn(Heard),
    last_friends: &mut Option<Ask>,
    outgoing: &mut Vec<String>,
) -> Result<()> {
    let (ws, _) = tokio::time::timeout(Duration::from_secs(90), tokio_tungstenite::connect_async(server)).await.context("the server didn't answer")??;
    let (mut tx, mut rx) = ws.split();
    let send = |v: Value| Message::Text(v.to_string().into());
    let name = match last_friends {
        Some(Ask::Friends(_, name)) => name.clone(),
        _ => String::new(),
    };
    tx.send(send(json!({ "type": "hello", "ed": B64.encode(me.ed_public()), "x": B64.encode(me.x_public()), "name": name }))).await?;
    let mut ready = false;
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    loop {
        tokio::select! {
            msg = rx.next() => {
                let Some(msg) = msg else { bail!("the server closed the connection") };
                let Message::Text(text) = msg? else { continue };
                let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
                match m["type"].as_str() {
                    Some("challenge") => {
                        let nonce = m["nonce"].as_str().unwrap_or("");
                        let sig = me.sign.sign(format!("hotaru-friends:{nonce}").as_bytes());
                        tx.send(send(json!({ "type": "auth", "sig": B64.encode(sig.to_bytes()) }))).await?;
                    }
                    Some("ready") => {
                        ready = true;
                        heard(Heard::Connected(true));
                        if let Some(Ask::Friends(codes, name)) = last_friends {
                            tx.send(send(json!({ "type": "friends", "codes": codes, "name": name }))).await?;
                        }
                        for code in outgoing.iter() {
                            tx.send(send(json!({ "type": "request", "to": code }))).await?;
                        }
                    }
                    Some("presence") => heard(Heard::Online {
                        code: m["code"].as_str().unwrap_or("").to_string(),
                        online: m["online"].as_bool().unwrap_or(false),
                        name: m["name"].as_str().unwrap_or("").to_string(),
                    }),
                    Some("request") => if let Some(c) = card(&m["from"]) { heard(Heard::Request(c)) },
                    Some("accepted") => if let Some(c) = card(&m["from"]) {
                        outgoing.retain(|o| *o != c.code);
                        heard(Heard::Accepted(c))
                    },
                    Some("declined") => if let Some(code) = m["from"].as_str() {
                        outgoing.retain(|o| o != code);
                        heard(Heard::Declined(code.to_string()))
                    },
                    Some("call") => if let Some(code) = m["from"].as_str() { heard(Heard::Call(code.to_string())) },
                    Some("call-end") => if let Some(code) = m["from"].as_str() { heard(Heard::CallEnd(code.to_string())) },
                    Some("call-answer") => if let Some(code) = m["from"].as_str() {
                        heard(Heard::CallAnswer(code.to_string(), m["accept"].as_bool().unwrap_or(false)))
                    },
                    _ => {}
                }
            }
            ask = asks.recv() => {
                let Some(ask) = ask else { return Ok(()) };
                let msg = match &ask {
                    Ask::Friends(codes, name) => json!({ "type": "friends", "codes": codes, "name": name }),
                    Ask::Request(code) => {
                        if !outgoing.contains(code) { outgoing.push(code.clone()); }
                        json!({ "type": "request", "to": code })
                    }
                    Ask::Accept(code) => json!({ "type": "accept", "to": code }),
                    Ask::Decline(code) => json!({ "type": "decline", "to": code }),
                    Ask::Call(code) => json!({ "type": "call", "to": code }),
                    Ask::CallEnd(code) => json!({ "type": "call-end", "to": code }),
                    Ask::CallAnswer(code, yes) => json!({ "type": "call-answer", "to": code, "accept": yes }),
                };
                if let Ask::Friends(..) = ask { *last_friends = Some(ask); }
                if ready { tx.send(send(msg)).await?; }
            }
            _ = ping.tick() => tx.send(Message::Ping(Vec::new().into())).await?,
        }
    }
}

/// The friends server: the default room server (HOTARU_SERVER: another, for tests).
pub fn server_url() -> String {
    let base = std::env::var("HOTARU_SERVER").unwrap_or_else(|_| crate::ui::DEFAULT_SERVER.to_string());
    match base.split_once("://") {
        Some(("http", rest)) => format!("ws://{}/", rest.trim_end_matches('/')),
        Some((_, rest)) => format!("wss://{}/", rest.trim_end_matches('/')),
        None => format!("wss://{}/", base.trim_end_matches('/')),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        let me = Identity::generate();
        let code = me.code();
        assert!(normalize_code(&code).as_deref() == Some(code.as_str()), "{code}");
        assert_eq!(code.len(), 19);
        assert_eq!(normalize_code(&format!("hotaru-{}", code.to_lowercase().replace('-', " "))).as_deref(), Some(code.as_str()));
        assert_eq!(normalize_code("not a code"), None);
        let again = Identity::from_json(&me.to_json()).unwrap();
        assert_eq!(again.code(), code, "saved and read back: the same code");
    }

    #[test]
    fn a_card_must_match_its_code() {
        let me = Identity::generate();
        let v = json!({ "code": me.code(), "name": "Bia", "ed": B64.encode(me.ed_public()), "x": B64.encode(me.x_public()) });
        assert_eq!(card(&v).map(|c| c.name), Some("Bia".to_string()));
        let other = Identity::generate();
        let lie = json!({ "code": me.code(), "name": "Bia", "ed": B64.encode(other.ed_public()), "x": B64.encode(me.x_public()) });
        assert!(card(&lie).is_none(), "keys that aren't the code's: refused");
    }

    #[test]
    fn friend_room_both_ways_and_like_the_website() {
        let (a, b) = (Identity::generate(), Identity::generate());
        assert_eq!(a.friend_room(&b.x_public()), b.friend_room(&a.x_public()), "the same room on both sides");
        // Node's X25519 (as WebCrypto) for secrets of all 2s and all 3s: the website's friendRoom
        let two = Identity { sign: SigningKey::from_bytes(&[0; 32]), x: x25519_dalek::StaticSecret::from([2; 32]) };
        let three = Identity { sign: SigningKey::from_bytes(&[0; 32]), x: x25519_dalek::StaticSecret::from([3; 32]) };
        assert_eq!(two.friend_room(&three.x_public()), "friends.NQDJAVaRldDoV19YY9lPYw");
    }

    #[test]
    fn same_code_as_the_server() {
        // the server's friendCode() for these keys (all zero bytes / all one bytes)
        assert_eq!(friend_code(&[0; 32], &[1; 32]), "LSCZ-KX3Q-SKB6-ZTRL");
    }
}
