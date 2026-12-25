//! Brings what is stored about the photos up to date with their folders.
//!
//! A scan reads only the files whose size or modification time changed since they were last read.
//! Those are hashed, decoded and embedded in batches, and each batch is one transaction, so
//! stopping in the middle loses at most one of them. Photos appear in the
//! [`Catalog`](crate::library::Catalog) as they are indexed, and leave it at the end of the first
//! scan that no longer finds their files.
//!
//! File: server/indexer.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use forkunion as fu;
use forkunion::prelude::*;
use image::ImageError;

use crate::files::{FILES_AT_ONCE, Key, PhotoFile, find_photos, identify, skip};
use crate::library::{Copies, Library, LibraryView, Outcome, Photo, Recalled};
use crate::photo::decode;
use crate::search::Search;
use crate::{Failure, Stage, Stop};

/// How many files one lookup in the store covers.
const FILES_PER_LOOKUP: usize = 256;

/// How long decoding threads sleep between looking for work, so an idle server stays idle.
const POOL_NAP_MICROSECONDS: usize = 10_000;

/// Brings the library and its index up to date with the folders.
pub struct Indexer<'home> {
    library: LibraryView<'home>,
    search: &'home Search,
    executor: &'home uform::Executor,
    encoded: uform::Arena<'home>,
    decoders: fu::ThreadPool,
    /// The files found damaged since the start, as only a newer server may read them.
    damaged: HashSet<Key>,
}

impl<'home> Indexer<'home> {
    pub fn new(
        library: &'home Library,
        search: &'home Search,
        executor: &'home uform::Executor,
    ) -> Result<Self, Failure> {
        let topology = fu::Topology::new()?;
        let mut decoders = fu::ThreadPool::spawn(&topology, FILES_AT_ONCE.min(topology.logical_cores_count()?))?;
        decoders.sleep(POOL_NAP_MICROSECONDS);
        // Its threads spin from the start, and a scan may find nothing to encode.
        executor.drain(uform::Mood::Parked)?;
        Ok(Indexer {
            library: library.view()?,
            search,
            executor,
            encoded: uform::Arena::new_in(executor)?,
            decoders,
            damaged: HashSet::new(),
        })
    }

    /// Shows every photo in the folders, and counts the files that changed, as only those are read.
    pub fn scan(&mut self, stop: &Stop) -> Result<usize, Failure> {
        self.library.start_scan();
        let paths = find_photos(self.library.folders());
        let mut changed = Vec::new();
        for paths in paths.chunks(FILES_PER_LOOKUP) {
            let files = self.measure(paths)?;
            for (file, recalled) in self.library.recall(files)? {
                match recalled {
                    Recalled::Photo(photo) => self.library.show(photo, &file),
                    Recalled::Damaged(problem) if self.damaged.contains(&file.key()) => {
                        self.library.report(file.path, &problem);
                    }
                    _ => changed.push(file),
                }
            }
        }

        let mut waiting = changed.len();
        self.library.expect(waiting);
        for files in changed.chunks(FILES_PER_LOOKUP) {
            let mut files = identify(files);
            files.sort_unstable_by_key(|(photo, _)| *photo);
            for files in files.chunks(FILES_AT_ONCE) {
                if stop.wait(Duration::ZERO) == Stage::Stopping {
                    return Ok(changed.len());
                }
                self.index(files)?;
                waiting -= files.len();
                self.library.expect(waiting);
            }
        }
        self.library.finish_scan();
        Ok(changed.len())
    }

