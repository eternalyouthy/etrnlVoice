//! Program files appended to the setup exe: packed files, a JSON list of them, its length, a mark.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

const MARK: &[u8; 8] = b"TYPELESS";
const TAIL: u64 = 16;

#[derive(Serialize, Deserialize)]
pub struct Entry {
    /// Relative to the install folder, with `/`.
    pub path: String,
    pub size: u64,
    offset: u64,
    packed: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Payload {
    /// Length of the plain exe before the packed files.
    pub exe_len: u64,
    pub files: Vec<Entry>,
}

impl Payload {
    /// `None` for an exe with nothing appended: the uninstaller.
    pub fn read(exe: &mut File) -> io::Result<Option<Self>> {
        let len = exe.seek(SeekFrom::End(0))?;
        if len < TAIL {
            return Ok(None);
        }
        exe.seek(SeekFrom::Start(len - TAIL))?;
        let mut tail = [0u8; TAIL as usize];
        exe.read_exact(&mut tail)?;
        if &tail[8..] != MARK {
            return Ok(None);
        }
        let list_len = u64::from_le_bytes(tail[..8].try_into().expect("8 bytes"));
        let start = (len - TAIL).checked_sub(list_len).ok_or_else(broken)?;
        exe.seek(SeekFrom::Start(start))?;
        let list: Self = serde_json::from_reader(exe.take(list_len)).map_err(|_| broken())?;
        let safe = |e: &Entry| Path::new(&e.path).components().all(|c| matches!(c, Component::Normal(_)));
        if list.files.iter().all(safe) { Ok(Some(list)) } else { Err(broken()) }
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

impl Entry {
    /// Unpacks into `out`; damage is found by the checksum zstd keeps for each file.
    pub fn unpack(&self, exe: &mut File, out: &mut impl Write, mut wrote: impl FnMut(u64)) -> io::Result<()> {
        exe.seek(SeekFrom::Start(self.offset))?;
        let mut unpacker = zstd::Decoder::new(exe.take(self.packed))?;
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0;
        loop {
            let n = unpacker.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            total += n as u64;
            wrote(n as u64);
        }
        if total == self.size { Ok(()) } else { Err(broken()) }
    }
}

/// Writes `exe` followed by `files` (path on disk, path in the install folder) to `out`.
#[allow(dead_code)] // only the packer calls it
pub fn write(exe: &Path, files: &[(std::path::PathBuf, String)], out: &Path) -> io::Result<()> {
    let mut out = File::create(out)?;
    let exe_len = io::copy(&mut File::open(exe)?, &mut out)?;
    let mut list = Payload { exe_len, files: Vec::new() };
    for (source, path) in files {
        let offset = out.stream_position()?;
        let mut packer = zstd::Encoder::new(&mut out, 12)?;
        packer.include_checksum(true)?;
        let size = io::copy(&mut File::open(source)?, &mut packer)?;
        packer.finish()?;
        let packed = out.stream_position()? - offset;
        println!("{path}: {size} -> {packed}");
        list.files.push(Entry { path: path.clone(), size, offset, packed });
    }
    let json = serde_json::to_vec(&list)?;
    out.write_all(&json)?;
    out.write_all(&(json.len() as u64).to_le_bytes())?;
    out.write_all(MARK)?;
    out.sync_all()
}

fn broken() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the setup file is damaged")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_files_come_back_unchanged_and_damage_is_noticed() {
        let dir = std::env::temp_dir().join(format!("typeless-payload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, a, out) = (dir.join("exe"), dir.join("a"), dir.join("out"));
        std::fs::write(&exe, b"plain exe, longer than the tail").unwrap();
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        std::fs::write(&a, &data).unwrap();

        assert!(Payload::read(&mut File::open(&exe).unwrap()).unwrap().is_none());
        write(&exe, &[(a.clone(), "bin/a".into())], &out).unwrap();

        let mut packed = File::open(&out).unwrap();
        let list = Payload::read(&mut packed).unwrap().unwrap();
        assert_eq!((list.exe_len, list.total_size()), (31, data.len() as u64));
        let mut back = Vec::new();
        list.files[0].unpack(&mut packed, &mut back, |_| {}).unwrap();
        assert!(back == data);

        let mut bytes = std::fs::read(&out).unwrap();
        // In the middle of the packed file, right after the plain exe
        let middle = (list.exe_len + list.files[0].packed / 2) as usize;
        bytes[middle] ^= 0xff;
        std::fs::write(&out, &bytes).unwrap();
        let mut packed = File::open(&out).unwrap();
        assert!(list.files[0].unpack(&mut packed, &mut Vec::new(), |_| {}).is_err());
        drop(packed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
