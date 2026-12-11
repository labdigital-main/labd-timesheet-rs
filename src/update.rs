//! Updating itself: a background thread looks for a newer release when Lazy starts (and every
//! few hours while it runs), downloads the binary for this machine, checks it and swaps it in
//! for the running one. The new version runs from the next start; the user is told.
//!
//! Releases are published to a place anyone can read (no login), as plain files next to each
//! other: `latest.json` and one binary per platform. `latest.json`:
//!
//! ```json
//! { "version": "1.4.0",
//!   "assets": { "aarch64-apple-darwin": { "file": "timesheet-v1.4.0-aarch64-apple-darwin", "sha256": "…" } } }
//! ```
//!
//! `latest.json` is signed: `latest.json.sig` holds an Ed25519 signature of its exact bytes, made
//! by the Release workflow with a private key only the repository's secret holds. Lazy has the
//! public key built in ([`SIGNING_KEY`]) and installs nothing from a `latest.json` that isn't
//! signed with it. The manifest names each binary's SHA-256, so the signature covers the binaries.
//!
//! Nothing here may get in the way of booking hours: every failure is dropped (and noted in the
//! cache folder's `update.log`), and nothing runs with `--demo` or `--dry-run`.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Where releases are published, when `[update] url` doesn't say.
pub const DEFAULT_URL: &str = "https://github.com/labdigital-main/labd-timesheet-rs/releases/latest/download";

/// The public half of the key releases are signed with: an Ed25519 public key, 32 bytes as 64
/// hexadecimal characters. Without it no update is installed. See "Releasing" in the README.
pub const SIGNING_KEY: &str = "b7f576a7e47bd24fef3c0163eb8318e06c2da1d49e8313040480ffb497343583";

/// This build's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// This build's platform, as release assets are named. Empty for a platform without releases.
pub const TARGET: &str = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "aarch64-apple-darwin"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "x86_64-apple-darwin"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "x86_64-unknown-linux-gnu"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "aarch64-unknown-linux-gnu"
} else {
    ""
};

/// How often a running Lazy looks again.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The new version is in place; it runs from the next start.
    Updated { version: String },
    /// A newer version exists, but this installation can't be replaced from here (no write access).
    Blocked { version: String },
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    UpToDate,
    Updated(String),
    Blocked(String),
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    assets: BTreeMap<String, Asset>,
}

#[derive(Deserialize)]
struct Asset {
    file: String,
    sha256: String,
}

/// Look for updates in the background. Events come on the returned channel.
pub fn spawn(base: String) -> Receiver<Event> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let Some(key) = signing_key() else {
            log("no valid release key is built in: not updating");
            return;
        };
        let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return };
        if !updatable(&exe) || TARGET.is_empty() {
            return;
        }
        loop {
            let event = match update_once(&base, CURRENT, TARGET, &exe, &key) {
                Ok(Outcome::Updated(version)) => Some(Event::Updated { version }),
                Ok(Outcome::Blocked(version)) => Some(Event::Blocked { version }),
                Ok(Outcome::UpToDate) => None,
                Err(e) => {
                    log(&format!("{e:#}"));
                    None
                }
            };
            if let Some(event) = event {
                // said once: after this there is nothing left to do
                let _ = tx.send(event);
                return;
            }
            std::thread::sleep(EVERY);
        }
    });
    rx
}

/// A binary that was installed rather than built from source or by `cargo install`.
pub fn updatable(exe: &Path) -> bool {
    let from_source = exe.ancestors().skip(1).take(6).any(|dir| dir.join("Cargo.toml").exists());
    let cargo_bin = exe.components().any(|c| c.as_os_str() == ".cargo");
    !from_source && !cargo_bin
}

