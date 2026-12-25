//! Answers the browsers of the home, and nobody else's.
//!
//! A photo library without accounts is protected only by where requests come from. Every request
//! must name the server by an address it knows, which stops websites that point their own names at
//! it, and all but the pages themselves must come from those pages. Everything else is refused
//! before it reaches the store.
//!
//! Searches and questions come in batches, each on a thread of its own, and everything else on the
//! main one. Each thread answers at a [`Desk`] of its own, whose memory is kept between requests.
//! A handler reads a [`Call`] and returns a [`Reply`] or a [`Problem`], and only the call's own
//! `reply` turns those into statuses and headers.
//!
//! File: server/routes.rs
//! Author: Ash Vardanian
//! Date: December 24, 2026

use std::net::IpAddr;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Mutex;

use serde::Serialize;
use ucall::{Batch, Deferred, HTTPStatus, PathRange, PercentMode, Refused, ReplyPart, Request, Server};
use ucall::{Status, Verb, decode_percent};

use crate::Failure;
use crate::files::Key;
use crate::library::{Area, Library, LibraryView, Limits, Original, Photo, Pinned, Preview};
use crate::places::PLACES;
use crate::question::Said;
use crate::reader::{Question, Reader};
use crate::search::Search;

/// The position of the client's folder among the served ones, with the photo folders after it.
const CLIENT: usize = 0;

/// How many bytes of a question are read, as every word may name one of many places.
const LONGEST_QUESTION: usize = 300;

/// The times an asker's clock may show, up to the year 6325, as calendars end with 9999.
const CLOCKS: Range<i64> = 0..1 << 37;

const JSON: &str = "content-type: application/json";
const JPEG: &str = "content-type: image/jpeg";
/// What the library answers changes with every scan and pin.
const NEVER: &str = "cache-control: no-store";
/// The pages are asked for again, as a newer server brings newer ones.
const REVALIDATED: &str = "cache-control: no-cache";
/// A photo's address names its contents, so what it answers never changes.
const FOREVER: &str = "cache-control: private, max-age=31536000, immutable";
/// Other websites can't even embed what they aren't allowed to read.
const OWN_PAGES_ONLY: &str = "cross-origin-resource-policy: same-origin";
/// Nor can they lay the pages under their own to borrow a click.
const NEVER_FRAMED: &str = "x-frame-options: DENY";

const NOTHING: Problem = Problem::Missing("nothing to show here");

/// Whose requests an address answers.
#[derive(Clone, Copy)]
enum Callers {
    /// Every page that names the server by a name it knows, as any website may link to it.
    Anyone,
    OwnPages,
}

/// What a request gets, which also decides how long browsers keep it.
enum Reply<'desk> {
    Json(&'desk [u8]),
    Preview(&'desk [u8]),
    /// A file of the client, by its path.
    Page(String),
    Original(Original),
}

/// Why a request gets nothing.
enum Problem {
    Foreign,
    Misspelled(&'static str),
    Missing(&'static str),
    Failed(Failure),
}

impl<Error: Into<Failure>> From<Error> for Problem {
    fn from(error: Error) -> Self {
        Problem::Failed(error.into())
    }
}

type Answer<'desk> = Result<Reply<'desk>, Problem>;

/// Lets in the requests that may be answered, and sends the files that leave after their reply.
struct Door<'home> {
    names: &'home [String],
    sending: Mutex<Vec<Pin<Box<Deferred<'static>>>>>,
}

impl Door<'_> {
    /// Takes a request that comes from where it may, and refuses any other.
    fn open<'door>(
        &'door self,
        server: &'door Server<'door>,
        request: Request,
        callers: Callers,
    ) -> Option<Call<'door>> {
        let door = self;
        let call = Call { door, server, request };
        let is_welcome = match callers {
            Callers::Anyone => call.is_addressed(),
            Callers::OwnPages => call.is_addressed() && call.is_from_own_pages(),
        };
        if is_welcome {
            return Some(call);
        }
        call.reply(Err(Problem::Foreign));
        None
    }

    /// Sends a file of a served folder, which leaves after this returns.
    fn send(&self, server: &Server<'_>, request: Request, file: &Original, caching: &str) -> Result<(), Refused> {
        let mut sending = self.sending.lock().unwrap();
        sending.retain(|sent| sent.status() == Err(Status::Deferred));
        let range = PathRange {
            directory: file.folder,
            path: file.path.as_str().into(),
            offset: 0,
            length: 0,
        };
        let headers = [content_type(&file.path), caching, OWN_PAGES_ONLY, NEVER_FRAMED].map(Into::into);
        let mut sent = Box::pin(Deferred::new());
        let parts = [ReplyPart::path(range)];
        let replied = server.reply_vectored(request, HTTPStatus::OK, &headers, &parts, sent.as_mut());
        sending.push(sent);
        match replied {
            Err(Refused {
                request: Some(request), ..
            }) => server.reply_error(request, HTTPStatus::NOT_FOUND, "no such file"),
            replied => replied,
        }
    }
}

