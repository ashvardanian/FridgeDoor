//! Finds photos by meaning, over an index that the store can always rebuild.
//!
//! UForm turns photos and phrases into comparable embeddings, and USearch finds the closest ones.
//! The embeddings are in the store, under a name made from the hash of the model, so another model
//! starts over without mixing with this one. The index file is named by the commit it holds: a
//! start loads it and adds the newer embeddings, or builds it again when that isn't possible.
//!
//! Without limits the index is walked, which is fast and nearly exact. With limits on dates or
//! places every embedding is compared, as a walk could end before it reaches the few photos that
//! fit.
//!
//! File: server/search.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use stringzilla as sz;
use uform::{EncodeVerbs, Model, ModelVerbs, Outputs};
use usearch::{
    DenseIndex, DenseMetric, DenseOptions, DenseSearchConfig, DenseVerbs, Predicate, Scalar, Traversal, rows,
};
use ustore::{Arena, CollectionID, CommitStamp, Database, KeyRange, Matching, Modality, Status};

use crate::Failure;
use crate::files::{Digits, Key};
use crate::library::{Catalog, Shown, find_or_create};

/// How many photos one search answers with.
const PHOTOS_PER_SEARCH: usize = 100;

/// How many stored embeddings are indexed at once while catching up.
const EMBEDDINGS_AT_ONCE: usize = 1024;

/// When and where the photos to find were taken.
pub struct Limits {
    pub dates: Range<i64>,
    /// The photos of a place in the order of their keys, or nothing for any place.
    pub photos: Option<Vec<ustore::Key>>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            dates: i64::MIN..i64::MAX,
            photos: None,
        }
    }
}

impl Limits {
    fn admit(&self, key: Key, photo: &Shown) -> bool {
        let is_there = |photos: &Vec<_>| photos.binary_search(&key.into()).is_ok();
        self.dates.contains(&photo.captured) && self.photos.as_ref().is_none_or(is_there)
    }

    fn are_set(&self) -> bool {
        self.photos.is_some() || self.dates != (i64::MIN..i64::MAX)
    }
}

/// Whether the store still knows what changed since the index was saved.
enum History {
    Kept,
    Forgotten,
}

/// A model, the embeddings it made of the photos, and the index over them.
pub struct Search {
    pub model: Model,
    pub embeddings: CollectionID,
    pub dimensions: usize,
    index: DenseIndex,
    folder: PathBuf,
}

impl Search {
    /// Loads a model, and brings its index up to the newest commit of the store.
    pub fn open(model: &Path, indexes: &Path, database: &Database) -> Result<Self, Failure> {
        let weights = fs::read(model).map_err(|error| format!("can't read the model {}: {error}", model.display()))?;
        let digest = sz::Sha256::hash(&weights);
        let name = Digits(*digest.first_chunk().expect("a digest is longer than a key")).to_string();
        let model = Model::load_ram_buffer(&weights)?;
        let dimensions = model.describe()?.dimensions;
        let embeddings = find_or_create(database, &format!("embeddings_{name}"), Modality::Blobs)?;
        let folder = indexes.join(name);
        fs::create_dir_all(&folder)?;

        let saved = saved_indexes(&folder)?.max();
        let mut search = Search {
            model,
            embeddings,
            index: empty_index(dimensions)?,
            dimensions,
            folder,
        };
        if let Some((commit, path)) = saved {
            match DenseIndex::load_ram(&path) {
                Ok(index) => {
                    search.index = index;
                    match search.catch_up(database, commit)? {
                        History::Kept => return Ok(search),
                        History::Forgotten => search.index = empty_index(dimensions)?,
                    }
                }
                Err(error) => eprintln!("Rebuilding the index, as {} can't be loaded: {error}", path.display()),
            }
        }
        search.rebuild(database)?;
        search.save(database)?;
        Ok(search)
    }

    /// Indexes the embeddings committed after `saved`, as long as the store remembers which those are.
    fn catch_up(&self, database: &Database, saved: u64) -> Result<History, Failure> {
        let mut arena = Arena::new()?;
        let mut feed = match database.changes_cursor(self.embeddings, CommitStamp(saved)) {
            Err(error) if error.status == Status::WriteConflict => return Ok(History::Forgotten),
            feed => feed?,
        };
        loop {
            let changes = feed.next_pairs(EMBEDDINGS_AT_ONCE, &mut arena)?;
            if changes.is_empty() {
                return Ok(History::Kept);
            }
            self.insert_stored(changes.keys(), |row| changes.value(row))?;
        }
    }

    fn rebuild(&self, database: &Database) -> Result<(), Failure> {
        let mut arena = Arena::new()?;
        let mut cursor = database
            .head()
            .cursor(self.embeddings, KeyRange::default(), Matching::default())?;
        loop {
            let page = cursor.next_pairs(EMBEDDINGS_AT_ONCE, &mut arena)?;
            if page.keys().is_empty() {
                return Ok(());
            }
            self.insert_stored(page.keys(), |row| page.get(row))?;
        }
    }

