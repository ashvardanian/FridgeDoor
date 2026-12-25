//! Asks a whole server as browsers do, from its own pages and from other websites.
//!
//! It starts a real server on a free port, with a tiny model, photos made up for the test and a
//! stand-in for the language model, and checks both what its own pages get and what others are
//! refused.
//!
//! File: server/browsers.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use jiff::civil::date;
use signal_hook::consts::SIGUSR1;
use signal_hook::iterator::{Handle, Signals};

use crate::photo::seconds_of;
use crate::testing::{Scratch, write_photo};
use crate::{Settings, serve};

/// Stops the server even when an assertion fails, so the test never hangs.
struct Stopping(Handle);

impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Sends one request, and answers the status and body of its reply.
fn ask(address: &str, verb: &str, path: &str, header: &str) -> (u16, Vec<u8>) {
    let host = if header.starts_with("host:") {
        String::new()
    } else {
        format!("host: {address}\r\n")
    };
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "{verb} {path} HTTP/1.1\r\n{host}{header}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let body = reply.windows(4).position(|bytes| bytes == b"\r\n\r\n").unwrap() + 4;
    let status = str::from_utf8(&reply[9..12]).unwrap().parse().unwrap();
    (status, reply.split_off(body))
}

/// Pretends to run a language model that fails at the first question.
fn run_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let split = r#"{"looks":"boats","place":"Paris","within_km":20,"dates":{"in":"2024"}}"#;
        let answer = serde_json::json!({ "choices": [{ "message": { "content": split } }] });
        for (body, stream) in ["loading".to_string(), answer.to_string()]
            .iter()
            .zip(listener.incoming())
        {
            let mut stream = stream.unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(br#""temperature": 0}"#) {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).unwrap();
                asked.extend_from_slice(&chunk[..count]);
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    address
}

/// What a browser says of requests that other websites make.
const FOREIGN: [&str; 4] = [
    "host: evil.example",
    "sec-fetch-site: cross-site",
    "origin: http://evil.example",
    "origin: null",
];

fn assert_only_own_pages_pin(address: &str, photo: &serde_json::Value) {
    let pin = format!("/api/board/{}", photo["key"].as_str().unwrap());
    let own = format!("origin: http://{address}\r\nsec-fetch-site: same-origin");
    let unknown = format!("/api/board/{}", "0".repeat(32));
    assert_eq!(ask(address, "PUT", &unknown, &own).0, 404);
    for foreign in FOREIGN {
        assert_eq!(ask(address, "PUT", &pin, foreign).0, 403, "{foreign}");
    }
    assert_eq!(ask(address, "GET", "/api/board", &own).1, b"[]");
    let (status, board) = ask(address, "PUT", &pin, &own);
    let board: serde_json::Value = serde_json::from_slice(&board).unwrap();
    assert_eq!((status, &board[0]), (200, photo));
    for foreign in FOREIGN {
        assert_eq!(ask(address, "DELETE", &pin, foreign).0, 403, "{foreign}");
    }
    // All that forms and images can send without asking first.
    for verb in ["GET", "POST", "HEAD"] {
        assert_ne!(ask(address, verb, &pin, "accept: */*").0, 200, "{verb}");
    }
    assert_ne!(ask(address, "GET", "/api/board", &own).1, b"[]");
    assert_eq!(ask(address, "DELETE", &pin, &own), (200, b"[]".to_vec()));
}

#[test]
fn browsers_get_photos_through_their_own_pages_only() {
    let scratch = Scratch::new();
    fs::create_dir_all(scratch.join("client")).unwrap();
    fs::write(scratch.join("client/index.html"), "the page").unwrap();
    for seed in 0..10 {
        write_photo(&scratch.join(&format!("photos/{seed}.jpg")), seed, None);
    }
    let settings = Settings {
        model: scratch.write_model(),
        reader: Some(run_model()),
        address: "127.0.0.1:0".into(),
        names: vec!["fridge.local".into()],
        data: scratch.join("data"),
        client: scratch.join("client"),
        folders: vec![scratch.join("photos")],
    };
    let mut signals = Signals::new([SIGUSR1]).unwrap();
    let stopping = Stopping(signals.handle());
    let (listening, address) = mpsc::channel();
    thread::scope(|scope| {
        let (stopping, settings, signals) = (stopping, &settings, &mut signals);
        scope.spawn(move || {
            serve(settings, signals, |address| {
                listening.send(address.to_string()).unwrap()
            })
            .unwrap();
        });
        let address = address.recv().unwrap();
        let get = |path: &str, header: &str| ask(&address, "GET", path, header);
        let photos = loop {
            let (status, body) = get("/api/timeline", "accept: */*");
            assert_eq!(status, 200);
            let photos: serde_json::Value = serde_json::from_slice(&body).unwrap();
            if photos.as_array().unwrap().len() == 10 {
                break photos;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let (status, found) = get("/api/search?text=caf%C3%A9+table", "accept: */*");
        assert_eq!(status, 200);
        let found: serde_json::Value = serde_json::from_slice(&found).unwrap();
        assert_eq!(found.as_array().unwrap().len(), 10);
        assert_eq!(get("/api/search?text=table&from=0&to=1", "accept: */*").1, b"[]");
        assert_eq!(get("/api/search?text=%FF", "accept: */*").0, 400);
        assert_eq!(get("/api/search?place=Vermont,+United+States", "accept: */*").1, b"[]");
        let (_, newest) = get("/api/search?from=0", "accept: */*");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&newest).unwrap(), photos);
        let (_, reading) = get("/api/question?text=Dogs+in+Vermont+last+winter&now=0", "accept: */*");
        let reading: serde_json::Value = serde_json::from_slice(&reading).unwrap();
        assert_eq!(
            (&reading["text"], &reading["place"]),
            (&"Dogs in Vermont last winter".into(), &serde_json::Value::Null),
            "without the model, everything is matched by looks"
        );

        let (_, reading) = get("/api/question?text=anything&now=0", "accept: */*");
        let reading: serde_json::Value = serde_json::from_slice(&reading).unwrap();
        assert_eq!(
            (&reading["text"], &reading["within"], &reading["from"]),
            (&"boats".into(), &20.0.into(), &seconds_of(date(2024, 1, 1)).into()),
            "the model answers the second question"
        );

        let key = photos[0]["key"].as_str().unwrap();
        let (status, similar) = get(&format!("/api/similar/{key}"), "accept: */*");
        let similar: serde_json::Value = serde_json::from_slice(&similar).unwrap();
        assert_eq!((status, &similar[0]["key"]), (200, &photos[0]["key"]));
        for size in ["grid", "screen"] {
            let (status, preview) = get(&format!("/media/{key}/{size}"), "accept: */*");
            assert_eq!((status, &preview[..2]), (200, &[0xFF, 0xD8][..]));
        }
        let (status, original) = get(&format!("/media/{key}/original"), "accept: */*");
        assert_eq!(status, 200);
        assert!((0..10).any(|seed| fs::read(scratch.join(&format!("photos/{seed}.jpg"))).unwrap() == original));
        assert_eq!(
            get(&format!("/media/{}/original", "0".repeat(32)), "accept: */*").0,
            404
        );

        assert_eq!(get("/", "sec-fetch-site: cross-site"), (200, b"the page".to_vec()));
        assert_eq!(get("/%2e%2e/model.safetensors", "accept: */*").0, 404);
        assert_eq!(get("/../model.safetensors", "accept: */*").0, 404);
        assert_eq!(get("/api/status", "host: fridge.local:8545").0, 200);

        assert_only_own_pages_pin(&address, &photos[0]);
        for foreign in FOREIGN {
            for path in [
                "/api/status",
                "/api/board",
                "/api/board/surprise",
                "/api/timeline",
                "/api/search?text=table",
                "/api/question?text=table&now=0",
                "/api/photos/0",
                "/media/0/original",
            ] {
                assert_eq!(get(path, foreign).0, 403, "{path} with {foreign}");
            }
        }
        drop(stopping);
    });
}