/// The key built in, when it is a real one.
fn signing_key() -> Option<Vec<u8>> {
    decode_hex(SIGNING_KEY).filter(|k| k.len() == 32)
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

/// One look: if the release in `base`, signed with `key`, is newer than `current`, replace `exe` with it.
pub fn update_once(base: &str, current: &str, target: &str, exe: &Path, key: &[u8]) -> Result<Outcome> {
    let base = base.trim_end_matches('/');
    let _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::blocking::Client::builder()
        .user_agent(concat!("timesheet-rs/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()?;
    let fetch = |name: &str| -> Result<Vec<u8>> {
        let response = http.get(format!("{base}/{name}")).timeout(Duration::from_secs(15)).send()?.error_for_status();
        Ok(response.with_context(|| format!("reading {name}"))?.bytes()?.to_vec())
    };
    let (manifest, signature) = (fetch("latest.json")?, fetch("latest.json.sig")?);
    // nothing in latest.json is believed before this
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(&manifest, &signature)
        .map_err(|_| anyhow::anyhow!("latest.json isn't signed with the release key"))?;
    let manifest: Manifest = serde_json::from_slice(&manifest).context("latest.json isn't what it should be")?;
    let (Some(remote), Some(have)) = (parse_version(&manifest.version), parse_version(current)) else {
        bail!("can't compare versions {:?} and {current:?}", manifest.version);
    };
    if remote <= have {
        return Ok(Outcome::UpToDate);
    }
    let Some(asset) = manifest.assets.get(target) else { return Ok(Outcome::UpToDate) };
    if asset.file.is_empty() || asset.file.contains(['/', '\\']) || asset.file.starts_with('.') {
        bail!("odd file name {:?} in latest.json", asset.file);
    }
    let version = manifest.version.trim().trim_start_matches('v').to_string();

    // the file is written next to the one it replaces (a rename is then one step)
    let Some(dir) = exe.parent() else { bail!("no folder for {}", exe.display()) };
    let tmp = dir.join(format!(".timesheet-update-{}", std::process::id()));
    match std::fs::File::create(&tmp) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            log(&format!("{version} is available, but {} can't be written to", dir.display()));
            return Ok(Outcome::Blocked(version));
        }
        Err(e) => return Err(e).with_context(|| format!("writing in {}", dir.display())),
    }
    let result = download_and_swap(&http, &format!("{base}/{}", asset.file), &asset.sha256, &tmp, exe);
    let _ = std::fs::remove_file(&tmp);
    result?;
    #[cfg(target_os = "macos")]
    refresh_app_bundle(exe, &version);
    Ok(Outcome::Updated(version))
}

fn download_and_swap(http: &reqwest::blocking::Client, url: &str, sha256: &str, tmp: &Path, exe: &Path) -> Result<()> {
    let bytes = http.get(url).send()?.error_for_status().with_context(|| format!("downloading {url}"))?.bytes()?;
    if !hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref()).eq_ignore_ascii_case(sha256.trim()) {
        bail!("the download of {url} doesn't match its checksum");
    }
    if !looks_like_a_program(&bytes) {
        bail!("{url} isn't a program");
    }
    std::fs::write(tmp, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    // atomic, and fine while the old one is running
    std::fs::rename(tmp, exe).with_context(|| format!("replacing {}", exe.display()))
}

/// ELF or Mach-O (also a universal one), and not a few bytes of an error page.
fn looks_like_a_program(bytes: &[u8]) -> bool {
    bytes.len() > 1_000_000
        && (bytes.starts_with(b"\x7fELF")
            || bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
            || bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
            || bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe]))
}

/// `1.4.0` (also `v1.4.0`) as numbers; a pre-release (`1.4.0-rc.1`) is never offered.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    if v.contains(['-', '+']) {
        return None;
    }
    let mut parts = v.split('.');
    let n = |p: Option<&str>| p?.parse().ok();
    let version = (n(parts.next())?, n(parts.next())?, n(parts.next())?);
    parts.next().is_none().then_some(version)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// When the program is the one in `Lazy.app`: the version Finder shows, and the signature (the
/// app is signed ad hoc, and changed since). Best effort: the program runs either way.
#[cfg(target_os = "macos")]
fn refresh_app_bundle(exe: &Path, version: &str) {
    let Some(app) = exe.parent().and_then(Path::parent).and_then(Path::parent) else { return };
    if app.extension().is_none_or(|e| e != "app") {
        return;
    }
    let plist = app.join("Contents/Info.plist");
    if let Ok(text) = std::fs::read_to_string(&plist) {
        let text = set_plist_string(&set_plist_string(&text, "CFBundleShortVersionString", version), "CFBundleVersion", version);
        let _ = std::fs::write(&plist, text);
    }
    let signed = std::process::Command::new("codesign").args(["--force", "--sign", "-", "--timestamp=none"]).arg(app).output();
    if !signed.is_ok_and(|o| o.status.success()) {
        log("couldn't sign the updated app again");
    }
}

