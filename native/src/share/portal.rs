//! Linux: the desktop's "what do you want to share?" dialog (xdg-desktop-portal), which hands us
//! a PipeWire stream of what was picked. (Windows has our own picker: wincapture.rs.)

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};

use anyhow::Result;
#[cfg(target_os = "linux")]
use anyhow::anyhow;
#[cfg(not(target_os = "linux"))]
use anyhow::bail;
#[cfg(target_os = "linux")]
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};

/// A screen-share session from the desktop portal. Keep it alive while capturing: dropping it
/// (or `close`) ends the session.
#[cfg(target_os = "linux")]
pub struct Portal {
    pub node_id: u32,
    pub size: Option<(i32, i32)>,
    pub fd: OwnedFd,
    _proxy: Screencast,
    session: Session<Screencast>,
}

#[cfg(target_os = "linux")]
impl Portal {
    /// The GStreamer source that captures what was picked.
    pub fn source(&self) -> String {
        format!(
            "pipewiresrc name=src fd={} path={} do-timestamp=true keepalive-time=1000 resend-last=true",
            self.fd.as_raw_fd(),
            self.node_id
        )
    }

    /// Tell the desktop we're done (removes its "sharing" indicator right away).
    pub async fn close(self) {
        let _ = self.session.close().await;
    }
}

/// Opens the desktop's "what do you want to share?" picker.
#[cfg(target_os = "linux")]
pub async fn open_portal() -> Result<Portal> {
    let proxy = Screencast::new().await?;
    let session = proxy.create_session(Default::default()).await?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await?;
    let response = proxy.start(&session, None, Default::default()).await?.response()?;
    let stream = response.streams().first().ok_or_else(|| anyhow!("nothing was selected"))?.to_owned();
    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok(Portal {
        node_id: stream.pipe_wire_node_id(),
        size: stream.size(),
        fd,
        _proxy: proxy,
        session,
    })
}

// Not on Linux: Windows shares through wincapture.rs instead
#[cfg(not(target_os = "linux"))]
pub struct Portal {
    pub node_id: u32,
    pub size: Option<(i32, i32)>,
}

#[cfg(not(target_os = "linux"))]
impl Portal {
    pub fn source(&self) -> String {
        unreachable!("open_portal never returns a Portal on this system")
    }

    pub async fn close(self) {}
}

#[cfg(not(target_os = "linux"))]
pub async fn open_portal() -> Result<Portal> {
    bail!("sharing your screen isn't supported on this system yet (HOTARU_FAKE_SCREEN=1 shares a test picture)")
}
