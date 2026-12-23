use super::{Region, VERSION};
use base64::prelude::*;
use reqwest::blocking::{Client, Response};
use ring::{digest, signature};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    time::Duration,
};

pub const ENDPOINT: &str =
    "https://api.github.com/repos/observer130/wuwa-tappo-linux/releases/latest";
const LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
    id: u64,
    state: String,
}

pub struct Update {
    pub version: String,
    pub notes: String,
    pub size: u64,
    id: u64,
    hash: String,
}
impl tauri::Resource for Update {}

fn version(s: &str) -> Result<[u32; 4], String> {
    let (base, revision) = s.split_once('-').ok_or("Invalid Linux revision")?;
    let parts: Vec<_> = base
        .split('.')
        .chain([revision])
        .map(|p| {
            let number = p.parse::<u32>().map_err(|_| "Invalid Linux version")?;
            if p != number.to_string() {
                return Err("Noncanonical version");
            }
            Ok(number)
        })
        .collect::<Result<_, _>>()?;
    parts.try_into().map_err(|_| "Invalid Linux version".into())
}

fn select(release: Release, region: Region, key: &[u8]) -> Result<Option<Update>, String> {
    let next = release
        .tag_name
        .strip_prefix('v')
        .ok_or("Invalid release tag")?;
    if release.draft || release.prerelease || version(next)? <= version(VERSION)? {
        return Ok(None);
    }
    let name = format!("wuwa-tappo-linux-{}-{next}-x86_64.tar.gz", region.name());
    let mut assets = release.assets.into_iter().filter(|a| a.name == name);
    let asset = assets.next().ok_or("Missing regional package")?;
    if assets.next().is_some() || asset.state != "uploaded" || !(1..=LIMIT).contains(&asset.size) {
        return Err("Invalid release assets".into());
    }
    let hash = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Missing GitHub SHA-256")?;
    let body = release.body.unwrap_or_default().replace("\r\n", "\n");
    let (notes, signatures) = body
        .trim()
        .rsplit_once("\n\n")
        .ok_or("Missing release signatures")?;
    let mut lines = signatures.lines();
    for r in [Region::Cn, Region::Global] {
        let encoded = lines
            .next()
            .and_then(|l| l.strip_prefix(&format!("<!-- wuwa-{} ", r.name())))
            .and_then(|s| s.strip_suffix(" -->"))
            .ok_or("Missing release signature")?;
        if region == r {
            let sig = BASE64_STANDARD
                .decode(encoded)
                .map_err(|_| "Invalid release signature")?;
            let message = format!("{name}\n{}\n{hash}\n{notes}", asset.size);
            signature::UnparsedPublicKey::new(&signature::ED25519, key)
                .verify(message.as_bytes(), &sig)
                .map_err(|_| "Release signature verification failed")?;
        }
    }
    if lines.next().is_some() {
        return Err("Unexpected signature data".into());
    }
    Ok(Some(Update {
        version: next.to_owned(),
        notes: notes.to_owned(),
        size: asset.size,
        id: asset.id,
        hash: hash.into(),
    }))
}

// No WebView cookies, supplied headers, alternate repositories or automatic redirects.
fn client(seconds: u64) -> Result<Client, String> {
    Client::builder()
        .user_agent("wuwa-tappo-linux")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(seconds))
        .build()
        .map_err(|_| "Cannot initialize HTTPS".into())
}
pub fn latest() -> Result<Option<Update>, String> {
    let key = BASE64_STANDARD
        .decode(include_str!("../../update.pub").trim())
        .map_err(|_| "Invalid build key")?;
    let response = client(20)?
        .get(ENDPOINT)
        .send()
        .map_err(|_| "GitHub update check failed")?;
    if response.status() != 200 {
        return Err(format!("GitHub update check: HTTP {}", response.status()));
    }
    let mut bytes = Vec::new();
    response
        .take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| "Incomplete release metadata")?;
    if bytes.len() > 1_048_576 {
        return Err("Release metadata too large".into());
    }
    select(
        serde_json::from_slice(&bytes).map_err(|_| "Invalid release metadata")?,
        super::REGION,
        &key,
    )
}

