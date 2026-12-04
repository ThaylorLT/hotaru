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

use std::collections::HashMap;
use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

const LATEST: &str = "https://api.github.com/repos/kleemxnn/hotaru/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    /// Optional 64-char lowercase hex SHA-256 digest from GitHub's release API ("sha256:...")
    pub digest: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// the release's page on GitHub
    pub page: String,
    /// the Windows installer's asset
    pub setup: Option<Asset>,
    /// the Linux package's asset
    pub linux: Option<Asset>,
    /// the SHA256SUMS asset's download link, if present
    pub checksums: Option<String>,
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
    check_url(&url, &current())
}

fn check_url(url: &str, current_version: &str) -> Result<Option<Release>> {
    let body = ureq::get(url)
        .header("User-Agent", "hotaru")
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("couldn't reach GitHub")?
        .body_mut()
        .read_to_string()?;
    let release = parse(&body)?;
    Ok(newer(&release.version, current_version).then_some(release))
}

fn normalize_sha256(s: &str) -> Option<String> {
    let hex = s.trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn parse(body: &str) -> Result<Release> {
    let json: serde_json::Value = serde_json::from_str(body)?;
    let tag = json["tag_name"].as_str().ok_or_else(|| anyhow!("no tag in the release"))?;
    let assets = json["assets"].as_array();
    let find_asset = |prefix: &str, suffix: &str| {
        assets.into_iter().flatten().find_map(|asset| {
            let name = asset["name"].as_str()?;
            if !(name.starts_with(prefix) && name.ends_with(suffix)) {
                return None;
            }
            let url = asset["browser_download_url"].as_str()?.to_string();
            let digest = asset["digest"]
                .as_str()
                .and_then(|d| d.strip_prefix("sha256:"))
                .and_then(normalize_sha256);
            Some(Asset { name: name.to_string(), url, digest })
        })
    };
    let checksums = assets.into_iter().flatten().find_map(|asset| {
        let name = asset["name"].as_str()?;
        (name == "SHA256SUMS" || name == "SHA256SUMS.txt")
            .then(|| asset["browser_download_url"].as_str().map(String::from))
            .flatten()
    });
    let (setup, linux) = (find_asset("hotaru-setup-", ".exe"), find_asset("hotaru-linux-x86_64-", ".tar.gz"));
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: json["html_url"].as_str().unwrap_or("https://github.com/kleemxnn/hotaru/releases/latest").to_string(),
        setup,
        linux,
        checksums,
    })
}

/// Parse a standard `sha256sum` file (`<64-hex>  <filename>` or `<64-hex> *<filename>`).
fn parse_sha256sums(body: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((hash, rest)) = line.split_once(|c: char| c.is_ascii_whitespace()) else { continue };
        let Some(hash) = normalize_sha256(hash) else { continue };
        let name = rest.trim_start().trim_start_matches('*');
        if !name.is_empty() {
            map.insert(name.to_string(), hash);
        }
    }
    map
}

