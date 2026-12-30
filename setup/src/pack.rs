//! `typeless-pack <setup exe> <folder with the program files> <output>`

#[allow(dead_code)] // reading is for the setup itself
mod payload;

use std::path::{Path, PathBuf};

fn collect(root: &Path, dir: &Path, files: &mut Vec<(PathBuf, String)>) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let path = item?.path();
        if path.is_dir() {
            collect(root, &path, files)?;
        } else {
            let name = path.strip_prefix(root).expect("inside root").to_string_lossy().replace('\\', "/");
            files.push((path, name));
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [exe, folder, out] = args.as_slice() else {
        eprintln!("Usage: typeless-pack <setup exe> <folder> <output>");
        std::process::exit(2);
    };
    let mut files = Vec::new();
    collect(folder, folder, &mut files)?;
    files.sort_by(|a, b| a.1.cmp(&b.1));
    payload::write(exe, &files, out)
}
