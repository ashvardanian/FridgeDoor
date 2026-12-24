//! Answers the browsers of the home, and nobody else's.

use std::io::Write;
use std::net::IpAddr;
use std::ops::Range;
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;

use ucall::{Batch, Deferred, HTTPStatus, PathRange, PercentMode, Refused, ReplyPart, Request, Server};
use ucall::{Status, decode_percent};
use ustore::{Arena, BlobsVerbs, CollectionID, DocsVerbs, FieldAddress, Text};

use crate::library::{Digits, Failure, Home, Key, parse_key};
use crate::search::parse_embedding;

/// The position of the client's folder among the served ones, with the photo folders after it.
const CLIENT: usize = 0;

const JSON: &str = "content-type: application/json";
/// A photo's address names its contents, so what it answers never changes.
const FOREVER: &str = "cache-control: private, max-age=31536000, immutable";
/// Other websites can't even embed what they aren't allowed to read.
const OWN_PAGES_ONLY: &str = "cross-origin-resource-policy: same-origin";

/// What every address answers, over buffers kept between requests.
pub struct Routes<'home> {
    home: &'home Home,
    names: &'home [String],
    buffers: Mutex<Buffers>,
    searches: Mutex<Searches>,
    sending: Mutex<Vec<Pin<Box<Deferred<'static>>>>>,
}

struct Buffers {
    stored: Arena<'static>,
    matches: usearch::Arena<'static>,
    page: Vec<(Key, i64)>,
    body: Vec<u8>,
}

struct Searches {
    embeddings: uform::Arena<'static>,
    matches: usearch::Arena<'static>,
    requests: Vec<(Request, Range<i64>)>,
    phrases: Vec<u8>,
    offsets: Vec<usize>,
    page: Vec<(Key, i64)>,
    body: Vec<u8>,
}

impl<'home> Routes<'home> {
    /// Serves browsers that address the server by its IP address, as `localhost` or by one of `names`.
    pub fn new(home: &'home Home, names: &'home [String]) -> Result<Self, Failure> {
        let buffers = Buffers {
            stored: Arena::new()?,
            matches: usearch::Arena::new()?,
            page: Vec::new(),
            body: Vec::new(),
        };
        let searches = Searches {
            embeddings: uform::Arena::new()?,
            matches: usearch::Arena::new()?,
            requests: Vec::new(),
            phrases: Vec::new(),
            offsets: Vec::new(),
            page: Vec::new(),
            body: Vec::new(),
        };
        Ok(Routes {
            home,
            names,
            buffers: buffers.into(),
            searches: searches.into(),
            sending: Mutex::default(),
        })
    }

    pub fn client(&self, server: &Server<'_>, request: Request) {
        if !self.is_addressed(server, &request) {
            return refuse(server, request);
        }
        let path = server.request_path_parameter(&request, "path").unwrap_or(b"index.html");
        let Ok(path) = str::from_utf8(path).map(str::to_string) else {
            return finish(server.reply_error(request, HTTPStatus::NOT_FOUND, "no such page"));
        };
        self.send(server, request, CLIENT, &path, "cache-control: no-cache");
    }

    pub fn status(&self, server: &Server<'_>, request: Request) {
        self.answer(server, request, JSON, |_, buffers| {
            let photos = self.home.catalog.photos.read().unwrap().len();
            write!(buffers.body, "{{\"photos\":{photos},\"progress\":")?;
            serde_json::to_writer(&mut buffers.body, &*self.home.catalog.progress.lock().unwrap())?;
            buffers.body.push(b'}');
            Ok(HTTPStatus::OK)
        });
    }

    pub fn timeline(&self, server: &Server<'_>, request: Request) {
        self.answer(server, request, JSON, |request, buffers| {
            let before = match server.request_query_parameter(request, "before") {
                Ok(before) => match parse_position(before) {
                    None => return Ok(HTTPStatus::BAD_REQUEST),
                    position => position,
                },
                Err(_) => None,
            };
            let Buffers { stored, page, body, .. } = buffers;
            self.home
                .library
                .read_timeline(&self.home.catalog, before, page, stored)?;
            write_photos(page, body)?;
            Ok(HTTPStatus::OK)
        });
    }

    /// Lists the photos closest to one, itself first.
    pub fn similar(&self, server: &Server<'_>, request: Request) {
        self.answer(server, request, JSON, |request, buffers| {
            let Some(key) = self.shown_photo(server, request) else {
                return Ok(HTTPStatus::NOT_FOUND);
            };
            let Home {
                library,
                search,
                catalog,
                ..
            } = self.home;
            let Buffers {
                stored,
                matches,
                page,
                body,
            } = buffers;
            let found = library.database.read(search.embeddings, &[key.into()], stored)?;
            let Some(embedding) = found.get(0) else {
                return Ok(HTTPStatus::NOT_FOUND);
            };
            let embedding: Vec<f32> = parse_embedding(embedding).collect();
            search.find(&embedding, &(i64::MIN..i64::MAX), catalog, page, matches)?;
            write_photos(page, body)?;
            Ok(HTTPStatus::OK)
        });
    }