/// Resolve the expected SHA-256 hex digest for `asset` from the release's `SHA256SUMS` file,
/// falling back to the GitHub API's asset `digest` field if `SHA256SUMS` isn't present.
fn resolve_checksum(release: &Release, asset: &Asset) -> Result<String> {
    if let Some(url) = release.checksums.as_deref() {
        let body = ureq::get(url)
            .header("User-Agent", "hotaru")
            .call()
            .context("couldn't download SHA256SUMS")?
            .body_mut()
            .read_to_string()
            .context("couldn't read SHA256SUMS")?;
        let sums = parse_sha256sums(&body);
        if let Some(expected) = sums.get(&asset.name) {
            return Ok(expected.clone());
        }
        bail!("SHA256SUMS has no checksum for {}", asset.name);
    }
    asset
        .digest
        .clone()
        .ok_or_else(|| anyhow!("this release has no SHA-256 checksum to verify {}", asset.name))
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

/// Download `url` to `path`, reporting 0–100, and verify its SHA-256 digest against `expected_sha256`.
/// Removes `path` if the download is incomplete or the checksum does not match.
fn download_verified(url: &str, expected_sha256: &str, path: &std::path::Path, mut progress: impl FnMut(u8)) -> Result<()> {
    let expected = normalize_sha256(expected_sha256).ok_or_else(|| anyhow!("invalid expected SHA-256 checksum"))?;
    let response = ureq::get(url).header("User-Agent", "hotaru").call().context("couldn't download the update")?;
    let total: u64 = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    let mut body = response.into_body().into_reader();
    let mut file = std::fs::File::create(path).with_context(|| format!("couldn't write {}", path.display()))?;
    let mut hasher = Sha256::new();
    let (mut done, mut shown) = (0u64, 0u8);
    let mut buf = vec![0u8; 64 * 1024];
    let result = (|| -> Result<String> {
        loop {
            let n = body.read(&mut buf).context("the download broke off")?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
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
        if total > 0 && done < total {
            bail!("the download broke off");
        }
        let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(actual)
    })();
    drop(file);
    match result {
        Ok(actual) if actual == expected => Ok(()),
        Ok(actual) => {
            let _ = std::fs::remove_file(path);
            bail!("update checksum mismatch (expected {expected}, got {actual})");
        }
        Err(e) => {
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

fn install_windows(release: &Release, progress: impl Fn(u8)) -> Result<()> {
    let asset = release.setup.as_ref().ok_or_else(|| anyhow!("this release has no installer"))?;
    let expected = resolve_checksum(release, asset)?;
    let path = std::env::temp_dir().join(format!("hotaru-setup-{}.exe", release.version));
    download_verified(&asset.url, &expected, &path, progress)?;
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
    let asset = release.linux.as_ref().ok_or_else(|| anyhow!("this release has no Linux package"))?;
    let expected = resolve_checksum(release, asset)?;
    let exe = std::env::current_exe().context("can't tell where hotaru is")?;
    let dir = exe.parent().context("hotaru isn't in a folder")?.to_path_buf();
    let work = std::env::temp_dir().join(format!("hotaru-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let result = (|| {
        let package = work.join("package.tar.gz");
        download_verified(&asset.url, &expected, &package, progress)?;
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
    use std::io::BufRead;
    use std::net::TcpListener;

    fn sha256_hex(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Tiny single-shot-per-request local HTTP server for testing `check_url`, `resolve_checksum`,
    /// and `download_verified` without touching the network.
    fn serve(routes: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let map: HashMap<String, Vec<u8>> = routes.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                // drain headers
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) <= 2 {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let mut stream = stream;
                if let Some(body) = map.get(path) {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });
        format!("http://{addr}")
    }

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
        let digest = sha256_hex(b"linux-payload");
        let body = format!(
            r#"{{"tag_name":"v0.2.0","html_url":"https://github.com/kleemxnn/hotaru/releases/tag/v0.2.0",
            "assets":[{{"name":"hotaru-linux-x86_64-0.2.0.tar.gz","browser_download_url":"https://x/linux","digest":"sha256:{digest}"}},
                      {{"name":"hotaru-portable-0.2.0.zip","browser_download_url":"https://x/zip"}},
                      {{"name":"hotaru-setup-0.2.0.exe","browser_download_url":"https://x/setup"}},
                      {{"name":"SHA256SUMS","browser_download_url":"https://x/SHA256SUMS"}}]}}"#
        );
        let r = parse(&body).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.setup.as_ref().map(|a| a.url.as_str()), Some("https://x/setup"));
        assert_eq!(r.linux.as_ref().map(|a| a.url.as_str()), Some("https://x/linux"));
        assert_eq!(r.linux.as_ref().and_then(|a| a.digest.as_deref()), Some(digest.as_str()));
        assert_eq!(r.checksums.as_deref(), Some("https://x/SHA256SUMS"));
        assert!(r.page.ends_with("/v0.2.0"));
    }

    #[test]
    fn parses_sha256sums() {
        let h1 = sha256_hex(b"one");
        let h2 = sha256_hex(b"two").to_uppercase();
        let body = format!(
            "# comment\n\n{h1}  hotaru-linux-x86_64-0.2.0.tar.gz\r\n{h2} *hotaru-setup-0.2.0.exe\nbadhash  ignored.bin\n"
        );
        let map = parse_sha256sums(&body);
        assert_eq!(map.get("hotaru-linux-x86_64-0.2.0.tar.gz").map(String::as_str), Some(h1.as_str()));
        assert_eq!(map.get("hotaru-setup-0.2.0.exe").map(String::as_str), Some(h2.to_lowercase().as_str()));
        assert!(!map.contains_key("ignored.bin"));
    }

    #[test]
    fn verifies_download_against_sha256sums_and_rejects_corruption() {
        let payload = b"pretend tar.gz release payload".to_vec();
        let good_hash = sha256_hex(&payload);
        let bad_payload = b"tampered release payload".to_vec();
        let sums = format!("{good_hash}  hotaru-linux-x86_64-0.2.0.tar.gz\n");
        let base = serve(vec![
            ("/SHA256SUMS", sums.into_bytes()),
            ("/good.tar.gz", payload.clone()),
            ("/bad.tar.gz", bad_payload),
        ]);
        let release_json = format!(
            r#"{{"tag_name":"v0.2.0","html_url":"{base}/tag","assets":[
                {{"name":"hotaru-linux-x86_64-0.2.0.tar.gz","browser_download_url":"{base}/good.tar.gz"}},
                {{"name":"SHA256SUMS","browser_download_url":"{base}/SHA256SUMS"}}
            ]}}"#
        );
        let api_base = serve(vec![("/latest", release_json.into_bytes())]);

        let release = check_url(&format!("{api_base}/latest"), "0.1.0").unwrap().unwrap();
        let asset = release.linux.as_ref().unwrap();
        let expected = resolve_checksum(&release, asset).unwrap();
        assert_eq!(expected, good_hash);

        let dir = std::env::temp_dir().join(format!("hotaru-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Valid download succeeds and keeps file
        let good_path = dir.join("good.tar.gz");
        let mut saw_100 = false;
        download_verified(&asset.url, &expected, &good_path, |p| {
            if p == 100 {
                saw_100 = true;
            }
        })
        .unwrap();
        assert!(saw_100);
        assert_eq!(std::fs::read(&good_path).unwrap(), payload);

        // Corrupted download fails and deletes the bad file
        let bad_path = dir.join("bad.tar.gz");
        let err = download_verified(&format!("{base}/bad.tar.gz"), &expected, &bad_path, |_| ()).unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "unexpected error: {err}");
        assert!(!bad_path.exists(), "corrupted file must be removed");

        // Fallback to GitHub asset digest when SHA256SUMS is absent
        let digest_only = Release {
            version: "0.2.0".into(),
            page: String::new(),
            setup: None,
            linux: Some(Asset {
                name: "hotaru-linux-x86_64-0.2.0.tar.gz".into(),
                url: format!("{base}/good.tar.gz"),
                digest: Some(good_hash.clone()),
            }),
            checksums: None,
        };
        assert_eq!(resolve_checksum(&digest_only, digest_only.linux.as_ref().unwrap()).unwrap(), good_hash);

        // Missing both SHA256SUMS and asset digest is refused
        let unsigned = Release {
            version: "0.2.0".into(),
            page: String::new(),
            setup: None,
            linux: Some(Asset {
                name: "hotaru-linux-x86_64-0.2.0.tar.gz".into(),
                url: format!("{base}/good.tar.gz"),
                digest: None,
            }),
            checksums: None,
        };
        assert!(resolve_checksum(&unsigned, unsigned.linux.as_ref().unwrap()).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
