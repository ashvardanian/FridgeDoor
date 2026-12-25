//! Keeps what the pages show of the photos, and answers which to show.
//!
//! The [`Library`] is a UStore database on disk, and its collections are:
//!
//! - `previews_grid` and `previews_screen`: the two JPEG previews of each photo
//! - `files`: the size, modification time and photo of each file, by the hash of its path
//! - `photos`: when and where each photo was taken, as JSON documents
//! - `timeline`: the same photos, by the time they were taken
//! - `pins`: the board, in the order photos were pinned
//! - `embeddings_<model>`: the embedding of each photo, by the hash of the model that made it
//!
//! Photos stay stored after their files are gone. The [`Catalog`] in memory names those the latest
//! scan found, and only they are shown.
//!
//! All threads share the library, and each reads it through a [`LibraryView`] of its own, which
//! lends what it read until it is asked again.
//!
//! File: server/library.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard};

use serde::Serialize;
use ustore::{
    Arena, BlobsVerbs, CollectionID, Column, CommitStamp, Database, DocsCursorConfig, DocsScanConfig, DocsVerbs,
    DocumentEntry, Durability, Entry, FieldAddress, Json, KeyRange, Matching, Modality, Modification, RocksDBOptions,
    ScanDirection, Status, StringsVerbs, Text, Transaction, Watch,
};

use crate::Failure;
use crate::files::{Key, PhotoFile};
use crate::photo::Decoded;
use crate::places::kilometers_between;
use crate::question::Taken;

/// How many photos one page of the timeline holds.
const PHOTOS_PER_PAGE: usize = 200;

/// How many photos a search answers with.
pub const PHOTOS_PER_SEARCH: usize = 100;

/// How many random photos an idle screen gets at a time.
const PHOTOS_PER_SURPRISE: usize = 64;

/// How many photos' places are read at a time.
const PLACES_AT_ONCE: usize = 4096;

/// How many stored embeddings are read at a time.
const EMBEDDINGS_AT_ONCE: usize = 1024;

/// A key no photo has, under which the board keeps the position it gave last.
const LATEST_PIN: Key = Key([0; 16]);

/// A photo as every list of them names it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Photo {
    pub key: Key,
    /// When it was taken by the camera's own clock, in seconds since 1970.
    pub captured: i64,
}

/// The photos whose files were found, and what the scan still has to do.
#[derive(Default)]
pub struct Catalog {
    shown: HashMap<Key, Shown>,
    /// What the running scan found so far, to show nothing else once it ends.
    found: HashMap<Key, Shown>,
    progress: Progress,
}

#[derive(Clone, Copy)]
struct Shown {
    captured: i64,
    /// The key of a file holding it.
    file: Key,
}

#[derive(Clone, Default, Serialize)]
pub struct Progress {
    pub waiting: usize,
    pub damaged: Vec<Damaged>,
}

#[derive(Clone, Serialize)]
pub struct Damaged {
    pub path: String,
    problem: String,
}

#[derive(Serialize)]
pub struct Summary {
    photos: usize,
    pub progress: Progress,
}

impl Catalog {
    pub fn find(&self, key: Key) -> Option<Photo> {
        let captured = self.shown.get(&key)?.captured;
        Some(Photo { key, captured })
    }
}

/// Where photos were taken.
pub enum Area {
    /// The full name of a town, region or country.
    Named(String),
    /// Around a latitude and longitude.
    Around { center: (f64, f64), kilometers: f64 },
}

/// When and where the photos to find were taken, or nothing for ever and anywhere.
#[derive(Default)]
pub struct Limits {
    dates: Option<Range<i64>>,
    /// The photos of an area in the order of their keys.
    photos: Option<Vec<Key>>,
}

impl Limits {
    pub fn admit(&self, photo: Photo) -> bool {
        let is_then = |dates: &Range<_>| dates.contains(&photo.captured);
        let is_there = |photos: &Vec<_>| photos.binary_search(&photo.key).is_ok();
        self.dates.as_ref().is_none_or(is_then) && self.photos.as_ref().is_none_or(is_there)
    }

    pub fn are_set(&self) -> bool {
        self.dates.is_some() || self.photos.is_some()
    }
}

