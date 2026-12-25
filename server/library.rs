//! Finds photos in folders, names each by its contents, and keeps what the pages show of them.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::UNIX_EPOCH;

use exif::{Exif, In, Tag, Value};
use forkunion as fu;
use forkunion::prelude::*;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageError, ImageReader};
use serde::Serialize;
use stringzilla as sz;
use uform::{EncodeVerbs, Outputs};
use ustore::{
    Arena, BlobsVerbs, CollectionID, Column, Database, DocsCursorConfig, DocsScanConfig, DocsVerbs, DocumentEntry,
    Durability, Entry, Json, KeyRange, Matching, Modality, Modification, RocksDBOptions, ScanDirection, Status,
    StringsVerbs, Text, Transaction, Watch,
};

use crate::places::{PLACES, Place, kilometers_between};
use crate::question::Taken;
use crate::reader::Reader;
use crate::search::Search;

/// The first half of a photo's SHA-256, the same wherever the file moves.
pub type Key = [u8; 16];

pub type Failure = Box<dyn std::error::Error + Send + Sync>;

/// How many files are read and hashed together, the widest that SHA-256 runs side by side.
const FILES_AT_ONCE: usize = 16;

/// How much of each file is in memory at a time.
const CHUNK_BYTES: u64 = 1 << 20;

/// How many files one lookup in the store covers.
const FILES_PER_LOOKUP: usize = 256;

/// How many photos one page of the timeline holds.
const PHOTOS_PER_PAGE: usize = 200;

/// How many photos' places are read at a time.
const PLACES_AT_ONCE: usize = 4096;

/// How many random photos an idle screen gets at a time.
const PHOTOS_PER_SURPRISE: usize = 64;

/// A key no photo has, under which the board keeps the position it gave last.
const LATEST_PIN: Key = [0; 16];

/// The longest sides of the two previews, in pixels.
const GRID_SIDE: u32 = 320;
const SCREEN_SIDE: u32 = 1600;

/// How long decoding threads sleep between looking for work, so an idle server stays idle.
const POOL_NAP_MICROSECONDS: usize = 10_000;

const EXTENSIONS: [&str; 5] = ["jpg", "jpeg", "png", "webp", "heic"];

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

fn skip(path: &Path, error: &io::Error) {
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
                    let digest = states[index].digest();
                    photos.push((*digest.first_chunk().expect("a digest is longer than a key"), *path));
                }
                Err(error) => skip(path.as_ref(), &error),
            }
            files.swap_remove(index);
            states.swap_remove(index);
        }
        sz::sha256_multistate_update(&mut states, &chunks[..files.len()]).expect("a chunk per state");
    }
}

/// What the pages need to know about one photo.
#[derive(Clone, Copy)]
pub struct Shown {
    /// When it was taken by the camera's own clock, in seconds since 1970.
    pub captured: i64,
    /// The key of a file holding it.
    pub file: Key,
    scan: u32,
}

#[derive(Serialize)]
pub struct Damaged {
    path: String,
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
    waiting: usize,
    damaged: Vec<Damaged>,
}

impl Catalog {
    fn show(&self, photo: Key, shown: Shown) {
        self.photos.write().unwrap().insert(photo, shown);
    }

    fn report(&self, path: &str, problem: &str) {
        let damaged = Damaged {
            path: path.into(),
            problem: problem.into(),
        };
        self.progress.lock().unwrap().damaged.push(damaged);
    }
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

