//! Splits a question into what a photo looks like, where it was taken and when.

use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::library::month_start;
use crate::places::PLACES;

const DAY: i64 = 86_400;

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Words that ask for photos without describing them.
const ASKING: [&str; 17] = [
    "a", "all", "find", "from", "image", "images", "me", "my", "of", "our", "photo", "photos", "picture", "pictures",
    "show", "taken", "the",
];

/// How far around a town "near" reaches, in kilometers.
const NEAR: f64 = 30.0;

/// The most words that name dates, as in "between may 5 2023 and june 6 2024".
const WORDS_PER_DATES: usize = 8;

/// The most words in the name of a place.
const WORDS_PER_NAME: usize = 5;

/// How many places a question offers to choose from.
const PLACES_OFFERED: usize = 5;

/// How many photos were taken at a place, ever and within the dates of a question.
#[derive(Clone, Copy, Default)]
pub struct Taken {
    pub ever: usize,
    pub within: usize,
}

/// The parts of a question in its own words, as a model splits it.
#[derive(Deserialize)]
pub struct Said {
    looks: String,
    place: Option<String>,
    within_km: Option<f64>,
    when: Option<String>,
}

/// A question with its dates understood, and its place not yet.
pub struct Question<'text> {
    /// Its words in order, emptied as they are understood.
    words: Vec<&'text str>,
    /// The place a model named, empty when it found none, or nothing to look for one in the words.
    place: Option<&'text str>,
    within: Option<f64>,
    said_dates: Option<String>,
    pub dates: Option<Range<i64>>,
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
    said_dates: Option<String>,
}

#[derive(Serialize)]
struct PlaceOffered {
    name: String,
    /// How many photos carry its name, unknown for those only near it.
    count: Option<usize>,
}

impl<'text> Question<'text> {
    /// Understands the dates in `text`, given the time by the asker's clock in seconds since 1970.
    pub fn new(text: &'text str, now: i64) -> Self {
        let mut words = split_words(text);
        let (mut said_dates, mut dates) = (None, None);
        if let Some((understood, said, found)) = find_dates(&words, now) {
            said_dates = Some(words[said].join(" "));
            dates = Some(found);
            words[understood].fill("");
        }
        Question {
            words,
            place: None,
            within: None,
            said_dates,
            dates,
        }
    }

    /// Understands the dates in what a model `said` of `text`, leaving those it can't to be matched by looks.
    pub fn split(said: &'text Said, text: &str, now: i64) -> Self {
        let mut words = split_words(&said.looks);
        let when = said.when.as_deref().unwrap_or_default();
        // A month on its own is a date only after a preposition, which the model leaves out.
        let mut spelled = vec!["in"];
        spelled.extend(split_words(when));
        let dates = find_dates(&spelled, now).map(|(_, _, dates)| dates);
        if dates.is_none() && !said.looks.contains(when) {
            words.push(when);
        }
        // Models tend to leave out a distance that isn't a number.
        let is_near = split_words(text).iter().any(|word| is_near(word));
        let within = said.within_km.filter(|distance| *distance > 0.0);
        Question {
            words,
            place: Some(said.place.as_deref().unwrap_or_default()),
            within: within.or(is_near.then_some(NEAR)),
            said_dates: dates.is_some().then(|| when.to_string()),
            dates,
        }
    }