/// A photo's own file, beneath one of the folders of the library.
pub struct Original {
    pub folder: usize,
    pub path: String,
}

/// Which of the two previews of a photo.
#[derive(Clone, Copy)]
pub enum Preview {
    Grid,
    Screen,
}

/// Where a photo is after a request to pin it.
#[derive(Debug, PartialEq)]
pub enum Pinned {
    OnBoard,
    NotShown,
}

/// What the store remembers of a file that hasn't changed since.
pub enum Recalled {
    Photo(Photo),
    Damaged(String),
    /// Nothing, or it doesn't know the photo in it.
    Unknown,
}

/// The files that hold one photo, and what became of reading it.
pub struct Copies<'scan> {
    /// At least one file, each with the key of the photo.
    pub files: &'scan [(Key, &'scan PhotoFile<'scan>)],
    pub outcome: Outcome,
}

pub enum Outcome {
    /// It was stored before, when it was found in other files.
    Known {
        captured: i64,
    },
    Decoded {
        photo: Box<Decoded>,
        embedding: Vec<f32>,
    },
    Damaged(String),
    /// A disk that failed may recover, so the next scan reads the file again.
    Unreadable(String),
}

impl Copies<'_> {
    pub fn key(&self) -> Key {
        self.files[0].0
    }
}

/// Whether the store still knows what changed since a commit.
pub enum History {
    Kept,
    Forgotten,
}

/// What the store keeps about one file, so an unchanged one is never read again.
#[derive(Serialize)]
struct FileRow<'row> {
    path: &'row str,
    size: u64,
    /// In nanoseconds since 1970.
    modified: u64,
    photo: Key,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<&'row str>,
}

/// The folders of photos, and everything worth keeping about them.
pub struct Library {
    folders: Vec<PathBuf>,
    database: Database,
    grids: CollectionID,
    screens: CollectionID,
    files: CollectionID,
    photos: CollectionID,
    timeline: CollectionID,
    pins: CollectionID,
    embeddings: CollectionID,
    catalog: RwLock<Catalog>,
}

impl Library {
    /// Opens the store in a folder, with the embeddings that `model` made.
    pub fn open(store: &Path, folders: Vec<PathBuf>, model: Key) -> Result<Self, Failure> {
        fs::create_dir_all(store)?;
        let store = store.to_str().ok_or("the data folder's path is not UTF-8")?;
        let database = Database::open_rocksdb(&RocksDBOptions::at(store))?;
        Ok(Library {
            folders,
            grids: find_or_create(&database, "previews_grid", Modality::Blobs)?,
            screens: find_or_create(&database, "previews_screen", Modality::Blobs)?,
            files: find_or_create(&database, "files", Modality::Docs)?,
            photos: find_or_create(&database, "photos", Modality::Docs)?,
            timeline: find_or_create(&database, "timeline", Modality::Blobs)?,
            pins: find_or_create(&database, "pins", Modality::Blobs)?,
            embeddings: find_or_create(&database, &format!("embeddings_{model}"), Modality::Blobs)?,
            catalog: RwLock::default(),
            database,
        })
    }

