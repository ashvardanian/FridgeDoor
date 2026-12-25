//! The home server: indexes photo folders, reading them and changing nothing, and serves them to
//! every browser.
//!
//! Two commands share the program: `serve` runs until a signal stops it, and `duplicates` only
//! lists the photos stored more than once. The work of a running server is split between threads:
//!
//! - The main one answers most requests, from what the store and the index already hold.
//! - One gathers the searches that arrive within 2 milliseconds and embeds their phrases together.
//! - One waits for the language model, which may take seconds to read a question.
//! - One scans the folders every ten minutes, and adds what changed.
//!
//! They share one [`Home`], and all of them stop once its `stopping` is set.
//!
//! File: server/fridgedoor.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

#[cfg(test)]
mod browsers;
mod files;
mod indexer;
mod library;
mod photo;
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

use files::{find_photos, identify};
use indexer::Indexer;
use library::{Catalog, Library};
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

/// Anything that can go wrong, for a person to read.
pub type Failure = Box<dyn std::error::Error + Send + Sync>;

/// What every thread of the server shares.
pub struct Home {
    pub folders: Vec<PathBuf>,
    pub library: Library,
    pub search: Search,
    /// What splits questions, or nothing to do so by fixed rules.
    pub reader: Option<Reader>,
    pub catalog: Catalog,
    pub stopping: AtomicBool,
}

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
    let home = Home {
        folders: settings.folders.clone(),
        library,
        search,
        reader: settings.reader.clone().map(|address| Reader { address }),
        catalog: Catalog::default(),
        stopping: AtomicBool::new(false),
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
    let grid = |server: &Server<'_>, request: Request| routes.preview(server, request, home.library.grids);
    let screen = |server: &Server<'_>, request: Request| routes.preview(server, request, home.library.screens);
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
        let scanned = indexer.scan().and_then(|changed| match changed {
            0 => Ok(()),
            _ => home.search.save(&home.library.database),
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