    /// Understands the place, preferring the one of its name where most photos were `taken`.
    pub fn read(mut self, taken: &HashMap<String, Taken>) -> Reading {
        let mut names = Vec::new();
        let mut said_place = None;
        if let Some(named) = self.place {
            let spelled = split_words(named);
            match find_name(&spelled, 0, taken).filter(|(end, _)| *end == spelled.len()) {
                Some((_, found)) => {
                    said_place = Some(named.to_string());
                    names = found;
                }
                // Mountains and lakes aren't in the table, but photos can look like them.
                None => self.words.push(named),
            }
        } else if let Some((said, found)) = self.find_place(taken) {
            self.within = is_near(self.words[said.start]).then_some(NEAR);
            said_place = Some(self.words[said.clone()].join(" "));
            self.words[said].fill("");
            names = found;
        }
        let place = names.first().cloned();
        let has_position = |place: &String| PLACES.position(place).is_some();
        let within = self.within.filter(|_| place.as_ref().is_some_and(has_position));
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
        }
        let left = self.words.iter().filter(|word| !word.is_empty());
        let left = left.skip_while(|word| ASKING.contains(&word.to_lowercase().as_str()));
        Reading {
            text: left.copied().collect::<Vec<_>>().join(" "),
            place,
            said_place,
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
            from: self
                .dates
                .as_ref()
                .map(|dates| dates.start)
                .filter(|from| *from != i64::MIN),
            to: self.dates.map(|dates| dates.end).filter(|to| *to != i64::MAX),
            said_dates: self.said_dates,
        }
    }

    /// Finds the words naming a place, and the full names they could mean, the likeliest first.
    fn find_place(&self, taken: &HashMap<String, Taken>) -> Option<(Range<usize>, Vec<String>)> {
        let words = &self.words;
        let is = |at: usize, known: &[&str]| {
            words
                .get(at)
                .is_some_and(|word| known.contains(&word.to_lowercase().as_str()))
        };
        for preposition in (0..words.len()).filter(|at| is(*at, &["in", "from", "at", "near", "around"])) {
            let start = preposition + 1 + usize::from(is(preposition + 1, &["the"]));
            if let Some((end, names)) = find_name(words, start, taken) {
                return Some((preposition..end, names));
            }
        }
        // Without a preposition, only a question of nothing else than a place names one.
        let left = words.iter().position(|word| !word.is_empty())?;
        let last = words.iter().rposition(|word| !word.is_empty())?;
        let (end, names) = find_name(words, left, taken)?;
        (end == last + 1 && taken.contains_key(&names[0])).then_some((left..end, names))
    }
}

fn is_near(word: &str) -> bool {
    ["near", "around"].iter().any(|near| word.eq_ignore_ascii_case(near))
}

fn split_words(text: &str) -> Vec<&str> {
    text.trim_end_matches(['.', '?', '!', ' '])
        .split_whitespace()
        .map(|word| word.trim_matches([',', ';', ':', '?', '!', '"', '“', '”', '(', ')']))
        .collect()
}

/// Reads the longest name starting at a word, narrowed by the region or country that may follow.
fn find_name(words: &[&str], start: usize, taken: &HashMap<String, Taken>) -> Option<(usize, Vec<String>)> {
    let ends = |start: usize| (start + 1..=words.len().min(start + WORDS_PER_NAME)).rev();
    let is_capitalized = words.get(start)?.starts_with(char::is_uppercase);
    let (mut end, mut names) = ends(start).find_map(|end| {
        let mut names = PLACES.named(&words[start..end].join(" "));
        // Towns are called Sunset and Home too, so those need a capital or photos.
        names.retain(|name| is_capitalized || taken.contains_key(name) || name.matches(", ").count() < 2);
        (!names.is_empty()).then_some((end, names))
    })?;
    while let Some(narrowed) = ends(end).find_map(|further| {
        let wider = PLACES.named(&words[end..further].join(" "));
        let is_inside = |name: &&String| wider.iter().any(|wider| name.ends_with(&format!(", {wider}")));
        let inside: Vec<_> = names.iter().filter(is_inside).cloned().collect();
        (!inside.is_empty()).then_some((further, inside))
    }) {
        (end, names) = narrowed;
    }
    names.sort_by_key(|name| std::cmp::Reverse(taken.get(name).copied().unwrap_or_default().ever));
    Some((end, names))
}

/// Finds the first words naming dates: all those understood, those without a preposition, and the dates.
fn find_dates(words: &[&str], now: i64) -> Option<(Range<usize>, Range<usize>, Range<i64>)> {
    let lowercase: Vec<_> = words.iter().map(|word| word.to_lowercase()).collect();
    let lowercase: Vec<_> = lowercase.iter().map(String::as_str).collect();
    let runs = (0..words.len()).flat_map(|start| {
        let longest = words.len().min(start + WORDS_PER_DATES);
        (start + 1..=longest).rev().map(move |end| start..end)
    });
    runs.into_iter().find_map(|run| {
        let before = run.start.checked_sub(1).map(|before| lowercase[before]);
        let is_after_preposition = matches!(before, Some("in" | "from" | "on" | "during" | "of"));
        let said = &lowercase[run.clone()];
        let dates = parse_span(said, now).or_else(|| parse_dates(said, is_after_preposition, now))?;
        Some((run.start - usize::from(is_after_preposition)..run.end, run, dates))
    })
}