    /// Sends a stored preview.
    pub fn preview(&self, server: &Server<'_>, request: Request, previews: CollectionID) {
        self.answer(server, request, "content-type: image/jpeg", |request, buffers| {
            let Some(key) = self.shown_photo(server, request) else {
                return Ok(HTTPStatus::NOT_FOUND);
            };
            let database = &self.home.library.database;
            let found = database.read(previews, &[key.into()], &mut buffers.stored)?;
            let Some(preview) = found.get(0) else {
                return Ok(HTTPStatus::NOT_FOUND);
            };
            buffers.body.extend_from_slice(preview);
            Ok(HTTPStatus::OK)
        });
    }

    /// Sends a photo's own file from the folder it lives in.
    pub fn original(&self, server: &Server<'_>, request: Request) {
        if !self.is_addressed(server, &request) || !is_from_own_pages(server, &request) {
            return refuse(server, request);
        }
        match self.find_original(server, &request) {
            Ok(Some((folder, path))) => self.send(server, request, folder, &path, FOREVER),
            Ok(None) => finish(server.reply_error(request, HTTPStatus::NOT_FOUND, "no such photo")),
            Err(error) => fail(server, request, &error),
        }
    }

    fn find_original(&self, server: &Server<'_>, request: &Request) -> Result<Option<(usize, String)>, Failure> {
        let Some(key) = self.shown_photo(server, request) else {
            return Ok(None);
        };
        let Some(photo) = self.home.catalog.photos.read().unwrap().get(&key).copied() else {
            return Ok(None);
        };
        let library = &self.home.library;
        let path = [FieldAddress::new(photo.file.into(), "path")];
        let mut buffers = self.buffers.lock().unwrap();
        let found = library
            .database
            .docs_read(library.files, &path, Text, &mut buffers.stored)?;
        let Some(path) = found.get(0) else { return Ok(None) };
        let path = Path::new(str::from_utf8(path)?);
        Ok(self.home.folders.iter().enumerate().find_map(|(position, folder)| {
            let relative = path.strip_prefix(folder).ok()?.to_str()?;
            Some((CLIENT + 1 + position, relative.to_string()))
        }))
    }

    /// Embeds the phrases of several browsers together, then answers each.
    pub fn search(&self, server: &Server<'_>, batch: Batch<'_>) {
        let mut searches = self.searches.lock().unwrap();
        let searches = &mut *searches;
        searches.phrases.clear();
        searches.offsets.clear();
        searches.offsets.push(0);
        for request in batch {
            if !self.is_addressed(server, &request) || !is_from_own_pages(server, &request) {
                refuse(server, request);
                continue;
            }
            let Some((phrase, dates)) = parse_search(server, &request) else {
                finish(server.reply_error(request, HTTPStatus::BAD_REQUEST, "no phrase to search for"));
                continue;
            };
            searches.phrases.extend_from_slice(phrase.as_bytes());
            searches.offsets.push(searches.phrases.len());
            searches.requests.push((request, dates));
        }
        if searches.requests.is_empty() {
            return;
        }

        let search = &self.home.search;
        let embeddings = match search.embed(&searches.phrases, &searches.offsets, &mut searches.embeddings) {
            Ok(embeddings) => embeddings,
            Err(error) => {
                return searches
                    .requests
                    .drain(..)
                    .for_each(|(request, _)| fail(server, request, &error));
            }
        };
        for ((request, dates), embedding) in searches.requests.drain(..).zip(embeddings) {
            let (page, body) = (&mut searches.page, &mut searches.body);
            body.clear();
            let found = search.find(embedding, &dates, &self.home.catalog, page, &mut searches.matches);
            match found
                .map_err(Failure::from)
                .and_then(|()| Ok(write_photos(page, body)?))
            {
                Ok(()) => {
                    finish(server.reply_content(request, HTTPStatus::OK, &[JSON.into(), OWN_PAGES_ONLY.into()], body))
                }
                Err(error) => fail(server, request, &error),
            }
        }
    }

    /// Replies with the body `fill` writes, or with the error it answers.
    fn answer(
        &self,
        server: &Server<'_>,
        request: Request,
        content_type: &str,
        fill: impl FnOnce(&Request, &mut Buffers) -> Result<HTTPStatus, Failure>,
    ) {
        if !self.is_addressed(server, &request) || !is_from_own_pages(server, &request) {
            return refuse(server, request);
        }
        let mut buffers = self.buffers.lock().unwrap();
        buffers.body.clear();
        match fill(&request, &mut buffers) {
            Ok(HTTPStatus::OK) => {
                let caching = if content_type == JSON {
                    "cache-control: no-store"
                } else {
                    FOREVER
                };
                let headers = [content_type.into(), caching.into(), OWN_PAGES_ONLY.into()];
                finish(server.reply_content(request, HTTPStatus::OK, &headers, &buffers.body));
            }
            Ok(status) => finish(server.reply_error(request, status, "nothing to show here")),
            Err(error) => fail(server, request, &error),
        }
    }

