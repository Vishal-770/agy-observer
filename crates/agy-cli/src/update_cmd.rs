use std::path::Path;
use std::process::Command;
use std::time::Duration;

use agy_core::atomic_write_bytes;
use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde_json::Value;

use crate::plugin_cmd;

const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/Vishal-770/agy-observer/releases/latest";

/// Pure-Rust SHA-256 (FIPS 180-4) so checksum verification works on every OS
/// with zero new crate dependencies and `#![forbid(unsafe_code)]`.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for (i, slot) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *slot =
                u32::from_be_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

pub(crate) fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

pub(crate) fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

pub(crate) fn parse_checksum_for_asset(sums_txt: &str, asset: &str) -> Option<String> {
    for line in sums_txt.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut iter = line.split_whitespace();
        let hash = iter.next()?;
        let name = iter.next()?.trim_start_matches('*');
        if name == asset && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn platform_asset_name() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("agy-observer-linux-x86_64"),
        ("macos", "aarch64") => Ok("agy-observer-macos-arm64"),
        ("windows", "x86_64") => Ok("agy-observer-windows-x86_64.exe"),
        (os, arch) => bail!(
            "No prebuilt release binary for {os}/{arch}; build from source with `cargo build --release -p agy-observer`"
        ),
    }
}

fn find_asset_url<'a>(release: &'a Value, name: &str) -> Option<&'a str> {
    release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(name))?
        .get("browser_download_url")
        .and_then(Value::as_str)
}

fn replace_binary(dst: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(windows)]
    {
        let staged = dst.with_extension("exe.new");
        let backup = dst.with_extension("exe.old");
        atomic_write_bytes(&staged, bytes)?;
        let _ = std::fs::remove_file(&backup);
        if dst.exists() {
            std::fs::rename(dst, &backup)
                .with_context(|| format!("failed to move existing {}", dst.display()))?;
        }
        if let Err(err) = std::fs::rename(&staged, dst) {
            let _ = std::fs::rename(&backup, dst);
            return Err(err).with_context(|| format!("failed to install {}", dst.display()));
        }
        let _ = std::fs::remove_file(&backup);
        Ok(())
    }

    #[cfg(not(windows))]
    {
        atomic_write_bytes(dst, bytes)?;
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dst)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(dst, perms)?;
        Ok(())
    }
}

pub fn run_update(check_only: bool, skip_plugin: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let client = Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(format!("agy-observer/{current}"))
        .build()
        .context("failed to initialize HTTP client")?;

    let release: Value = client
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("failed to check GitHub Releases")?
        .error_for_status()
        .context("GitHub Releases API returned an error")?
        .json()
        .context("failed to parse GitHub Releases response")?;

    let latest_tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .context("release payload missing tag_name")?;

    if !is_newer_version(current, latest_tag) {
        println!("Already up to date (v{current})");
        return Ok(());
    }

    if check_only {
        println!("Update available: v{current} -> {latest_tag}");
        println!("Run `agy-observer update` to install");
        return Ok(());
    }

    let asset = platform_asset_name()?;
    let bin_url = find_asset_url(&release, asset)
        .with_context(|| format!("release {latest_tag} is missing asset {asset}"))?;
    let sums_url = find_asset_url(&release, "SHA256SUMS.txt")
        .with_context(|| format!("release {latest_tag} is missing SHA256SUMS.txt"))?;

    println!("Updating v{current} -> {latest_tag} ({asset})...");
    let sums_txt = client
        .get(sums_url)
        .send()
        .context("failed to download SHA256SUMS.txt")?
        .error_for_status()
        .context("failed to fetch SHA256SUMS.txt")?
        .text()
        .context("failed to read SHA256SUMS.txt")?;

    let expected_hash = parse_checksum_for_asset(&sums_txt, asset)
        .with_context(|| format!("SHA256SUMS.txt has no entry for {asset}"))?;

    let bin_bytes = client
        .get(bin_url)
        .send()
        .context("failed to download release binary")?
        .error_for_status()
        .context("failed to fetch release binary")?
        .bytes()
        .context("failed to read release binary")?;

    let actual_hash = sha256_hex(&bin_bytes);
    if actual_hash != expected_hash {
        bail!("SHA-256 mismatch for {asset}: expected {expected_hash}, got {actual_hash}");
    }
    println!("Verified SHA-256 checksum");

    let exe_path =
        std::env::current_exe().context("failed to locate current agy-observer binary")?;
    replace_binary(&exe_path, &bin_bytes)?;
    println!("Updated {}", exe_path.display());

    if !skip_plugin && plugin_cmd::is_plugin_installed() {
        let status = Command::new(&exe_path)
            .arg("install-plugin")
            .status()
            .context("failed to invoke updated binary for `install-plugin`")?;
        if !status.success() {
            bail!("updated binary exited with {status} while refreshing plugin bundle");
        }
    }

    println!("Done! Restart or reload Antigravity if the plugin sidecar is running.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn version_comparison_handles_v_prefix() {
        assert!(is_newer_version("0.1.3", "v0.1.4"));
        assert!(is_newer_version("v0.1.3", "v0.2.0"));
        assert!(!is_newer_version("0.1.4", "v0.1.4"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
    }

    #[test]
    fn checksum_parser_matches_asset() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let txt = format!("{hash}  agy-observer-linux-x86_64\n");
        assert_eq!(
            parse_checksum_for_asset(&txt, "agy-observer-linux-x86_64").as_deref(),
            Some(hash)
        );
        assert!(parse_checksum_for_asset(&txt, "agy-observer-macos-arm64").is_none());
    }
}
