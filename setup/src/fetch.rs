//! Downloads the models. Each one is finished under another name next to its place, so a running
//! program keeps its files, and a download that was cut off continues.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{describe, patiently, system};

pub const CANCELLED: &str = "cancelled";
const OFFLINE: &str = "offline";
/// Failures in a row, with not a byte received, before giving up.
const TRIES: u32 = 4;

#[derive(Deserialize)]
pub struct Model {
    pub name: String,
    url: String,
    gzip: bool,
    /// Bytes to download.
    pub download: u64,
    /// Bytes on the disk.
    pub size: u64,
    /// Of the unpacked file.
    sha256: String,
}

fn models() -> &'static [Model] {
    static MODELS: OnceLock<Vec<Model>> = OnceLock::new();
    MODELS.get_or_init(|| serde_json::from_str(include_str!("../../scripts/models.json")).expect("models.json"))
}

impl Model {
    fn place(&self, dir: &Path) -> PathBuf {
        dir.join("models").join(&self.name)
    }

    /// What has been received so far.
    fn part(&self, dir: &Path) -> PathBuf {
        dir.join("models").join(format!("{}.part", self.name))
    }

    /// Complete and checked, waiting to be put in place.
    fn ready(&self, dir: &Path) -> PathBuf {
        dir.join("models").join(format!("{}.new", self.name))
    }

    fn is_at(&self, path: &Path) -> bool {
        len(path) == self.size && File::open(path).and_then(|f| copy_hashed(f, io::sink())).is_ok_and(|h| h == self.sha256)
    }

    /// Unpacks and checks a complete download. `Ok(false)`: these are not the right bytes.
    fn finish(&self, dir: &Path) -> io::Result<bool> {
        let (part, ready) = (self.part(dir), self.ready(dir));
        let right = if self.gzip {
            let unpacked = copy_hashed(flate2::read::GzDecoder::new(File::open(&part)?), File::create(&ready)?);
            match unpacked {
                Ok(hash) => hash == self.sha256,
                Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => false,
                Err(e) => return Err(e),
            }
        } else {
            let right = self.is_at(&part);
            if right {
                fs::rename(&part, &ready)?;
            }
            right
        };
        let _ = fs::remove_file(&part);
        if !right {
            let _ = fs::remove_file(&ready);
        }
        Ok(right)
    }
}

fn len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn copy_hashed(mut from: impl Read, mut to: impl Write) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        to.write_all(&buf[..n])?;
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn total_size() -> u64 {
    models().iter().map(|m| m.size).sum()
}

/// For showing only, so files are told by their size.
pub fn download_size(dir: &Path) -> u64 {
    models().iter().filter(|m| len(&m.place(dir)) != m.size).map(|m| m.download).sum()
}

/// Models that are not in `dir` yet, or are damaged there.
pub fn missing(dir: &Path) -> Vec<&'static Model> {
    models().iter().filter(|m| !m.is_at(&m.place(dir))).collect()
}

/// Everything this module may leave in the install folder.
pub fn all_paths() -> impl Iterator<Item = String> {
    models().iter().flat_map(|m| ["", ".part", ".new"].map(|end| format!("models/{}{end}", m.name)))
}

pub fn download(
    missing: &[&Model],
    dir: &Path,
    cancelled: &AtomicBool,
    mut received: impl FnMut(u64),
) -> Result<(), String> {
    fs::create_dir_all(dir.join("models")).map_err(describe)?;
    let mut before = 0;
    for model in missing {
        let mut spoiled = 0;
        while !model.is_at(&model.ready(dir)) {
            receive(model, dir, cancelled, |n| received(before + n))?;
            if !model.finish(dir).map_err(describe)? {
                spoiled += 1;
                if spoiled == 2 {
                    return Err("damaged".into());
                }
            }
        }
        before += model.download;
        received(before);
    }
    Ok(())
}