/// Reads dates with an open end, or between two others.
fn parse_span(words: &[&str], now: i64) -> Option<Range<i64>> {
    let parse = |words: &[&str]| parse_dates(words, true, now);
    match *words {
        ["since", ref from @ ..] => Some(parse(from)?.start..i64::MAX),
        ["after", ref from @ ..] => Some(parse(from)?.end..i64::MAX),
        ["before", ref to @ ..] => Some(i64::MIN..parse(to)?.start),
        ["until" | "till", ref to @ ..] => Some(i64::MIN..parse(to)?.end),
        ["between" | "from", ref rest @ ..] | ref rest => {
            let middle = rest
                .iter()
                .position(|word| matches!(*word, "and" | "to" | "until" | "till"))?;
            let (from, to) = (&rest[..middle], &rest[middle + 1..]);
            let last = parse(to)?;
            // "May to August 2023" names the year once.
            let with_year = to.last().and_then(|year| parse(&[from, &[*year]].concat()));
            let mut start = with_year.or_else(|| parse(from))?.start;
            if start > last.start {
                let month = month_of(start);
                start -= month_start(month) - month_start(month - 12);
            }
            (start < last.end).then_some(start..last.end)
        }
    }
}

fn parse_dates(words: &[&str], is_after_preposition: bool, now: i64) -> Option<Range<i64>> {
    let today = now.div_euclid(DAY);
    let days = |start: i64, count: i64| Some(start * DAY..(start + count) * DAY);
    // The first day of 1970 was a Thursday.
    let monday = today - (today + 3).rem_euclid(7);
    let this_month = month_of(now);
    let months = |start: i64, count: i64| Some(month_start(start)..month_start(start + count));
    let this_year = this_month - this_month.rem_euclid(12);
    if let Some(day) = parse_day(words, now) {
        return days(day, 1);
    }
    match *words {
        ["today"] => days(today, 1),
        ["yesterday"] => days(today - 1, 1),
        ["day", "before", "yesterday"] => days(today - 2, 1),
        ["last" | "past", count, unit] => {
            let length = match unit.trim_end_matches('s') {
                "day" => 1,
                "week" => 7,
                "month" => 30,
                "year" => 365,
                _ => return None,
            };
            let length = length * parse_count(count)?;
            days(today + 1 - length, length)
        }
        [count, unit, "ago"] => {
            let count = parse_count(count)?;
            match unit.trim_end_matches('s') {
                "day" => days(today - count, 1),
                "week" => days(monday - 7 * count, 7),
                "month" => months(this_month - count, 1),
                "year" => months(this_year - 12 * count, 12),
                _ => None,
            }
        }
        ["this", "weekend"] => days(monday + 5, 2),
        ["last", "weekend"] => days(monday - 2, 2),
        ["this", "week"] => days(monday, 7),
        ["last", "week"] => days(monday - 7, 7),
        ["this", "month"] => months(this_month, 1),
        ["last", "month"] => months(this_month - 1, 1),
        ["this", "year"] => months(this_year, 12),
        ["last", "year"] => months(this_year - 12, 12),
        [which @ ("this" | "last"), name] => {
            let (month, count) = parse_season(name)?;
            // What is still going on isn't the last one yet.
            let latest = if which == "last" {
                this_month - count
            } else {
                this_month
            };
            months(latest - (latest - month).rem_euclid(12), count)
        }
        [name, year] | [name, "of", year] => {
            let (month, count) = parse_season(name)?;
            months(parse_year(year, this_year)? + month, count)
        }
        [name] if is_after_preposition && MONTHS.contains(&name) => {
            let (month, count) = parse_season(name)?;
            months(this_month - (this_month - month).rem_euclid(12), count)
        }
        [year] => months(parse_year(year, this_year)?, 12),
        _ => None,
    }
}