/// `<key>KEY</key><string>…</string>` with a new value.
#[cfg(any(target_os = "macos", test))]
fn set_plist_string(text: &str, key: &str, value: &str) -> String {
    let marker = format!("<key>{key}</key><string>");
    let Some(from) = text.find(&marker).map(|i| i + marker.len()) else { return text.to_string() };
    let Some(len) = text[from..].find("</string>") else { return text.to_string() };
    format!("{}{value}{}", &text[..from], &text[from + len..])
}

/// The last thing that went wrong, for whoever wonders why Lazy doesn't update.
fn log(message: &str) {
    // tests must not write in the real cache folder
    if cfg!(test) {
        return;
    }
    let path: PathBuf = dirs::cache_dir().unwrap_or_default().join("timesheet-rs").join("update.log");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format!("{} {message}\n", chrono::Local::now().format("%Y-%m-%d %H:%M")));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A web server for the files given (path → bytes), until the test ends.
    fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                // a body of `->/other` redirects there, as GitHub's `releases/latest/download` does
                let (status, body) = match files.iter().find(|(p, _)| *p == path) {
                    Some((_, body)) if body.starts_with(b"->") => (format!("302 Found\r\nLocation: {}", String::from_utf8_lossy(&body[2..])), Vec::new()),
                    Some((_, body)) => ("200 OK".to_string(), body.clone()),
                    None => ("404 Not Found".to_string(), b"nope".to_vec()),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://{addr}")
    }

    fn key_pair() -> Ed25519KeyPair {
        let rng = ring::rand::SystemRandom::new();
        Ed25519KeyPair::from_pkcs8(Ed25519KeyPair::generate_pkcs8(&rng).unwrap().as_ref()).unwrap()
    }

    fn program(tag: u8) -> Vec<u8> {
        let mut bytes = b"\x7fELF".to_vec();
        bytes.resize(1_100_000, tag);
        bytes
    }

    fn manifest(version: &str, target: &str, file: &str, program: &[u8]) -> Vec<u8> {
        let sha = hex(ring::digest::digest(&ring::digest::SHA256, program).as_ref());
        format!(r#"{{"version":"{version}","assets":{{"{target}":{{"file":"{file}","sha256":"{sha}"}}}}}}"#).into_bytes()
    }

    /// `latest.json` and its signature, as the Release workflow publishes them.
    fn signed(keys: &Ed25519KeyPair, manifest: Vec<u8>) -> Vec<(String, Vec<u8>)> {
        let sig = keys.sign(&manifest).as_ref().to_vec();
        vec![("/latest.json".into(), manifest), ("/latest.json.sig".into(), sig)]
    }

    fn files(mut release: Vec<(String, Vec<u8>)>, more: Vec<(&str, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
        release.extend(more.into_iter().map(|(p, b)| (p.to_string(), b)));
        release
    }

    fn installed() -> (tempdir::Dir, PathBuf) {
        let dir = tempdir::Dir::new();
        let exe = dir.path().join("timesheet");
        std::fs::write(&exe, program(1)).unwrap();
        (dir, exe)
    }

    /// A folder that goes away (no extra crate).
    mod tempdir {
        use std::path::{Path, PathBuf};
        pub struct Dir(PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let path = std::env::temp_dir().join(format!("timesheet-update-test-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&path).unwrap();
                Dir(path)
            }
            pub fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn versions_compare_as_numbers_and_prereleases_are_ignored() {
        assert!(parse_version("1.10.0") > parse_version("1.9.9"));
        assert_eq!(parse_version("v1.4.0"), Some((1, 4, 0)));
        for bad in ["", "1.4", "1.4.0.1", "1.4.x", "1.4.0-rc.1", "latest"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_newer_release_replaces_the_program() {
        let (keys, new) = (key_pair(), program(2));
        let base = serve(files(signed(&keys, manifest("1.4.0", "x-test", "timesheet-v1.4.0-x-test", &new)), vec![("/timesheet-v1.4.0-x-test", new.clone())]));
        let (dir, exe) = installed();
        assert_eq!(update_once(&base, "1.3.0", "x-test", &exe, keys.public_key().as_ref()).unwrap(), Outcome::Updated("1.4.0".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), new);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0o111, "still runnable");
        }
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["timesheet"], "no temporary file left");
    }

    #[test]
    fn redirects_are_followed_like_githubs_latest_download() {
        let (keys, new) = (key_pair(), program(2));
        let release = signed(&keys, manifest("1.4.0", "x-test", "f", &new));
        let (json, sig) = (release[0].1.clone(), release[1].1.clone());
        let base = serve(vec![
            ("/latest/latest.json".into(), b"->/objects/manifest".to_vec()),
            ("/objects/manifest".into(), json),
            ("/latest/latest.json.sig".into(), b"->/objects/sig".to_vec()),
            ("/objects/sig".into(), sig),
            ("/latest/f".into(), b"->/objects/binary".to_vec()),
            ("/objects/binary".into(), new.clone()),
        ]);
        let (_dir, exe) = installed();
        assert_eq!(update_once(&format!("{base}/latest"), "1.3.0", "x-test", &exe, keys.public_key().as_ref()).unwrap(), Outcome::Updated("1.4.0".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), new);
    }

    #[test]
    fn the_same_or_an_older_release_changes_nothing() {
        let (keys, new) = (key_pair(), program(2));
        let base = serve(files(signed(&keys, manifest("1.3.0", "x-test", "f", &new)), vec![("/f", new)]));
        let (_dir, exe) = installed();
        let key = keys.public_key().as_ref().to_vec();
        assert_eq!(update_once(&base, "1.3.0", "x-test", &exe, &key).unwrap(), Outcome::UpToDate);
        assert_eq!(update_once(&base, "1.9.0", "x-test", &exe, &key).unwrap(), Outcome::UpToDate);
        // a release without a build for this platform
        assert_eq!(update_once(&base, "1.0.0", "other", &exe, &key).unwrap(), Outcome::UpToDate);
        assert_eq!(std::fs::read(&exe).unwrap(), program(1));
    }

    #[test]
    fn a_release_that_isnt_signed_with_our_key_is_never_installed() {
        let (ours, theirs, new) = (key_pair(), key_pair(), program(2));
        let (_dir, exe) = installed();
        let key = ours.public_key().as_ref().to_vec();
        let m = manifest("1.4.0", "x-test", "f", &new);
        let sig_error = |base: String| update_once(&base, "1.3.0", "x-test", &exe, &key).unwrap_err().to_string();
        // signed with another key
        assert!(sig_error(serve(files(signed(&theirs, m.clone()), vec![("/f", new.clone())]))).contains("signed"));
        // no signature at all
        assert!(sig_error(serve(vec![("/latest.json".into(), m.clone()), ("/f".into(), new.clone())])).contains("latest.json.sig"));
        // a real signature, but of another manifest: the one served was changed
        let mut changed = signed(&ours, m.clone());
        changed[0].1 = manifest("1.4.0", "x-test", "f", &program(9));
        assert!(sig_error(serve(files(changed, vec![("/f", new.clone())]))).contains("signed"));
        // garbage for a signature
        let garbage = vec![("/latest.json".into(), m), ("/latest.json.sig".into(), b"nope".to_vec()), ("/f".into(), new)];
        assert!(sig_error(serve(garbage)).contains("signed"));
        assert_eq!(std::fs::read(&exe).unwrap(), program(1));
    }

    #[test]
    fn a_download_that_doesnt_match_is_never_installed() {
        let (keys, new) = (key_pair(), program(2));
        let key = keys.public_key().as_ref().to_vec();
        // signed, but the checksum is of another file; and a file that isn't a program at all
        let wrong = manifest("1.4.0", "x-test", "f", &program(3));
        let base = serve(files(signed(&keys, wrong), vec![("/f", new)]));
        let (_dir, exe) = installed();
        assert!(update_once(&base, "1.3.0", "x-test", &exe, &key).unwrap_err().to_string().contains("checksum"));
        let page = b"<html>not found</html>".to_vec();
        let base = serve(files(signed(&keys, manifest("1.4.0", "x-test", "f", &page)), vec![("/f", page)]));
        assert!(update_once(&base, "1.3.0", "x-test", &exe, &key).unwrap_err().to_string().contains("isn't a program"));
        assert_eq!(std::fs::read(&exe).unwrap(), program(1));
        // no release published at all, or a name that points elsewhere
        assert!(update_once(&serve(vec![]), "1.3.0", "x-test", &exe, &key).is_err());
        let sneaky = format!(r#"{{"version":"1.4.0","assets":{{"x-test":{{"file":"../x","sha256":"{}"}}}}}}"#, "0".repeat(64)).into_bytes();
        assert!(update_once(&serve(signed(&keys, sneaky)), "1.3.0", "x-test", &exe, &key).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cant_be_written_to_is_reported_not_failed() {
        use std::os::unix::fs::PermissionsExt;
        let (keys, new) = (key_pair(), program(2));
        let base = serve(files(signed(&keys, manifest("1.4.0", "x-test", "f", &new)), vec![("/f", new)]));
        let (dir, exe) = installed();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        // running as root nothing is refused
        let writable = std::fs::File::create(dir.path().join("probe")).is_ok();
        let outcome = update_once(&base, "1.3.0", "x-test", &exe, keys.public_key().as_ref());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert_eq!(outcome.unwrap(), Outcome::Blocked("1.4.0".into()));
            assert_eq!(std::fs::read(&exe).unwrap(), program(1));
        }
    }

    #[test]
    fn only_installed_programs_update_themselves() {
        let dir = tempdir::Dir::new();
        let exe = dir.path().join("bin/timesheet");
        assert!(updatable(&exe));
        assert!(!updatable(&dir.path().join(".cargo/bin/timesheet")));
        // a build from source: Cargo.toml up the tree (target/debug/timesheet)
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        assert!(!updatable(&dir.path().join("target/debug/timesheet")));
    }

    #[test]
    fn the_key_built_in_is_a_real_one() {
        // without it no installed Lazy would ever update again
        assert!(signing_key().is_some(), "SIGNING_KEY must be 64 hexadecimal characters: {SIGNING_KEY:?}");
        assert_eq!(decode_hex("00ff10"), Some(vec![0, 255, 16]));
        for bad in ["0", "zz", "0é"] {
            assert_eq!(decode_hex(bad), None, "{bad:?}");
        }
    }

    /// What the Release workflow does (scripts/sign-manifest.sh): `openssl` makes the key and the
    /// signature, and the app, with `ring`, has to accept them. Skipped without a modern `openssl`.
    #[test]
    fn a_signature_made_by_openssl_is_accepted() {
        use std::process::Command;
        let dir = tempdir::Dir::new();
        let path = |name: &str| dir.path().join(name);
        let run = |args: &[&str]| Command::new("openssl").args(args).output().ok().filter(|o| o.status.success());
        let (key, json, sig) = (path("key.pem"), path("latest.json"), path("latest.json.sig"));
        let manifest = manifest("1.4.0", "x-test", "f", b"program");
        std::fs::write(&json, &manifest).unwrap();
        let s = |p: &PathBuf| p.to_str().unwrap().to_string();
        let made = run(&["genpkey", "-algorithm", "ED25519", "-out", &s(&key)])
            .and_then(|_| run(&["pkeyutl", "-sign", "-rawin", "-inkey", &s(&key), "-in", &s(&json), "-out", &s(&sig)]))
            .and_then(|_| run(&["pkey", "-in", &s(&key), "-pubout", "-outform", "DER"]));
        let Some(der) = made else {
            eprintln!("skipped: no openssl that signs with Ed25519");
            return;
        };
        // the public key is the last 32 bytes of its DER form, as the script takes it
        let public = &der.stdout[der.stdout.len() - 32..];
        let signature = std::fs::read(&sig).unwrap();
        let verify = |bytes: &[u8]| ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public).verify(bytes, &signature);
        assert!(verify(&manifest).is_ok(), "ring refuses what openssl signed");
        assert!(verify(b"{}").is_err());
    }

    #[test]
    fn the_version_in_the_app_is_set() {
        let plist = "<key>CFBundleShortVersionString</key><string>1.3.0</string>\n<key>CFBundleVersion</key><string>1.3.0</string>";
        let text = set_plist_string(&set_plist_string(plist, "CFBundleShortVersionString", "1.4.0"), "CFBundleVersion", "1.4.0");
        assert_eq!(text, "<key>CFBundleShortVersionString</key><string>1.4.0</string>\n<key>CFBundleVersion</key><string>1.4.0</string>");
        assert_eq!(set_plist_string("nothing", "CFBundleVersion", "1"), "nothing");
    }
}