    /// Sends a file of a served folder, which leaves after this returns.
    fn send(&self, server: &Server<'_>, request: Request, folder: usize, path: &str, caching: &str) {
        let mut sending = self.sending.lock().unwrap();
        sending.retain(|sent| sent.status() == Err(Status::Deferred));
        let file = PathRange {
            directory: folder,
            path: path.into(),
            offset: 0,
            length: 0,
        };
        let headers = [content_type(path).into(), caching.into(), OWN_PAGES_ONLY.into()];
        let mut sent = Box::pin(Deferred::new());
        let parts = [ReplyPart::path(file)];
        let replied = server.reply_vectored(request, HTTPStatus::OK, &headers, &parts, sent.as_mut());
        if let Err(Refused {
            request: Some(request), ..
        }) = replied
        {
            finish(server.reply_error(request, HTTPStatus::NOT_FOUND, "no such file"));
        }
        sending.push(sent);
    }

    fn shown_photo(&self, server: &Server<'_>, request: &Request) -> Option<Key> {
        let key = parse_key(server.request_path_parameter(request, "key").ok()?)?;
        self.home
            .catalog
            .photos
            .read()
            .unwrap()
            .contains_key(&key)
            .then_some(key)
    }

    /// Whether the browser asked for this server, as a hostile name can be made to lead here too.
    fn is_addressed(&self, server: &Server<'_>, request: &Request) -> bool {
        let Ok(host) = server.request_header(request, "host").map(str::from_utf8) else {
            return false;
        };
        let Ok(host) = host else { return false };
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|digit| digit.is_ascii_digit()) => name,
            _ => host,
        };
        let address = name.trim_start_matches('[').trim_end_matches(']');
        address.parse::<IpAddr>().is_ok()
            || name.eq_ignore_ascii_case("localhost")
            || self.names.iter().any(|known| known.eq_ignore_ascii_case(name))
    }
}

/// Whether a request comes from the server's own pages, as far as the browser tells.
fn is_from_own_pages(server: &Server<'_>, request: &Request) -> bool {
    let header = |name| server.request_header(request, name).ok();
    let is_own_origin = header("origin").is_none_or(|origin| {
        let host = origin.strip_prefix(b"http://").or(origin.strip_prefix(b"https://"));
        host.is_some() && host == header("host")
    });
    is_own_origin && header("sec-fetch-site").is_none_or(|site| site == b"same-origin" || site == b"none")
}

fn parse_search(server: &Server<'_>, request: &Request) -> Option<(String, Range<i64>)> {
    let phrase = server.request_query_parameter(request, "text").ok()?;
    let phrase = String::from_utf8(decode_percent(phrase, PercentMode::Query).ok()?).ok()?;
    let second = |name, unbounded| match server.request_query_parameter(request, name) {
        Ok(second) => str::from_utf8(second).ok()?.parse().ok(),
        Err(_) => Some(unbounded),
    };
    let dates = second("from", i64::MIN)?..second("to", i64::MAX)?;
    (!phrase.is_empty()).then_some((phrase, dates))
}

/// Reads a place in the timeline, spelled like `1719843600.` and a photo's key.
fn parse_position(text: &[u8]) -> Option<(i64, Key)> {
    let (captured, key) = str::from_utf8(text).ok()?.split_once('.')?;
    Some((captured.parse().ok()?, parse_key(key.as_bytes())?))
}

fn write_photos(photos: &[(Key, i64)], body: &mut Vec<u8>) -> std::io::Result<()> {
    body.push(b'[');
    for (position, (key, captured)) in photos.iter().enumerate() {
        let comma = if position == 0 { "" } else { "," };
        write!(body, "{comma}{{\"key\":\"{}\",\"captured\":{captured}}}", Digits(*key))?;
    }
    body.push(b']');
    Ok(())
}

fn content_type(path: &str) -> &'static str {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("html") => "content-type: text/html; charset=utf-8",
        Some("css") => "content-type: text/css; charset=utf-8",
        Some("js") => "content-type: text/javascript; charset=utf-8",
        Some("jpg" | "jpeg") => "content-type: image/jpeg",
        Some("png") => "content-type: image/png",
        Some("webp") => "content-type: image/webp",
        _ => "content-type: application/octet-stream",
    }
}

fn refuse(server: &Server<'_>, request: Request) {
    finish(server.reply_error(request, HTTPStatus::FORBIDDEN, "this address serves only its own pages"));
}

fn fail(server: &Server<'_>, request: Request, error: &Failure) {
    eprintln!("Failed to answer a request: {error}");
    finish(server.reply_error(request, HTTPStatus::INTERNAL_ERROR, "the server failed to answer"));
}

/// Passes over browsers that left before their reply.
fn finish(reply: Result<(), Refused>) {
    if let Err(refused) = reply
        && refused.request.is_some()
    {
        eprintln!("Failed to reply: {refused}");
    }
}