/// Reads one day as those since 1970, as in "24 december", "may 5th 2023" or "2023-05-05".
fn parse_day(words: &[&str], now: i64) -> Option<i64> {
    let this_month = month_of(now);
    let month_named = |name: &str| MONTHS.iter().position(|month| *month == name).map(|month| month as i64);
    let (month, day) = match *words {
        [first, "of", second, ref year @ ..] | [first, second, ref year @ ..] if year.len() < 2 => {
            let (month, day) = match month_named(first) {
                Some(month) => (month, second),
                None => (month_named(second)?, first),
            };
            let day = day.trim_end_matches(char::is_alphabetic).parse().ok();
            let day: i64 = day.filter(|day| (1..=31).contains(day))?;
            match year.first() {
                Some(year) => (parse_year(year, this_month)? + month, day),
                None => {
                    let latest = this_month - (this_month - month).rem_euclid(12);
                    let is_ahead = month_start(latest) + (day - 1) * DAY > now;
                    (latest - if is_ahead { 12 } else { 0 }, day)
                }
            }
        }
        [date] => {
            let mut parts = date.splitn(3, '-');
            let year = parse_year(parts.next()?, this_month)?;
            let month: i64 = parts.next()?.parse().ok()?;
            (
                (1..=12).contains(&month).then_some(year + month - 1)?,
                parts.next()?.parse().ok()?,
            )
        }
        _ => return None,
    };
    let day = Some(day).filter(|day| (1..=31).contains(day))?;
    let time = month_start(month) + (day - 1) * DAY;
    (time < month_start(month + 1)).then_some(time / DAY)
}

fn parse_count(text: &str) -> Option<i64> {
    const COUNTS: [&str; 10] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    match COUNTS.iter().position(|count| *count == text) {
        Some(position) => Some(position as i64 + 1),
        None if matches!(text, "a" | "an") => Some(1),
        None => text.parse().ok().filter(|count| (1..1000).contains(count)),
    }
}

/// Reads a month or a season as the month it starts with, counting from zero, and how many it lasts.
fn parse_season(name: &str) -> Option<(i64, i64)> {
    match name {
        "spring" => Some((2, 3)),
        "summer" => Some((5, 3)),
        "autumn" | "fall" => Some((8, 3)),
        "winter" => Some((11, 3)),
        _ => Some((MONTHS.iter().position(|month| *month == name)? as i64, 1)),
    }
}

/// Reads a year that photos can be from, as the months before it since year zero.
fn parse_year(text: &str, this_year: i64) -> Option<i64> {
    let year: i64 = text.parse().ok()?;
    (text.len() == 4 && year >= 1850 && year * 12 <= this_year).then(|| year * 12)
}