/// A request that may be answered, until its reply takes it.
#[must_use = "a request without a reply keeps its browser waiting"]
struct Call<'door> {
    door: &'door Door<'door>,
    server: &'door Server<'door>,
    request: Request,
}

/// A parameter that can't be read, unlike a missing one.
struct Unreadable;

impl Call<'_> {
    /// Whether the browser asked for this server, as a hostile name can be made to lead here too.
    fn is_addressed(&self) -> bool {
        let Some(host) = self.header("host").and_then(|host| str::from_utf8(host).ok()) else {
            return false;
        };
        let name = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|digit| digit.is_ascii_digit()) => name,
            _ => host,
        };
        let address = name.trim_start_matches('[').trim_end_matches(']');
        address.parse::<IpAddr>().is_ok()
            || name.eq_ignore_ascii_case("localhost")
            || self.door.names.iter().any(|known| known.eq_ignore_ascii_case(name))
    }

    /// Whether a request for this server comes from its own pages, as far as the browser tells.
    fn is_from_own_pages(&self) -> bool {
        let is_own_origin = self.header("origin").is_none_or(|origin| {
            let host = origin.strip_prefix(b"http://").or(origin.strip_prefix(b"https://"));
            host.is_some() && host == self.header("host")
        });
        let site = self.header("sec-fetch-site");
        is_own_origin && site.is_none_or(|site| site == b"same-origin" || site == b"none")
    }

    fn header(&self, name: &str) -> Option<&[u8]> {
        self.server.request_header(&self.request, name).ok()
    }

    /// The photo in the address.
    fn photo(&self) -> Result<Key, Problem> {
        let digits = self.server.request_path_parameter(&self.request, "key").ok();
        digits.and_then(Key::parse).ok_or(NOTHING)
    }

    /// Reads a parameter, telling a missing one from one that can't be read.
    fn parameter<Value>(
        &self,
        name: &str,
        parse: impl FnOnce(&[u8]) -> Option<Value>,
    ) -> Result<Option<Value>, Unreadable> {
        match self.server.request_query_parameter(&self.request, name) {
            Ok(text) => parse(text).map(Some).ok_or(Unreadable),
            Err(_) => Ok(None),
        }
    }

    fn reply(self, answer: Answer<'_>) {
        let Call { door, server, request } = self;
        let content = |request, content_type: &str, caching: &str, body: &[u8]| {
            let headers = [content_type, caching, OWN_PAGES_ONLY].map(Into::into);
            server.reply_content(request, HTTPStatus::OK, &headers, body)
        };
        let replied = match answer {
            Ok(Reply::Json(body)) => content(request, JSON, NEVER, body),
            Ok(Reply::Preview(body)) => content(request, JPEG, FOREVER, body),
            Ok(Reply::Page(path)) => door.send(server, request, &Original { folder: CLIENT, path }, REVALIDATED),
            Ok(Reply::Original(Original { folder, path })) => {
                let folder = CLIENT + 1 + folder;
                door.send(server, request, &Original { folder, path }, FOREVER)
            }
            Err(Problem::Foreign) => {
                server.reply_error(request, HTTPStatus::FORBIDDEN, "this address serves only its own pages")
            }
            Err(Problem::Misspelled(message)) => server.reply_error(request, HTTPStatus::BAD_REQUEST, message),
            Err(Problem::Missing(message)) => server.reply_error(request, HTTPStatus::NOT_FOUND, message),
            Err(Problem::Failed(error)) => {
                eprintln!("Failed to answer a request: {error}");
                server.reply_error(request, HTTPStatus::INTERNAL_ERROR, "the server failed to answer")
            }
        };
        // Browsers that left before their reply are nothing to report.
        if let Err(refused) = replied
            && refused.request.is_some()
        {
            eprintln!("Failed to reply: {refused}");
        }
    }
}

/// What a search asks for.
struct Conditions {
    looks: String,
    area: Option<Area>,
    dates: Option<Range<i64>>,
}

