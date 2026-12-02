//! Linux: which apps are playing sound right now (read from PipeWire with `pw-dump`), so the
//! sound of what was shared can go with it.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// An audio stream that an application is playing (a PipeWire "Stream/Output/Audio" node).
#[derive(Debug, Clone, PartialEq)]
pub struct AppStream {
    pub serial: u64,     // object.serial, what pipewiresrc's target-object expects
    pub app: String,     // application.name, e.g. "Firefox"
    pub binary: String,  // application.process.binary, e.g. "zen-bin"
    pub title: String,   // media.name, e.g. a video's title
    pub playing: bool,   // node state is "running"
    pub pid: Option<u32>, // the process playing it (from PipeWire's socket credentials when known)
}

/// Turn `pw-dump` output into the list of app audio streams, playing ones first.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only its tests use it there
pub fn parse_pw_dump(json: &str) -> Result<Vec<AppStream>> {
    let objects: Vec<Value> = serde_json::from_str(json).context("unexpected pw-dump output")?;
    // The app's process: what the app reports (application.process.id) first. The client's
    // pipewire.sec.pid comes from the socket, but for apps that play through PulseAudio (most
    // games, browsers) that's pipewire-pulse's pid, not the app's: only a last resort.
    let number = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok()).and_then(|n| u32::try_from(n).ok());
    let client_pids: HashMap<u64, u32> = objects
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Client")
        .filter_map(|o| {
            let props = &o["info"]["props"];
            Some((o["id"].as_u64()?, number(&props["application.process.id"]).or_else(|| number(&props["pipewire.sec.pid"]))?))
        })
        .collect();
    let mut streams = Vec::new();
    for obj in &objects {
        if obj["type"] != "PipeWire:Interface:Node" {
            continue;
        }
        let props = &obj["info"]["props"];
        if props["media.class"] != "Stream/Output/Audio" {
            continue;
        }
        let text = |key: &str| props[key].as_str().unwrap_or("").trim().to_string();
        let Some(serial) = props["object.serial"].as_u64() else { continue };
        let app = ["application.name", "node.description", "node.name"]
            .iter()
            .map(|k| text(k))
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| "unknown app".into());
        streams.push(AppStream {
            serial,
            app,
            binary: text("application.process.binary"),
            title: text("media.name"),
            playing: obj["info"]["state"] == "running",
            pid: number(&props["application.process.id"])
                .or_else(|| number(&props["client.id"]).and_then(|c| client_pids.get(&(c as u64)).copied())),
        });
    }
    streams.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.app.to_lowercase().cmp(&b.app.to_lowercase())));
    Ok(streams)
}

#[cfg(not(target_os = "linux"))]
pub fn list_app_streams() -> Result<Vec<AppStream>> {
    bail!("listing the apps that play sound isn't supported on this system yet")
}

#[cfg(target_os = "linux")]
pub fn list_app_streams() -> Result<Vec<AppStream>> {
    let out = std::process::Command::new("pw-dump")
        .output()
        .context("could not run pw-dump (it comes with PipeWire: sudo pacman -S pipewire)")?;
    if !out.status.success() {
        bail!("pw-dump failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    parse_pw_dump(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_pid_not_pipewire_pulse() {
        // what pw-dump shows for a game playing through PulseAudio (pid 6152, pipewire-pulse 6143)
        let dump = r#"[
            {"id": 40, "type": "PipeWire:Interface:Client", "info": {"props": {"pipewire.sec.pid": 6143, "application.process.id": "6152"}}},
            {"id": 41, "type": "PipeWire:Interface:Client", "info": {"props": {"pipewire.sec.pid": 7000}}},
            {"id": 50, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {
                "media.class": "Stream/Output/Audio", "object.serial": 90, "application.name": "PulseGame", "application.process.id": "6152", "client.id": 40}}},
            {"id": 51, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {
                "media.class": "Stream/Output/Audio", "object.serial": 91, "application.name": "Native", "client.id": 41}}}
        ]"#;
        let streams = parse_pw_dump(dump).unwrap();
        assert_eq!(streams.iter().find(|s| s.serial == 90).unwrap().pid, Some(6152));
        assert_eq!(streams.iter().find(|s| s.serial == 91).unwrap().pid, Some(7000), "no app pid: the socket's");
    }

    // trimmed real-world shape of `pw-dump` output
    const SAMPLE: &str = r#"[
      { "id": 31, "type": "PipeWire:Interface:Node",
        "info": { "state": "suspended", "props": { "media.class": "Audio/Sink", "node.name": "alsa_output.pci", "object.serial": 31 } } },
      { "id": 88, "type": "PipeWire:Interface:Node",
        "info": { "state": "running", "props": { "media.class": "Stream/Output/Audio", "application.name": "Firefox",
          "application.process.binary": "zen-bin", "media.name": "It's All About You!", "node.name": "Firefox", "object.serial": 412 } } },
      { "id": 90, "type": "PipeWire:Interface:Node",
        "info": { "state": "idle", "props": { "media.class": "Stream/Output/Audio", "application.name": "WEBRTC VoiceEngine",
          "application.process.binary": "Discord", "media.name": "playStream", "object.serial": 415 } } },
      { "id": 95, "type": "PipeWire:Interface:Node",
        "info": { "state": "running", "props": { "media.class": "Stream/Input/Audio", "application.name": "OBS", "object.serial": 420 } } },
      { "id": 99, "type": "PipeWire:Interface:Link", "info": { "props": {} } }
    ]"#;

    #[test]
    fn lists_only_app_playback_streams_playing_first() {
        let streams = parse_pw_dump(SAMPLE).unwrap();
        assert_eq!(streams.len(), 2, "sinks, capture streams and links are ignored");
        assert_eq!(streams[0].serial, 412);
        assert!(streams[0].playing);
        assert_eq!((streams[0].app.as_str(), streams[0].binary.as_str(), streams[0].title.as_str()), ("Firefox", "zen-bin", "It's All About You!"));
        assert_eq!(streams[1].binary, "Discord");
        assert!(!streams[1].playing);
    }
}