    pub fn view(&self) -> ustore::Result<LibraryView<'_>> {
        Ok(LibraryView {
            library: self,
            arena: Arena::new()?,
        })
    }

    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// The photos as they are shown at one moment, which no scan changes meanwhile.
    pub fn catalog(&self) -> RwLockReadGuard<'_, Catalog> {
        self.catalog.read().unwrap()
    }

    pub fn summarize(&self) -> Summary {
        let catalog = self.catalog();
        Summary {
            photos: catalog.shown.len(),
            progress: catalog.progress.clone(),
        }
    }

    /// Lists the newest photos within `limits`.
    pub fn newest(&self, limits: &Limits) -> Vec<Photo> {
        let catalog = self.catalog();
        let shown = catalog.shown.keys().filter_map(|key| catalog.find(*key));
        let mut newest: Vec<_> = shown.filter(|photo| limits.admit(*photo)).collect();
        drop(catalog);
        newest.sort_unstable_by_key(|photo| Reverse((photo.captured, photo.key)));
        newest.truncate(PHOTOS_PER_SEARCH);
        newest
    }

    pub fn start_scan(&self) {
        let mut catalog = self.catalog.write().unwrap();
        catalog.found.clear();
        catalog.progress.damaged.clear();
    }

    /// Hides the photos that the scan didn't find, and stops waiting for files it couldn't open.
    pub fn finish_scan(&self) {
        let mut catalog = self.catalog.write().unwrap();
        catalog.shown = std::mem::take(&mut catalog.found);
        catalog.progress.waiting = 0;
    }

    /// Counts the files left to read.
    pub fn expect(&self, waiting: usize) {
        self.catalog.write().unwrap().progress.waiting = waiting;
    }

    pub fn show(&self, photo: Photo, file: &PhotoFile<'_>) {
        let shown = Shown {
            captured: photo.captured,
            file: file.key(),
        };
        let mut catalog = self.catalog.write().unwrap();
        catalog.shown.insert(photo.key, shown);
        catalog.found.insert(photo.key, shown);
    }

    pub fn report(&self, path: &str, problem: &str) {
        let (path, problem) = (path.to_string(), problem.to_string());
        let mut catalog = self.catalog.write().unwrap();
        catalog.progress.damaged.push(Damaged { path, problem });
    }

    /// Keeps the photos that were decoded, and what is known about every file.
    pub fn store(&self, photos: &[Copies<'_>]) -> Result<(), Failure> {
        let mut transaction = self.database.transaction()?;
        for copies in photos {
            if let Outcome::Decoded { photo, embedding } = &copies.outcome {
                self.write_photo(&transaction, copies.key(), photo, embedding)?;
            }
            let problem = match &copies.outcome {
                Outcome::Damaged(problem) => Some(problem.as_str()),
                _ => None,
            };
            for (photo, file) in copies.files {
                let row = serde_json::to_string(&FileRow {
                    path: file.path,
                    size: file.size,
                    modified: file.modified,
                    photo: *photo,
                    problem,
                })?;
                let row = [DocumentEntry::<Json>::new(file.key().into(), &row)];
                transaction.docs_write(self.files, &row, Modification::Upsert, Durability::Buffered)?;
            }
        }
        // Losing the newest commits to a power cut only means indexing those files again.
        transaction.commit(Durability::Buffered)?;
        Ok(())
    }

    fn write_photo(
        &self,
        transaction: &Transaction<'_>,
        key: Key,
        photo: &Decoded,
        embedding: &[f32],
    ) -> Result<(), Failure> {
        let buffered = Durability::Buffered;
        let details = serde_json::to_string(&photo.details)?;
        let details = [DocumentEntry::<Json>::new(key.into(), &details)];
        transaction.docs_write(self.photos, &details, Modification::Upsert, buffered)?;
        let embedding: Vec<u8> = embedding.iter().flat_map(|scalar| scalar.to_le_bytes()).collect();
        let taken = timeline_key(photo.details.captured, key);
        for (collection, key, value) in [
            (self.embeddings, key, &embedding[..]),
            (self.grids, key, &photo.grid),
            (self.screens, key, &photo.screen),
            (self.timeline, taken, &key.0),
        ] {
            transaction.write(collection, &[Entry::new(key.into(), value)], buffered)?;
        }
        Ok(())
    }

    /// Writes everything to the disk, and names the newest commit there.
    pub fn flush(&self) -> ustore::Result<u64> {
        self.database.flush()?;
        Ok(self.database.snapshot()?.read_stamp().0)
    }

    pub fn unpin(&self, photo: Key) -> ustore::Result<()> {
        let pins = [photo.into()];
        self.database.head().remove(self.pins, &pins, Durability::Flushed)?;
        Ok(())
    }
}

/// The library as one thread reads it, into memory kept from one answer to the next.
pub struct LibraryView<'library> {
    library: &'library Library,
    arena: Arena<'static>,
}

impl Deref for LibraryView<'_> {
    type Target = Library;

    fn deref(&self) -> &Library {
        self.library
    }
}

