//! The updater. On start, copies from a release (the `packaged` feature: the Windows installer
//! and portable zip, the Linux package) ask GitHub for the latest release. If it's newer, the
//! start screen offers it:
//! - installed on Windows: download the new installer and run it quietly; it updates this copy
//!   and opens hotaru again (hotaru.iss), and we quit so it can replace us;
//! - Linux: download the new package, put its program in place of ours (Linux lets a running
//!   program's file be replaced) and start it;
//! - portable copies on Windows: open the release's page to download it by hand.
//!
//! `hotaru update` does the same from a terminal.
//!
//! HOTARU_NO_UPDATE=1 turns the check off. HOTARU_UPDATE_TEST=0.0.1 checks even in a build from
//! source, pretending to be that version (to try the updater against the current release).
//! HOTARU_UPDATE_URL: ask there instead of GitHub (tests).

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
    /// the Linux package's download link
    pub linux: Option<String>,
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
    let url = std::env::var("HOTARU_UPDATE_URL").unwrap_or_else(|_| LATEST.into());
    let body = ureq::get(&url)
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
    let asset = |prefix: &str, suffix: &str| {
        json["assets"].as_array().into_iter().flatten().find_map(|asset| {
            let name = asset["name"].as_str()?;
            (name.starts_with(prefix) && name.ends_with(suffix))
                .then(|| asset["browser_download_url"].as_str().map(String::from))
                .flatten()
        })
    };
    let (setup, linux) = (asset("hotaru-setup-", ".exe"), asset("hotaru-linux-x86_64-", ".tar.gz"));
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: json["html_url"].as_str().unwrap_or("https://github.com/kleemxnn/hotaru/releases/latest").to_string(),
        setup,
        linux,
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

/// Can this copy install the update itself? (installed on Windows, or Linux where we may write
/// our own program file; portable copies on Windows open the download page instead)
pub fn installs_itself(release: &Release) -> bool {
    if cfg!(target_os = "windows") {
        crate::util::portable_dir().is_none() && release.setup.is_some()
    } else {
        cfg!(target_arch = "x86_64") && release.linux.is_some() && can_replace_ourselves()
    }
}

/// Our program file's folder is writable (~/.local/bin, where install.sh puts it), so the new
/// one can be put next to it and renamed over it.
fn can_replace_ourselves() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.to_path_buf())) else { return false };
    let probe = dir.join(format!(".hotaru-write-test-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Install the update (downloading reports 0–100). Windows: start the installer; the caller quits
/// right after so it can replace us, and it opens hotaru again. Linux: put the new program in
/// place of ours; `relaunch` starts it (the caller quits right after).
pub fn install(release: &Release, progress: impl Fn(u8), relaunch: bool) -> Result<()> {
    if cfg!(target_os = "windows") {
        install_windows(release, progress)
    } else {
        install_linux(release, progress, relaunch)
    }
}

/// Download `url` to `path`, reporting 0–100.
fn download(url: &str, path: &std::path::Path, progress: impl Fn(u8)) -> Result<()> {
    let response = ureq::get(url).header("User-Agent", "hotaru").call().context("couldn't download the update")?;
    let total: u64 = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    let mut body = response.into_body().into_reader();
    let mut file = std::fs::File::create(path).with_context(|| format!("couldn't write {}", path.display()))?;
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
    Ok(())
}

fn install_windows(release: &Release, progress: impl Fn(u8)) -> Result<()> {
    let url = release.setup.as_deref().ok_or_else(|| anyhow!("this release has no installer"))?;
    let path = std::env::temp_dir().join(format!("hotaru-setup-{}.exe", release.version));
    download(url, &path, progress)?;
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

/// Linux: unpack the new package and rename its program over ours (in the same folder, so the
/// rename is one step: a crash halfway leaves the old program, never half of one).
fn install_linux(release: &Release, progress: impl Fn(u8), relaunch: bool) -> Result<()> {
    let url = release.linux.as_deref().ok_or_else(|| anyhow!("this release has no Linux package"))?;
    let exe = std::env::current_exe().context("can't tell where hotaru is")?;
    let dir = exe.parent().context("hotaru isn't in a folder")?.to_path_buf();
    let work = std::env::temp_dir().join(format!("hotaru-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let result = (|| {
        let package = work.join("package.tar.gz");
        download(url, &package, progress)?;
        let unpacked = std::process::Command::new("tar").arg("-xzf").arg(&package).arg("-C").arg(&work).status();
        if !unpacked.is_ok_and(|s| s.success()) {
            anyhow::bail!("couldn't unpack the update");
        }
        let new = std::fs::read_dir(&work)?
            .flatten()
            .map(|e| e.path().join("hotaru"))
            .find(|p| p.is_file())
            .context("the update has no hotaru program in it")?;
        let next = dir.join(".hotaru.new");
        std::fs::copy(&new, &next).with_context(|| format!("couldn't write to {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&next, &exe).with_context(|| format!("couldn't replace {}", exe.display()))?;
        // the icon too, if install.sh put one where the menu looks
        if let (Some(home), true) = (std::env::var_os("HOME"), new.with_file_name("hotaru.png").is_file()) {
            let icon = std::path::Path::new(&home).join(".local/share/icons/hicolor/256x256/apps/hotaru.png");
            if icon.is_file() {
                let _ = std::fs::copy(new.with_file_name("hotaru.png"), icon);
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    result?;
    if relaunch {
        std::process::Command::new(&exe).env_remove("HOTARU_UPDATE_TEST").spawn().context("couldn't start the new version")?;
    }
    Ok(())
}

/// `hotaru update`: check, and install a newer release if there is one.
pub fn update_command() -> Result<()> {
    println!("hotaru {}: looking for a newer release…", current());
    let Some(release) = check()? else {
        println!("you have the latest.");
        return Ok(());
    };
    if !installs_itself(&release) {
        println!("hotaru {} is out: {}", release.version, release.page);
        return Ok(());
    }
    println!("installing hotaru {}…", release.version);
    install(&release, |p| if p % 20 == 0 { println!("  {p}%") }, false)?;
    if cfg!(target_os = "windows") {
        println!("the installer is running; it opens hotaru when it's done.");
    } else {
        println!("done: hotaru {} is installed. Open it again to use it.", release.version);
    }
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
        assert_eq!(r.linux.as_deref(), Some("https://x/linux"));
        assert!(r.page.ends_with("/v0.2.0"));
    }
}
