//! The updater. On start, copies from a release (the `packaged` feature: the Windows installer
//! and portable zip, the Linux package) ask GitHub for the latest release. If it's newer, the
//! start screen offers it:
//! - installed on Windows: download the new installer and run it quietly; it updates this copy
//!   and opens hotaru again (hotaru.iss), and we quit so it can replace us;
//! - portable copies and Linux: open the release's page to download it by hand.
//!
//! HOTARU_NO_UPDATE=1 turns the check off. HOTARU_UPDATE_TEST=0.0.1 checks even in a build from
//! source, pretending to be that version (to try the updater against the current release).

use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

const LATEST: &str = "https://api.github.com/repos/kleemxnn/hotaru/releases/latest";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// the release's page on GitHub
    pub page: String,
    /// the Windows installer's download link
    pub setup: Option<String>,
}

pub fn enabled() -> bool {
    std::env::var_os("HOTARU_NO_UPDATE").is_none() && (cfg!(feature = "packaged") || test_version().is_some())
}

fn test_version() -> Option<String> {
    std::env::var("HOTARU_UPDATE_TEST").ok().filter(|v| !v.trim().is_empty())
}

/// The version this copy is (or pretends to be, for testing).
fn current() -> String {
    test_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// The latest release, if it's newer than this copy.
pub fn check() -> Result<Option<Release>> {
    let body = ureq::get(LATEST)
        .header("User-Agent", "hotaru")
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("couldn't reach GitHub")?
        .body_mut()
        .read_to_string()?;
    let release = parse(&body)?;
    Ok(newer(&release.version, &current()).then_some(release))
}

fn parse(body: &str) -> Result<Release> {
    let json: serde_json::Value = serde_json::from_str(body)?;
    let tag = json["tag_name"].as_str().ok_or_else(|| anyhow!("no tag in the release"))?;
    let setup = json["assets"].as_array().into_iter().flatten().find_map(|asset| {
        let name = asset["name"].as_str()?;
        (name.starts_with("hotaru-setup-") && name.ends_with(".exe"))
            .then(|| asset["browser_download_url"].as_str().map(String::from))
            .flatten()
    });
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: json["html_url"].as_str().unwrap_or("https://github.com/kleemxnn/hotaru/releases/latest").to_string(),
        setup,
    })
}

/// Is `a` a newer version than `b`? (numbers separated by dots; anything after a '-' is ignored)
fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v').split('-').next().unwrap_or("").split('.').map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(a), parts(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Can this copy install the update itself? (installed on Windows; portable copies and Linux
/// open the download page instead)
pub fn installs_itself(release: &Release) -> bool {
    cfg!(target_os = "windows") && crate::util::portable_dir().is_none() && release.setup.is_some()
}

/// Download the new installer (reporting 0–100) and start it. The caller quits right after, so
/// the installer can replace this copy; it opens hotaru again when it's done.
pub fn install(release: &Release, progress: impl Fn(u8)) -> Result<()> {
    let url = release.setup.as_deref().ok_or_else(|| anyhow!("this release has no installer"))?;
    let path = std::env::temp_dir().join(format!("hotaru-setup-{}.exe", release.version));
    let response = ureq::get(url).header("User-Agent", "hotaru").call().context("couldn't download the update")?;
    let total: u64 = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    let mut body = response.into_body().into_reader();
    let mut file = std::fs::File::create(&path).with_context(|| format!("couldn't write {}", path.display()))?;
    let (mut done, mut shown) = (0u64, 0u8);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = body.read(&mut buf).context("the download broke off")?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        if total > 0 {
            let percent = (done * 100 / total).min(100) as u8;
            if percent != shown {
                shown = percent;
                progress(percent);
            }
        }
    }
    file.flush()?;
    drop(file);
    if total > 0 && done < total {
        anyhow::bail!("the download broke off");
    }
    // fully quiet: no questions, no window; it closes us if we're still running. The test
    // setting stays here, so the hotaru it opens afterwards is just the new version.
    std::process::Command::new(&path)
        .args(["/SP-", "/VERYSILENT", "/NOCANCEL", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .env_remove("HOTARU_UPDATE_TEST")
        .spawn()
        .context("couldn't start the installer")?;
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// Open the release's page in the browser.
pub fn open_page(release: &Release) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(&release.page).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(&release.page).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.2.0", "0.1.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.99.1"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("0.1.0-beta", "0.1.0"));
    }

    #[test]
    fn reads_a_release() {
        let body = r#"{"tag_name":"v0.2.0","html_url":"https://github.com/kleemxnn/hotaru/releases/tag/v0.2.0",
            "assets":[{"name":"hotaru-linux-x86_64-0.2.0.tar.gz","browser_download_url":"https://x/linux"},
                      {"name":"hotaru-portable-0.2.0.zip","browser_download_url":"https://x/zip"},
                      {"name":"hotaru-setup-0.2.0.exe","browser_download_url":"https://x/setup"}]}"#;
        let r = parse(body).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.setup.as_deref(), Some("https://x/setup"));
        assert!(r.page.ends_with("/v0.2.0"));
    }
}