    fn insert_stored<'page>(
        &self,
        keys: &[ustore::Key],
        value: impl Fn(usize) -> Option<&'page [u8]>,
    ) -> Result<(), Failure> {
        let mut embeddings = Vec::with_capacity(keys.len() * self.dimensions);
        for row in 0..keys.len() {
            embeddings.extend(parse_embedding(value(row).unwrap_or_default()));
        }
        self.insert(keys.iter().map(|key| key.0.0), &embeddings)
    }

    /// Makes photos searchable, passing over those that already are.
    pub fn insert(&self, photos: impl Iterator<Item = Key>, embeddings: &[f32]) -> Result<(), Failure> {
        let mut keys = Vec::new();
        let mut missing = Vec::new();
        for (key, embedding) in photos.zip(embeddings.chunks_exact(self.dimensions)) {
            if !self.index.contains(usearch::Key(key))? {
                keys.push(usearch::Key(key));
                missing.extend_from_slice(embedding);
            }
        }
        if !keys.is_empty() {
            self.index.insert(&keys, &rows(&missing, self.dimensions)?)?;
        }
        Ok(())
    }

    /// Saves the index under the newest commit it holds, for the next start to load.
    pub fn save(&self, database: &Database) -> Result<(), Failure> {
        // An index ahead of the store would name photos that a power cut took back.
        database.flush()?;
        let commit = database.snapshot()?.read_stamp().0;
        let partial = self.folder.join("partial.safegraphs");
        self.index.save(&partial)?;
        fs::rename(&partial, self.folder.join(format!("photos-{commit}.safegraphs")))?;
        for (older, path) in saved_indexes(&self.folder)? {
            if older != commit {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Turns phrases, laid end to end between their offsets, into an embedding each.
    pub fn embed<'arena>(
        &self,
        phrases: &[u8],
        offsets: &[usize],
        arena: &'arena mut uform::Arena<'_>,
    ) -> Result<impl Iterator<Item = &'arena [f32]> + use<'arena>, Failure> {
        let encoded = self
            .model
            .text_encode((phrases, offsets), Outputs::EMBEDDINGS, uform::Scalar::F32, arena)?;
        let embeddings = encoded.embeddings.ok_or("the model answered no embeddings")?;
        Ok(embeddings.values()?.chunks_exact(self.dimensions))
    }

    /// Fills `page` with the photos of the catalog closest to an embedding, among those within `limits`.
    pub fn find(
        &self,
        embedding: &[f32],
        limits: &Limits,
        catalog: &Catalog,
        page: &mut Vec<(Key, i64)>,
        arena: &mut usearch::Arena<'_>,
    ) -> usearch::Result<()> {
        page.clear();
        let shown = catalog.photos.read().unwrap();
        let admits = |key: usearch::Key| shown.get(&key.0).is_some_and(|photo| limits.admit(key.0, photo));
        let config = DenseSearchConfig {
            predicate: Some(Predicate::each(&admits)),
            // By default the walk is narrower than a page and returns only as many matches.
            expansion_factor: 2 * PHOTOS_PER_SEARCH,
            // A walk could end before it reaches the few photos within limits.
            traversal: if limits.are_set() {
                Traversal::Scan
            } else {
                Traversal::Walk
            },
            ..DenseSearchConfig::from(PHOTOS_PER_SEARCH)
        };
        let matches = self.index.search(&rows(embedding, self.dimensions)?, config, arena)?;
        page.extend(matches.query(0)?.keys.iter().map(|key| (key.0, shown[&key.0].captured)));
        Ok(())
    }
}

/// Fills `page` with the newest photos of the catalog within `limits`.
pub fn find_newest(limits: &Limits, catalog: &Catalog, page: &mut Vec<(Key, i64)>) {
    page.clear();
    let shown = catalog.photos.read().unwrap();
    let within = shown.iter().filter(|(key, photo)| limits.admit(**key, photo));
    page.extend(within.map(|(key, photo)| (*key, photo.captured)));
    page.sort_unstable_by_key(|(key, captured)| std::cmp::Reverse((*captured, *key)));
    page.truncate(PHOTOS_PER_SEARCH);
}

/// Reads an embedding the way the store keeps it.
pub fn parse_embedding(stored: &[u8]) -> impl Iterator<Item = f32> {
    stored.as_chunks().0.iter().map(|scalar| f32::from_le_bytes(*scalar))
}

fn empty_index(dimensions: usize) -> usearch::Result<DenseIndex> {
    let options = DenseOptions {
        dimensions,
        metric: DenseMetric::Angular,
        quantization: Scalar::BF16,
        ..DenseOptions::default()
    };
    DenseIndex::init_ram(&options, &[])
}

/// Lists the indexes in a folder, each with the newest commit it holds.
fn saved_indexes(folder: &Path) -> io::Result<impl Iterator<Item = (u64, PathBuf)>> {
    Ok(fs::read_dir(folder)?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let commit = name
            .to_str()?
            .strip_prefix("photos-")?
            .strip_suffix(".safegraphs")?
            .parse()
            .ok()?;
        Some((commit, entry.path()))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, open_home};

    #[test]
    fn searches_fill_a_whole_page() {
        let scratch = Scratch::new();
        scratch.write_model();
        let home = open_home(&scratch);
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
