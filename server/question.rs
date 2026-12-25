//! Looks up what a language model understood of a question.
//!
//! The model answers with [`Said`]: what the photo looks like, the name of a place, and partial
//! dates like "2024-07". This turns them into a [`Reading`] to search with:
//!
//! - The place becomes the full name that photos carry, preferring the one where most of them were
//!   taken.
//! - A place that isn't in the table, like a lake, is matched by looks instead.
//! - Dates become seconds since 1970, from the start of the first one to the end of the last.
//! - Impossible dates are dropped, so a mistake of the model never hides all photos.
//!
//! File: server/question.rs
//! Author: Ash Vardanian
//! Date: December 25, 2026

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ops::Range;

use jiff::ToSpan;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::photo::seconds_of;
use crate::places::PLACES;

/// How many places a question offers to choose from.
const PLACES_OFFERED: usize = 5;

/// How many photos were taken at a place, ever and within the dates of a question.
#[derive(Clone, Copy, Default)]
pub struct Taken {
    pub ever: usize,
    pub within: usize,
}

/// The parts of a question, as a model splits it.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Said {
    pub looks: String,
    pub place: Option<String>,
    pub within_km: Option<f64>,
    pub dates: Option<Dates>,
}

/// When photos were taken, in years, months or days spelled like "2024", "2024-07" or "2024-07-31".
///
/// All of them count the named dates in, besides `After` and `Before`.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Dates {
    In(String),
    Between(String, String),
    Since(String),
    After(String),
    Until(String),
    Before(String),
}

/// What a question asks for.
#[derive(Serialize)]
pub struct Reading {
    /// What to match by looks.
    text: String,
    /// The full name of a place, as photos carry it.
    place: Option<String>,
    said_place: Option<String>,
    /// The places it could mean instead, itself first.
    places: Vec<PlaceOffered>,
    /// How far around the place to search, in kilometers.
    within: Option<f64>,
    from: Option<i64>,
    to: Option<i64>,
}

#[derive(Serialize)]
struct PlaceOffered {
    name: String,
    /// How many photos carry its name, unknown for those only near it.
    count: Option<usize>,
}

impl Said {
    /// The seconds since 1970 to search within, all of them unless the dates make sense.
    pub fn seconds(&self) -> Range<i64> {
        let covered = self.dates.as_ref().and_then(Dates::seconds);
        covered
            .filter(|seconds| !seconds.is_empty())
            .unwrap_or(i64::MIN..i64::MAX)
    }

    /// Looks up the place, preferring the one of its name where most photos were `taken`.
    pub fn read(self, taken: &HashMap<String, Taken>) -> Reading {
        let seconds = self.seconds();
        let mut text = self.looks;
        let mut names = self.place.as_deref().map(find_names).unwrap_or_default();
        names.sort_by_key(|name| Reverse(taken.get(name).copied().unwrap_or_default().ever));
        let place = names.first().cloned();
        let has_position = |place: &String| PLACES.position(place).is_some();
        let within = self.within_km.filter(|distance| *distance > 0.0);
        let within = within.filter(|_| place.as_ref().is_some_and(has_position));
        if let Some(place) = &place {
            names.retain(|name| name == place || taken.contains_key(name));
            names.truncate(PLACES_OFFERED);
            let inside = format!(", {place}");
            let mut cities: Vec<_> = taken
                .iter()
                .filter(|(name, _)| name.ends_with(&inside) && !names.contains(name))
                .collect();
            cities.sort_unstable_by(|left, right| right.1.ever.cmp(&left.1.ever).then(left.0.cmp(right.0)));
            names.extend(cities.into_iter().map(|(name, _)| name.clone()));
            names.truncate(PLACES_OFFERED);
        } else if let Some(unknown) = &self.place {
            // Mountains and lakes aren't in the table, but photos can look like them.
            text = format!("{text} {unknown}").trim_start().to_string();
        }
        Reading {
            text,
            said_place: self.place.filter(|_| place.is_some()),
            place,
            places: names
                .into_iter()
                .map(|name| PlaceOffered {
                    count: within
                        .is_none()
                        .then(|| taken.get(&name).copied().unwrap_or_default().within),
                    name,
                })
                .collect(),
            within,
            from: Some(seconds.start).filter(|from| *from != i64::MIN),
            to: Some(seconds.end).filter(|to| *to != i64::MAX),
        }
    }
}

