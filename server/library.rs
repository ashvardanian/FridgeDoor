//! Keeps what the pages show of the photos, and answers which to show.
//!
//! The [`Library`] is a UStore database on disk, and its collections are:
//!
//! - `previews_grid` and `previews_screen`: the two JPEG previews of each photo
//! - `files`: the size, modification time and photo of each file, by the hash of its path
//! - `photos`: when and where each photo was taken, as JSON documents
//! - `timeline`: the same photos, by the time they were taken
//! - `pins`: the board, in the order photos were pinned
//!
//! Photos stay stored after their files are gone. The [`Catalog`] in memory names those the latest
//! scan found, and only they are shown.
//!
//! File: server/library.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, RwLock};

use serde::Serialize;
use ustore::{
    Arena, BlobsVerbs, CollectionID, Column, Database, DocsCursorConfig, DocsScanConfig, DocsVerbs, DocumentEntry,
    Durability, Entry, Json, KeyRange, Matching, Modality, Modification, RocksDBOptions, ScanDirection, Status,
    StringsVerbs, Text, Transaction, Watch,
};

use crate::Failure;
use crate::files::{Changed, Digits, Key, file_key};
use crate::photo::Photo;
use crate::places::kilometers_between;
use crate::question::Taken;

/// How many photos one page of the timeline holds.
const PHOTOS_PER_PAGE: usize = 200;

/// How many photos' places are read at a time.
const PLACES_AT_ONCE: usize = 4096;

/// How many random photos an idle screen gets at a time.
const PHOTOS_PER_SURPRISE: usize = 64;

/// A key no photo has, under which the board keeps the position it gave last.
const LATEST_PIN: Key = [0; 16];

/// What the pages need to know about one photo.
#[derive(Clone, Copy)]
pub struct Shown {
    /// When it was taken by the camera's own clock, in seconds since 1970.
    pub captured: i64,
    /// The key of a file holding it.
    pub file: Key,
    pub scan: u32,
}

#[derive(Serialize)]
pub struct Damaged {
    pub path: String,
    problem: String,
}

/// The photos whose files the latest scan found, and what it still has to do.
#[derive(Default)]
pub struct Catalog {
    pub photos: RwLock<HashMap<Key, Shown>>,
    pub progress: Mutex<Progress>,
}

#[derive(Default, Serialize)]
pub struct Progress {
    pub waiting: usize,
    pub damaged: Vec<Damaged>,
}

impl Catalog {
    pub fn show(&self, photo: Key, shown: Shown) {
        self.photos.write().unwrap().insert(photo, shown);
    }

    pub fn report(&self, path: &str, problem: &str) {
        let damaged = Damaged {
            path: path.into(),
            problem: problem.into(),
        };
        self.progress.lock().unwrap().damaged.push(damaged);
    }
}

/// What the store keeps about one file, so an unchanged one is never read again.
#[derive(Serialize)]
struct FileRow<'row> {
    path: &'row str,
    size: u64,
    /// In nanoseconds since 1970.
    modified: u64,
    photo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

/// Everything worth keeping about the photos, their files aside.
pub struct Library {
    pub database: Database,
    pub grids: CollectionID,
    pub screens: CollectionID,
    pub files: CollectionID,
    pub photos: CollectionID,
    timeline: CollectionID,
    pins: CollectionID,
}

/// Where a photo is after a request to pin it.
#[derive(Debug, PartialEq)]
pub enum Pinned {
    OnBoard,
    NotShown,
}

impl Library {
    pub fn open(folder: &Path) -> Result<Self, Failure> {
        fs::create_dir_all(folder)?;
        let folder = folder.to_str().ok_or("the data folder's path is not UTF-8")?;
        let database = Database::open_rocksdb(&RocksDBOptions::at(folder))?;
        Ok(Library {
            grids: find_or_create(&database, "previews_grid", Modality::Blobs)?,
            screens: find_or_create(&database, "previews_screen", Modality::Blobs)?,
            files: find_or_create(&database, "files", Modality::Docs)?,
            photos: find_or_create(&database, "photos", Modality::Docs)?,
            timeline: find_or_create(&database, "timeline", Modality::Blobs)?,
            pins: find_or_create(&database, "pins", Modality::Blobs)?,
            database,
        })
    }