    /// Pins a photo after all others, or answers `false` for one that isn't shown.
    pub fn pin(&self, catalog: &Catalog, photo: Key, arena: &mut Arena<'_>) -> ustore::Result<bool> {
        let mut transaction = self.database.transaction()?;
        loop {
            // Held until the commit, so no scan can hide the photo in between.
            let shown = catalog.photos.read().unwrap();
            if !shown.contains_key(&photo) {
                return Ok(false);
            }
            let keys = [photo.into(), LATEST_PIN.into()];
            let found = transaction.view(Watch::Keys).read(self.pins, &keys, arena)?;
            if found.get(0).is_some() {
                return Ok(true);
            }
            let position = (found.get(1).map_or(0, parse_pin) + 1).to_be_bytes();
            let entries = keys.map(|key| Entry::new(key, &position));
            transaction.write(self.pins, &entries, Durability::Buffered)?;
            match transaction.commit(Durability::Flushed) {
                Err(error) if matches!(error.status, Status::WriteConflict | Status::ReadConflict) => {
                    transaction.reset()?
                }
                committed => return committed.map(|_| true),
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

pub fn parse_key(text: &[u8]) -> Option<Key> {
    let digits = str::from_utf8(text)
        .ok()
        .filter(|digits| digits.len() == 2 * size_of::<Key>())?;
    u128::from_str_radix(digits, 16).ok().map(u128::to_be_bytes)
}

/// Spells a key the way addresses and documents hold it.
pub struct Digits(pub Key);

impl fmt::Display for Digits {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:032x}", u128::from_be_bytes(self.0))
    }
}

/// A file that is new or changed since it was last read.
struct Changed<'scan> {
    path: &'scan str,
    size: u64,
    modified: u64,
}

impl AsRef<Path> for Changed<'_> {
    fn as_ref(&self) -> &Path {
        self.path.as_ref()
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

#[derive(Default, Serialize)]
struct Details {
    captured: i64,
    width: u32,
    height: u32,
    latitude: Option<f64>,
    longitude: Option<f64>,
    /// Where the camera pointed, in degrees clockwise from north.
    heading: Option<f64>,
    #[serde(flatten)]
    place: Place,
}

struct Photo {
    details: Details,
    pixels: DynamicImage,
    grid: Vec<u8>,
    screen: Vec<u8>,
}

/// What every thread of the server shares.
pub struct Home {
    pub folders: Vec<PathBuf>,
    pub library: Library,
    pub search: Search,
    /// What splits questions, or nothing to do so by fixed rules.
    pub reader: Option<Reader>,
    pub catalog: Catalog,
    pub stopping: AtomicBool,
}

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

    /// Shows every photo in the folders, reading only the files that changed, and answers whether any did.
    pub fn scan(&mut self) -> Result<bool, Failure> {
        self.scans += 1;
        self.home.catalog.progress.lock().unwrap().damaged.clear();
        let paths = find_photos(&self.home.folders);
        let mut changed = Vec::new();
        for paths in paths.chunks(FILES_PER_LOOKUP) {
            self.look_up(paths, &mut changed)?;
        }
        self.home.catalog.progress.lock().unwrap().waiting = changed.len();

        for changed in changed.chunks(FILES_PER_LOOKUP) {
            let mut photos = identify(changed);
            photos.sort_unstable_by_key(|(key, _)| *key);
            for photos in photos.chunks(FILES_AT_ONCE) {
                if self.home.stopping.load(Ordering::Relaxed) {
                    return Ok(true);
                }
                self.index(photos)?;
                self.home.catalog.progress.lock().unwrap().waiting -= photos.len();
            }
        }
        self.home
            .catalog
            .photos
            .write()
            .unwrap()
            .retain(|_, photo| photo.scan == self.scans);
        Ok(!changed.is_empty())
    }

    /// Shows the photos of the files that kept their size and modification time, and lists the others.
    fn look_up<'scan>(&mut self, paths: &'scan [PathBuf], changed: &mut Vec<Changed<'scan>>) -> Result<(), Failure> {
        let mut files = Vec::with_capacity(paths.len());
        let mut keys = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(name) = path.to_str() else {
                self.home
                    .catalog
                    .report(&path.to_string_lossy(), "its name is not UTF-8");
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
        let rows = self
            .home
            .library
            .database
            .docs_gather(self.home.library.files, &keys, &columns, &mut self.found)?;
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
                    self.home.catalog.report(file.path, &String::from_utf8_lossy(problem));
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
                Some(captured) => self.home.catalog.show(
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
        let database = &self.home.library.database;
        let embedded = database
            .head()
            .contains(self.home.search.embeddings, photos, &mut self.found)?;
        let mut captured: Vec<_> = (0..photos.len()).map(|row| embedded.get(row).then_some(0)).collect();
        let columns = [Column::new::<i64>("captured")];
        let rows = database.docs_gather(self.home.library.photos, photos, &columns, &mut self.found)?;
        for (captured, stored) in captured.iter_mut().zip(rows.scalars::<i64>(0)?) {
            *captured = captured.map(|_| *stored);
        }
        Ok(captured)
    }

    /// Decodes, embeds and stores the photos of up to sixteen files, sorted by key.
    fn index(&mut self, files: &[(Key, &Changed<'_>)]) -> Result<(), Failure> {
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
            let (model, scalar) = (self.home.search.model.on(self.executor), uform::Scalar::F32);
            let (outputs, arena) = (Outputs::EMBEDDINGS, &mut self.encoded);
            let encoded = model.image_encode_pixels(&pixels, &heights, &widths, outputs, scalar, arena)?;
            let embeddings = encoded.embeddings.ok_or("the model answered no embeddings")?;
            (stored, indexed) = (embeddings.as_bytes()?, embeddings.values()?);
            // Its threads would otherwise spin through everything that isn't encoding.
            self.executor.drain(uform::Mood::Parked)?;
        }

        // Losing the newest commits to a power cut only means indexing those files again.
        let buffered = Durability::Buffered;
        let mut transaction = self.home.library.database.transaction()?;
        for ((key, photo), embedding) in
            fresh().zip(stored.chunks_exact(size_of::<f32>() * self.home.search.dimensions))
        {
            transaction.write(
                self.home.search.embeddings,
                &[Entry::new(key.into(), embedding)],
                buffered,
            )?;
            self.home.library.write(&transaction, key, photo)?;
        }
        for (row, (key, file)) in files.iter().enumerate() {
            let problem = match &decoded[first(row)] {
                // A disk that failed may recover, so without a problem the next scan reads the file again.
                Some(Err(ImageError::IoError(error))) if error.kind() != io::ErrorKind::UnexpectedEof => None,
                Some(Err(problem)) => Some(problem.to_string()),
                _ => None,
            };
            self.home.library.write_file(&transaction, *key, file, problem)?;
        }
        transaction.commit(buffered)?;
        self.home.search.insert(fresh().map(|(key, _)| key), indexed)?;

        for (row, (key, file)) in files.iter().enumerate() {
            let captured = match &decoded[first(row)] {
                Some(Ok(photo)) => photo.details.captured,
                Some(Err(problem)) => {
                    self.home.catalog.report(file.path, &problem.to_string());
                    continue;
                }
                None => known[row].expect("an unknown photo was decoded"),
            };
            let file = file_key(file.path);
            self.home.catalog.show(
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

impl Library {
    fn write(&self, transaction: &Transaction<'_>, key: Key, photo: &Photo) -> Result<(), Failure> {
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

    fn write_file(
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

/// Names a file by its path, as two files may hold the same photo.
fn file_key(path: &str) -> Key {
    let digest = sz::Sha256::hash(path.as_bytes());
    *digest.first_chunk().expect("a digest is longer than a key")
}

/// Reads one photo upright, with its previews.
fn decode(file: &Changed<'_>) -> Result<Photo, ImageError> {
    let mut decoder = ImageReader::open(file.path)?.with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let exif = decoder
        .exif_metadata()?
        .and_then(|exif| exif::Reader::new().read_raw(exif).ok());
    // The pixels become RGB, which a profile of ink or gray would distort.
    let is_rgb = decoder.color_type().has_color() && decoder.original_color_type() != ExtendedColorType::Cmyk8;
    let profile = if is_rgb { decoder.icc_profile()? } else { None };

    let mut pixels = shrink(DynamicImage::from_decoder(decoder)?, SCREEN_SIDE);
    pixels.apply_orientation(orientation);
    let pixels = DynamicImage::ImageRgb8(pixels.into_rgb8());
    let screen = encode(&pixels, profile.clone())?;
    let grid = encode(&shrink(pixels.clone(), GRID_SIDE), profile)?;
    let position = |angle, reference, negative| degrees(exif.as_ref()?, angle, reference, negative);
    let latitude = position(Tag::GPSLatitude, Tag::GPSLatitudeRef, b"S");
    let longitude = position(Tag::GPSLongitude, Tag::GPSLongitudeRef, b"W");
    let details = Details {
        captured: exif
            .as_ref()
            .and_then(captured)
            .unwrap_or((file.modified / 1_000_000_000) as i64),
        width: pixels.width(),
        height: pixels.height(),
        latitude,
        longitude,
        heading: position(Tag::GPSImgDirection, Tag::GPSImgDirectionRef, b""),
        place: latitude
            .zip(longitude)
            .map(|(latitude, longitude)| PLACES.around(latitude, longitude))
            .unwrap_or_default(),
    };
    Ok(Photo {
        details,
        pixels,
        grid,
        screen,
    })
}

/// Scales a photo down to fit a square, never up.
fn shrink(photo: DynamicImage, side: u32) -> DynamicImage {
    match photo.width().max(photo.height()) > side {
        true => photo.thumbnail(side, side),
        false => photo,
    }
}

fn encode(photo: &DynamicImage, profile: Option<Vec<u8>>) -> Result<Vec<u8>, ImageError> {
    let mut file = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut file, 85);
    if let Some(profile) = profile {
        encoder.set_icc_profile(profile).map_err(ImageError::Unsupported)?;
    }
    photo.write_with_encoder(encoder)?;
    Ok(file)
}

/// When a photo was taken by the camera's own clock, in seconds since 1970.
fn captured(exif: &Exif) -> Option<i64> {
    let Value::Ascii(lines) = &exif.get_field(Tag::DateTimeOriginal, In::PRIMARY)?.value else {
        return None;
    };
    let taken = exif::DateTime::from_ascii(lines.first()?).ok()?;
    if !(1..=12).contains(&taken.month) || !(1..=31).contains(&taken.day) {
        return None;
    }
    let month = month_start(i64::from(taken.year) * 12 + i64::from(taken.month) - 1);
    let hours = (i64::from(taken.day) - 1) * 24 + i64::from(taken.hour);
    Some(month + hours * 3600 + i64::from(taken.minute) * 60 + i64::from(taken.second))
}

/// The first second of a month counted since year zero, in seconds since 1970.
pub fn month_start(month: i64) -> i64 {
    // Years start in March here, so the leap day comes last.
    let (year, month) = ((month - 2).div_euclid(12), (month - 2).rem_euclid(12));
    let days = 365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + (153 * month + 2) / 5;
    (days - 719_468) * 86_400
}

/// Reads an angle of up to degrees, minutes and seconds, negated when its reference is `negative`.
fn degrees(exif: &Exif, angle: Tag, reference: Tag, negative: &[u8]) -> Option<f64> {
    let Value::Rational(parts) = &exif.get_field(angle, In::PRIMARY)?.value else {
        return None;
    };
    let degrees: f64 = parts
        .iter()
        .zip([1.0, 60.0, 3600.0])
        .map(|(part, unit)| part.to_f64() / unit)
        .sum();
    let is_negative = exif
        .get_field(reference, In::PRIMARY)
        .is_some_and(|field| match &field.value {
            Value::Ascii(lines) => lines.first().is_some_and(|line| line == negative),
            _ => false,
        });
    degrees
        .is_finite()
        .then_some(if is_negative { -degrees } else { degrees })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{Limits, parse_embedding};
    use crate::testing::{Scratch, write_photo};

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
            assert_eq!(key, digest[..key.len()], "{}", path.display());
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    fn open(scratch: &Scratch) -> Home {
        let library = Library::open(&scratch.join("store")).unwrap();
        let search = Search::open(
            &scratch.join("model.safetensors"),
            &scratch.join("indexes"),
            &library.database,
        )
        .unwrap();
        let folders = vec![scratch.join("photos")];
        Home {
            folders,
            library,
            search,
            reader: None,
            catalog: Catalog::default(),
            stopping: AtomicBool::new(false),
        }
    }

    fn timeline(home: &Home, before: Option<(i64, Key)>) -> Vec<(Key, i64)> {
        let mut page = Vec::new();
        home.library
            .read_timeline(&home.catalog, before, &mut page, &mut Arena::new().unwrap())
            .unwrap();
        page
    }

    fn board(home: &Home) -> Vec<Key> {
        let mut page = Vec::new();
        home.library
            .read_board(&home.catalog, &mut page, &mut Arena::new().unwrap())
            .unwrap();
        page.into_iter().map(|(key, _)| key).collect()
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
        let home = open(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&home, &executor).unwrap();
        indexer.scan().unwrap();

        let [(key, captured)] = timeline(&home, None)[..] else {
            panic!("one photo was written")
        };
        assert_eq!(captured, 1_709_211_605);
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
        let home = open(&scratch);
        let executor = uform::Executor::default();
        let mut indexer = Indexer::new(&home, &executor).unwrap();
        indexer.scan().unwrap();
        assert_eq!(timeline(&home, None).len(), 20);
        assert_eq!(
            home.catalog.progress.lock().unwrap().damaged[0].path,
            photo("damaged.jpg").to_str().unwrap()
        );
        assert!(!indexer.scan().unwrap(), "nothing changed");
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
            assert!(home.library.pin(&home.catalog, pinned, &mut arena).unwrap());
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
        assert!(!home.library.pin(&home.catalog, key, &mut arena).unwrap());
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
        let home = open(&scratch);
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
            let home = open(&scratch);
            Indexer::new(&home, &uform::Executor::default())
                .unwrap()
                .scan()
                .unwrap();
            assert_eq!(closest(&home, key)[0], key);
            assert_eq!(closest(&home, key).len(), 2);
        }
    }

    #[test]
    fn photos_pinned_at_once_get_positions_of_their_own() {
        let scratch = Scratch::new();
        scratch.write_model();
        let home = open(&scratch);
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
                        assert!(home.library.pin(&home.catalog, photo(number), &mut arena).unwrap());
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

    #[test]
    fn searches_fill_a_whole_page() {
        let scratch = Scratch::new();
        scratch.write_model();
        let home = open(&scratch);
        let photos = (0..300_u128).map(u128::to_be_bytes);
        let embeddings: Vec<f32> = (0..300 * home.search.dimensions).map(|at| (at as f32).sin()).collect();
        home.search.insert(photos.clone(), &embeddings).unwrap();
        photos.for_each(|key| {
            home.catalog.show(
                key,
                Shown {
                    captured: 0,
                    file: key,
                    scan: 0,
                },
            )
        });

        let mut page = Vec::new();
        let mut arena = usearch::Arena::new().unwrap();
        let query = &embeddings[..home.search.dimensions];
        home.search
            .find(query, &Limits::default(), &home.catalog, &mut page, &mut arena)
            .unwrap();
        assert_eq!(page.len(), 100);
    }
}
