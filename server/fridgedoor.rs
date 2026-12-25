//! The home server: indexes photo folders, reading them and changing nothing, and serves them to every browser.

mod library;
mod places;
mod question;
mod reader;
mod routes;
mod search;
#[cfg(test)]
mod testing;

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use ucall::{Batch, Batching, Interface, Request, Server, Verb};

use library::{Catalog, Failure, Home, Indexer, Library, find_photos, identify};
use reader::Reader;
use routes::Routes;
use search::Search;

const USAGE: &str = "\
Usage: fridgedoor serve --model <file> [options] <folder>...
       fridgedoor duplicates <folder>...

Options:
  --model <file>        the UForm model that reads photos and phrases
  --reader <address>    a server running a language model to read questions with, as http://127.0.0.1:8080
  --address <address>   where to listen, 127.0.0.1:8545 by default, or 0.0.0.0:8545 for the whole home
  --name <name>         a name browsers may reach the server by, beside its IP address; repeat for more
  --data <folder>       where previews and indexes are kept, ~/.fridgedoor by default
  --client <folder>     the built pages, client/dist by default";

/// How long new photos may wait to be noticed.
const BETWEEN_SCANS: Duration = Duration::from_secs(600);

struct Settings {
    model: PathBuf,
    reader: Option<String>,
    address: String,
    names: Vec<String>,
    data: PathBuf,
    client: PathBuf,
    folders: Vec<PathBuf>,
}

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1).map(PathBuf::from);
    let command = arguments.next().unwrap_or_default();
    let done = match command.to_str() {
        Some("duplicates") => list_duplicates(&arguments.collect::<Vec<_>>()).map_err(Failure::from),
        Some("serve") => parse_settings(arguments).and_then(|settings| {
            let mut signals = Signals::new([SIGINT, SIGTERM])?;
            serve(&settings, &mut signals, |address| println!("Open http://{address}"))
        }),
        _ => Err(USAGE.into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn parse_settings(mut arguments: impl Iterator<Item = PathBuf>) -> Result<Settings, Failure> {
    let mut model = None;
    let mut data = None;
    let mut settings = Settings {
        model: PathBuf::new(),
        reader: None,
        address: "127.0.0.1:8545".into(),
        names: Vec::new(),
        data: PathBuf::new(),
        client: "client/dist".into(),
        folders: Vec::new(),
    };
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or(USAGE);
        let mut text = || value()?.into_os_string().into_string().map_err(|_| USAGE);
        match argument.to_str() {
            Some("--model") => model = Some(value()?),
            Some("--reader") => settings.reader = Some(text()?),
            Some("--address") => settings.address = text()?,
            Some("--name") => settings.names.push(text()?),
            Some("--data") => data = Some(value()?),
            Some("--client") => settings.client = value()?,
            Some(unknown) if unknown.starts_with("--") => return Err(USAGE.into()),
            _ => {
                let folder = argument.canonicalize();
                let folder = folder.map_err(|error| format!("can't open {}: {error}", argument.display()))?;
                settings.folders.push(folder);
            }
        }
    }
    settings.model = model.ok_or(USAGE)?;
    settings.data = match data {
        Some(data) => data,
        None => std::env::home_dir()
            .ok_or("no home folder to keep data in, name one with --data")?
            .join(".fridgedoor"),
    };
    if settings.folders.is_empty() {
        return Err(USAGE.into());
    }
    Ok(settings)
}

/// Indexes and serves until a signal arrives, calling `ready` with the address once it listens.
fn serve(settings: &Settings, signals: &mut Signals, ready: impl FnOnce(&str)) -> Result<(), Failure> {
    let library = Library::open(&settings.data.join("store"))?;
    let search = Search::open(&settings.model, &settings.data.join("indexes"), &library.database)?;
    let (grids, screens) = (library.grids, library.screens);
    let stopping = AtomicBool::new(false);
    let home = Home {
        folders: settings.folders.clone(),
        library,
        search,
        reader: settings.reader.clone().map(|address| Reader { address }),
        catalog: Catalog::default(),
        stopping,
    };

    let routes = Routes::new(&home, &settings.names)?;
    let client = |server: &Server<'_>, request: Request| routes.client(server, request);
    let status = |server: &Server<'_>, request: Request| routes.status(server, request);
    let timeline = |server: &Server<'_>, request: Request| routes.timeline(server, request);
    let find = |server: &Server<'_>, batch: Batch<'_>| routes.search(server, batch);
    let similar = |server: &Server<'_>, request: Request| routes.similar(server, request);
    let photo = |server: &Server<'_>, request: Request| routes.photo(server, request);
    let question = |server: &Server<'_>, batch: Batch<'_>| routes.question(server, batch);
    let board = |server: &Server<'_>, request: Request| routes.board(server, request);
    let pin = |server: &Server<'_>, request: Request| routes.pin(server, request);
    let unpin = |server: &Server<'_>, request: Request| routes.unpin(server, request);
    let surprise = |server: &Server<'_>, request: Request| routes.surprise(server, request);
    let grid = |server: &Server<'_>, request: Request| routes.preview(server, request, grids);
    let screen = |server: &Server<'_>, request: Request| routes.preview(server, request, screens);
    let original = |server: &Server<'_>, request: Request| routes.original(server, request);

    let mut folders = Vec::with_capacity(1 + settings.folders.len());
    for folder in std::iter::once(&settings.client).chain(&settings.folders) {
        folders.push(
            folder
                .to_str()
                .ok_or_else(|| format!("{} is not UTF-8", folder.display()))?,
        );
    }
    let mut server = Server::new(&[Interface::new(&settings.address).reply_directories(folders)]).map_err(|error| {
        format!(
            "can't serve {} at {}: {error}",
            settings.client.display(),
            settings.address
        )
    })?;
    server.get("/", &client)?;
    server.get("/{*path}", &client)?;
    server.get("/api/status", &status)?;
    server.get("/api/timeline", &timeline)?;
    server.get("/api/similar/{key}", &similar)?;
    server.get("/api/photos/{key}", &photo)?;
    server.get("/api/board", &board)?;
    server.put("/api/board/{key}", &pin)?;
    server.delete("/api/board/{key}", &unpin)?;
    server.get("/api/board/surprise", &surprise)?;
    server.get("/media/{key}/grid", &grid)?;
    server.get("/media/{key}/screen", &screen)?;
    server.get("/media/{key}/original", &original)?;
    let batching = Batching {
        min_size: 1,
        max_size: 32,
        max_latency: Duration::from_millis(2),
    };
    let searches = server.add_http_pooled_batch_endpoint("/api/search", Verb::Get, batching, &find)?;
    let questions = server.add_http_pooled_batch_endpoint("/api/question", Verb::Get, batching, &question)?;
    ready(server.address(0).unwrap_or(&settings.address));

    let signal = signals.handle();
    let server = &server;
    thread::scope(|scope| {
        let indexing = scope.spawn(|| {
            if let Err(error) = keep_indexing(&home) {
                eprintln!("Can't index photos: {error}");
            }
        });
        let searching = scope.spawn(move || server.take_pooled_batches(searches));
        // On a thread of its own, as a model may take seconds.
        let reading = scope.spawn(move || server.take_pooled_batches(questions));
        scope.spawn(|| {
            signals.forever().next();
            home.stopping.store(true, Ordering::Relaxed);
            server.stop();
        });
        let served = server.take_calls(0);

        signal.close();
        server.stop();
        home.stopping.store(true, Ordering::Relaxed);
        indexing.thread().unpark();
        searching.join().expect("searching doesn't panic")?;
        reading.join().expect("reading questions doesn't panic")?;
        served
    })?;
    Ok(())
}

/// Scans now and then, trying again later when the disk or an engine fails.
fn keep_indexing(home: &Home) -> Result<(), Failure> {
    let executor = uform::Executor::for_ram(&[], None, 0, 0)?;
    let mut indexer = Indexer::new(home, &executor)?;
    while !home.stopping.load(Ordering::Relaxed) {
        let scanned = indexer.scan().and_then(|is_changed| match is_changed {
            true => home.search.save(&home.library.database),
            false => Ok(()),
        });
        if let Err(error) = scanned {
            eprintln!("Failed to index new photos: {error}");
        }
        if !home.stopping.load(Ordering::Relaxed) {
            thread::park_timeout(BETWEEN_SCANS);
        }
    }
    Ok(())
}

fn list_duplicates(folders: &[PathBuf]) -> io::Result<()> {
    let paths = find_photos(folders);
    let mut photos = identify(&paths);
    photos.sort_unstable();

    let mut output = BufWriter::new(io::stdout().lock());
    let mut copies = 0;
    for group in photos.chunk_by(|left, right| left.0 == right.0) {
        if group.len() == 1 {
            continue;
        }
        copies += group.len() - 1;
        for (_, path) in group {
            writeln!(output, "{}", path.display())?;
        }
        writeln!(output)?;
    }
    writeln!(output, "{} photos, {copies} extra copies", photos.len())?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;

    use signal_hook::consts::SIGUSR1;
    use signal_hook::iterator::Handle;

    use super::*;
    use crate::testing::{Scratch, write_photo};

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
            let split = r#"{"looks":"boats","place":"Paris","within_km":20,"when":null}"#;
            let answer = serde_json::json!({ "choices": [{ "message": { "content": split } }] });
            for (body, stream) in ["loading".to_string(), answer.to_string()]
                .iter()
                .zip(listener.incoming())
            {
                let mut stream = stream.unwrap();
                let mut asked = Vec::new();
                while !asked.ends_with(b"}") {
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
            let (_, reading) = get(
                "/api/question?text=Dogs+in+Vermont+last+winter&now=1798113600",
                "accept: */*",
            );
            let reading: serde_json::Value = serde_json::from_slice(&reading).unwrap();
            assert_eq!(
                (&reading["text"], &reading["place"]),
                (&"Dogs".into(), &"Vermont, United States".into())
            );

            let (_, reading) = get("/api/question?text=anything&now=1798113600", "accept: */*");
            let reading: serde_json::Value = serde_json::from_slice(&reading).unwrap();
            assert_eq!(
                (&reading["text"], &reading["within"]),
                (&"boats".into(), &20.0.into()),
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
}
