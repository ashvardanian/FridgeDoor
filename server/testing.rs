//! A model, photos and folders made up for the tests.
//!
//! The model has random weights in the layout of a UForm checkpoint, so tests need no download. It
//! gives the same embedding to the same photo, and its matches mean nothing else.
//!
//! File: server/testing.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::fmt::Write;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use exif::experimental::Writer;
use exif::{Field, In, Rational, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageEncoder, RgbImage};
use ustore::Arena;

use crate::Home;
use crate::files::Key;
use crate::library::{Catalog, Library};
use crate::search::Search;

/// A folder of its own for one test, removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        static FOLDERS: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "fridgedoor-{}-{}",
            std::process::id(),
            FOLDERS.fetch_add(1, Ordering::Relaxed)
        );
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(folder.join("photos")).unwrap();
        // The scanner spells paths without links, and so must the assertions.
        Scratch(folder.canonicalize().unwrap())
    }

    pub fn join(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }

    /// Writes an untrained model, small enough to run in a test.
    pub fn write_model(&self) -> PathBuf {
        let path = self.join("model.safetensors");
        fs::write(&path, tiny_model()).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Lays out a safetensors checkpoint: its header's length, the header, then every tensor in `BF16`.
fn tiny_model() -> Vec<u8> {
    const HIDDEN: usize = 128;
    const PATCH: usize = 8;
    let tensors = [
        ("embedding", 258, HIDDEN),
        ("blocks.0.qkv", 3 * HIDDEN, HIDDEN),
        ("blocks.0.out", HIDDEN, HIDDEN),
        ("blocks.0.gate_up", 4 * HIDDEN, HIDDEN),
        ("blocks.0.down", HIDDEN, 2 * HIDDEN),
        ("blocks.0.pre_norm", 1, HIDDEN),
        ("blocks.0.post_norm", 1, HIDDEN),
        ("final_norm", 1, HIDDEN),
        ("pool_query", 1, HIDDEN),
        ("head.norm", 1, HIDDEN),
        ("head.fc1", HIDDEN, HIDDEN),
        ("head.fc2", HIDDEN, HIDDEN),
        ("image_projection", HIDDEN, PATCH * PATCH * 4),
    ];

    let mut header = format!(
        "{{\"__metadata__\":{{\"step\":\"0\",\"depth\":\"1\",\"hidden\":\"{HIDDEN}\",\"ffn_expansion\":\"2\",\
         \"head_width\":\"64\",\"rms_epsilon\":\"1e-06\",\"rope_temporal\":\"32\",\"rope_height\":\"16\",\
         \"rope_width\":\"16\",\"rope_base\":\"10000\",\"context\":\"64\",\"image_patch_side\":\"{PATCH}\",\
         \"image_channels\":\"4\",\"image_pixel_mean\":\"0.485,0.456,0.406,0\",\
         \"image_pixel_std\":\"0.229,0.224,0.225,1\",\"video_patch_side\":\"0\",\"video_tube_frames\":\"0\",\
         \"video_frame_stride\":\"0\",\"video_channels\":\"1\",\"video_pixel_mean\":\"0\",\"video_pixel_std\":\"1\",\
         \"audio_chunk_samples\":\"0\",\"audio_sample_rate\":\"0\"}}"
    );
    let mut weights = Vec::new();
    let mut state = 42_u64;
    for (name, rows, columns) in tensors {
        let start = weights.len();
        for _ in 0..rows * columns {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let random = ((state >> 40) as f32 / (1 << 23) as f32 - 1.0) * 0.1;
            let weight = if name.ends_with("norm") { 1.0 } else { random };
            weights.extend_from_slice(&weight.to_le_bytes()[2..]);
        }
        let end = weights.len();
        write!(
            header,
            ",\"model.{name}\":{{\"dtype\":\"BF16\",\"shape\":[{rows},{columns}],\"data_offsets\":[{start},{end}]}}"
        )
        .unwrap();
    }
    header.push('}');
    header.extend(std::iter::repeat_n(
        ' ',
        header.len().next_multiple_of(8) - header.len(),
    ));
    let mut model = (header.len() as u64).to_le_bytes().to_vec();
    model.extend_from_slice(header.as_bytes());
    model.extend_from_slice(&weights);
    model
}

/// Writes a wide JPEG whose colors and stripes follow from `seed`, as a phone held upright would store it.
pub fn write_photo(path: &Path, seed: u32, taken: Option<&str>) {
    // Multiplying by the golden ratio of 32 bits spreads close seeds into distant colors.
    let color = |shift: u32| (seed.wrapping_mul(2_654_435_761) >> shift) as u8;
    let pixels = RgbImage::from_fn(640, 480, |column, row| {
        match (column / (8 + seed % 7 * 8) + row / 60) % 2 {
            0 => [color(0), color(8), color(16)].into(),
            _ => [color(16), color(24), color(4)].into(),
        }
    });
    let mut file = Vec::new();
    let mut encoder = JpegEncoder::new(&mut file);
    if let Some(taken) = taken {
        encoder.set_exif_metadata(write_exif(taken)).unwrap();
    }
    DynamicImage::ImageRgb8(pixels).write_with_encoder(encoder).unwrap();
    fs::write(path, file).unwrap();
}

/// Describes a photo to turn by a quarter, taken in Buenos Aires with the camera facing west.
fn write_exif(taken: &str) -> Vec<u8> {
    let text = |text: &str| Value::Ascii(vec![text.into()]);
    let angle = |parts: &[u32]| Value::Rational(parts.iter().map(|&num| Rational { num, denom: 1 }).collect());
    let fields = [
        (Tag::Orientation, Value::Short(vec![6])),
        (Tag::DateTimeOriginal, text(taken)),
        (Tag::GPSLatitude, angle(&[34, 36])),
        (Tag::GPSLatitudeRef, text("S")),
        (Tag::GPSLongitude, angle(&[58, 24])),
        (Tag::GPSLongitudeRef, text("W")),
        (Tag::GPSImgDirection, angle(&[270])),
        (Tag::GPSImgDirectionRef, text("T")),
    ]
    .map(|(tag, value)| Field {
        tag,
        ifd_num: In::PRIMARY,
        value,
    });
    let mut writer = Writer::new();
    fields.iter().for_each(|field| writer.push_field(field));
    let mut file = Cursor::new(Vec::new());
    writer.write(&mut file, false).unwrap();
    file.into_inner()
}

pub fn open_home(scratch: &Scratch) -> Home {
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

pub fn board(home: &Home) -> Vec<Key> {
    let mut page = Vec::new();
    home.library
        .read_board(&home.catalog, &mut page, &mut Arena::new().unwrap())
        .unwrap();
    page.into_iter().map(|(key, _)| key).collect()
}
