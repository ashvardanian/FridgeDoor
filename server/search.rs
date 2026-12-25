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
use std::path::{Path, PathBuf};
use std::slice::ChunksExact;

use image::DynamicImage;
use uform::{EncodeVerbs, Executor, Model, ModelVerbs, Outputs};
use usearch::{
    DenseIndex, DenseMetric, DenseOptions, DenseSearchConfig, DenseVerbs, Predicate, Scalar, Traversal, rows,
};

use crate::Failure;
use crate::files::Key;
use crate::library::{History, Library, Limits, PHOTOS_PER_SEARCH, Photo};

/// What turns photos and phrases into comparable embeddings.
pub struct Encoder {
    /// Names the model by the hash of its file.
    pub key: Key,
    model: Model,
}

impl Encoder {
    pub fn load(path: &Path) -> Result<Self, Failure> {
        let weights = fs::read(path).map_err(|error| format!("can't read the model {}: {error}", path.display()))?;
        Ok(Encoder {
            key: Key::of(&weights),
            model: Model::load_ram_buffer(&weights)?,
        })
    }

    /// Embeds photos together, in their order.
    pub fn embed_photos(
        &self,
        photos: &[&DynamicImage],
        executor: &Executor,
        arena: &mut uform::Arena<'_>,
    ) -> Result<Vec<Vec<f32>>, Failure> {
        let pixels: Vec<_> = photos.iter().map(|photo| photo.as_bytes()).collect();
        let heights: Vec<_> = photos.iter().map(|photo| photo.height()).collect();
        let widths: Vec<_> = photos.iter().map(|photo| photo.width()).collect();
        let (model, scalar) = (self.model.on(executor), uform::Scalar::F32);
        let encoded = model.image_encode_pixels(&pixels, &heights, &widths, Outputs::EMBEDDINGS, scalar, arena)?;
        let embeddings = encoded.embeddings.ok_or("the model answered no embeddings")?.values()?;
        let embeddings = embeddings.chunks_exact(embeddings.len() / photos.len());
        Ok(embeddings.map(<[f32]>::to_vec).collect())
    }

    /// Embeds at least one phrase, in their order.
    pub fn embed_phrases<'phrase, 'arena>(
        &self,
        phrases: impl Iterator<Item = &'phrase str>,
        arena: &'arena mut uform::Arena<'_>,
    ) -> Result<ChunksExact<'arena, f32>, Failure> {
        let mut tape = String::new();
        let mut offsets = vec![0];
        for phrase in phrases {
            tape.push_str(phrase);
            offsets.push(tape.len());
        }
        let tape = (tape.as_bytes(), offsets.as_slice());
        let encoded = self
            .model
            .text_encode(tape, Outputs::EMBEDDINGS, uform::Scalar::F32, arena)?;
        let embeddings = encoded.embeddings.ok_or("the model answered no embeddings")?.values()?;
        Ok(embeddings.chunks_exact(embeddings.len() / (offsets.len() - 1)))
    }
}

/// The index over the embeddings of the library.
pub struct Search {
    pub encoder: Encoder,
    index: DenseIndex,
    folder: PathBuf,
}

impl Search {
    /// Brings the index in a folder up to the newest commit of the library, which holds the encoder's embeddings.
    pub fn open(encoder: Encoder, indexes: &Path, library: &Library) -> Result<Self, Failure> {
        let folder = indexes.join(encoder.key.to_string());
        fs::create_dir_all(&folder)?;
        let saved = saved_indexes(&folder)?.max();
        let caught_up = saved
            .map(|(commit, path)| catch_up(&path, commit, library))
            .transpose()?;
        if let Some(index) = caught_up.flatten() {
            return Ok(Search { encoder, index, folder });
        }
        let index = empty_index(encoder.model.describe()?.dimensions)?;
        library
            .view()?
            .embeddings(|photos| insert(&index, photos.into_iter()))?;
        let search = Search { encoder, index, folder };
        search.save(library)?;
        Ok(search)
    }

    /// Makes photos searchable, passing over those that already are.
    pub fn insert(&self, photos: impl Iterator<Item = (Key, impl AsRef<[f32]>)>) -> Result<(), Failure> {
        insert(&self.index, photos)
    }

    /// Saves the index under the newest commit it holds, for the next start to load.
    pub fn save(&self, library: &Library) -> Result<(), Failure> {
        // An index ahead of the store would name photos that a power cut took back.
        let commit = library.flush()?;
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

    /// Lists the shown photos closest to an embedding, among those within `limits`.
    pub fn closest(
        &self,
        embedding: &[f32],
        limits: &Limits,
        library: &Library,
        arena: &mut usearch::Arena<'_>,
    ) -> usearch::Result<Vec<Photo>> {
        let catalog = library.catalog();
        let admits = |key: usearch::Key| catalog.find(Key(key.0)).is_some_and(|photo| limits.admit(photo));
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
        let matches = self.index.search(&rows(embedding, embedding.len())?, config, arena)?;
        let closest = matches.query(0)?.keys.iter();
        Ok(closest.filter_map(|key| catalog.find(Key(key.0))).collect())
    }
}

/// Loads a saved index and adds the embeddings committed since, or nothing when it has to be built again.
fn catch_up(path: &Path, commit: u64, library: &Library) -> Result<Option<DenseIndex>, Failure> {
    let index = match DenseIndex::load_ram(path) {
        Ok(index) => index,
        Err(error) => {
            eprintln!("Rebuilding the index, as {} can't be loaded: {error}", path.display());
            return Ok(None);
        }
    };
    let history = library
        .view()?
        .embeddings_since(commit, |photos| insert(&index, photos.into_iter()))?;
    Ok(match history {
        History::Kept => Some(index),
        History::Forgotten => None,
    })
}

fn insert(index: &DenseIndex, photos: impl Iterator<Item = (Key, impl AsRef<[f32]>)>) -> Result<(), Failure> {
    let mut keys = Vec::new();
    let mut embeddings = Vec::new();
    for (key, embedding) in photos {
        let key = usearch::Key(key.0);
        if !index.contains(key)? {
            keys.push(key);
            embeddings.extend_from_slice(embedding.as_ref());
        }
    }
    if !keys.is_empty() {
        index.insert(&keys, &rows(&embeddings, embeddings.len() / keys.len())?)?;
    }
    Ok(())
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
    use crate::testing::{Scratch, open_home, show};

    #[test]
    fn searches_fill_a_whole_page() {
        let scratch = Scratch::new();
        scratch.write_model();
        let (library, search) = open_home(&scratch);
        let dimensions = search.encoder.model.describe().unwrap().dimensions;
        let photos = (0..300_u128).map(|number| {
            let start = number as usize * dimensions;
            let embedding: Vec<_> = (start..start + dimensions).map(|at| (at as f32).sin()).collect();
            (Key(number.to_be_bytes()), embedding)
        });
        search.insert(photos.clone()).unwrap();
        photos.clone().for_each(|(key, _)| show(&library, key));

        let mut arena = usearch::Arena::new().unwrap();
        let (_, embedding) = photos.clone().next().unwrap();
        let closest = search
            .closest(&embedding, &Limits::default(), &library, &mut arena)
            .unwrap();
        assert_eq!(closest.len(), 100);
    }
}