/// Reads the conditions of a search, of which there must be one.
fn read_conditions(call: &Call<'_>) -> Result<Conditions, Unreadable> {
    let looks = call.parameter("text", parse_text)?.unwrap_or_default();
    let place = call.parameter("place", parse_text)?;
    let area = match (place, call.parameter("within", parse_distance)?) {
        (None, None) => None,
        (None, Some(_)) => return Err(Unreadable),
        (Some(place), None) => Some(Area::Named(place)),
        (Some(place), Some(kilometers)) => Some(Area::Around {
            center: PLACES.position(&place).ok_or(Unreadable)?,
            kilometers,
        }),
    };
    let dates = match (
        call.parameter("from", parse_second)?,
        call.parameter("to", parse_second)?,
    ) {
        (None, None) => None,
        (from, to) => Some(from.unwrap_or(i64::MIN)..to.unwrap_or(i64::MAX)),
    };
    if looks.is_empty() && area.is_none() && dates.is_none() {
        return Err(Unreadable);
    }
    Ok(Conditions { looks, area, dates })
}

fn read_question(call: &Call<'_>) -> Result<Question, Unreadable> {
    let text = call.parameter("text", parse_text)?.ok_or(Unreadable)?;
    let now = call.parameter("now", parse_second)?.ok_or(Unreadable)?;
    if text.len() > LONGEST_QUESTION || !CLOCKS.contains(&now) {
        return Err(Unreadable);
    }
    Ok(Question { text, now })
}

fn parse_text(text: &[u8]) -> Option<String> {
    String::from_utf8(decode_percent(text, PercentMode::Query).ok()?).ok()
}

fn parse_distance(text: &[u8]) -> Option<f64> {
    let kilometers = parse_text(text)?.parse().ok();
    kilometers.filter(|kilometers: &f64| kilometers.is_finite() && *kilometers > 0.0)
}

fn parse_second(text: &[u8]) -> Option<i64> {
    str::from_utf8(text).ok()?.parse().ok()
}

/// Reads a place in the timeline, spelled as seconds since 1970, a dot and a photo's key.
fn parse_position(text: &[u8]) -> Option<Photo> {
    let (captured, key) = str::from_utf8(text).ok()?.split_once('.')?;
    Some(Photo {
        captured: captured.parse().ok()?,
        key: Key::parse(key.as_bytes())?,
    })
}

/// What one thread answers with.
struct Desk<'home> {
    library: LibraryView<'home>,
    search: &'home Search,
    /// What splits questions, or nothing to do so by fixed rules.
    reader: Option<&'home Reader<'home>>,
    embeddings: uform::Arena<'static>,
    matches: usearch::Arena<'static>,
    body: Vec<u8>,
}