impl Dates {
    fn seconds(&self) -> Option<Range<i64>> {
        Some(match self {
            Dates::In(date) => parse_date(date)?,
            Dates::Between(first, last) => parse_date(first)?.start..parse_date(last)?.end,
            Dates::Since(date) => parse_date(date)?.start..i64::MAX,
            Dates::After(date) => parse_date(date)?.end..i64::MAX,
            Dates::Until(date) => i64::MIN..parse_date(date)?.end,
            Dates::Before(date) => i64::MIN..parse_date(date)?.start,
        })
    }
}

/// Lists the full names a place could mean, narrowed by the region or country after a comma.
fn find_names(place: &str) -> Vec<String> {
    let mut parts = place.split(',').map(str::trim);
    let mut names = parts.next().map(|name| PLACES.named(name)).unwrap_or_default();
    for part in parts {
        let wider = PLACES.named(part);
        names.retain(|name| wider.iter().any(|wider| name.ends_with(&format!(", {wider}"))));
    }
    names
}

/// The seconds of a whole year, month or day.
fn parse_date(text: &str) -> Option<Range<i64>> {
    let mut parts = text.splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let (month, day) = (parts.next(), parts.next());
    let length = match (month, day) {
        (None, _) => 1.year(),
        (_, None) => 1.month(),
        _ => 1.day(),
    };
    let start = Date::new(
        year,
        month.unwrap_or("1").parse().ok()?,
        day.unwrap_or("1").parse().ok()?,
    )
    .ok()?;
    Some(seconds_of(start)..seconds_of(start.checked_add(length).ok()?))
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn read(said: &str) -> Reading {
        let taken = [
            ("Vermont, United States", 10),
            ("Burlington, Vermont, United States", 4),
            ("United States", 12),
        ];
        let taken = taken.map(|(name, ever)| (name.to_string(), Taken { ever, within: ever }));
        serde_json::from_str::<Said>(said).unwrap().read(&taken.into())
    }

    #[test]
    fn places_are_looked_up() {
        let vermont = read(r#"{"looks":"dogs","place":"Vermont"}"#);
        assert_eq!((vermont.text.as_str(), vermont.from), ("dogs", None));
        assert_eq!(vermont.places[1].name, "Burlington, Vermont, United States");
        for (named, full) in [
            ("Burlington", "Burlington, Vermont, United States"),
            ("Burlington, Iowa", "Burlington, Iowa, United States"),
            ("Burlington, Vermont, USA", "Burlington, Vermont, United States"),
            ("the UK", "United Kingdom"),
            ("Netherlands", "The Netherlands"),
        ] {
            let reading = read(&format!(r#"{{"looks":"","place":"{named}"}}"#));
            assert_eq!(reading.place.as_deref(), Some(full));
        }
        let near = read(r#"{"looks":"snow","place":"Burlington","within_km":30}"#);
        assert_eq!((near.within, near.places[0].count), (Some(30.0), None));
        let near = read(r#"{"looks":"snow","place":"Vermont","within_km":30}"#);
        assert_eq!(near.within, None, "a region has no single position");
        let alps = read(r#"{"looks":"skiing","place":"the Alps"}"#);
        assert_eq!((alps.text.as_str(), alps.place), ("skiing the Alps", None));
    }

    #[test]
    fn dates_cover_whole_years_months_and_days() {
        let start = |year, month, day| seconds_of(date(year, month, day));
        let ever = i64::MIN..i64::MAX;
        for (dates, seconds) in [
            (r#"{"in":"2024"}"#, start(2024, 1, 1)..start(2025, 1, 1)),
            (r#"{"in":"2024-02-29"}"#, start(2024, 2, 29)..start(2024, 3, 1)),
            (
                r#"{"between":["2025-12","2026-02"]}"#,
                start(2025, 12, 1)..start(2026, 3, 1),
            ),
            (r#"{"since":"2020"}"#, start(2020, 1, 1)..i64::MAX),
            (r#"{"after":"2020"}"#, start(2021, 1, 1)..i64::MAX),
            (r#"{"until":"2019-03"}"#, i64::MIN..start(2019, 4, 1)),
            (r#"{"before":"2019-03"}"#, i64::MIN..start(2019, 3, 1)),
            (r#"{"in":"2023-02-29"}"#, ever.clone()),
            (r#"{"between":["2024","2020"]}"#, ever),
        ] {
            let said = format!(r#"{{"dates":{dates}}}"#);
            assert_eq!(
                serde_json::from_str::<Said>(&said).unwrap().seconds(),
                seconds,
                "{dates}"
            );
        }
    }
}
