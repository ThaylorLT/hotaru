//! RTP payload types and the small SDP fixes browsers need.

use super::*;

/// The RTP payload type for our H.264. With BUNDLE, one number can't mean two codecs on the same
/// connection, so: reuse the number their browser already uses for this exact codec, otherwise
/// take one that hasn't appeared in either side's SDP.
pub(super) fn pick_payload_types(peer: &Peer) -> (u32, u32) {
    let seen = peer.payload_types.lock().unwrap();
    let video = choose(&seen);
    (video, choose_opus(&seen, video))
}

pub(super) fn choose(seen: &HashMap<u32, String>) -> u32 {
    let theirs = seen.iter().find(|(_, codec)| {
        let codec = codec.to_ascii_lowercase();
        codec.starts_with("h264/90000") && codec.contains("packetization-mode=1") && codec.contains("profile-level-id=42e0")
    });
    if let Some((pt, _)) = theirs {
        return *pt;
    }
    // numbers Chrome and Firefox don't hand out by default
    [123, 122, 121, 125, 124, 112, 113, 106, 105, 62, 61, 60]
        .into_iter()
        .chain(96..128)
        .find(|pt| !seen.contains_key(pt))
        .unwrap_or(123)
}

/// Opus: their number for it if we've seen one, else 111 (Chrome's) if free.
pub(super) fn choose_opus(seen: &HashMap<u32, String>, taken: u32) -> u32 {
    if let Some((pt, _)) = seen.iter().find(|(pt, codec)| **pt != taken && codec.to_ascii_lowercase().starts_with("opus/48000")) {
        return *pt;
    }
    [111, 109, 114, 115, 116, 117]
        .into_iter()
        .chain(96..128)
        .find(|pt| *pt != taken && !seen.contains_key(pt))
        .unwrap_or(111)
}

/// Remember which payload type means which codec (see `pick_payload_type`).
pub(super) fn record_payload_types(peer: &Peer, sdp: &str) {
    record(&mut peer.payload_types.lock().unwrap(), sdp);
}

pub(super) fn record(seen: &mut HashMap<u32, String>, sdp: &str) {
    for line in sdp.lines() {
        if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            if let Some((pt, codec)) = rest.split_once(' ').and_then(|(pt, c)| Some((pt.parse::<u32>().ok()?, c))) {
                seen.entry(pt).or_insert_with(|| codec.trim().to_string());
            }
        } else if let Some(rest) = line.strip_prefix("a=fmtp:")
            && let Some((pt, params)) = rest.split_once(' ').and_then(|(pt, p)| Some((pt.parse::<u32>().ok()?, p)))
                && let Some(codec) = seen.get_mut(&pt)
                    && !codec.contains(' ') {
                        codec.push(' ');
                        codec.push_str(params.trim());
                    }
    }
}

/// Details browsers need that webrtcbin doesn't write the way they expect:
///  - a=msid in each media section (webrtcbin only puts it in a=ssrc lines); without it a
///    browser doesn't know which stream a track belongs to and doesn't show it
///  - H.264 with profile-level-id=42e0.. (constrained baseline). Firefox compares that text and
///    refuses the video without it, and our encoder writes the same profile as "42c0.." when it
///    does write one.
pub(super) fn for_browsers(sdp: &str) -> String {
    let mut out = String::with_capacity(sdp.len() + 256);
    let mut section: Vec<String> = Vec::new();
    for line in sdp.split_inclusive("\r\n") {
        if line.starts_with("m=") {
            finish_section(&mut section, &mut out);
        }
        section.push(line.to_string());
    }
    finish_section(&mut section, &mut out);
    out
}