fn receive(model: &Model, dir: &Path, cancelled: &AtomicBool, mut received: impl FnMut(u64)) -> Result<(), String> {
    let part = model.part(dir);
    let mut failures = 0;
    loop {
        let had = len(&part);
        if had == model.download {
            return Ok(());
        }
        if had > model.download {
            fs::remove_file(&part).map_err(describe)?;
            continue;
        }
        // curl is a part of Windows 10 and 11. "-q" keeps the user's own curl settings out.
        let mut curl = system::hidden("curl.exe")
            .args(["-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https"])
            .args(["--connect-timeout", "15", "--speed-limit", "1000", "--speed-time", "20", "-C", "-", "-o"])
            .arg(&part)
            .arg(&model.url)
            .spawn()
            .map_err(describe)?;
        let status = loop {
            if cancelled.load(Ordering::SeqCst) {
                let _ = curl.kill();
                let _ = curl.wait();
                return Err(CANCELLED.into());
            }
            received(len(&part));
            if let Some(status) = curl.try_wait().map_err(describe)? {
                break status;
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        let now = len(&part);
        if status.success() && now < model.download {
            // The server has another file there than the one this setup knows.
            let _ = fs::remove_file(&part);
            return Err("damaged".into());
        }
        // 23: curl could not write
        if status.code() == Some(23) {
            let full = system::free_space(dir).is_some_and(|free| free < 1 << 20);
            return Err(if full { "disk-full" } else { "no-access" }.into());
        }
        failures = if now > had { 0 } else { failures + 1 };
        if failures == TRIES {
            return Err(OFFLINE.into());
        }
        if !status.success() {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

pub fn put_in_place(dir: &Path) -> io::Result<()> {
    for model in models() {
        let ready = model.ready(dir);
        if ready.is_file() {
            patiently(|| fs::rename(&ready, model.place(dir)))?;
        }
    }
    Ok(())
}

/// Removes what a setup that was not finished has downloaded.
pub fn discard(dir: &Path) {
    for model in models() {
        let _ = fs::remove_file(model.part(dir));
        let _ = fs::remove_file(model.ready(dir));
    }
    // Only if empty
    let _ = fs::remove_dir(dir.join("models"));
    let _ = fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_bytes_are_accepted() {
        let dir = std::env::temp_dir().join(format!("typeless-fetch-{}", std::process::id()));
        fs::create_dir_all(dir.join("models")).unwrap();
        let data = b"a speech model".repeat(1000);
        let sha256 = copy_hashed(&data[..], io::sink()).unwrap();
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        packer.write_all(&data).unwrap();
        let packed = packer.finish().unwrap();

        for (gzip, bytes) in [(true, &packed), (false, &data)] {
            let model = Model {
                name: "m".into(),
                url: String::new(),
                gzip,
                download: bytes.len() as u64,
                size: data.len() as u64,
                sha256: sha256.clone(),
            };
            let mut spoiled = bytes.clone();
            spoiled[bytes.len() / 2] ^= 0xff;
            for wrong in [&spoiled[..], &bytes[..bytes.len() / 2], b"<html>404</html>"] {
                fs::write(model.part(&dir), wrong).unwrap();
                assert!(!model.finish(&dir).unwrap());
                assert!(!model.ready(&dir).exists() && !model.part(&dir).exists());
            }
            fs::write(model.part(&dir), bytes).unwrap();
            assert!(model.finish(&dir).unwrap());
            assert!(model.is_at(&model.ready(&dir)));
            assert!(fs::read(model.ready(&dir)).unwrap() == data);
            fs::remove_file(model.ready(&dir)).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_list_of_models_is_sound() {
        assert_eq!(models().len(), 7);
        for m in models() {
            assert!(m.url.starts_with("https://") && m.sha256.len() == 64 && m.download <= m.size, "{}", m.name);
            assert!(!m.name.contains(['/', '\\']), "{}", m.name);
        }
    }
}
