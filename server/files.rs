//! Finds photo files in folders, and names each by its contents.
//!
//! A photo is known by half of the SHA-256 of its bytes, so it stays the same photo when its file
//! moves, and its copies in several folders are one photo. Files are hashed 16 side by side, a
//! megabyte of each at a time, so huge files take no more memory than small ones.
//!
//! File: server/files.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Serialize, Serializer};
use stringzilla as sz;

/// The first half of a SHA-256, of a photo's contents or of a file's path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub [u8; 16]);

impl Key {
    pub fn of(bytes: &[u8]) -> Self {
        sz::Sha256::hash(bytes).into()
    }

    /// Reads the digits that [`Key`] is displayed with.
    pub fn parse(digits: &[u8]) -> Option<Self> {
        let digits = str::from_utf8(digits).ok()?;
        let key = u128::from_str_radix(digits, 16).ok()?;
        (digits.len() == 2 * size_of::<Key>()).then(|| Key(key.to_be_bytes()))
    }
}

impl From<sz::Sha256Digest> for Key {
    fn from(digest: sz::Sha256Digest) -> Self {
        Key(*digest.first_chunk().expect("a digest is longer than a key"))
    }
}

impl From<Key> for ustore::Key {
    fn from(key: Key) -> Self {
        key.0.into()
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:032x}", u128::from_be_bytes(self.0))
    }
}

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// How many files are read and hashed together, the widest that SHA-256 runs side by side.
pub const FILES_AT_ONCE: usize = 16;

/// How much of each file is in memory at a time.
const CHUNK_BYTES: u64 = 1 << 20;

const EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "webp", "heic", "heif"];

/// Lists every photo under `folders` once, passing over hidden files, links and whatever can't be read.
pub fn find_photos(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut photos = Vec::new();
    for folder in folders {
        // One spelling per file, or overlapping folders would report a photo as its own copy.
        if let Err(error) = folder.canonicalize().and_then(|folder| visit(&folder, &mut photos)) {
            skip(folder, &error);
        }
    }
    photos.sort_unstable();
    photos.dedup();
    photos
}

fn visit(folder: &Path, photos: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            if let Err(error) = visit(&path, photos) {
                skip(&path, &error);
            }
        } else if kind.is_file() && is_photo(&path) {
            photos.push(path);
        }
    }
    Ok(())
}

fn is_photo(path: &Path) -> bool {
    let extension = path.extension().unwrap_or_default();
    EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known))
}

pub fn skip(path: &Path, error: &io::Error) {
    eprintln!("Skipped {}: {error}", path.display());
}

/// Pairs every readable photo with the key of its contents, in no particular order.
pub fn identify<Photo: AsRef<Path>>(paths: &[Photo]) -> Vec<(Key, &Photo)> {
    let mut photos = Vec::with_capacity(paths.len());
    let mut paths = paths.iter();
    let mut files: Vec<(&Photo, File)> = Vec::with_capacity(FILES_AT_ONCE);
    let mut states = Vec::with_capacity(FILES_AT_ONCE);
    let mut chunks: [Vec<u8>; FILES_AT_ONCE] = Default::default();
    loop {
        while files.len() < FILES_AT_ONCE
            && let Some(path) = paths.next()
        {
            match File::open(path) {
                Ok(file) => {
                    files.push((path, file));
                    states.push(sz::Sha256::new());
                }
                Err(error) => skip(path.as_ref(), &error),
            }
        }
        if files.is_empty() {
            return photos;
        }

        let mut index = 0;
        while index < files.len() {
            let (path, file) = &mut files[index];
            chunks[index].clear();
            match file.take(CHUNK_BYTES).read_to_end(&mut chunks[index]) {
                Ok(1..) => {
                    index += 1;
                    continue;
                }
                Ok(0) => {
                    photos.push((states[index].digest().into(), *path));
                }
                Err(error) => skip(path.as_ref(), &error),
            }
            files.swap_remove(index);
            states.swap_remove(index);
        }
        sz::sha256_multistate_update(&mut states, &chunks[..files.len()]).expect("a chunk per state");
    }
}

/// A photo's file, as a scan found it.
pub struct PhotoFile<'scan> {
    pub path: &'scan str,
    pub size: u64,
    /// In nanoseconds since 1970.
    pub modified: u64,
}

impl PhotoFile<'_> {
    /// Names the file by its path, as two files may hold the same photo.
    pub fn key(&self) -> Key {
        Key::of(self.path.as_bytes())
    }
}

impl AsRef<Path> for PhotoFile<'_> {
    fn as_ref(&self) -> &Path {
        self.path.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_folders_list_each_photo_once_with_its_own_key() {
        let folder = std::env::temp_dir().join(format!("fridgedoor-{}", std::process::id()));
        fs::create_dir_all(folder.join("trip")).unwrap();
        let long = "5".repeat(CHUNK_BYTES as usize + 7);
        for index in 0..FILES_AT_ONCE + 3 {
            fs::write(folder.join(format!("{index:02}.jpg")), &long[..index * 40]).unwrap();
        }
        fs::write(folder.join("long.png"), &long).unwrap();
        fs::write(folder.join("trip/copy.JPG"), &long).unwrap();
        fs::write(folder.join(".hidden.jpg"), "hidden").unwrap();
        fs::write(folder.join("notes.txt"), "text").unwrap();

        let mut paths = find_photos(&[folder.join("trip/.."), folder.join("missing"), folder.join("trip")]);
        assert_eq!(paths.len(), FILES_AT_ONCE + 5);
        paths.insert(0, folder.join("missing.jpg"));
        let photos = identify(&paths);
        assert_eq!(photos.len(), FILES_AT_ONCE + 5);
        for (key, path) in photos {
            let digest = sz::Sha256::hash(&fs::read(path).unwrap());
            assert_eq!(key.0, digest[..16], "{}", path.display());
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
