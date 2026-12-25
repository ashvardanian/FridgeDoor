//! Names where photos were taken, by the closest town of GeoNames.
//!
//! The table in `places.tsv` is built into the program, so no position ever leaves the server. It
//! lists every region and the towns of more than 1,000 people. Full names end with the wider ones,
//! as in "Burlington, Vermont, United States", so one name can be checked to be inside another by
//! its end.
//!
//! File: server/places.rs
//! Author: Ash Vardanian
//! Date: December 25, 2026

use std::sync::LazyLock;

use serde::Serialize;

/// How far from the closest town a photo may be and still count as taken there, in degrees of latitude.
const FARTHEST_DEGREES: f32 = 1.0;

/// Short names people use, beside those the table spells out.
const SHORT_NAMES: [(&str, &str); 3] = [
    ("America", "United States"),
    ("UK", "United Kingdom"),
    ("USA", "United States"),
];

pub static PLACES: LazyLock<Places> = LazyLock::new(|| Places::parse(include_str!("places.tsv")));

/// Every region of the world, and its towns from the most populous down.
pub struct Places {
    regions: Vec<Region>,
    towns: Vec<Town>,
}

/// A region with its own towns, or a whole country when its name is empty.
struct Region {
    country: &'static str,
    name: &'static str,
    ascii: &'static str,
}

struct Town {
    region: usize,
    latitude: f32,
    longitude: f32,
    name: &'static str,
    ascii: &'static str,
}

/// Full names, each ending with the wider ones, as in "Burlington, Vermont, United States".
#[derive(Default, Serialize)]
pub struct Place {
    city: Option<String>,
    region: Option<String>,
    country: Option<&'static str>,
}