type Handler<'home> = for<'desk> fn(&'desk mut Desk<'home>, &Call<'_>) -> Answer<'desk>;
type BatchHandler<'home> = fn(&mut Desk<'home>, Vec<Call<'_>>);

impl<'home> Desk<'home> {
    const ROUTES: [(Callers, Verb, &'static str, Handler<'home>); 13] = [
        (Callers::Anyone, Verb::Get, "/", Desk::page),
        (Callers::Anyone, Verb::Get, "/{*path}", Desk::page),
        (Callers::OwnPages, Verb::Get, "/api/status", Desk::status),
        (Callers::OwnPages, Verb::Get, "/api/timeline", Desk::timeline),
        (Callers::OwnPages, Verb::Get, "/api/similar/{key}", Desk::similar),
        (Callers::OwnPages, Verb::Get, "/api/photos/{key}", Desk::photo),
        (Callers::OwnPages, Verb::Get, "/api/board", Desk::board),
        (Callers::OwnPages, Verb::Put, "/api/board/{key}", Desk::pin),
        (Callers::OwnPages, Verb::Delete, "/api/board/{key}", Desk::unpin),
        (Callers::OwnPages, Verb::Get, "/api/board/surprise", Desk::surprise),
        (Callers::OwnPages, Verb::Get, "/media/{key}/grid", Desk::grid),
        (Callers::OwnPages, Verb::Get, "/media/{key}/screen", Desk::screen),
        (Callers::OwnPages, Verb::Get, "/media/{key}/original", Desk::original),
    ];

    fn page(&mut self, call: &Call<'_>) -> Answer<'_> {
        let path = call.server.request_path_parameter(&call.request, "path");
        let path = str::from_utf8(path.unwrap_or(b"index.html"));
        path.map(|path| Reply::Page(path.to_string()))
            .map_err(|_| Problem::Missing("no such page"))
    }

    fn status(&mut self, _: &Call<'_>) -> Answer<'_> {
        write_json(&mut self.body, &self.library.summarize())
    }

    fn timeline(&mut self, call: &Call<'_>) -> Answer<'_> {
        let before = call.parameter("before", parse_position);
        let before = before.map_err(|Unreadable| Problem::Misspelled("nothing to show here"))?;
        write_json(&mut self.body, &self.library.timeline(before)?)
    }

    /// Lists the photos closest to one, itself first.
    fn similar(&mut self, call: &Call<'_>) -> Answer<'_> {
        let embedding = self.library.embedding(call.photo()?)?.ok_or(NOTHING)?;
        let limits = Limits::default();
        let closest = self
            .search
            .closest(&embedding, &limits, &self.library, &mut self.matches)?;
        write_json(&mut self.body, &closest)
    }

    /// Answers everything stored about a photo.
    fn photo(&mut self, call: &Call<'_>) -> Answer<'_> {
        let details = self.library.details(call.photo()?)?;
        details.map(Reply::Json).ok_or(NOTHING)
    }

    /// Lists the pinned photos in the order they were pinned.
    fn board(&mut self, _: &Call<'_>) -> Answer<'_> {
        write_json(&mut self.body, &self.library.board()?)
    }

    /// Pins a photo, and lists the board it is now on.
    fn pin(&mut self, call: &Call<'_>) -> Answer<'_> {
        match self.library.pin(call.photo()?)? {
            Pinned::OnBoard => self.board(call),
            Pinned::NotShown => Err(NOTHING),
        }
    }

    /// Unpins a photo, and lists the board without it.
    fn unpin(&mut self, call: &Call<'_>) -> Answer<'_> {
        self.library.unpin(call.photo()?)?;
        self.board(call)
    }

    /// Lists random photos, for a screen nobody is using.
    fn surprise(&mut self, _: &Call<'_>) -> Answer<'_> {
        write_json(&mut self.body, &self.library.surprise()?)
    }

    fn grid(&mut self, call: &Call<'_>) -> Answer<'_> {
        let preview = self.library.preview(call.photo()?, Preview::Grid)?;
        preview.map(Reply::Preview).ok_or(NOTHING)
    }

    fn screen(&mut self, call: &Call<'_>) -> Answer<'_> {
        let preview = self.library.preview(call.photo()?, Preview::Screen)?;
        preview.map(Reply::Preview).ok_or(NOTHING)
    }

    /// Sends a photo's own file from the folder it lives in.
    fn original(&mut self, call: &Call<'_>) -> Answer<'_> {
        let missing = || Problem::Missing("no such photo");
        let photo = call.photo().map_err(|_| missing())?;
        let original = self.library.original(photo)?;
        original.map(Reply::Original).ok_or_else(missing)
    }

    /// Embeds the phrases of several browsers together, then answers each.
    fn search(&mut self, calls: Vec<Call<'_>>) {
        let searches = read_each(calls, |call| {
            let conditions = read_conditions(call);
            let conditions = conditions.map_err(|Unreadable| Problem::Misspelled("nothing to search for"))?;
            let limits = self.library.limits(conditions.dates, conditions.area.as_ref())?;
            Ok((conditions.looks, limits))
        });
        let (newest, matching): (Vec<_>, Vec<_>) = searches.into_iter().partition(|(_, (looks, _))| looks.is_empty());
        for (call, (_, limits)) in newest {
            call.reply(write_json(&mut self.body, &self.library.newest(&limits)));
        }
        if matching.is_empty() {
            return;
        }

        let phrases = matching.iter().map(|(_, (looks, _))| looks.as_str());
        let embeddings = match self.search.encoder.embed_phrases(phrases, &mut self.embeddings) {
            Ok(embeddings) => embeddings,
            Err(error) => {
                let error = error.to_string();
                return matching
                    .into_iter()
                    .for_each(|(call, _)| call.reply(Err(error.as_str().into())));
            }
        };
        for ((call, (_, limits)), embedding) in matching.into_iter().zip(embeddings) {
            let closest = self
                .search
                .closest(embedding, &limits, &self.library, &mut self.matches);
            let answer = closest
                .map_err(Problem::from)
                .and_then(|photos| write_json(&mut self.body, &photos));
            call.reply(answer);
        }
    }

    /// Splits questions into what to match by looks, and the places and dates to search within.
    fn question(&mut self, calls: Vec<Call<'_>>) {
        let read =
            |call: &Call<'_>| read_question(call).map_err(|Unreadable| Problem::Misspelled("no question to read"));
        let (calls, questions): (Vec<_>, Vec<_>) = read_each(calls, read).into_iter().unzip();
        if calls.is_empty() {
            return;
        }
        let said = self.reader.map(|reader| reader.read(&questions)).transpose();
        let said = said.unwrap_or_else(|error| {
            eprintln!("Matching questions by looks alone, as the model can't be asked: {error}");
            None
        });
        let mut said = said.unwrap_or_default().into_iter();
        for (call, question) in calls.into_iter().zip(questions) {
            let said = said.next().flatten().unwrap_or_else(|| Said {
                looks: question.text,
                ..Said::default()
            });
            let taken = self.library.count_places(&said.seconds());
            let answer = taken
                .map_err(Problem::from)
                .and_then(|taken| write_json(&mut self.body, &said.read(&taken)));
            call.reply(answer);
        }
    }
}

/// Pairs calls with what they ask for, answering those that can't be read.
fn read_each<'door, Asked>(
    calls: Vec<Call<'door>>,
    mut read: impl FnMut(&Call<'_>) -> Result<Asked, Problem>,
) -> Vec<(Call<'door>, Asked)> {
    let mut asked = Vec::with_capacity(calls.len());
    for call in calls {
        match read(&call) {
            Ok(asks) => asked.push((call, asks)),
            Err(problem) => call.reply(Err(problem)),
        }
    }
    asked
}

fn write_json<'desk>(body: &'desk mut Vec<u8>, answer: &impl Serialize) -> Answer<'desk> {
    body.clear();
    serde_json::to_writer(&mut *body, answer)?;
    Ok(Reply::Json(body))
}

/// Every address of the server, and the desks of the threads answering them.
///
/// Each desk is one thread's own, and locked only because `ucall` wants handlers that threads could share.
pub struct Routes<'home> {
    door: Door<'home>,
    main: Mutex<Desk<'home>>,
    searches: Mutex<Desk<'home>>,
    questions: Mutex<Desk<'home>>,
}

impl<'home> Routes<'home> {
    /// Serves browsers that address the server by its IP address, as `localhost` or by one of `names`.
    pub fn new(
        library: &'home Library,
        search: &'home Search,
        reader: Option<&'home Reader<'home>>,
        names: &'home [String],
    ) -> Result<Self, Failure> {
        let desk = || {
            Ok::<_, Failure>(Mutex::new(Desk {
                library: library.view()?,
                search,
                reader,
                embeddings: uform::Arena::new()?,
                matches: usearch::Arena::new()?,
                body: Vec::new(),
            }))
        };
        let sending = Mutex::default();
        Ok(Routes {
            door: Door { names, sending },
            main: desk()?,
            searches: desk()?,
            questions: desk()?,
        })
    }

    /// The handlers of the main thread, each with its address.
    pub fn handlers(&self) -> impl Iterator<Item = (Verb, &'static str, impl Fn(&Server<'_>, Request) + Sync)> {
        Desk::ROUTES.into_iter().map(move |(callers, verb, path, handle)| {
            let handler = move |server: &Server<'_>, request: Request| {
                if let Some(call) = self.door.open(server, request, callers) {
                    let mut desk = self.main.lock().unwrap();
                    let answer = handle(&mut desk, &call);
                    call.reply(answer);
                }
            };
            (verb, path, handler)
        })
    }

    /// The handlers that take several requests at once, each on a thread of its own.
    pub fn batch_handlers(&self) -> [(&'static str, impl Fn(&Server<'_>, Batch<'_>) + Sync); 2] {
        let routes: [(_, _, BatchHandler<'home>); 2] = [
            ("/api/search", &self.searches, Desk::search),
            ("/api/question", &self.questions, Desk::question),
        ];
        routes.map(|(path, desk, handle)| {
            let handler = move |server: &Server<'_>, batch: Batch<'_>| {
                let calls = batch.filter_map(|request| self.door.open(server, request, Callers::OwnPages));
                handle(&mut desk.lock().unwrap(), calls.collect());
            };
            (path, handler)
        })
    }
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
        Some("heic") => "content-type: image/heic",
        Some("heif") => "content-type: image/heif",
        Some("woff2") => "content-type: font/woff2",
        _ => "content-type: application/octet-stream",
    }
}
