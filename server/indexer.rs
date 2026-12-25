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

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::UNIX_EPOCH;

use forkunion as fu;
use forkunion::prelude::*;
use image::ImageError;
use uform::{EncodeVerbs, Outputs};
use ustore::{Arena, BlobsVerbs, Column, DocsVerbs, Durability, Entry, Text};

use crate::files::{Changed, FILES_AT_ONCE, Key, file_key, find_photos, identify, parse_key, skip};
use crate::library::Shown;
use crate::photo::{Photo, decode};
use crate::{Failure, Home};

/// How many files one lookup in the store covers.
const FILES_PER_LOOKUP: usize = 256;

/// How long decoding threads sleep between looking for work, so an idle server stays idle.
const POOL_NAP_MICROSECONDS: usize = 10_000;

/// Brings the store, the index and the catalog up to date with the folders.
pub struct Indexer<'home> {
    home: &'home Home,
    executor: &'home uform::Executor,
    encoded: uform::Arena<'home>,
    decoders: fu::ThreadPool,
    found: Arena<'static>,
    scans: u32,
}

impl<'home> Indexer<'home> {
    pub fn new(home: &'home Home, executor: &'home uform::Executor) -> Result<Self, Failure> {
        let topology = fu::Topology::new()?;
        let mut decoders = fu::ThreadPool::spawn(&topology, FILES_AT_ONCE.min(topology.logical_cores_count()?))?;
        decoders.sleep(POOL_NAP_MICROSECONDS);
        // Its threads spin from the start, and a scan may find nothing to encode.
        executor.drain(uform::Mood::Parked)?;
        let encoded = uform::Arena::new_in(executor)?;
        Ok(Indexer {
            home,
            executor,
            encoded,
            decoders,
            found: Arena::new()?,
            scans: 0,
        })
    }

    /// Shows every photo in the folders, and counts the files that changed, as only those are read.
    pub fn scan(&mut self) -> Result<usize, Failure> {
        let home = self.home;
        self.scans += 1;
        home.catalog.progress.lock().unwrap().damaged.clear();
        let paths = find_photos(&home.folders);
        let mut changed = Vec::new();
        for paths in paths.chunks(FILES_PER_LOOKUP) {
            self.look_up(paths, &mut changed)?;
        }
        home.catalog.progress.lock().unwrap().waiting = changed.len();

        for changed in changed.chunks(FILES_PER_LOOKUP) {
            let mut photos = identify(changed);
            photos.sort_unstable_by_key(|(key, _)| *key);
            for photos in photos.chunks(FILES_AT_ONCE) {
                if home.stopping.load(Ordering::Relaxed) {
                    return Ok(changed.len());
                }
                self.index(photos)?;
                home.catalog.progress.lock().unwrap().waiting -= photos.len();
            }
        }
        home.catalog
            .photos
            .write()
            .unwrap()
            .retain(|_, photo| photo.scan == self.scans);
        Ok(changed.len())
    }