impl Places {
    /// Reads the regions up to an empty line, then the towns, which name their region by its line.
    fn parse(table: &'static str) -> Self {
        let (regions, towns) = table.split_once("\n\n").expect("an empty line after the regions");
        let region = |line: &'static str| {
            let mut fields = line.split('\t');
            let mut field = || fields.next().unwrap_or_default();
            Region {
                country: field(),
                name: field(),
                ascii: field(),
            }
        };
        let town = |line: &'static str| {
            let mut fields = line.split('\t');
            let mut field = || fields.next().unwrap_or_default();
            Town {
                region: field().parse().expect("the line of a region"),
                latitude: field().parse().expect("a latitude"),
                longitude: field().parse().expect("a longitude"),
                name: field(),
                ascii: field(),
            }
        };
        Places {
            regions: regions.lines().map(region).collect(),
            towns: towns.lines().map(town).collect(),
        }
    }

    /// Names the closest town, unless there is none around or the camera wrote zeros for a position it lacked.
    pub fn around(&self, latitude: f64, longitude: f64) -> Place {
        if (latitude, longitude) == (0.0, 0.0) {
            return Place::default();
        }
        let (latitude, longitude) = (latitude as f32, longitude as f32);
        let narrowing = latitude.to_radians().cos();
        let distance = |town: &Town| {
            let east = (town.longitude - longitude).abs();
            (town.latitude - latitude).hypot(east.min(360.0 - east) * narrowing)
        };
        let closest = self.towns.iter().map(|town| (distance(town), town));
        let closest = closest.min_by(|left, right| left.0.total_cmp(&right.0));
        let Some((_, town)) = closest.filter(|(distance, _)| *distance <= FARTHEST_DEGREES) else {
            return Place::default();
        };
        let region = &self.regions[town.region];
        let city = region.full_name_of(town);
        Place {
            region: Some(region.full_name()).filter(|name| *name != city && name != region.country),
            city: Some(city),
            country: Some(region.country),
        }
    }

    /// Finds the latitude and longitude of a town by its full name.
    pub fn position(&self, full_name: &str) -> Option<(f64, f64)> {
        let is_called = |town: &&Town| {
            full_name.starts_with(town.name) && self.regions[town.region].full_name_of(town) == full_name
        };
        let town = self.towns.iter().find(is_called)?;
        Some((town.latitude.into(), town.longitude.into()))
    }

    /// Lists the full names of the countries, regions and towns called `name`, the widest and most populous first.
    pub fn named(&self, name: &str) -> Vec<String> {
        let name = without_article(name);
        let short = SHORT_NAMES.iter().find(|(short, _)| *short == name);
        let name = short.map_or(name, |(_, name)| name);
        let is_named = |spelled: &str, ascii: &str| {
            [spelled, ascii]
                .iter()
                .any(|own| without_article(own).eq_ignore_ascii_case(name))
        };
        if name.is_empty() {
            return Vec::new();
        }
        let country = self.regions.iter().find(|region| is_named(region.country, ""));
        let regions = self.regions.iter().filter(|region| is_named(region.name, region.ascii));
        let towns = self.towns.iter().filter(|town| is_named(town.name, town.ascii));
        let country = country.map(|region| region.country.to_string());
        let mut names: Vec<_> = country.into_iter().chain(regions.map(Region::full_name)).collect();
        for town in towns {
            let name = self.regions[town.region].full_name_of(town);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}

fn without_article(name: &str) -> &str {
    match name.split_at_checked(4) {
        Some((the, name)) if the.eq_ignore_ascii_case("the ") => name,
        _ => name,
    }
}

/// The distance between two positions along the ground, in kilometers.
pub fn kilometers_between(from: (f64, f64), to: (f64, f64)) -> f64 {
    const EARTH_RADIUS: f64 = 6371.0;
    let half_sine = |degrees: f64| (degrees.to_radians() / 2.0).sin().powi(2);
    let narrowing = from.0.to_radians().cos() * to.0.to_radians().cos();
    let chord = half_sine(to.0 - from.0) + narrowing * half_sine(to.1 - from.1);
    2.0 * EARTH_RADIUS * chord.sqrt().min(1.0).asin()
}

impl Region {
    fn full_name(&self) -> String {
        match self.name {
            "" => self.country.to_string(),
            name => format!("{name}, {}", self.country),
        }
    }

    /// Names a town, or the region itself when both are called the same.
    fn full_name_of(&self, town: &Town) -> String {
        match self.full_name() {
            name if town.name == self.name || town.name == name => name,
            name => format!("{}, {name}", town.name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_are_named_after_the_closest_town() {
        let stowe = PLACES.around(44.47, -72.68);
        assert_eq!(stowe.region.as_deref(), Some("Vermont, United States"));
        assert_eq!(stowe.country, Some("United States"));
        let louvre = PLACES.around(48.861, 2.336);
        assert_eq!(louvre.city.as_deref(), Some("Paris, Île-de-France, France"));
        let yerevan = PLACES.around(40.18, 44.51);
        assert_eq!(
            (yerevan.city.as_deref(), yerevan.region),
            (Some("Yerevan, Armenia"), None)
        );
        assert!(PLACES.around(0.0, 0.0).country.is_none(), "zeros are no position");
        assert!(PLACES.around(30.0, -40.0).country.is_none(), "an ocean has no towns");
        assert_eq!(
            PLACES.around(-16.8, -179.99).country,
            Some("Fiji"),
            "the date line is no border"
        );
    }

    #[test]
    fn towns_are_measured_apart() {
        let position = |name| PLACES.position(name).unwrap();
        let apart = kilometers_between(
            position("Paris, Île-de-France, France"),
            position("London, England, United Kingdom"),
        );
        assert!((340.0..348.0).contains(&apart), "{apart}");
        assert_eq!(PLACES.position("France"), None);
    }

    #[test]
    fn names_are_found_with_and_without_accents() {
        assert_eq!(PLACES.named("georgia")[..2], ["Georgia", "Georgia, United States"]);
        for spelled in ["Montreal", "montréal"] {
            assert_eq!(PLACES.named(spelled)[0], "Montréal, Quebec, Canada");
        }
        assert_eq!(PLACES.named("Paris")[0], "Paris, Île-de-France, France");
        assert_eq!(PLACES.named("USA")[0], "United States");
    }
}
