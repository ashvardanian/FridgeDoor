//! Asks a language model to split questions, over the HTTP interface most model servers share.
//!
//! Nothing but the question and today's date is sent, to an address the owner of the server chose.
//! A schema limits the answer to the fields of [`Said`]. The instructions carry a calendar of the
//! days, months and years that count from today, as small models copy dates well and calculate them
//! badly. It comes last, so the server of the model can reuse its work on everything above it.
//!
//! Photos matched by looks are on the screen meanwhile, so a slow or missing model only leaves out
//! the place and the dates.
//!
//! File: server/reader.rs
//! Author: Ash Vardanian
//! Date: December 25, 2026

use std::time::Duration;

use jiff::civil::{Date, date};
use jiff::{SignedDuration, ToSpan};
use serde::Deserialize;
use serde_json::json;
use ucall::{Client, ClientCall, ClientOptions, Completed};

use crate::photo::EPOCH;
use crate::question::{Dates, Said};
use crate::{Failure, Stage, Stop};

/// How long a question may take, as photos matched by looks are shown meanwhile.
const LONGEST_READING: Duration = Duration::from_secs(30);

/// How soon a stopping server notices that it waits for the model.
const BETWEEN_CHECKS: Duration = Duration::from_millis(100);

const INSTRUCTIONS: &str = r#"You split a question about a family's photo library into a search.
looks: what is seen in the photo, in English, with colours, objects and actions, but without the place, the time, or words like "show me photos of". Empty if the question describes nothing visible.
place: the town, region or country the question names, in English, with commas as in "Lyon, France", or null. A thing or a colour is not a place.
within_km: the distance from the place in kilometres, if the question gives one. 30 if it only says near or around, in any language. Otherwise null.
dates: null if the question names no date; a time of day is not a date. Otherwise one of "in", "between", "since", "after", "until" and "before", with years, months or days written as 2024, 2024-07 or 2024-07-31, only as exact as the question is.
Examples:
"boats at sunrise" -> {"looks":"boats at sunrise","place":null,"within_km":null,"dates":null}
"Cats on a red roof in Norway in May 2020" -> {"looks":"cats on a red roof","place":"Norway","within_km":null,"dates":{"in":"2020-05"}}
"what happened less than 10 miles from Rome since 2015" -> {"looks":"","place":"Rome","within_km":16,"dates":{"since":"2015"}}
"montagnes près de Genève avant 2011" -> {"looks":"mountains","place":"Geneva","within_km":30,"dates":{"before":"2011"}}
"trains around Osaka after June 2017" -> {"looks":"trains","place":"Osaka","within_km":30,"dates":{"after":"2017-06"}}
"winter 2016" -> {"looks":"","place":null,"within_km":null,"dates":{"between":["2016-12","2017-02"]}}
"a red kite on 3 June 2018" -> {"looks":"a red kite","place":null,"within_km":null,"dates":{"in":"2018-06-03"}}
Without a year, take the latest date that isn't ahead. These count from today, in any language:
"#;

/// Spelled out rather than built, as the model fills the fields in this order, and a map would sort them.
const SETTINGS: &str = r##"
    "max_tokens": 200,
    "chat_template_kwargs": { "enable_thinking": false },
    "response_format": { "type": "json_schema", "json_schema": { "name": "search", "strict": true, "schema": {
        "type": "object",
        "properties": {
            "looks": { "type": "string" },
            "place": { "type": ["string", "null"] },
            "within_km": { "type": ["number", "null"] },
            "dates": { "anyOf": [
                { "type": "null" },
                { "$ref": "#/$defs/between" },
                { "$ref": "#/$defs/in" },
                { "$ref": "#/$defs/since" },
                { "$ref": "#/$defs/after" },
                { "$ref": "#/$defs/until" },
                { "$ref": "#/$defs/before" }
            ]}
        },
        "required": ["looks", "place", "within_km", "dates"],
        "additionalProperties": false,
        "$defs": {
            "date": { "type": "string", "pattern": "^[0-9]{4}(-(0[1-9]|1[0-2])(-(0[1-9]|[12][0-9]|3[01]))?)?$" },
            "between": {
                "type": "object",
                "properties": {
                    "between": { "type": "array", "items": { "$ref": "#/$defs/date" }, "minItems": 2, "maxItems": 2 }
                },
                "required": ["between"],
                "additionalProperties": false
            },
            "in": {
                "type": "object",
                "properties": { "in": { "$ref": "#/$defs/date" } },
                "required": ["in"],
                "additionalProperties": false
            },
            "since": {
                "type": "object",
                "properties": { "since": { "$ref": "#/$defs/date" } },
                "required": ["since"],
                "additionalProperties": false
            },
            "after": {
                "type": "object",
                "properties": { "after": { "$ref": "#/$defs/date" } },
                "required": ["after"],
                "additionalProperties": false
            },
            "until": {
                "type": "object",
                "properties": { "until": { "$ref": "#/$defs/date" } },
                "required": ["until"],
                "additionalProperties": false
            },
            "before": {
                "type": "object",
                "properties": { "before": { "$ref": "#/$defs/date" } },
                "required": ["before"],
                "additionalProperties": false
            }
        }
    }}},
    "temperature": 0"##;

/// A server that runs the model, such as the one of llama.cpp.
pub struct Reader<'home> {
    pub address: String,
    pub stop: &'home Stop,
}

pub struct Question {
    pub text: String,
    /// The time by the asker's clock, in seconds since 1970.
    pub now: i64,
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    content: String,
}

