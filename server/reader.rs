//! Asks a language model to split questions, over the HTTP interface most model servers share.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use ucall::{Client, ClientCall, ClientOptions, Completed};

use crate::library::Failure;
use crate::question::Said;

/// How long a question may take, as photos matched by looks are shown meanwhile.
const LONGEST_READING: Duration = Duration::from_secs(10);

/// How soon a stopping server notices that it waits for the model.
const BETWEEN_CHECKS: Duration = Duration::from_millis(100);

/// The model only copies words out, as small ones get the arithmetic of dates wrong.
const INSTRUCTIONS: &str = r#"You split a question about a family's photo library into a search.
looks: everything visible in the photo, in English, with colours, objects and actions, but without the place, the time, or words like "show me photos of". Empty if nothing visible is described.
place: the town, region or country the question names, in English, or null. A thing or a colour is not a place.
within_km: the distance from the place in kilometres, if the question gives one. 30 if it only says near or around. Otherwise null.
when: the words about dates, in English, or null. Do not calculate dates. A time of day is not a date.
Examples:
"Cats on a red roof in Norway last autumn" -> {"looks":"cats on a red roof","place":"Norway","within_km":null,"when":"last autumn"}
"boats at sunrise" -> {"looks":"boats at sunrise","place":null,"within_km":null,"when":null}
"what happened less than 10 miles from Rome since May 2020" -> {"looks":"","place":"Rome","within_km":16,"when":"since May 2020"}
"montagnes près de Lyon il y a trois ans" -> {"looks":"mountains","place":"Lyon","within_km":30,"when":"three years ago"}"#;

/// A server that runs the model, such as the one of llama.cpp.
pub struct Reader {
    pub address: String,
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

impl Reader {
    /// Splits several questions at once, leaving out those the model failed to.
    pub fn read(&self, questions: &[String], stopping: &AtomicBool) -> Result<Vec<Option<Said>>, Failure> {
        let mut client = Client::new(ClientOptions {
            connections: questions.len(),
            call_timeout: LONGEST_READING,
            ..ClientOptions::default()
        })?;
        let url = format!("{}/v1/chat/completions", self.address);
        for (position, question) in questions.iter().enumerate() {
            let mut call = ClientCall::post(url.clone(), serde_json::to_vec(&ask_for(question))?);
            call.headers.push(b"content-type: application/json".into());
            client.submit(call, position as u64)?;
        }
        let mut said: Vec<_> = questions.iter().map(|_| None).collect();
        let mut completed: [Completed; 8] = Default::default();
        let mut remaining = questions.len();
        while remaining != 0 {
            if stopping.load(Ordering::Relaxed) {
                return Err("the server is stopping".into());
            }
            for done in client.take_completed(&mut completed, BETWEEN_CHECKS)? {
                remaining -= 1;
                let answer = done.response.as_ref().map_err(|error| error.to_string());
                match answer.and_then(|response| parse_answer(response.body().map_err(|error| error.to_string())?)) {
                    Ok(answer) => said[done.context as usize] = Some(answer),
                    Err(error) => eprintln!("Reading a question by rules, as the model failed: {error}"),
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

fn ask_for(question: &str) -> Value {
    let or_null = |kind: &str| json!({ "type": [kind, "null"] });
    json!({
        "messages": [
            { "role": "system", "content": INSTRUCTIONS },
            { "role": "user", "content": question },
        ],
        "temperature": 0,
        "max_tokens": 200,
        "chat_template_kwargs": { "enable_thinking": false },
        "response_format": { "type": "json_schema", "json_schema": { "name": "search", "strict": true, "schema": {
            "type": "object",
            "properties": {
                "looks": { "type": "string" },
                "place": or_null("string"),
                "within_km": or_null("number"),
                "when": or_null("string"),
            },
            "required": ["looks", "place", "within_km", "when"],
            "additionalProperties": false,
        }}},
    })
}