impl LibraryView<'_> {
    /// Lists the newest photos, or the newest ones older than `before`.
    pub fn timeline(&mut self, before: Option<Photo>) -> ustore::Result<Vec<Photo>> {
        let library = self.library;
        let start = before.map(|photo| u128::from_be_bytes(timeline_key(photo.captured, photo.key).0).wrapping_sub(1));
        let range = KeyRange {
            start: start.map(Into::into),
            end: None,
            direction: ScanDirection::Descending,
        };
        let head = library.database.head();
        let mut cursor = head.cursor(library.timeline, range, Matching::default())?;
        let mut page = Vec::with_capacity(PHOTOS_PER_PAGE);
        loop {
            let entries = cursor.next_pairs(PHOTOS_PER_PAGE, &mut self.arena)?;
            let catalog = library.catalog();
            let photos = entries.keys().iter().enumerate().filter_map(|(row, taken)| {
                let photo = catalog.find(Key(entries.get(row)?.try_into().ok()?))?;
                // A photo read again under another model may have left an older place behind.
                (timeline_key(photo.captured, photo.key).0 == taken.0.0).then_some(photo)
            });
            page.extend(photos.take(PHOTOS_PER_PAGE - page.len()));
            if page.len() == PHOTOS_PER_PAGE || entries.keys().len() < PHOTOS_PER_PAGE {
                return Ok(page);
            }
        }
    }

    /// Lists the pinned photos, in the order they were pinned.
    pub fn board(&mut self) -> ustore::Result<Vec<Photo>> {
        let library = self.library;
        let head = library.database.head();
        let mut cursor = head.cursor(library.pins, KeyRange::default(), Matching::default())?;
        let mut pins = Vec::new();
        loop {
            let page = cursor.next_pairs(PHOTOS_PER_PAGE, &mut self.arena)?;
            if page.keys().is_empty() {
                pins.sort_unstable_by_key(|(position, _)| *position);
                return Ok(pins.into_iter().map(|(_, photo)| photo).collect());
            }
            let catalog = library.catalog();
            let rows = page.keys().iter().enumerate();
            pins.extend(rows.filter_map(|(row, key)| {
                let photo = catalog.find(Key(key.0.0))?;
                Some((page.get(row).map_or(0, parse_pin), photo))
            }));
        }
    }

    /// Pins a photo after all others, unless it already is on the board or isn't shown.
    pub fn pin(&mut self, photo: Key) -> ustore::Result<Pinned> {
        let library = self.library;
        let mut transaction = library.database.transaction()?;
        loop {
            // Held until the commit, so no scan can hide the photo in between.
            let catalog = library.catalog();
            if catalog.find(photo).is_none() {
                return Ok(Pinned::NotShown);
            }
            let keys = [photo.into(), LATEST_PIN.into()];
            let view = transaction.view(Watch::Keys);
            let found = view.read(library.pins, &keys, &mut self.arena)?;
            if found.get(0).is_some() {
                return Ok(Pinned::OnBoard);
            }
            let position = (found.get(1).map_or(0, parse_pin) + 1).to_be_bytes();
            let entries = keys.map(|key| Entry::new(key, &position));
            transaction.write(library.pins, &entries, Durability::Buffered)?;
            match transaction.commit(Durability::Flushed) {
                Err(error) if matches!(error.status, Status::WriteConflict | Status::ReadConflict) => {
                    transaction.reset()?
                }
                committed => return committed.map(|_| Pinned::OnBoard),
            }
        }
    }

    /// Lists random photos.
    pub fn surprise(&mut self) -> ustore::Result<Vec<Photo>> {
        let Library { database, photos, .. } = self.library;
        let drawn = database.docs_sample(*photos, PHOTOS_PER_SURPRISE, &mut self.arena)?;
        let catalog = self.library.catalog();
        Ok(drawn.iter().filter_map(|key| catalog.find(Key(key.0.0))).collect())
    }

    /// Everything stored about a shown photo, as JSON.
    pub fn details(&mut self, photo: Key) -> ustore::Result<Option<&[u8]>> {
        let Library { database, photos, .. } = self.library;
        if self.catalog().find(photo).is_none() {
            return Ok(None);
        }
        let keys = [ustore::Key::from(photo)];
        Ok(database.docs_read(*photos, &keys, Json, &mut self.arena)?.get(0))
    }

    /// A shown photo as a JPEG file.
    pub fn preview(&mut self, photo: Key, preview: Preview) -> ustore::Result<Option<&[u8]>> {
        let previews = match preview {
            Preview::Grid => self.library.grids,
            Preview::Screen => self.library.screens,
        };
        self.read_shown(previews, photo)
    }

    pub fn embedding(&mut self, photo: Key) -> ustore::Result<Option<Vec<f32>>> {
        let stored = self.read_shown(self.library.embeddings, photo)?;
        Ok(stored.map(parse_embedding))
    }

    fn read_shown(&mut self, collection: CollectionID, photo: Key) -> ustore::Result<Option<&[u8]>> {
        if self.catalog().find(photo).is_none() {
            return Ok(None);
        }
        let database = &self.library.database;
        Ok(database.read(collection, &[photo.into()], &mut self.arena)?.get(0))
    }

    /// The file of a shown photo.
    pub fn original(&mut self, photo: Key) -> Result<Option<Original>, Failure> {
        let Library {
            database,
            files,
            folders,
            ..
        } = self.library;
        let Some(file) = self.catalog().shown.get(&photo).map(|shown| shown.file) else {
            return Ok(None);
        };
        let address = [FieldAddress::new(file.into(), "path")];
        let found = database.docs_read(*files, &address, Text, &mut self.arena)?;
        let Some(path) = found.get(0) else { return Ok(None) };
        let path = Path::new(str::from_utf8(path)?);
        Ok(folders.iter().enumerate().find_map(|(folder, root)| {
            let path = path.strip_prefix(root).ok()?.to_str()?.to_string();
            Some(Original { folder, path })
        }))
    }

    /// Looks up which photos were taken in an area, to search among those and within `dates`.
    pub fn limits(&mut self, dates: Option<Range<i64>>, area: Option<&Area>) -> Result<Limits, Failure> {
        let photos = match area {
            None => None,
            Some(Area::Named(place)) => Some(self.taken_at(place)?),
            Some(Area::Around { center, kilometers }) => Some(self.taken_near(*center, *kilometers)?),
        };
        Ok(Limits { dates, photos })
    }

    /// Lists the photos taken at a place, named in full, in the order of their keys.
    fn taken_at(&mut self, place: &str) -> Result<Vec<Key>, Failure> {
        let Library { database, photos, .. } = self.library;
        // JSONPath quotes text the way JSON does.
        let name = serde_json::to_string(place)?;
        let filter = format!("?@.city == {name} || @.region == {name} || @.country == {name}");
        let matching = matching(&filter);
        let config = DocsScanConfig {
            matching,
            ..DocsScanConfig::from(usize::MAX)
        };
        let taken = database.docs_scan(*photos, KeyRange::default(), config, &mut self.arena)?;
        Ok(taken.iter().map(|key| Key(key.0.0)).collect())
    }

    /// Lists the photos taken at most some kilometers from a position, in the order of their keys.
    fn taken_near(&mut self, center: (f64, f64), kilometers: f64) -> ustore::Result<Vec<Key>> {
        /// Slightly less than there are, to never leave a photo out.
        const KILOMETERS_PER_DEGREE: f64 = 111.0;
        let degrees = kilometers / KILOMETERS_PER_DEGREE;
        let (south, north) = (center.0 - degrees, center.0 + degrees);
        let filter = format!("?@.latitude >= {south:.6} && @.latitude <= {north:.6}");
        let matching = matching(&filter);
        let columns = ["latitude", "longitude"].map(Column::new::<f64>).into();
        let config = DocsCursorConfig { matching, columns };
        let head = self.library.database.head();
        let mut cursor = head.docs_cursor(self.library.photos, KeyRange::default(), config)?;
        let mut near = Vec::new();
        loop {
            let batches = cursor.next(PLACES_AT_ONCE, &mut self.arena)?;
            if batches.is_empty() {
                return Ok(near);
            }
            for (keys, positions) in batches.iter() {
                let positions = positions.scalars(0)?.iter().zip(positions.scalars(1)?);
                let is_near = |taken: (&f64, &f64)| kilometers_between(center, (*taken.0, *taken.1)) <= kilometers;
                let found = keys.iter().zip(positions).filter(|(_, taken)| is_near(*taken));
                near.extend(found.map(|(key, _)| Key(key.0.0)));
            }
        }
    }

    /// Counts the shown photos at every city, region and country, ever and within `dates`.
    pub fn count_places(&mut self, dates: &Range<i64>) -> ustore::Result<HashMap<String, Taken>> {
        let matching = matching("?@.country != null");
        let columns = ["city", "region", "country"].map(Column::new::<Text>).into();
        let config = DocsCursorConfig { matching, columns };
        let head = self.library.database.head();
        let mut cursor = head.docs_cursor(self.library.photos, KeyRange::default(), config)?;
        let mut taken = HashMap::<String, Taken>::new();
        loop {
            let batches = cursor.next(PLACES_AT_ONCE, &mut self.arena)?;
            if batches.is_empty() {
                return Ok(taken);
            }
            let catalog = self.library.catalog();
            for (keys, places) in batches.iter() {
                for column in 0..places.columns() {
                    for (key, name) in keys.iter().zip(places.strings(column)?.iter()) {
                        let name = name.and_then(|name| str::from_utf8(name).ok());
                        let (Some(photo), Some(name)) = (catalog.find(Key(key.0.0)), name) else {
                            continue;
                        };
                        if !taken.contains_key(name) {
                            taken.insert(name.to_string(), Taken::default());
                        }
                        let count = taken.get_mut(name).expect("a name counted before");
                        count.ever += 1;
                        count.within += usize::from(dates.contains(&photo.captured));
                    }
                }
            }
        }
    }

    /// Looks up files by their paths, to read only those that are new or changed.
    pub fn recall<'scan>(
        &mut self,
        files: Vec<PhotoFile<'scan>>,
    ) -> Result<Vec<(PhotoFile<'scan>, Recalled)>, Failure> {
        let Library {
            database,
            files: stored,
            ..
        } = self.library;
        let keys: Vec<_> = files.iter().map(|file| ustore::Key::from(file.key())).collect();
        let columns = [
            Column::new::<u64>("size"),
            Column::new::<u64>("modified"),
            Column::new::<Text>("photo"),
            Column::new::<Text>("problem"),
        ];
        let rows = database.docs_gather(*stored, &keys, &columns, &mut self.arena)?;
        let (sizes, times) = (rows.scalars::<u64>(0)?, rows.scalars::<u64>(1)?);
        let (photos, problems) = (rows.strings(2)?, rows.strings(3)?);
        let unchanged: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(row, file)| {
                let photo = photos.get(row).and_then(Key::parse);
                let photo = photo.filter(|_| (sizes[row], times[row]) == (file.size, file.modified))?;
                let problem = problems.get(row).map(|text| String::from_utf8_lossy(text).into_owned());
                Some((photo, problem))
            })
            .collect();

        let photos: Vec<_> = unchanged.iter().flatten().map(|(photo, _)| *photo).collect();
        let captured = self.captured(&photos)?;
        let recalled = unchanged.into_iter().map(|unchanged| match unchanged {
            Some((_, Some(problem))) => Recalled::Damaged(problem),
            Some((key, None)) => captured.get(&key).map_or(Recalled::Unknown, |captured| {
                let captured = *captured;
                Recalled::Photo(Photo { key, captured })
            }),
            None => Recalled::Unknown,
        });
        Ok(files.into_iter().zip(recalled).collect())
    }

    /// When each photo was taken, without those that the store or the model hasn't seen.
    pub fn captured(&mut self, photos: &[Key]) -> ustore::Result<HashMap<Key, i64>> {
        let Library {
            database,
            photos: details,
            embeddings,
            ..
        } = self.library;
        let keys: Vec<_> = photos.iter().map(|key| ustore::Key::from(*key)).collect();
        let embedded = database.head().contains(*embeddings, &keys, &mut self.arena)?;
        let rows = 0..keys.len();
        let known: Vec<_> = rows.filter(|row| embedded.get(*row)).map(|row| keys[row]).collect();
        let columns = [Column::new::<i64>("captured")];
        let rows = database.docs_gather(*details, &known, &columns, &mut self.arena)?;
        let captured = known.iter().zip(rows.scalars::<i64>(0)?);
        Ok(captured.map(|(key, captured)| (Key(key.0.0), *captured)).collect())
    }

    /// Visits the embeddings committed after `commit`, as long as the store remembers which those are.
    pub fn embeddings_since(
        &mut self,
        commit: u64,
        mut visit: impl FnMut(Vec<(Key, Vec<f32>)>) -> Result<(), Failure>,
    ) -> Result<History, Failure> {
        let Library {
            database, embeddings, ..
        } = self.library;
        let mut feed = match database.changes_cursor(*embeddings, CommitStamp(commit)) {
            Err(error) if error.status == Status::WriteConflict => return Ok(History::Forgotten),
            feed => feed?,
        };
        loop {
            let changes = feed.next_pairs(EMBEDDINGS_AT_ONCE, &mut self.arena)?;
            if changes.is_empty() {
                return Ok(History::Kept);
            }
            visit(parse_embeddings(changes.keys(), |row| changes.value(row)))?;
        }
    }

    /// Visits every stored embedding.
    pub fn embeddings(
        &mut self,
        mut visit: impl FnMut(Vec<(Key, Vec<f32>)>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let head = self.library.database.head();
        let mut cursor = head.cursor(self.library.embeddings, KeyRange::default(), Matching::default())?;
        loop {
            let page = cursor.next_pairs(EMBEDDINGS_AT_ONCE, &mut self.arena)?;
            if page.keys().is_empty() {
                return Ok(());
            }
            visit(parse_embeddings(page.keys(), |row| page.get(row)))?;
        }
    }
}