    fn measure<'scan>(&self, paths: &'scan [PathBuf]) -> Result<Vec<PhotoFile<'scan>>, Failure> {
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(name) = path.to_str() else {
                self.library.report(&path.to_string_lossy(), "its name is not UTF-8");
                continue;
            };
            match fs::metadata(path) {
                Ok(metadata) => files.push(PhotoFile {
                    path: name,
                    size: metadata.len(),
                    modified: metadata
                        .modified()?
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64,
                }),
                Err(error) => skip(path, &error),
            }
        }
        Ok(files)
    }

    /// Stores and shows the photos of up to sixteen files, sorted by the keys of their photos.
    fn index(&mut self, files: &[(Key, &PhotoFile<'_>)]) -> Result<(), Failure> {
        let photos = self.read(files)?;
        self.library.store(&photos)?;
        let embedded = photos.iter().filter_map(|copies| match &copies.outcome {
            Outcome::Decoded { embedding, .. } => Some((copies.key(), embedding)),
            _ => None,
        });
        self.search.insert(embedded)?;

        for copies in &photos {
            let captured = match &copies.outcome {
                Outcome::Known { captured } => Ok(*captured),
                Outcome::Decoded { photo, .. } => Ok(photo.details.captured),
                Outcome::Damaged(problem) | Outcome::Unreadable(problem) => Err(problem),
            };
            for (key, file) in copies.files {
                match captured {
                    Ok(captured) => self.library.show(Photo { key: *key, captured }, file),
                    Err(problem) => self.library.report(file.path, problem),
                }
            }
            if let Outcome::Damaged(_) = copies.outcome {
                self.damaged.extend(copies.files.iter().map(|(_, file)| file.key()));
            }
        }
        Ok(())
    }

    /// Decodes and embeds the photos that aren't stored yet, each from the first of its files.
    fn read<'scan>(&mut self, files: &'scan [(Key, &'scan PhotoFile<'scan>)]) -> Result<Vec<Copies<'scan>>, Failure> {
        let photos: Vec<_> = files.chunk_by(|left, right| left.0 == right.0).collect();
        let keys: Vec<_> = photos.iter().map(|copies| copies[0].0).collect();
        let known = self.library.captured(&keys)?;
        let mut decoded: Vec<_> = photos.iter().map(|_| None).collect();
        (&mut decoded[..])
            .into_par_iter()
            .with_schedule(&mut self.decoders, DynamicScheduler)
            .for_each(|decoded, task, _| {
                if !known.contains_key(&keys[task]) {
                    *decoded = Some(decode(photos[task][0].1));
                }
            })?;
        self.decoders.sleep(POOL_NAP_MICROSECONDS);

        let pixels: Vec<_> = decoded.iter().flatten().flatten().map(|photo| &photo.pixels).collect();
        let mut embeddings = Vec::new();
        if !pixels.is_empty() {
            let encoder = &self.search.encoder;
            embeddings = encoder.embed_photos(&pixels, self.executor, &mut self.encoded)?;
            // Its threads would otherwise spin through everything that isn't encoding.
            self.executor.drain(uform::Mood::Parked)?;
        }

        let mut embeddings = embeddings.into_iter();
        let outcomes = decoded.into_iter().zip(&keys).map(|(decoded, key)| match decoded {
            None => Outcome::Known { captured: known[key] },
            Some(Ok(photo)) => Outcome::Decoded {
                photo: Box::new(photo),
                embedding: embeddings.next().expect("an embedding per photo"),
            },
            Some(Err(problem)) => match &problem {
                ImageError::IoError(error) if error.kind() != ErrorKind::UnexpectedEof => {
                    Outcome::Unreadable(problem.to_string())
                }
                _ => Outcome::Damaged(problem.to_string()),
            },
        });
        let photos = photos.iter().zip(outcomes);
        Ok(photos.map(|(files, outcome)| Copies { files, outcome }).collect())
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use std::fs::File;

    use super::*;
    use crate::library::{Area, Limits, Pinned, Preview};
    use crate::photo::seconds_of;
    use crate::testing::{Scratch, open_home, write_photo};

    fn embedding(library: &Library, photo: Key) -> Vec<f32> {
        library.view().unwrap().embedding(photo).unwrap().unwrap()
    }

    fn closest(library: &Library, search: &Search, embedding: &[f32]) -> Vec<Key> {
        let mut arena = usearch::Arena::new().unwrap();
        let closest = search.closest(embedding, &Limits::default(), library, &mut arena);
        closest.unwrap().into_iter().map(|photo| photo.key).collect()
    }

    fn board(library: &Library) -> Vec<Key> {
        let board = library.view().unwrap().board().unwrap();
        board.into_iter().map(|photo| photo.key).collect()
    }

    #[test]
    fn photos_are_stored_upright_with_their_time_and_place() {
        let scratch = Scratch::new();
        scratch.write_model();
        write_photo(&scratch.join("photos/leap.jpg"), 1, Some("2024:02:29 13:00:05"));
        // Red over blue once upright, taken where and when the other photo was.
        let turned = include_bytes!("testing.heic");
        fs::write(scratch.join("photos/turned.heic"), turned).unwrap();
        fs::write(scratch.join("photos/cut.heic"), &turned[..turned.len() / 2]).unwrap();
        let (library, search) = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&library, &search, &executor).unwrap();
        indexer.scan(&Stop::default()).unwrap();

        let mut view = library.view().unwrap();
        assert_eq!(view.timeline(None).unwrap().len(), 2);
        for (name, size, grid_size) in [
            ("leap.jpg", (480, 640), (240, 320)),
            ("turned.heic", (64, 96), (64, 96)),
        ] {
            let key = identify(&[scratch.join("photos").join(name)])[0].0;
            let details = view.details(key).unwrap().unwrap();
            let details: serde_json::Value = serde_json::from_slice(details).unwrap();
            assert_eq!(
                details["captured"],
                seconds_of(date(2024, 2, 29).at(13, 0, 5, 0)),
                "{name}"
            );
            assert_eq!(
                (&details["width"], &details["height"]),
                (&size.0.into(), &size.1.into())
            );
            assert_eq!(
                (&details["latitude"], &details["longitude"]),
                (&(-34.6).into(), &(-58.4).into())
            );
            assert_eq!(details["heading"], 270.0);
            assert_eq!(details["country"], "Argentina");
            let grid = view.preview(key, Preview::Grid).unwrap().unwrap();
            let grid = image::load_from_memory(grid).unwrap().into_rgb8();
            assert_eq!(grid.dimensions(), grid_size);
            if name == "turned.heic" {
                let [top, bottom] = [10, 86].map(|row| grid.get_pixel(32, row).0);
                assert!(top[0] > 200 && top[2] < 60 && bottom[0] < 60 && bottom[2] > 170);
            }
        }
        let taken = view.count_places(&(0..1)).unwrap()["Argentina"];
        assert_eq!((taken.ever, taken.within), (2, 0));
        for (place, count) in [("Argentina", 2), ("Uruguay", 0), ("\" || @.width > 0 || \"", 0)] {
            let limits = view.limits(None, Some(&Area::Named(place.into()))).unwrap();
            assert_eq!(library.newest(&limits).len(), count, "{place}");
        }
    }

    #[test]
    fn scans_follow_copied_damaged_removed_and_restored_files() {
        let scratch = Scratch::new();
        scratch.write_model();
        for seed in 0..20 {
            write_photo(&scratch.join(&format!("photos/{seed:02}.jpg")), seed, None);
        }
        let photo = |name: &str| scratch.join("photos").join(name);
        fs::copy(photo("03.jpg"), photo("copy.jpg")).unwrap();
        File::open(photo("copy.jpg")).unwrap().set_modified(UNIX_EPOCH).unwrap();
        fs::write(photo("damaged.jpg"), "not a photo").unwrap();
        let (library, search) = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&library, &search, &executor).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        let mut view = library.view().unwrap();
        assert_eq!(view.timeline(None).unwrap().len(), 20);
        assert_eq!(
            library.summarize().progress.damaged[0].path,
            photo("damaged.jpg").to_str().unwrap()
        );
        assert_eq!(indexer.scan(&Stop::default()).unwrap(), 0, "nothing changed");
        assert_eq!(library.summarize().progress.damaged.len(), 1);
        let mut restarted = Indexer::new(&library, &search, &executor).unwrap();
        assert_eq!(
            restarted.scan(&Stop::default()).unwrap(),
            1,
            "a newer server may read a damaged file"
        );
        assert_eq!(library.summarize().progress.damaged.len(), 1);

        let key = identify(&[photo("03.jpg")])[0].0;
        let embedding = embedding(&library, key);
        assert_eq!(closest(&library, &search, &embedding)[0], key);
        fs::remove_file(photo("03.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(view.timeline(None).unwrap().len(), 20, "the copy still holds it");
        fs::rename(photo("copy.jpg"), scratch.join("elsewhere.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(view.timeline(None).unwrap().len(), 19);
        assert!(!closest(&library, &search, &embedding).contains(&key));
        fs::rename(scratch.join("elsewhere.jpg"), photo("copy.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(closest(&library, &search, &embedding)[0], key);

        let [other, another] = [photo("09.jpg"), photo("01.jpg")].map(|path| identify(&[path])[0].0);
        for pinned in [other, key, another, other] {
            assert_eq!(view.pin(pinned).unwrap(), Pinned::OnBoard);
        }
        assert_eq!(
            board(&library),
            [other, key, another],
            "in the order they were first pinned"
        );
        fs::rename(photo("copy.jpg"), photo("moved.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(board(&library), [other, key, another], "moving a file keeps its pin");
        fs::rename(photo("moved.jpg"), scratch.join("elsewhere.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(board(&library), [other, another]);
        assert_eq!(view.pin(key).unwrap(), Pinned::NotShown);
        assert_eq!(view.surprise().unwrap().len(), 19, "a deleted photo surprises nobody");
        fs::rename(scratch.join("elsewhere.jpg"), photo("copy.jpg")).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        assert_eq!(
            board(&library),
            [other, key, another],
            "restoring a file brings its pin back"
        );
        library.unpin(other).unwrap();
        assert_eq!(board(&library), [key, another]);

        let everything = view.timeline(None).unwrap();
        assert_eq!(view.timeline(Some(everything[9])).unwrap(), everything[10..]);
    }

    #[test]
    fn restarts_index_what_was_committed_after_the_last_save() {
        let scratch = Scratch::new();
        scratch.write_model();
        let photo = |seed: u32| scratch.join(&format!("photos/{seed}.jpg"));
        write_photo(&photo(0), 0, None);
        let (library, search) = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&library, &search, &executor).unwrap();
        indexer.scan(&Stop::default()).unwrap();
        search.save(&library).unwrap();
        write_photo(&photo(1), 1, None);
        indexer.scan(&Stop::default()).unwrap();
        drop(indexer);
        drop((library, search));

        let key = identify(&[photo(1)])[0].0;
        for lost in ["", "indexes"] {
            if !lost.is_empty() {
                fs::remove_dir_all(scratch.join(lost)).unwrap();
            }
            let (library, search) = open_home(&scratch);
            Indexer::new(&library, &search, &uform::Executor::default())
                .unwrap()
                .scan(&Stop::default())
                .unwrap();
            let embedding = embedding(&library, key);
            assert_eq!(closest(&library, &search, &embedding)[0], key);
            assert_eq!(closest(&library, &search, &embedding).len(), 2);
        }
    }
}
