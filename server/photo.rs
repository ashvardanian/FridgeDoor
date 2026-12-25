//! Decodes photos, with their previews and what their cameras wrote about them.
//!
//! Every photo is turned upright and shrunk to fit a screen before anything else, and both previews
//! are JPEG files that keep its color profile. Cameras write the time on their own clock without a
//! time zone, so [`seconds_of`] counts it as if it was UTC, and the pages spell it the same way
//! back.
//!
//! File: server/photo.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::time::Duration;

use exif::{Exif, In, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageError, ImageReader};
use jiff::civil::{Date, DateTime, Time, date};
use serde::Serialize;

use crate::files::Changed;
use crate::places::{PLACES, Place};

/// The longest sides of the two previews, in pixels.
const GRID_SIDE: u32 = 320;
const SCREEN_SIDE: u32 = 1600;

/// Where the times of photos count from.
pub const EPOCH: DateTime = date(1970, 1, 1).at(0, 0, 0, 0);

#[derive(Default, Serialize)]
pub struct Details {
    pub captured: i64,
    width: u32,
    height: u32,
    latitude: Option<f64>,
    longitude: Option<f64>,
    /// Where the camera pointed, in degrees clockwise from north.
    heading: Option<f64>,
    #[serde(flatten)]
    place: Place,
}

pub struct Photo {
    pub details: Details,
    pub pixels: DynamicImage,
    pub grid: Vec<u8>,
    pub screen: Vec<u8>,
}

/// Reads one photo upright, with its previews.
pub fn decode(file: &Changed<'_>) -> Result<Photo, ImageError> {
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
            .unwrap_or(Duration::from_nanos(file.modified).as_secs() as i64),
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
    let date = Date::new(
        taken.year.try_into().ok()?,
        taken.month.try_into().ok()?,
        taken.day.try_into().ok()?,
    );
    let time = Time::new(
        taken.hour.try_into().ok()?,
        taken.minute.try_into().ok()?,
        taken.second.try_into().ok()?,
        0,
    );
    Some(seconds_of(date.ok()?.to_datetime(time.ok()?)))
}

/// Counts seconds since 1970 on a clock without a time zone, which is all that cameras write down.
pub fn seconds_of(time: impl Into<DateTime>) -> i64 {
    time.into().duration_since(EPOCH).as_secs()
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