    /// Fills `page` with the newest photos of the catalog, or the newest ones older than `before`.
    pub fn read_timeline(
        &self,
        catalog: &Catalog,
        before: Option<(i64, Key)>,
        page: &mut Vec<(Key, i64)>,
        arena: &mut Arena<'_>,
    ) -> ustore::Result<()> {
        page.clear();
        let start = before.map(|(captured, key)| u128::from_be_bytes(timeline_key(captured, key)).wrapping_sub(1));
        let range = KeyRange {
            start: start.map(Into::into),
            end: None,
            direction: ScanDirection::Descending,
        };
        let mut cursor = self.database.head().cursor(self.timeline, range, Matching::default())?;
        let shown = catalog.photos.read().unwrap();
        loop {
            let entries = cursor.next_pairs(PHOTOS_PER_PAGE, arena)?;
            for index in 0..entries.keys().len() {
                let key = entries.get(index).and_then(|value| Key::try_from(value).ok());
                let photo = key.and_then(|key| Some((key, shown.get(&key)?)));
                // A photo read again under another model may have left an older place behind.
                if let Some((key, photo)) = photo
                    && timeline_key(photo.captured, key) == entries.keys()[index].0.0
                {
                    page.push((key, photo.captured));
                }
                if page.len() == PHOTOS_PER_PAGE {
                    return Ok(());
                }
            }
            if entries.keys().len() < PHOTOS_PER_PAGE {
                return Ok(());
            }
        }
    }