fn matching(filter: &str) -> Matching<'_> {
    Matching {
        filter: Some(filter),
        ..Matching::default()
    }
}

/// Reads the position of a pin the way the store keeps it.
fn parse_pin(stored: &[u8]) -> i64 {
    stored.try_into().map_or(0, i64::from_be_bytes)
}

/// Reads an embedding the way the store keeps it.
fn parse_embedding(stored: &[u8]) -> Vec<f32> {
    let scalars = stored.as_chunks().0.iter();
    scalars.map(|scalar| f32::from_le_bytes(*scalar)).collect()
}

fn parse_embeddings<'page>(keys: &[ustore::Key], value: impl Fn(usize) -> Option<&'page [u8]>) -> Vec<(Key, Vec<f32>)> {
    let rows = keys.iter().enumerate();
    rows.filter_map(|(row, key)| Some((Key(key.0.0), parse_embedding(value(row)?))))
        .collect()
}

fn find_or_create(database: &Database, name: &str, modality: Modality) -> ustore::Result<CollectionID> {
    match database.collection_find(name, &mut Arena::new()?) {
        Ok((collection, _)) => Ok(collection),
        Err(error) if error.status == Status::NotFound => database.collection_create(name, modality),
        Err(error) => Err(error),
    }
}

/// Orders photos by when they were taken, telling apart those of the same second.
fn timeline_key(captured: i64, photo: Key) -> Key {
    let seconds = captured as u64 ^ (1 << 63);
    let mut key = photo.0;
    key.copy_within(..8, 8);
    key[..8].copy_from_slice(&seconds.to_be_bytes());
    Key(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, open_home, show};

    #[test]
    fn photos_pinned_at_once_get_positions_of_their_own() {
        let scratch = Scratch::new();
        scratch.write_model();
        let (library, _) = open_home(&scratch);
        let photo = |number: u8| Key([number; 16]);
        for number in 1..=40 {
            show(&library, photo(number));
        }
        std::thread::scope(|scope| {
            for first in 1..=4 {
                let library = &library;
                scope.spawn(move || {
                    let mut view = library.view().unwrap();
                    for number in (first..=40).step_by(4) {
                        view.pin(photo(number)).unwrap();
                    }
                });
            }
        });
        assert_eq!(library.view().unwrap().board().unwrap().len(), 40);
        let mut arena = Arena::new().unwrap();
        let latest = library
            .database
            .read(library.pins, &[LATEST_PIN.into()], &mut arena)
            .unwrap();
        assert_eq!(
            latest.get(0).map(parse_pin),
            Some(40),
            "a lost conflict would reuse a position"
        );
    }
}