    /// Shows the photos of the files that kept their size and modification time, and lists the others.
    fn look_up<'scan>(&mut self, paths: &'scan [PathBuf], changed: &mut Vec<Changed<'scan>>) -> Result<(), Failure> {
        let home = self.home;
        let mut files = Vec::with_capacity(paths.len());
        let mut keys = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(name) = path.to_str() else {
                home.catalog.report(&path.to_string_lossy(), "its name is not UTF-8");
                continue;
            };
            match fs::metadata(path) {
                Ok(metadata) => {
                    let modified = metadata.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default();
                    keys.push(file_key(name).into());
                    files.push(Changed {
                        path: name,
                        size: metadata.len(),
                        modified: modified.as_nanos() as u64,
                    });
                }
                Err(error) => skip(path, &error),
            }
        }

        let columns = [
            Column::new::<u64>("size"),
            Column::new::<u64>("modified"),
            Column::new::<Text>("photo"),
            Column::new::<Text>("problem"),
        ];
        let rows = home
            .library
            .database
            .docs_gather(home.library.files, &keys, &columns, &mut self.found)?;
        let (sizes, times, photos, problems) = (
            rows.scalars::<u64>(0)?,
            rows.scalars::<u64>(1)?,
            rows.strings(2)?,
            rows.strings(3)?,
        );
        let mut unchanged = Vec::with_capacity(files.len());
        for (row, (file, key)) in files.into_iter().zip(&keys).enumerate() {
            let photo = photos.get(row).and_then(parse_key);
            match photo.filter(|_| (sizes[row], times[row]) == (file.size, file.modified)) {
                Some(_) if let Some(problem) = problems.get(row) => {
                    home.catalog.report(file.path, &String::from_utf8_lossy(problem));
                }
                Some(photo) => unchanged.push((photo, file, key.0.0)),
                None => changed.push(file),
            }
        }

        keys.clear();
        keys.extend(unchanged.iter().map(|(photo, ..)| ustore::Key::from(*photo)));
        let captured = self.captured(&keys)?;
        for ((photo, file, file_key), captured) in unchanged.into_iter().zip(captured) {
            match captured {
                Some(captured) => home.catalog.show(
                    photo,
                    Shown {
                        captured,
                        file: file_key,
                        scan: self.scans,
                    },
                ),
                None => changed.push(file),
            }
        }
        Ok(())
    }

    /// When each photo was taken, or nothing for one the store or the model hasn't seen.
    fn captured(&mut self, photos: &[ustore::Key]) -> Result<Vec<Option<i64>>, Failure> {
        let Home { library, search, .. } = self.home;
        let database = &library.database;
        let embedded = database.head().contains(search.embeddings, photos, &mut self.found)?;
        let mut captured: Vec<_> = (0..photos.len()).map(|row| embedded.get(row).then_some(0)).collect();
        let columns = [Column::new::<i64>("captured")];
        let rows = database.docs_gather(library.photos, photos, &columns, &mut self.found)?;
        for (captured, stored) in captured.iter_mut().zip(rows.scalars::<i64>(0)?) {
            *captured = captured.map(|_| *stored);
        }
        Ok(captured)
    }

    /// Decodes, embeds and stores the photos of up to sixteen files, sorted by key.
    fn index(&mut self, files: &[(Key, &Changed<'_>)]) -> Result<(), Failure> {
        let home = self.home;
        let keys: Vec<_> = files.iter().map(|(key, _)| ustore::Key::from(*key)).collect();
        let known = self.captured(&keys)?;
        // Copies share a key and follow the first file holding the photo.
        let first = |row: usize| files.partition_point(|(key, _)| *key < files[row].0);
        let mut decoded: [Option<Result<Photo, ImageError>>; FILES_AT_ONCE] = Default::default();
        (&mut decoded[..files.len()])
            .into_par_iter()
            .with_schedule(&mut self.decoders, DynamicScheduler)
            .for_each(|photo, task, _| {
                if known[task].is_none() && first(task) == task {
                    *photo = Some(decode(files[task].1));
                }
            })?;
        self.decoders.sleep(POOL_NAP_MICROSECONDS);

        let fresh = || {
            let photos = decoded.iter().zip(files);
            photos.filter_map(|(photo, (key, _))| Some((*key, photo.as_ref()?.as_ref().ok()?)))
        };
        let pixels: Vec<&[u8]> = fresh().map(|(_, photo)| photo.pixels.as_bytes()).collect();
        let heights: Vec<u32> = fresh().map(|(_, photo)| photo.pixels.height()).collect();
        let widths: Vec<u32> = fresh().map(|(_, photo)| photo.pixels.width()).collect();
        let mut stored: &[u8] = &[];
        let mut indexed: &[f32] = &[];
        if !pixels.is_empty() {
            let (model, scalar) = (home.search.model.on(self.executor), uform::Scalar::F32);
            let (outputs, arena) = (Outputs::EMBEDDINGS, &mut self.encoded);
            let encoded = model.image_encode_pixels(&pixels, &heights, &widths, outputs, scalar, arena)?;
            let embeddings = encoded.embeddings.ok_or("the model answered no embeddings")?;
            (stored, indexed) = (embeddings.as_bytes()?, embeddings.values()?);
            // Its threads would otherwise spin through everything that isn't encoding.
            self.executor.drain(uform::Mood::Parked)?;
        }

        // Losing the newest commits to a power cut only means indexing those files again.
        let buffered = Durability::Buffered;
        let mut transaction = home.library.database.transaction()?;
        for ((key, photo), embedding) in fresh().zip(stored.chunks_exact(size_of::<f32>() * home.search.dimensions)) {
            transaction.write(home.search.embeddings, &[Entry::new(key.into(), embedding)], buffered)?;
            home.library.write(&transaction, key, photo)?;
        }
        for (row, (key, file)) in files.iter().enumerate() {
            let problem = match &decoded[first(row)] {
                // A disk that failed may recover, so without a problem the next scan reads the file again.
                Some(Err(ImageError::IoError(error))) if error.kind() != io::ErrorKind::UnexpectedEof => None,
                Some(Err(problem)) => Some(problem.to_string()),
                _ => None,
            };
            home.library.write_file(&transaction, *key, file, problem)?;
        }
        transaction.commit(buffered)?;
        home.search.insert(fresh().map(|(key, _)| key), indexed)?;

        for (row, (key, file)) in files.iter().enumerate() {
            let captured = match &decoded[first(row)] {
                Some(Ok(photo)) => photo.details.captured,
                Some(Err(problem)) => {
                    home.catalog.report(file.path, &problem.to_string());
                    continue;
                }
                None => known[row].expect("an unknown photo was decoded"),
            };
            let file = file_key(file.path);
            home.catalog.show(
                *key,
                Shown {
                    captured,
                    file,
                    scan: self.scans,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use std::fs::File;

    use ustore::Json;

    use super::*;
    use crate::library::Pinned;
    use crate::photo::seconds_of;
    use crate::search::{Limits, parse_embedding};
    use crate::testing::{Scratch, board, open_home, write_photo};

    fn timeline(home: &Home, before: Option<(i64, Key)>) -> Vec<(Key, i64)> {
        let mut page = Vec::new();
        home.library
            .read_timeline(&home.catalog, before, &mut page, &mut Arena::new().unwrap())
            .unwrap();
        page
    }

    /// Searches with the embedding the store keeps of a photo.
    fn closest(home: &Home, photo: Key) -> Vec<Key> {
        let mut stored = Arena::new().unwrap();
        let stored = home
            .library
            .database
            .read(home.search.embeddings, &[photo.into()], &mut stored)
            .unwrap();
        let embedding: Vec<_> = parse_embedding(stored.get(0).unwrap()).collect();
        let mut page = Vec::new();
        let mut arena = usearch::Arena::new().unwrap();
        home.search
            .find(&embedding, &Limits::default(), &home.catalog, &mut page, &mut arena)
            .unwrap();
        page.into_iter().map(|(key, _)| key).collect()
    }

    #[test]
    fn photos_are_stored_upright_with_their_time_and_place() {
        let scratch = Scratch::new();
        scratch.write_model();
        write_photo(&scratch.join("photos/leap.jpg"), 1, Some("2024:02:29 13:00:05"));
        let home = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&home, &executor).unwrap();
        indexer.scan().unwrap();

        let [(key, captured)] = timeline(&home, None)[..] else {
            panic!("one photo was written")
        };
        assert_eq!(captured, seconds_of(date(2024, 2, 29).at(13, 0, 5, 0)));
        let mut arena = Arena::new().unwrap();
        let database = &home.library.database;
        let details = database
            .docs_read(home.library.photos, &[ustore::Key::from(key)], Json, &mut arena)
            .unwrap();
        let details: serde_json::Value = serde_json::from_slice(details.get(0).unwrap()).unwrap();
        assert_eq!((&details["width"], &details["height"]), (&480.into(), &640.into()));
        assert_eq!(
            (&details["latitude"], &details["longitude"]),
            (&(-34.6).into(), &(-58.4).into())
        );
        assert_eq!(details["heading"], 270.0);
        assert_eq!(details["country"], "Argentina");
        let taken = home.library.count_places(&home.catalog, &(0..1), &mut arena).unwrap()["Argentina"];
        assert_eq!((taken.ever, taken.within), (1, 0));
        for (place, count) in [("Argentina", 1), ("Uruguay", 0), ("\" || @.width > 0 || \"", 0)] {
            let found = home.library.find_taken_at(place, &mut arena).unwrap();
            assert_eq!(found.len(), count, "{place}");
        }
        let grid = database.read(home.library.grids, &[key.into()], &mut arena).unwrap();
        let grid = image::load_from_memory(grid.get(0).unwrap()).unwrap();
        assert_eq!((grid.width(), grid.height()), (240, 320));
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
        let home = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&home, &executor).unwrap();
        indexer.scan().unwrap();
        assert_eq!(timeline(&home, None).len(), 20);
        assert_eq!(
            home.catalog.progress.lock().unwrap().damaged[0].path,
            photo("damaged.jpg").to_str().unwrap()
        );
        assert_eq!(indexer.scan().unwrap(), 0, "nothing changed");
        assert_eq!(home.catalog.progress.lock().unwrap().damaged.len(), 1);

        let key = identify(&[photo("03.jpg")])[0].0;
        assert_eq!(closest(&home, key)[0], key);
        fs::remove_file(photo("03.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(timeline(&home, None).len(), 20, "the copy still holds it");
        fs::rename(photo("copy.jpg"), scratch.join("elsewhere.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(timeline(&home, None).len(), 19);
        assert!(!closest(&home, key).contains(&key));
        fs::rename(scratch.join("elsewhere.jpg"), photo("copy.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(closest(&home, key)[0], key);

        let mut arena = Arena::new().unwrap();
        let [other, another] = [photo("09.jpg"), photo("01.jpg")].map(|path| identify(&[path])[0].0);
        for pinned in [other, key, another, other] {
            let pinned = home.library.pin(&home.catalog, pinned, &mut arena).unwrap();
            assert_eq!(pinned, Pinned::OnBoard);
        }
        assert_eq!(
            board(&home),
            [other, key, another],
            "in the order they were first pinned"
        );
        fs::rename(photo("copy.jpg"), photo("moved.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(board(&home), [other, key, another], "moving a file keeps its pin");
        fs::rename(photo("moved.jpg"), scratch.join("elsewhere.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(board(&home), [other, another]);
        let hidden = home.library.pin(&home.catalog, key, &mut arena).unwrap();
        assert_eq!(hidden, Pinned::NotShown);
        let mut drawn = Vec::new();
        home.library
            .read_surprise(&home.catalog, &mut drawn, &mut arena)
            .unwrap();
        assert_eq!(drawn.len(), 19, "a deleted photo surprises nobody");
        fs::rename(scratch.join("elsewhere.jpg"), photo("copy.jpg")).unwrap();
        indexer.scan().unwrap();
        assert_eq!(
            board(&home),
            [other, key, another],
            "restoring a file brings its pin back"
        );
        home.library.unpin(other).unwrap();
        assert_eq!(board(&home), [key, another]);

        let everything = timeline(&home, None);
        let (captured, middle) = (everything[9].1, everything[9].0);
        assert_eq!(timeline(&home, Some((captured, middle))), everything[10..]);
    }

    #[test]
    fn restarts_index_what_was_committed_after_the_last_save() {
        let scratch = Scratch::new();
        scratch.write_model();
        let photo = |seed: u32| scratch.join(&format!("photos/{seed}.jpg"));
        write_photo(&photo(0), 0, None);
        let home = open_home(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&home, &executor).unwrap();
        indexer.scan().unwrap();
        home.search.save(&home.library.database).unwrap();
        write_photo(&photo(1), 1, None);
        indexer.scan().unwrap();
        drop(indexer);
        drop(home);

        let key = identify(&[photo(1)])[0].0;
        for lost in ["", "indexes"] {
            if !lost.is_empty() {
                fs::remove_dir_all(scratch.join(lost)).unwrap();
            }
            let home = open_home(&scratch);
            Indexer::new(&home, &uform::Executor::default())
                .unwrap()
                .scan()
                .unwrap();
            assert_eq!(closest(&home, key)[0], key);
            assert_eq!(closest(&home, key).len(), 2);
        }
    }
}