    /// Lists the photos taken at a place, named in full, in the order of their keys.
    pub fn find_taken_at<'arena>(
        &self,
        place: &str,
        arena: &'arena mut Arena<'_>,
    ) -> Result<&'arena [ustore::Key], Failure> {
        // JSONPath quotes text the way JSON does.
        let name = serde_json::to_string(place)?;
        let filter = format!("?@.city == {name} || @.region == {name} || @.country == {name}");
        let matching = Matching {
            filter: Some(&filter),
            ..Matching::default()
        };
        let config = DocsScanConfig {
            matching,
            ..DocsScanConfig::from(usize::MAX)
        };
        Ok(self
            .database
            .docs_scan(self.photos, KeyRange::default(), config, arena)?)
    }

    /// Lists the photos taken at most some kilometers from a position, in the order of their keys.
    pub fn find_taken_near(
        &self,
        position: (f64, f64),
        kilometers: f64,
        arena: &mut Arena<'_>,
    ) -> ustore::Result<Vec<ustore::Key>> {
        /// Slightly less than there are, to never leave a photo out.
        const KILOMETERS_PER_DEGREE: f64 = 111.0;
        let degrees = kilometers / KILOMETERS_PER_DEGREE;
        let (south, north) = (position.0 - degrees, position.0 + degrees);
        let filter = format!("?@.latitude >= {south:.6} && @.latitude <= {north:.6}");
        let matching = Matching {
            filter: Some(&filter),
            ..Matching::default()
        };
        let columns = ["latitude", "longitude"].map(Column::new::<f64>).into();
        let config = DocsCursorConfig { matching, columns };
        let head = self.database.head();
        let mut cursor = head.docs_cursor(self.photos, KeyRange::default(), config)?;
        let mut near = Vec::new();
        loop {
            let batches = cursor.next(PLACES_AT_ONCE, arena)?;
            if batches.is_empty() {
                return Ok(near);
            }
            for (keys, positions) in batches.iter() {
                let positions = positions.scalars(0)?.iter().zip(positions.scalars(1)?);
                let is_near = |taken: (&f64, &f64)| kilometers_between(position, (*taken.0, *taken.1)) <= kilometers;
                let found = keys.iter().zip(positions).filter(|(_, taken)| is_near(*taken));
                near.extend(found.map(|(key, _)| *key));
            }
        }
    }

    /// Counts the photos of the catalog at every city, region and country, ever and within `dates`.
    pub fn count_places(
        &self,
        catalog: &Catalog,
        dates: &Range<i64>,
        arena: &mut Arena<'_>,
    ) -> ustore::Result<HashMap<String, Taken>> {
        let matching = Matching {
            filter: Some("?@.country != null"),
            ..Matching::default()
        };
        let columns = ["city", "region", "country"].map(Column::new::<Text>).into();
        let config = DocsCursorConfig { matching, columns };
        let head = self.database.head();
        let mut cursor = head.docs_cursor(self.photos, KeyRange::default(), config)?;
        let mut taken = HashMap::<String, Taken>::new();
        loop {
            let batches = cursor.next(PLACES_AT_ONCE, arena)?;
            if batches.is_empty() {
                return Ok(taken);
            }
            let shown = catalog.photos.read().unwrap();
            for (keys, places) in batches.iter() {
                for column in 0..places.columns() {
                    for (key, name) in keys.iter().zip(places.strings(column)?.iter()) {
                        let name = name.and_then(|name| str::from_utf8(name).ok());
                        let (Some(photo), Some(name)) = (shown.get(&key.0.0), name) else {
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

    /// Pins a photo after all others, unless it already is on the board or isn't shown.
    pub fn pin(&self, catalog: &Catalog, photo: Key, arena: &mut Arena<'_>) -> ustore::Result<Pinned> {
        let mut transaction = self.database.transaction()?;
        loop {
            // Held until the commit, so no scan can hide the photo in between.
            let shown = catalog.photos.read().unwrap();
            if !shown.contains_key(&photo) {
                return Ok(Pinned::NotShown);
            }
            let keys = [photo.into(), LATEST_PIN.into()];
            let found = transaction.view(Watch::Keys).read(self.pins, &keys, arena)?;
            if found.get(0).is_some() {
                return Ok(Pinned::OnBoard);
            }
            let position = (found.get(1).map_or(0, parse_pin) + 1).to_be_bytes();
            let entries = keys.map(|key| Entry::new(key, &position));
            transaction.write(self.pins, &entries, Durability::Buffered)?;
            match transaction.commit(Durability::Flushed) {
                Err(error) if matches!(error.status, Status::WriteConflict | Status::ReadConflict) => {
                    transaction.reset()?
                }
                committed => return committed.map(|_| Pinned::OnBoard),
            }
        }
    }

    pub fn unpin(&self, photo: Key) -> ustore::Result<()> {
        self.database
            .head()
            .remove(self.pins, &[photo.into()], Durability::Flushed)?;
        Ok(())
    }

    /// Fills `page` with the pinned photos of the catalog, in the order they were pinned.
    pub fn read_board(
        &self,
        catalog: &Catalog,
        page: &mut Vec<(Key, i64)>,
        arena: &mut Arena<'_>,
    ) -> ustore::Result<()> {
        page.clear();
        let mut cursor = self
            .database
            .head()
            .cursor(self.pins, KeyRange::default(), Matching::default())?;
        let shown = catalog.photos.read().unwrap();
        loop {
            let pins = cursor.next_pairs(PHOTOS_PER_PAGE, arena)?;
            if pins.keys().is_empty() {
                break;
            }
            for (index, key) in pins.keys().iter().enumerate() {
                if shown.contains_key(&key.0.0) {
                    page.push((key.0.0, pins.get(index).map_or(0, parse_pin)));
                }
            }
        }
        page.sort_unstable_by_key(|(_, position)| *position);
        for (key, captured) in page {
            *captured = shown[key].captured;
        }
        Ok(())
    }

    /// Fills `page` with random photos of the catalog.
    pub fn read_surprise(
        &self,
        catalog: &Catalog,
        page: &mut Vec<(Key, i64)>,
        arena: &mut Arena<'_>,
    ) -> ustore::Result<()> {
        page.clear();
        let drawn = self.database.docs_sample(self.photos, PHOTOS_PER_SURPRISE, arena)?;
        let shown = catalog.photos.read().unwrap();
        page.extend(
            drawn
                .iter()
                .filter_map(|key| Some((key.0.0, shown.get(&key.0.0)?.captured))),
        );
        Ok(())
    }

    pub fn write(&self, transaction: &Transaction<'_>, key: Key, photo: &Photo) -> Result<(), Failure> {
        let buffered = Durability::Buffered;
        let details = serde_json::to_string(&photo.details)?;
        let details = [DocumentEntry::<Json>::new(key.into(), &details)];
        transaction.docs_write(self.photos, &details, Modification::Upsert, buffered)?;
        transaction.write(self.grids, &[Entry::new(key.into(), &photo.grid)], buffered)?;
        transaction.write(self.screens, &[Entry::new(key.into(), &photo.screen)], buffered)?;
        let taken = timeline_key(photo.details.captured, key);
        transaction.write(self.timeline, &[Entry::new(taken.into(), &key)], buffered)?;
        Ok(())
    }

    pub fn write_file(
        &self,
        transaction: &Transaction<'_>,
        photo: Key,
        file: &Changed<'_>,
        problem: Option<String>,
    ) -> Result<(), Failure> {
        let Changed { path, size, modified } = *file;
        let row = serde_json::to_string(&FileRow {
            path,
            size,
            modified,
            photo: Digits(photo).to_string(),
            problem,
        })?;
        let row = [DocumentEntry::<Json>::new(file_key(file.path).into(), &row)];
        transaction.docs_write(self.files, &row, Modification::Upsert, Durability::Buffered)?;
        Ok(())
    }
}

/// Reads the position of a pin the way the store keeps it.
fn parse_pin(stored: &[u8]) -> i64 {
    stored.try_into().map_or(0, i64::from_be_bytes)
}

pub fn find_or_create(database: &Database, name: &str, modality: Modality) -> ustore::Result<CollectionID> {
    match database.collection_find(name, &mut Arena::new()?) {
        Ok((collection, _)) => Ok(collection),
        Err(error) if error.status == Status::NotFound => database.collection_create(name, modality),
        Err(error) => Err(error),
    }
}

/// Orders photos by when they were taken, telling apart those of the same second.
fn timeline_key(captured: i64, photo: Key) -> Key {
    let seconds = captured as u64 ^ (1 << 63);
    let mut key = photo;
    key.copy_within(..8, 8);
    key[..8].copy_from_slice(&seconds.to_be_bytes());
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, board, open_home};

    #[test]
    fn photos_pinned_at_once_get_positions_of_their_own() {
        let scratch = Scratch::new();
        scratch.write_model();
        let home = open_home(&scratch);
        let photo = |number: u8| [number; 16];
        for number in 1..=40 {
            let shown = Shown {
                captured: 0,
                file: photo(number),
                scan: 0,
            };
            home.catalog.show(photo(number), shown);
        }
        std::thread::scope(|scope| {
            for first in 1..=4 {
                let home = &home;
                scope.spawn(move || {
                    let mut arena = Arena::new().unwrap();
                    for number in (first..=40).step_by(4) {
                        home.library.pin(&home.catalog, photo(number), &mut arena).unwrap();
                    }
                });
            }
        });
        assert_eq!(board(&home).len(), 40);
        let mut arena = Arena::new().unwrap();
        let database = &home.library.database;
        let latest = database
            .read(home.library.pins, &[LATEST_PIN.into()], &mut arena)
            .unwrap();
        assert_eq!(
            latest.get(0).map(parse_pin),
            Some(40),
            "a lost conflict would reuse a position"
        );
    }
}
