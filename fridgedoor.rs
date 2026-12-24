//! The home server: today it finds identical photos across folders, reading them and changing nothing.

mod library;

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use library::{find_photos, identify};

fn main() -> io::Result<ExitCode> {
    let folders: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if folders.is_empty() {
        eprintln!("Usage: fridgedoor <folder>...");
        return Ok(ExitCode::FAILURE);
    }
    let paths = find_photos(&folders);
    let mut photos = identify(&paths);
    photos.sort_unstable();

    let mut output = BufWriter::new(io::stdout().lock());
    let mut copies = 0;
    for group in photos.chunk_by(|left, right| left.0 == right.0) {
        if group.len() == 1 {
            continue;
        }
        copies += group.len() - 1;
        for (_, path) in group {
            writeln!(output, "{}", path.display())?;
        }
        writeln!(output)?;
    }
    writeln!(output, "{} photos, {copies} extra copies", photos.len())?;
    output.flush()?;
    Ok(ExitCode::SUCCESS)
}