pub(super) fn finish_section(section: &mut Vec<String>, out: &mut String) {
    let is_media = section.first().is_some_and(|l| l.starts_with("m="));
    if is_media {
        // H.264 payload types in this section
        let h264: Vec<String> = section
            .iter()
            .filter_map(|l| {
                let (pt, codec) = l.strip_prefix("a=rtpmap:")?.split_once(' ')?;
                codec.to_ascii_uppercase().starts_with("H264/").then(|| pt.to_string())
            })
            .collect();
        for pt in &h264 {
            let prefix = format!("a=fmtp:{pt} ");
            match section.iter_mut().find(|l| l.starts_with(&prefix)) {
                Some(fmtp) => *fmtp = with_baseline_profile(fmtp),
                None => {
                    let at = section.iter().position(|l| l.starts_with(&format!("a=rtpmap:{pt} "))).map_or(section.len(), |i| i + 1);
                    section.insert(at, format!("{prefix}packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1\r\n"));
                }
            }
        }
        let has_msid = section.iter().any(|l| l.starts_with("a=msid:"));
        let ssrc_msid = section.iter().find_map(|l| {
            let (_, value) = l.strip_prefix("a=ssrc:")?.split_once(" msid:")?;
            Some(value.trim_end().to_string())
        });
        if let (false, Some(msid)) = (has_msid, ssrc_msid) {
            section.push(format!("a=msid:{msid}\r\n"));
        }
    }
    for l in section.drain(..) {
        out.push_str(&l);
    }
}

/// "a=fmtp:123 packetization-mode=1;profile-level-id=42c01f" → "…42e01f"; adds it if missing.
pub(super) fn with_baseline_profile(fmtp: &str) -> String {
    let (body, end) = fmtp.split_at(fmtp.trim_end().len());
    let key = "profile-level-id=";
    match body.find(key) {
        Some(i) => {
            let v = i + key.len();
            let mut s = body.to_string();
            // 42 = baseline family; the next byte holds the constraint flags
            if s.get(v..v + 2).is_some_and(|p| p.eq_ignore_ascii_case("42")) && s.get(v + 4..v + 6).is_some() {
                s.replace_range(v + 2..v + 4, "e0");
            }
            s + end
        }
        None => format!("{body};{key}42e01f{end}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_for_browsers() {
        let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                   m=video 0 UDP/TLS/RTP/SAVPF 123\r\na=sendonly\r\na=rtpmap:123 H264/90000\r\n\
                   a=ssrc:1 msid:hotaru-x webrtctransceiver8\r\na=mid:video0\r\n";
        let out = for_browsers(sdp);
        assert!(out.contains("a=rtpmap:123 H264/90000\r\na=fmtp:123 packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1\r\n"));
        assert!(out.ends_with("a=mid:video0\r\na=msid:hotaru-x webrtctransceiver8\r\n"));
        assert_eq!(out.matches("a=msid:").count(), 1, "only in the video section");
        assert_eq!(for_browsers(&out), out, "applying it twice changes nothing");
        assert_eq!(with_baseline_profile("a=fmtp:96 packetization-mode=1;profile-level-id=42C02A\r\n"), "a=fmtp:96 packetization-mode=1;profile-level-id=42e02A\r\n");
        assert_eq!(with_baseline_profile("a=fmtp:96 profile-level-id=640c1f\r\n"), "a=fmtp:96 profile-level-id=640c1f\r\n", "high profile untouched");
        assert_eq!(with_baseline_profile("a=fmtp:96 packetization-mode=1\r\n"), "a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n");
    }

    #[test]
    fn payload_type_reuses_theirs_or_avoids_theirs() {
        let sdp = "a=rtpmap:96 VP8/90000\r\na=rtpmap:106 H264/90000\r\na=fmtp:106 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
                   a=rtpmap:123 red/90000\r\n";
        let mut seen = HashMap::new();
        record(&mut seen, sdp);
        assert_eq!(choose(&seen), 106, "same codec as their browser: same number");
        assert_eq!(choose_opus(&seen, 106), 111);
        record(&mut seen, "a=rtpmap:109 opus/48000/2\r\n");
        assert_eq!(choose_opus(&seen, 106), 109, "Firefox's number for Opus");
        let mut seen = HashMap::new();
        record(&mut seen, "a=rtpmap:123 red/90000\r\na=rtpmap:122 ulpfec/90000\r\n");
        assert_eq!(choose(&seen), 121, "a number they don't use");
    }
}