fn redirect(location: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(location).map_err(|_| "Invalid asset redirect")?;
    if url.scheme() != "https"
        || url.host_str() != Some("release-assets.githubusercontent.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with("/github-production-release-asset/")
    {
        return Err("Untrusted asset redirect".into());
    }
    Ok(url)
}

fn asset_response(id: u64) -> Result<Response, String> {
    let http = client(300)?;
    let mut response = http
        .get(format!(
            "https://api.github.com/repos/observer130/wuwa-tappo-linux/releases/assets/{id}"
        ))
        .header("Accept", "application/octet-stream")
        .send()
        .map_err(|_| "GitHub asset request failed")?;
    if response.status() == 302 {
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or("Missing asset redirect")?;
        response = http
            .get(redirect(location)?)
            .send()
            .map_err(|_| "Asset download failed")?;
    }
    if response.status() != 200 {
        return Err(format!("GitHub asset: HTTP {}", response.status()));
    }
    Ok(response)
}

impl Update {
    pub fn download(
        &self,
        output: impl Write,
        progress: impl Fn(usize) -> Result<(), String>,
    ) -> Result<(), String> {
        self.copy(asset_response(self.id)?, output, progress)
    }
    fn copy(
        &self,
        mut input: impl Read,
        mut output: impl Write,
        progress: impl Fn(usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut remaining = self.size;
        let mut buffer = [0; 65536];
        loop {
            let n = input
                .read(&mut buffer)
                .map_err(|_| "Interrupted download")?;
            if n == 0 {
                break;
            }
            remaining = remaining
                .checked_sub(n as u64)
                .ok_or("Oversized download")?;
            hash.update(&buffer[..n]);
            output
                .write_all(&buffer[..n])
                .map_err(|_| "Cannot write package")?;
            progress(n)?;
        }
        let actual: String = hash
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if remaining != 0 || actual != self.hash {
            return Err("Package checksum mismatch".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn numeric_revision_and_exact_version_shape() {
        assert!(version("1.0.6-10").unwrap() > version("1.0.6-9").unwrap());
        assert!(version("1.0.7-1").unwrap() > version("1.0.6-99").unwrap());
        for s in [
            "1.2.3",
            "v1.2.3-1",
            "1.2.3-01",
            "1.2.3-1.2",
            "1.2.3-+1",
            "1.2.3-1/../",
        ] {
            assert!(version(s).is_err());
        }
    }

    #[test]
    fn redirect_is_only_the_release_cdn() {
        let host = "https://release-assets.githubusercontent.com";
        let url = format!("{host}/github-production-release-asset/123/file?token=abc");
        assert!(redirect(&url).is_ok());
        for bad in [
            url.replace("https:", "http:"),
            url.replace(".com/", ".com.invalid/"),
            url.replace(".com/", ".com:444/"),
            url.replace("//", "//user@"),
            url.replace("github-production-release-asset", "other"),
            format!("{url}#x"),
        ] {
            assert!(redirect(&bad).is_err());
        }
    }

    #[test]
    fn node_signatures_bind_region_version_notes_and_download() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for d in ["src-tauri", "dist", "scripts"] {
            fs::create_dir(dir.join(d)).unwrap();
        }
        fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/sign-update.mjs"),
            dir.join("scripts/sign-update.mjs"),
        )
        .unwrap();
        let run = |args: &[&str]| {
            Command::new("node")
                .current_dir(dir)
                .env("XDG_CONFIG_HOME", dir)
                .arg("scripts/sign-update.mjs")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(run(&["generate"]));
        assert!(!run(&["generate"]));
        let key = BASE64_STANDARD
            .decode(
                fs::read_to_string(dir.join("src-tauri/update.pub"))
                    .unwrap()
                    .trim(),
            )
            .unwrap();
        let version = "9999.0.1-10";
        fs::write(
            dir.join("package.json"),
            format!(r#"{{"version":"{version}"}}"#),
        )
        .unwrap();
        let notes = dir.join(format!("dist/RELEASE_NOTES-v{version}.md"));
        fs::write(&notes, "更新\r\n\r\nEnglish\n").unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let name = |r: Region| format!("wuwa-tappo-linux-{}-{version}-x86_64.tar.gz", r.name());
        for r in [Region::Cn, Region::Global] {
            let file = name(r);
            fs::write(dir.join(&file), "abc").unwrap();
            fs::write(
                dir.join(format!("{file}.sha256")),
                format!("{hash}  {file}\n"),
            )
            .unwrap();
        }
        assert!(run(&["sign", "."]));
        assert!(!run(&["sign", "."]));
        let body = fs::read_to_string(notes).unwrap().replace('\n', "\r\n");
        let release = |r| Release {
            tag_name: format!("v{version}"),
            draft: false,
            prerelease: false,
            body: Some(body.clone()),
            assets: vec![Asset {
                name: name(r),
                size: 3,
                digest: Some(format!("sha256:{hash}")),
                id: 42,
                state: "uploaded".into(),
            }],
        };
        for r in [Region::Cn, Region::Global] {
            let update = select(release(r), r, &key).unwrap().unwrap();
            assert_eq!(update.notes, "更新\n\nEnglish");
            let mut bytes = Vec::new();
            update
                .copy(&b"abc"[..], &mut bytes, |n| {
                    assert_eq!(n, 3);
                    Ok(())
                })
                .unwrap();
            assert_eq!(bytes, b"abc");
            for bad in ["abcd", "ab", "xyz"] {
                assert!(update
                    .copy(bad.as_bytes(), std::io::sink(), |_| Ok(()))
                    .is_err());
            }
            let mut bad = release(r);
            bad.body = Some(body.replace("English", "altered"));
            assert!(select(bad, r, &key).is_err());
            let mut bad = release(r);
            bad.assets[0].size = 42;
            assert!(select(bad, r, &key).is_err());
            let mut old = release(r);
            old.tag_name = format!("v{VERSION}");
            assert!(select(old, r, &key).unwrap().is_none());
            let mut preview = release(r);
            preview.prerelease = true;
            assert!(select(preview, r, &key).unwrap().is_none());
            assert!(select(release(r), r, &[0; 32]).is_err());
        }
        assert!(select(release(Region::Global), Region::Cn, &key).is_err());
    }
}
