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
//! They share the [`Library`], the [`Search`] over it and one [`Stop`], which wakes and ends them.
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
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use ucall::{Batching, BodyDelivery, Interface, Server, Verb};

use files::{find_photos, identify};
use indexer::Indexer;
use library::Library;
use reader::Reader;
use routes::Routes;
use search::{Encoder, Search};

const USAGE: &str = "\
Usage: fridgedoor serve --model <file> --client <folder> [options] <folder>...
       fridgedoor duplicates <folder>...

Options:
  --model <file>        the UForm model that reads photos and phrases
  --client <folder>     the built pages
  --reader <address>    a server running a language model to read questions with, as http://127.0.0.1:8080
  --address <address>   where to listen, 127.0.0.1:8545 by default, or 0.0.0.0:8545 for the whole home
  --name <name>         a name browsers may reach the server by, beside its IP address; repeat for more
  --data <folder>       where previews and indexes are kept, ~/.fridgedoor by default";

/// How long new photos may wait to be noticed.
const BETWEEN_SCANS: Duration = Duration::from_secs(600);

/// Anything that can go wrong, for a person to read.
pub type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Asks the threads of the server to finish, waking those that wait.
#[derive(Default)]
pub struct Stop {
    stage: Mutex<Stage>,
    changed: Condvar,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Stage {
    #[default]
    Running,
    Stopping,
}

impl Stop {
    fn request(&self) {
        *self.stage.lock().unwrap() = Stage::Stopping;
        self.changed.notify_all();
    }

    /// Waits for a stop, but no longer than `longest`.
    pub fn wait(&self, longest: Duration) -> Stage {
        let stage = self.stage.lock().unwrap();
        let is_running = |stage: &mut Stage| *stage == Stage::Running;
        *self.changed.wait_timeout_while(stage, longest, is_running).unwrap().0
    }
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
            serve(settings, &mut signals, |address| println!("Open http://{address}"))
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
    let (mut model, mut client, mut data) = (None, None, None);
    let (mut reader, mut address) = (None, None);
    let (mut names, mut folders) = (Vec::new(), Vec::new());
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or(USAGE);
        let mut text = || value()?.into_os_string().into_string().map_err(|_| USAGE);
        match argument.to_str() {
            Some("--model") => model = Some(value()?),
            Some("--client") => client = Some(value()?),
            Some("--reader") => reader = Some(text()?),
            Some("--address") => address = Some(text()?),
            Some("--name") => names.push(text()?),
            Some("--data") => data = Some(value()?),
            Some(unknown) if unknown.starts_with("--") => return Err(USAGE.into()),
            _ => {
                let folder = argument.canonicalize();
                folders.push(folder.map_err(|error| format!("can't open {}: {error}", argument.display()))?);
            }
        }
    }
    if folders.is_empty() {
        return Err(USAGE.into());
    }
    let in_home = || std::env::home_dir().map(|home| home.join(".fridgedoor"));
    Ok(Settings {
        model: model.ok_or(USAGE)?,
        reader,
        address: address.unwrap_or_else(|| "127.0.0.1:8545".into()),
        names,
        data: data
            .or_else(in_home)
            .ok_or("no home folder to keep data in, name one with --data")?,
        client: client.ok_or(USAGE)?,
        folders,
    })
}

/// Indexes and serves until a signal arrives, calling `ready` with the address once it listens.
fn serve(settings: Settings, signals: &mut Signals, ready: impl FnOnce(&str)) -> Result<(), Failure> {
    let mut served = Vec::with_capacity(1 + settings.folders.len());
    for folder in std::iter::once(&settings.client).chain(&settings.folders) {
        let path = folder.to_str();
        served.push(
            path.ok_or_else(|| format!("{} is not UTF-8", folder.display()))?
                .to_string(),
        );
    }
    let encoder = Encoder::load(&settings.model)?;
    let library = Library::open(&settings.data.join("store"), settings.folders, encoder.key)?;
    let search = Search::open(encoder, &settings.data.join("indexes"), &library)?;
    let stop = Stop::default();
    let reader = settings.reader.map(|address| Reader { address, stop: &stop });
    let routes = Routes::new(&library, &search, reader.as_ref(), &settings.names)?;
    let handlers: Vec<_> = routes.handlers().collect();
    let batch_handlers = routes.batch_handlers();

    let interface = Interface::new(&settings.address).reply_directories(served);
    let mut server = Server::new(&[interface]).map_err(|error| {
        let client = settings.client.display();
        format!("can't serve {client} at {}: {error}", settings.address)
    })?;
    for (verb, path, handler) in &handlers {
        server.add_http_endpoint(path, *verb, BodyDelivery::Buffered, handler)?;
    }
    let batching = Batching {
        min_size: 1,
        max_size: 32,
        max_latency: Duration::from_millis(2),
    };
    let mut batches = Vec::with_capacity(batch_handlers.len());
    for (path, handler) in &batch_handlers {
        batches.push(server.add_http_pooled_batch_endpoint(path, Verb::Get, batching, handler)?);
    }
    ready(server.address(0).unwrap_or(&settings.address));

    let signal = signals.handle();
    let server = &server;
    thread::scope(|scope| {
        scope.spawn(|| {
            if let Err(error) = keep_indexing(&library, &search, &stop) {
                eprintln!("Can't index photos: {error}");
            }
        });
        let answering = batches.into_iter();
        let answering: Vec<_> = answering
            .map(|batches| scope.spawn(move || server.take_pooled_batches(batches)))
            .collect();
        scope.spawn(|| {
            // Ends with a signal, or once the main thread closes them.
            signals.forever().next();
            stop.request();
            server.stop();
        });
        let served = server.take_calls(0);

        signal.close();
        for thread in answering {
            thread.join().expect("answering doesn't panic")?;
        }
        served
    })?;
    Ok(())
}

/// Scans now and then, trying again later when the disk or an engine fails.
fn keep_indexing(library: &Library, search: &Search, stop: &Stop) -> Result<(), Failure> {
    let executor = uform::Executor::for_ram(&[], None, 0, 0)?;
    let mut indexer = Indexer::new(library, search, &executor)?;
    loop {
        let scanned = indexer.scan(stop).and_then(|changed| match changed {
            0 => Ok(()),
            _ => search.save(library),
        });
        if let Err(error) = scanned {
            eprintln!("Failed to index new photos: {error}");
        }
        if stop.wait(BETWEEN_SCANS) == Stage::Stopping {
            return Ok(());
        }
    }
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