/// The month of a time, counted since year zero.
fn month_of(time: i64) -> i64 {
    const SECONDS_PER_MONTH: i64 = 31_556_952 / 12;
    let guess = 1970 * 12 + time.div_euclid(SECONDS_PER_MONTH);
    (guess - 1..=guess + 1)
        .rev()
        .find(|month| month_start(*month) <= time)
        .unwrap_or(guess)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noon on 24 December 2026.
    const NOW: i64 = 1_798_113_600;

    fn read(text: &str) -> Reading {
        let taken = [
            ("Vermont, United States", 10),
            ("Burlington, Vermont, United States", 4),
            ("United States", 12),
        ];
        let taken = taken.map(|(name, ever)| (name.to_string(), Taken { ever, within: ever }));
        Question::new(text, NOW).read(&taken.into())
    }

    #[test]
    fn questions_split_into_looks_place_and_dates() {
        let reading = read("Show me photos of dogs in Vermont last winter?");
        assert_eq!(reading.text, "dogs");
        assert_eq!(reading.place.as_deref(), Some("Vermont, United States"));
        assert_eq!(reading.said_place.as_deref(), Some("in Vermont"));
        assert_eq!(reading.places[1].name, "Burlington, Vermont, United States");
        assert_eq!((reading.from, reading.to), (Some(1_764_547_200), Some(1_772_323_200)));
        assert_eq!(reading.said_dates.as_deref(), Some("last winter"));

        assert_eq!(
            read("burlington 2025").place.as_deref(),
            Some("Burlington, Vermont, United States")
        );
        assert_eq!(
            read("cake in Burlington, Iowa").place.as_deref(),
            Some("Burlington, Iowa, United States")
        );
        assert_eq!(read("cafés in the UK").place.as_deref(), Some("United Kingdom"));
        assert_eq!(
            read("tulips in the Netherlands").place.as_deref(),
            Some("The Netherlands")
        );
        assert_eq!(read("may 9223372036854775807").from, None);
        let near = read("snow near Burlington, Vermont");
        assert_eq!((near.within, near.places[0].count), (Some(NEAR), None));
        assert_eq!(
            read("snow near Vermont").within,
            None,
            "a region has no single position"
        );
        for looks in [
            "a dog at sunset",
            "children in orange boots",
            "turkey dinner",
            "a march through snow",
        ] {
            let reading = read(looks);
            assert_eq!((reading.place, reading.from), (None, None), "{looks}");
        }
    }

    #[test]
    fn what_a_model_says_is_looked_up() {
        let split = |said: &str| {
            Question::split(&serde_json::from_str(said).unwrap(), "Flowers near Paris", NOW).read(&HashMap::new())
        };
        let reading = split(r#"{"looks":"flowers","place":"Paris","within_km":null,"when":null}"#);
        assert_eq!(reading.within, Some(NEAR));
        let reading = split(r#"{"looks":"pizza","place":"Naples","within_km":50,"when":"February"}"#);
        assert_eq!(reading.place.as_deref(), Some("Naples, Campania, Italy"));
        assert_eq!((reading.text.as_str(), reading.within), ("pizza", Some(50.0)));
        assert_eq!((reading.from, reading.to), (Some(1_769_904_000), Some(1_772_323_200)));
        for (named, full) in [
            ("Burlington, Vermont, USA", "Burlington, Vermont, United States"),
            ("the UK", "United Kingdom"),
        ] {
            let said = format!(r#"{{"looks":"","place":"{named}","within_km":null,"when":null}}"#);
            assert_eq!(split(&said).place.as_deref(), Some(full));
        }
        let reading = split(r#"{"looks":"skiing","place":"the Alps","within_km":null,"when":"last christmas"}"#);
        assert_eq!((reading.place, reading.from), (None, None));
        assert_eq!(reading.text, "skiing last christmas the Alps");
        let reading = split(r#"{"looks":"dinner in Turkey","place":null,"within_km":null,"when":null}"#);
        assert_eq!((reading.text.as_str(), reading.place), ("dinner in Turkey", None));
    }

    #[test]
    fn dates_count_back_from_the_asker() {
        let month = |year: i64, month: i64| month_start(year * 12 + month - 1);
        for (said, dates) in [
            ("this winter", month(2026, 12)..month(2027, 3)),
            ("last summer", month(2026, 6)..month(2026, 9)),
            ("last december", month(2025, 12)..month(2026, 1)),
            ("in may", month(2026, 5)..month(2026, 6)),
            ("summer of 2019", month(2019, 6)..month(2019, 9)),
            ("2024", month(2024, 1)..month(2025, 1)),
            ("two years ago", month(2024, 1)..month(2025, 1)),
            ("since 2022", month(2022, 1)..i64::MAX),
            ("before last winter", i64::MIN..month(2025, 12)),
            ("between May and August 2023", month(2023, 5)..month(2023, 9)),
            ("from November to February", month(2025, 11)..month(2026, 3)),
            ("on May 5th 2023", month(2023, 5) + 4 * DAY..month(2023, 5) + 5 * DAY),
            (
                "on the 5th of May 2023",
                month(2023, 5) + 4 * DAY..month(2023, 5) + 5 * DAY,
            ),
            (
                "the day before yesterday",
                NOW - NOW % DAY - 2 * DAY..NOW - NOW % DAY - DAY,
            ),
            (
                "from December 24 to January 2 2024",
                month(2023, 12) + 23 * DAY..month(2024, 1) + 2 * DAY,
            ),
            ("last 3 days", NOW - NOW % DAY - 2 * DAY..NOW - NOW % DAY + DAY),
            ("last week", NOW - NOW % DAY - 10 * DAY..NOW - NOW % DAY - 3 * DAY),
        ] {
            assert_eq!(Question::new(&format!("dogs {said}"), NOW).dates, Some(dates), "{said}");
        }
    }
}
