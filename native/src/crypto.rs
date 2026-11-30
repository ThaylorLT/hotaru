//! Room links and signaling encryption. Must match PROTOCOL.md (and the website) byte for byte.
//!
//! Link: https://host/#<label>.<secret>. The fragment never reaches the server. HKDF-SHA256 over it
//! gives the room id (sent to the server) and the AES-256-GCM key that seals every signaling message.

use aes_gcm::aead::{Aead, Generate, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hkdf::Hkdf;
use sha2::Sha256;

pub struct Room {
    /// http(s)://host[:port] of the Hotaru server
    pub origin: String,
    /// ws(s)://host[:port]/ for signaling
    pub ws_url: String,
    /// 32 hex chars, the only thing the server learns about the room
    pub room_id: String,
    /// human label from the link ("" if none)
    pub label: String,
    cipher: Aes256Gcm,
}

impl Room {
    pub fn from_link(link: &str) -> Result<Room> {
        let (base, fragment) = link.trim().split_once('#').context("the link has no #key part")?;
        let frag = percent_encoding::percent_decode_str(fragment).decode_utf8().context("bad characters in link")?.to_string();
        let (label, secret) = match frag.rfind('.') {
            Some(i) => (&frag[..i], &frag[i + 1..]),
            None => ("", frag.as_str()),
        };
        if secret.len() < 22 || !secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("the link's key part looks wrong (copy the whole link, including everything after #)");
        }
        let scheme_end = base.find("://").context("the link should start with https://")? + 3;
        let host_end = base[scheme_end..].find('/').map_or(base.len(), |i| scheme_end + i);
        let origin = base[..host_end].to_string();
        let ws_url = match origin.split_once("://") {
            Some(("https", rest)) => format!("wss://{rest}/"),
            Some(("http", rest)) => format!("ws://{rest}/"),
            _ => bail!("the link should start with https://"),
        };
        let (room_id, cipher) = derive(&frag);
        Ok(Room { origin, ws_url, room_id, label: label.to_string(), cipher })
    }

    /// base64( iv[12] || AES-256-GCM(plaintext, aad = "roomId|from|to") )
    pub fn seal(&self, plaintext: &[u8], from: &str, to: &str) -> String {
        let nonce = Nonce::generate();
        let aad = format!("{}|{from}|{to}", self.room_id);
        let ct = self.cipher.encrypt(&nonce, Payload { msg: plaintext, aad: aad.as_bytes() }).expect("AES-GCM encryption");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&ct);
        B64.encode(out)
    }

    /// Reverse of `seal`; fails if the message was tampered with or wasn't meant for us.
    pub fn unseal(&self, sealed: &str, from: &str, to: &str) -> Result<Vec<u8>> {
        let bytes = B64.decode(sealed).context("not base64")?;
        if bytes.len() < 12 + 16 {
            bail!("too short");
        }
        let nonce = Nonce::try_from(&bytes[..12]).map_err(|_| anyhow!("bad nonce"))?;
        let aad = format!("{}|{from}|{to}", self.room_id);
        self.cipher
            .decrypt(&nonce, Payload { msg: &bytes[12..], aad: aad.as_bytes() })
            .map_err(|_| anyhow!("decryption failed"))
    }
}

fn derive(frag: &str) -> (String, Aes256Gcm) {
    // "telinha" is the app's first name: kept here, or every room link made so far would stop
    // working (and older versions couldn't talk to this one)
    let hk = Hkdf::<Sha256>::new(Some(b"telinha-v1"), frag.as_bytes());
    let mut id = [0u8; 16];
    let mut key = [0u8; 32];
    hk.expand(b"room-id", &mut id).expect("16 bytes is a valid HKDF length");
    hk.expand(b"signal-key", &mut key).expect("32 bytes is a valid HKDF length");
    let room_id = id.iter().map(|b| format!("{b:02x}")).collect();
    (room_id, Aes256Gcm::new_from_slice(&key).expect("32-byte key"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://telinha-je2k.onrender.com/#game-night.Pc0Ltx2C6BDef-YZ6MRawQ";

    #[test]
    fn parses_link_and_derives_room() {
        let room = Room::from_link(LINK).unwrap();
        assert_eq!(room.origin, "https://telinha-je2k.onrender.com");
        assert_eq!(room.ws_url, "wss://telinha-je2k.onrender.com/");
        assert_eq!(room.label, "game-night");
        assert_eq!(room.room_id.len(), 32);
        let local = Room::from_link("http://localhost:3000/#Pc0Ltx2C6BDef-YZ6MRawQ").unwrap();
        assert_eq!(local.ws_url, "ws://localhost:3000/");
        assert_eq!(local.label, "");
        assert!(Room::from_link("https://x.com/").is_err());
        assert!(Room::from_link("https://x.com/#short").is_err());
    }

    #[test]
    fn seal_roundtrip_and_binding() {
        let room = Room::from_link(LINK).unwrap();
        let sealed = room.seal(b"{\"hello\":{\"name\":\"Lucas\"}}", "1", "2");
        assert_eq!(room.unseal(&sealed, "1", "2").unwrap(), b"{\"hello\":{\"name\":\"Lucas\"}}");
        assert!(room.unseal(&sealed, "1", "3").is_err(), "redirected to another peer");
        let other = Room::from_link("https://telinha-je2k.onrender.com/#game-night.Pc0Ltx2C6BDef-YZ6MRawX").unwrap();
        assert!(other.unseal(&sealed, "1", "2").is_err(), "different room key");
        let mut bytes = B64.decode(&sealed).unwrap();
        bytes[20] ^= 1;
        assert!(room.unseal(&B64.encode(bytes), "1", "2").is_err(), "tampered");
    }

    /// Values produced by the website's own code (WebCrypto in Node) for the same link.
    #[test]
    fn matches_the_browser_implementation() {
        let room = Room::from_link(LINK).unwrap();
        assert_eq!(room.room_id, BROWSER_ROOM_ID);
        assert_eq!(room.unseal(BROWSER_SEALED, "7", "3").unwrap(), b"{\"hello\":{\"name\":\"Su\xc3\xa9len\"}}");
    }
    const BROWSER_ROOM_ID: &str = "7534f572e305ef2f44ae0ade213e4100";
    const BROWSER_SEALED: &str = "xIlOZhWR7Hq0PCVeOG9jtY5r7CUqF/HKM1svw9YAj76Vqc6hfEVkyLJe3saCSvEenBLynR+wFY8=";
}