impl Reader<'_> {
    /// Splits several questions at once, leaving out those the model failed to.
    pub fn read(&self, questions: &[Question]) -> Result<Vec<Option<Said>>, Failure> {
        let mut client = Client::new(ClientOptions {
            connections: questions.len(),
            call_timeout: LONGEST_READING,
            ..ClientOptions::default()
        })?;
        let url = format!("{}/v1/chat/completions", self.address);
        for (position, question) in questions.iter().enumerate() {
            let mut call = ClientCall::post(url.clone(), ask_for(question).into_bytes());
            call.headers.push(b"content-type: application/json".into());
            client.submit(call, position as u64)?;
        }
        let mut said: Vec<_> = questions.iter().map(|_| None).collect();
        let mut completed: [Completed; 8] = Default::default();
        let mut remaining = questions.len();
        while remaining != 0 {
            if self.stop.wait(Duration::ZERO) == Stage::Stopping {
                return Err("the server is stopping".into());
            }
            for done in client.take_completed(&mut completed, BETWEEN_CHECKS)? {
                remaining -= 1;
                let answer = done.response.as_ref().map_err(|error| error.to_string());
                match answer.and_then(|response| parse_answer(response.body().map_err(|error| error.to_string())?)) {
                    Ok(answer) => said[done.context as usize] = Some(answer),
                    Err(error) => eprintln!("Matching a question by looks alone, as the model failed: {error}"),
                }
            }
        }
        Ok(said)
    }
}

fn parse_answer(body: &[u8]) -> Result<Said, String> {
    let completion: Completion =
        serde_json::from_slice(body).map_err(|_| String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned())?;
    let choice = completion.choices.first().ok_or("it answered nothing")?;
    serde_json::from_str(&choice.message.content).map_err(|error| error.to_string())
}

fn ask_for(question: &Question) -> String {
    let messages = json!([
        { "role": "system", "content": format!("{INSTRUCTIONS}{}", calendar(question.now)) },
        { "role": "user", "content": question.text },
    ]);
    format!(r#"{{"messages":{messages},{SETTINGS}}}"#)
}

/// Spells out the dates that depend on today, as small models get their arithmetic wrong.
fn calendar(now: i64) -> String {
    const SEASONS: [(&str, i8); 4] = [("spring", 3), ("summer", 6), ("autumn", 9), ("winter", 12)];
    const COUNTS: [&str; 5] = ["two", "three", "four", "five", "six"];
    let today = (EPOCH + SignedDuration::from_secs(now)).date();
    let monday = today - i64::from(today.weekday().to_monday_zero_offset()).days();
    let this_month = today.first_of_month();

    let mut lines = format!("today: {today}\n");
    let mut add = |name: &str, format: &str, from: Date, to: Date| {
        let (from, to) = (from.strftime(format).to_string(), to.strftime(format).to_string());
        let dates = if from == to {
            Dates::In(from)
        } else {
            Dates::Between(from, to)
        };
        lines += &format!("{name}: {}\n", json!(dates));
    };
    let day = "%Y-%m-%d";
    add("yesterday", day, today - 1.day(), today - 1.day());
    add("the day before yesterday", day, today - 2.days(), today - 2.days());
    add("this week", day, monday, monday + 6.days());
    add("last weekend", day, monday - 2.days(), monday - 1.day());
    add("last week", day, monday - 1.week(), monday - 1.day());
    for (count, weeks) in COUNTS.iter().zip(2..=3) {
        let start = monday - weeks.weeks();
        add(&format!("{count} weeks ago"), day, start, start + 6.days());
    }
    for days in [7, 14, 30] {
        add(&format!("the last {days} days"), day, today - (days - 1).days(), today);
    }

    let month = "%Y-%m";
    add("last month", month, this_month - 1.month(), this_month - 1.month());
    for (name, start) in SEASONS {
        let mut start = date(today.year(), start, 1);
        if start > today {
            start -= 1.year();
        }
        if today < start + 3.months() {
            add(&format!("this {name}"), month, start, start + 2.months());
            // What is still going on isn't the last one yet.
            start -= 1.year();
        }
        add(&format!("last {name}"), month, start, start + 2.months());
    }
    for start in (0..12).map(|months| this_month - months.months()) {
        add(&start.strftime("%B").to_string(), month, start, start);
    }

    let year = "%Y";
    add("this year", year, today, today);
    add("last year", year, today - 1.year(), today - 1.year());
    for (count, years) in COUNTS.iter().zip(2..) {
        add(
            &format!("{count} years ago"),
            year,
            today - years.years(),
            today - years.years(),
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photo::seconds_of;

    #[test]
    fn the_calendar_counts_back_from_the_asker() {
        let christmas = calendar(seconds_of(date(2026, 12, 25)));
        let leap = calendar(seconds_of(date(2024, 2, 29)));
        for (calendar, line) in [
            (&christmas, r#"last weekend: {"between":["2026-12-19","2026-12-20"]}"#),
            (&christmas, r#"this winter: {"between":["2026-12","2027-02"]}"#),
            (&christmas, r#"last winter: {"between":["2025-12","2026-02"]}"#),
            (&christmas, r#"last summer: {"between":["2026-06","2026-08"]}"#),
            (&leap, "today: 2024-02-29"),
            (&leap, r#"the last 30 days: {"between":["2024-01-31","2024-02-29"]}"#),
            (&leap, r#"this winter: {"between":["2023-12","2024-02"]}"#),
            (&leap, r#"March: {"in":"2023-03"}"#),
            (&leap, r#"two years ago: {"in":"2022"}"#),
        ] {
            assert!(calendar.lines().any(|own| own == line), "{line} in {calendar}");
        }
    }

    #[test]
    fn settings_are_valid_json() {
        let text = "a \"red\" kite".into();
        serde_json::from_str::<serde_json::Value>(&ask_for(&Question { text, now: 0 })).unwrap();
    }
}
