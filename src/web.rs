mod blocks;
mod site;
mod style;

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use pulldown_cmark::{CodeBlockKind, CowStr, Event, Tag, TagEnd, html};
use pulldown_cmark_escape::{escape_href, escape_html};

use self::blocks::{DIAGRAM_PREFIX, Diagrams};
use self::site::{Kind, Site};
use crate::document::{events, fence_language, video_source_range};
use crate::theme::Palette;
use crate::video::video_type;
use crate::watch::{DEBOUNCE, watch_file};

/// Fixed, so a bookmark on a phone keeps working.
pub const DEFAULT_PORT: u16 = 4747;

/// Runs only the server's own script, so raw HTML in a Markdown file cannot run code in the
/// reader's browser, and lets the page reach only this server, as the terminal view shows local
/// pictures only. `default-src` does not govern the last three directives, so each closes on its
/// own: a raw form that posts to another site, a `<base>` that moves every link, and a frame on
/// another site.
const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     font-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; form-action 'none'; base-uri 'none'; \
     frame-ancestors 'none'";

/// A reader can open a picture on its own, and an SVG opened that way is a document that could
/// run its own script with this server's origin, so every served file runs in a sandbox.
const FILE_POLICY: &str = "default-src 'none'; sandbox";

/// A drawn diagram styles itself from within, which only a picture may do, and runs no script.
const DIAGRAM_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";

/// Fetches the page again on each save and swaps it in where the reader is.
const LIVE_SCRIPT: &str = include_str!("live.js");

/// A few readers on a few devices need one stream each, and every stream holds a thread and a file
/// descriptor for as long as its page stays open.
const MAX_EVENT_STREAMS: usize = 16;
/// How often an idle event stream checks that its reader is still there, so a closed page frees
/// its place without waiting for the next save.
const READER_CHECK: Duration = Duration::from_secs(1);

/// What every request thread shares.
#[derive(Debug)]
struct Served {
    site: Site,
    open_streams: AtomicUsize,
    diagrams: Diagrams,
    /// The page design in the colours of the theme of the config file.
    stylesheet: String,
}

impl Served {
    fn new(file: &Path, palette: &Palette) -> io::Result<Self> {
        Ok(Self {
            site: Site::of(file)?,
            open_streams: AtomicUsize::default(),
            diagrams: Diagrams::new(style::diagram_theme(palette)),
            stylesheet: style::stylesheet(palette),
        })
    }
}

/// Gives back a place among the open event streams when its stream ends, however it ends.
struct Place<'a>(&'a AtomicUsize);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Browsers send a request head of a few hundred bytes, so a longer one is cut off and refused
/// rather than buffered without end.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
/// Browsers open spare connections and leave them silent, and a client can stop reading a page,
/// and each holds a thread until this ends.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_RETRY_PAUSE: Duration = Duration::from_millis(100);

/// `announce` receives the bound port once the socket listens, which differs from `port` when
/// `port` is 0.
pub fn serve(
    file: &Path,
    port: u16,
    palette: &Palette,
    announce: impl FnOnce(u16),
) -> io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    let served = Arc::new(Served::new(file, palette)?);
    announce(listener.local_addr()?.port());
    for connection in listener.incoming() {
        // A failed accept, such as a client that left before it was accepted, ends only that
        // connection and never the server. Out of file descriptors, every accept fails at once
        // until a connection closes, so the pause keeps that from spinning the processor.
        let stream = match connection {
            Ok(stream) => stream,
            Err(error) => {
                log(format_args!("cannot accept a connection: {error}"));
                thread::sleep(ACCEPT_RETRY_PAUSE);
                continue;
            }
        };
        let served = Arc::clone(&served);
        let spawned = thread::Builder::new().spawn(move || {
            if let Err(error) = answer(stream, &served) {
                log(format_args!("cannot answer a request: {error}"));
            }
        });
        if let Err(error) = spawned {
            log(format_args!("cannot start a thread for a request: {error}"));
        }
    }
    Ok(())
}

fn answer(mut stream: TcpStream, served: &Served) -> io::Result<()> {
    stream.set_write_timeout(Some(STALL_TIMEOUT))?;
    let Some(head) = read_head(&mut stream, Instant::now() + STALL_TIMEOUT)? else {
        return Ok(());
    };
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    if !matches!(request.parse(&head), Ok(httparse::Status::Complete(_))) {
        return respond(&mut stream, "400 Bad Request", &[], b"Bad request");
    }
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .and_then(|header| std::str::from_utf8(header.value).ok())
    };
    if !header("host").is_some_and(is_local_name) {
        return respond(&mut stream, "403 Forbidden", &[], b"Forbidden");
    }
    if request.method != Some("GET") {
        return respond(&mut stream, "404 Not Found", &[], b"Not found");
    }
    let Some(path) = request.path else {
        return respond(&mut stream, "400 Bad Request", &[], b"Bad request");
    };
    if let Some(font) = style::font(path) {
        return respond(&mut stream, "200 OK", &[("Content-Type", "font/ttf")], font);
    }
    match path {
        "/live.js" => respond(
            &mut stream,
            "200 OK",
            &[("Content-Type", "text/javascript; charset=utf-8")],
            LIVE_SCRIPT.as_bytes(),
        ),
        "/style.css" => respond(
            &mut stream,
            "200 OK",
            &[("Content-Type", "text/css; charset=utf-8")],
            served.stylesheet.as_bytes(),
        ),
        path if path == "/events" || path.starts_with("/events?") => {
            let page = path.strip_prefix("/events?").unwrap_or("/");
            match served.site.file(page) {
                Some((path, Kind::Page, _)) => {
                    send_events(&mut stream, &served.open_streams, &path)
                }
                _ => respond(&mut stream, "404 Not Found", &[], b"Not found"),
            }
        }
        _ if path.starts_with(DIAGRAM_PREFIX) => {
            let svg = path
                .strip_prefix(DIAGRAM_PREFIX)
                .and_then(|rest| rest.strip_suffix(".svg"))
                .and_then(|name| served.diagrams.svg(name, &served.site));
            match svg {
                Some(svg) => respond(
                    &mut stream,
                    "200 OK",
                    &[
                        ("Content-Type", "image/svg+xml"),
                        ("Content-Security-Policy", DIAGRAM_POLICY),
                    ],
                    svg.as_bytes(),
                ),
                None => respond(&mut stream, "404 Not Found", &[], b"Not found"),
            }
        }
        _ => match served.site.file(path) {
            Some((file, Kind::Page, opened)) => answer_page(&mut stream, served, &file, opened),
            Some((_, Kind::Media(kind), opened)) => {
                send_file(&mut stream, opened, kind, header("range"))
            }
            None => respond(&mut stream, "404 Not Found", &[], b"Not found"),
        },
    }
}

fn answer_page(
    stream: &mut TcpStream,
    served: &Served,
    file: &Path,
    opened: File,
) -> io::Result<()> {
    match io::read_to_string(opened) {
        Ok(markdown) => respond(
            stream,
            "200 OK",
            &[
                ("Content-Type", "text/html; charset=utf-8"),
                ("Content-Security-Policy", PAGE_POLICY),
            ],
            page(served, file, &markdown).as_bytes(),
        ),
        Err(error) => {
            log(format_args!("cannot read {}: {error}", file.display()));
            respond(
                stream,
                "500 Internal Server Error",
                &[],
                b"Cannot read the file",
            )
        }
    }
}

/// Sends a picture or a video from the disk, whole or in the one byte range the browser asks for.
fn send_file(
    stream: &mut TcpStream,
    mut opened: File,
    kind: &str,
    range: Option<&str>,
) -> io::Result<()> {
    let size = opened.metadata()?.len();
    let mut headers = vec![
        ("Content-Type", kind.to_owned()),
        ("Content-Security-Policy", FILE_POLICY.to_owned()),
        ("Accept-Ranges", "bytes".to_owned()),
    ];
    let (status, start, length) = match range.map_or(Wanted::Whole, |range| wanted(range, size)) {
        Wanted::Whole => ("200 OK", 0, size),
        Wanted::Part(start, end) => {
            headers.push(("Content-Range", format!("bytes {start}-{end}/{size}")));
            ("206 Partial Content", start, end - start + 1)
        }
        Wanted::Outside => {
            headers.push(("Content-Range", format!("bytes */{size}")));
            ("416 Range Not Satisfiable", 0, 0)
        }
    };
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    write_head(stream, status, &headers, length)?;
    opened.seek(SeekFrom::Start(start))?;
    io::copy(&mut opened.take(length), stream)?;
    stream.flush()
}

/// The part of a file a `Range` header asks for.
#[derive(Debug, PartialEq, Eq)]
enum Wanted {
    Whole,
    /// The first and the last byte, both inside the file.
    Part(u64, u64),
    Outside,
}

/// Reads one byte range of `size` bytes. A header with several ranges or a malformed one asks
/// for the whole file, which HTTP allows, because a browser asks for one range at a time.
fn wanted(range: &str, size: u64) -> Wanted {
    let Some((first, last)) = range
        .trim()
        .strip_prefix("bytes=")
        .and_then(|ranges| ranges.split_once('-'))
    else {
        return Wanted::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    match (first.parse::<u64>(), last.parse::<u64>()) {
        (Ok(start), _) if start >= size => Wanted::Outside,
        (Ok(start), Ok(end)) if end >= start => Wanted::Part(start, end.min(size - 1)),
        (Ok(start), Err(_)) if last.is_empty() => Wanted::Part(start, size - 1),
        (Err(_), Ok(0)) if first.is_empty() => Wanted::Outside,
        (Err(_), Ok(count)) if first.is_empty() && size > 0 => {
            Wanted::Part(size - count.min(size), size - 1)
        }
        (Err(_), Ok(_)) if first.is_empty() => Wanted::Outside,
        _ => Wanted::Whole,
    }
}

/// Holds the connection open and sends one `reload` event per save, until the reader leaves.
fn send_events(stream: &mut TcpStream, open: &AtomicUsize, file: &Path) -> io::Result<()> {
    if open.fetch_add(1, Ordering::SeqCst) >= MAX_EVENT_STREAMS {
        open.fetch_sub(1, Ordering::SeqCst);
        return respond(
            stream,
            "503 Service Unavailable",
            &[],
            b"Too many open pages",
        );
    }
    let _place = Place(open);
    let (sender, saves) = mpsc::sync_channel(1);
    let watched = file.display().to_string();
    let _watch = match watch_file(file, DEBOUNCE, move |change| match change {
        Ok(()) => {
            let _ = sender.try_send(());
        }
        Err(error) => log(format_args!("cannot watch {watched}: {error}")),
    }) {
        Ok(watch) => watch,
        Err(error) => {
            log(format_args!("cannot watch {}: {error}", file.display()));
            return respond(
                stream,
                "503 Service Unavailable",
                &[],
                b"Cannot watch the page",
            );
        }
    };
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\
          X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
    )?;
    stream.flush()?;
    loop {
        match saves.recv_timeout(READER_CHECK) {
            Ok(()) => {
                stream.write_all(b"data: reload\n\n")?;
                stream.flush()?;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if reader_left(stream)? => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// A browser sends nothing on an event stream after its request, so the end of the stream and a
/// stray byte both end it. A check for the end alone would let a client that sends one byte and
/// closes hold its place for ever.
fn reader_left(stream: &TcpStream) -> io::Result<bool> {
    stream.set_nonblocking(true)?;
    let peeked = stream.peek(&mut [0; 1]);
    stream.set_nonblocking(false)?;
    match peeked {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reads up to the blank line that ends a request head. `None` means the client closed, fell
/// silent or ran past the deadline first, which leaves nobody to answer.
fn read_head(stream: &mut TcpStream, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::new();
    let mut chunk = [0; 2048];
    while head.len() < MAX_HEAD_BYTES {
        // A timeout per read restarts with each byte, so the time left to the deadline is the
        // timeout of the next read.
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(left))?;
        let read = match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(read) => read,
            Err(error) if is_silence(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        // Only the new bytes and the three before them can complete the blank line, so a client
        // that sends one byte at a time costs no rescan of the whole head.
        let scan_from = head.len().saturating_sub(3);
        head.extend_from_slice(&chunk[..read]);
        if head[scan_from..]
            .windows(4)
            .any(|window| window == b"\r\n\r\n")
        {
            break;
        }
    }
    Ok(Some(head))
}

fn is_silence(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Answers once and closes, so no request ever waits behind another on one connection.
fn respond(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    write_head(stream, status, headers, body.len() as u64)?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_head(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(&str, &str)],
    length: u64,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nX-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n"
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())
}

/// Admits a browser that reached the server by an IP address, `localhost` or an mDNS `.local`
/// name. A DNS rebinding arrives under a domain name its attacker controls, which none of these
/// is.
fn is_local_name(host: &str) -> bool {
    let name = host_name(host).to_ascii_lowercase();
    name == "localhost" || name.ends_with(".local") || name.parse::<IpAddr>().is_ok()
}

fn host_name(host: &str) -> &str {
    match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(bracketed),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    }
}

/// The page for a Markdown `file`, with each picture and link that names a file the server answers
/// for pointed at that file's address, each video as a player, code in colour, maths as text and
/// each Mermaid block as a picture.
fn page(served: &Served, file: &Path, markdown: &str) -> String {
    served.site.mark_shown(file);
    let title = file
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let base = file.parent().unwrap_or(Path::new("/"));
    let mut out = String::from(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <link rel=\"stylesheet\" href=\"/style.css\">\n\
         <script src=\"/live.js\" defer></script>\n<title>",
    );
    // A String never refuses a write, so the result carries no error.
    let _ = escape_html(&mut out, &title);
    out.push_str("</title>\n</head>\n<body>\n");
    html::push_html(
        &mut out,
        page_events(served, file, base, markdown).into_iter(),
    );
    out.push_str("</body>\n</html>\n");
    out
}

/// CommonMark can split one HTML video across inline tags or block lines.
fn web_events(markdown: &str) -> impl Iterator<Item = Event<'_>> {
    let mut events = events(markdown).map(|(event, _)| event).peekable();
    std::iter::from_fn(move || {
        let first = events.next()?;
        let (Event::Html(raw) | Event::InlineHtml(raw)) = &first else {
            return Some(first);
        };
        if !raw
            .trim_start()
            .get(..6)
            .is_some_and(|head| head.eq_ignore_ascii_case("<video"))
        {
            return Some(first);
        }
        let mut element = raw.to_string();
        while !element
            .trim_end()
            .as_bytes()
            .last_chunk::<8>()
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b"</video>"))
        {
            match events.peek() {
                Some(Event::Html(tag) | Event::InlineHtml(tag)) => element.push_str(tag),
                Some(Event::SoftBreak) => element.push('\n'),
                _ => break,
            }
            events.next();
        }
        Some(if matches!(first, Event::Html(_)) {
            Event::Html(element.into())
        } else {
            Event::InlineHtml(element.into())
        })
    })
}

fn reference<'a>(event: &'a Event<'_>) -> Option<&'a str> {
    match event {
        Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => Some(dest_url),
        Event::Html(raw) | Event::InlineHtml(raw) => Some(&raw[video_source_range(raw)?]),
        _ => None,
    }
}

fn page_events<'a>(served: &Served, file: &Path, base: &Path, markdown: &'a str) -> Vec<Event<'a>> {
    let site = &served.site;
    let mut diagrams = served.diagrams.redraw(file, markdown);
    let mut table = blocks::Table::default();
    let mut out = Vec::new();
    let mut parser = web_events(markdown);
    let mut heading_start = None;
    let mut anchors: HashMap<String, usize> = HashMap::new();
    while let Some(event) = parser.next() {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                heading_start = Some(out.len());
                out.push(event);
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(start) = heading_start.take() {
                    let mut text = String::new();
                    for inner in &out[start + 1..] {
                        match inner {
                            Event::Text(value) | Event::Code(value) => text.push_str(value),
                            Event::SoftBreak | Event::HardBreak => text.push(' '),
                            _ => {}
                        }
                    }
                    let base = crate::heading_anchor(&text);
                    let mut anchor = base.clone();
                    if anchors.contains_key(&base) {
                        let mut suffix = anchors[&base];
                        loop {
                            suffix += 1;
                            anchor = format!("{base}-{suffix}");
                            if !anchors.contains_key(&anchor) {
                                break;
                            }
                        }
                        anchors.insert(base, suffix);
                    }
                    anchors.insert(anchor.clone(), 0);
                    if let Event::Start(Tag::Heading { id, .. }) = &mut out[start] {
                        *id = Some(anchor.into());
                    }
                }
                out.push(event);
            }
            Event::Html(ref raw) | Event::InlineHtml(ref raw) => {
                if let Some(range) = video_source_range(raw)
                    && let Some(address) = site.address(base, &raw[range.clone()])
                    && video_type(Path::new(&address)).is_some()
                {
                    let mut element = raw.to_string();
                    element.replace_range(range, &address);
                    out.push(Event::Html(element.into()));
                } else {
                    out.push(event);
                }
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => match site.address(base, &dest_url) {
                Some(address) if video_type(Path::new(&address)).is_some() => {
                    let mut alt = String::new();
                    for inner in parser.by_ref() {
                        match inner {
                            Event::End(TagEnd::Image) => break,
                            Event::Text(text) | Event::Code(text) => alt.push_str(&text),
                            _ => {}
                        }
                    }
                    out.push(Event::Html(video_player(&address, &alt).into()));
                }
                found => out.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url: found.map_or(dest_url, CowStr::from),
                    title,
                    id,
                })),
            },
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let (target, fragment) = dest_url
                    .split_once('#')
                    .map_or((&*dest_url, None), |(target, fragment)| {
                        (target, Some(fragment))
                    });
                let found = match (site.address(base, target), fragment) {
                    (Some(address), Some(fragment)) => Some(format!("{address}#{fragment}")),
                    (address, _) => address,
                };
                out.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url: found.map_or(dest_url, CowStr::from),
                    title,
                    id,
                }));
            }
            Event::Start(Tag::Table(alignments)) => {
                table = blocks::Table::new(&alignments);
                out.push(Event::Html("<div class=\"table-scroll\">".into()));
                out.push(Event::Start(Tag::Table(alignments)));
            }
            Event::End(TagEnd::Table) => {
                out.push(Event::End(TagEnd::Table));
                out.push(Event::Html("</div>".into()));
            }
            Event::Start(Tag::TableHead) => {
                table.start_head();
                out.push(Event::Start(Tag::TableHead));
            }
            Event::End(TagEnd::TableHead) => {
                table.end_head();
                out.push(Event::End(TagEnd::TableHead));
            }
            Event::Start(Tag::TableRow) => {
                table.start_row();
                out.push(Event::Start(Tag::TableRow));
            }
            // The writer would align a cell with a style attribute, which the policy refuses.
            Event::Start(Tag::TableCell) => out.push(Event::Html(table.start_cell().into())),
            Event::End(TagEnd::TableCell) => out.push(Event::Html(table.end_cell().into())),
            Event::InlineMath(latex) => {
                out.push(Event::InlineHtml(blocks::inline_math(&latex).into()))
            }
            Event::DisplayMath(latex) => {
                out.push(Event::InlineHtml(blocks::display_math(&latex).into()));
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let mut source = String::new();
                for inner in parser.by_ref() {
                    match inner {
                        Event::End(TagEnd::CodeBlock) => break,
                        Event::Text(text) => source.push_str(&text),
                        _ => {}
                    }
                }
                let language = match &kind {
                    CodeBlockKind::Fenced(info) => fence_language(info),
                    CodeBlockKind::Indented => "",
                };
                let drawn = if language == "mermaid" {
                    diagrams.block(&source)
                } else {
                    blocks::code(&source, language)
                };
                match drawn {
                    Some(html) => out.push(Event::Html(html.into())),
                    None => out.extend([
                        Event::Start(Tag::CodeBlock(kind)),
                        Event::Text(source.into()),
                        Event::End(TagEnd::CodeBlock),
                    ]),
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn video_player(address: &str, alt: &str) -> String {
    let mut player = String::from("<video controls preload=\"metadata\" src=\"");
    // A String never refuses a write, so the results carry no error.
    let _ = escape_href(&mut player, address);
    player.push_str("\" title=\"");
    let _ = escape_html(&mut player, alt);
    player.push_str("\"></video>");
    player
}

/// A closed stderr, as a closed terminal leaves, must not stop the server, and `eprintln!` panics
/// on one.
fn log(message: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "mdlive: {message}");
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Wanted, read_head, wanted};

    /// A client that sends its request head one byte at a time is cut off at the deadline.
    ///
    /// Why it matters: each byte would restart a timeout per read, so a few slow clients could
    /// hold every file descriptor of the server for hours.
    #[test]
    fn cuts_off_a_request_head_that_arrives_too_slowly() {
        // Given: a client that sends a byte every 50 ms for two seconds and never ends its head
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            for _ in 0..40 {
                if stream.write_all(b"x").is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();

        // When: the server reads the head with 300 ms to go
        let started = Instant::now();
        let head = read_head(&mut stream, started + Duration::from_millis(300)).unwrap();

        // Then: it gives up near the deadline, with nothing to answer
        assert!(head.is_none(), "{head:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        drop(stream);
        client.join().unwrap();
    }

    /// Reads the one byte range a browser asks for, and asks for the whole file when the header
    /// is anything else.
    ///
    /// Why it matters: a wrong range plays the wrong part of a video, and an error on a header
    /// some client sends would leave that client with no file at all.
    #[test]
    fn reads_one_byte_range_and_falls_back_to_the_whole_file() {
        for (header, size, expected) in [
            ("bytes=0-0", 10, Wanted::Part(0, 0)),
            ("bytes=-20", 10, Wanted::Part(0, 9)),
            ("bytes=-0", 10, Wanted::Outside),
            ("bytes=0-", 0, Wanted::Outside),
            ("bytes=0-1,4-5", 10, Wanted::Whole),
            ("bytes=5-2", 10, Wanted::Whole),
            ("items=0-1", 10, Wanted::Whole),
            ("bytes=x-1", 10, Wanted::Whole),
        ] {
            assert_eq!(wanted(header, size), expected, "{header} of {size}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod sharing_tests {
    use super::*;
    use crate::theme::ROSE_PINE;
    use std::fs;

    /// Withdraws media after its chapter is removed from the starting page.
    /// Given a rendered chapter with a local picture.
    /// When the starting page drops the link to that chapter.
    /// Then the server stops resolving the picture for requests.
    /// Why it matters: a direct media address must follow the current sharing decision.
    #[test]
    fn withdraws_media_in_a_removed_chapter() {
        // Given: two pages that have both been shown
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let entry = root.join("entry.md");
        let chapter = root.join("chapter.md");
        fs::write(&entry, "[Chapter](chapter.md)").unwrap();
        fs::write(&chapter, "![Chart](chart.png)").unwrap();
        fs::write(root.join("chart.png"), b"Chart").unwrap();
        let served = Served::new(&entry, &ROSE_PINE).unwrap();
        for file in [&entry, &chapter] {
            page(&served, file, &fs::read_to_string(file).unwrap());
        }
        assert!(served.site.file("/chart.png").is_some());

        // When: the author saves the starting page without the chapter
        fs::write(&entry, "# Index").unwrap();

        // Then: the picture has no address on the site
        assert!(served.site.file("/chart.png").is_none());
    }

    /// Keeps the selected directory across renames and accepts ordinary editor saves.
    /// Given a served directory that moves while a preview is running.
    /// When the original directory name is reused and the selected page is saved.
    /// Then the reader sees the save in the selected directory.
    /// Why it matters: a pathname can later belong to a different project.
    #[test]
    fn keeps_the_selected_directory_after_a_rename() {
        // Given: an open guide in a directory that moves
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("guide");
        let moved = dir.path().join("published");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("index.md"), "First").unwrap();
        let site = Site::of(&original.join("index.md")).unwrap();
        fs::rename(&original, &moved).unwrap();
        fs::create_dir(&original).unwrap();
        fs::write(original.join("index.md"), "Other guide").unwrap();

        // When: an editor saves the selected page by rename
        fs::write(moved.join("saved.md"), "Second").unwrap();
        fs::rename(moved.join("saved.md"), moved.join("index.md")).unwrap();

        // Then: the root request reads the saved page from the same directory
        let (_, _, page) = site.file("/").unwrap();
        assert_eq!(io::read_to_string(page).unwrap(), "Second");
    }

    /// Refuses an entry path replaced with a link to another local page.
    /// Given two readable pages in the same guide.
    /// When a symlink replaces the selected file or its parent directory.
    /// Then the root request can no longer open the selected page.
    /// Why it matters: checking only the final component misses directory replacements.
    #[test]
    fn refuses_links_in_the_selected_path() {
        // Given: two chapters inside one repository
        let dir = tempfile::tempdir().unwrap();
        for name in [".git", "chapters", "appendix"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        let chapters = dir.path().join("chapters");
        let selected = chapters.join("index.md");
        let appendix = dir.path().join("appendix/index.md");
        fs::write(&selected, "Chapter").unwrap();
        fs::write(&appendix, "Appendix").unwrap();
        let site = Site::of(&selected).unwrap();
        assert!(site.file("/").is_some());

        // When: a link replaces the selected file
        fs::rename(&selected, chapters.join("saved.md")).unwrap();
        std::os::unix::fs::symlink(&appendix, &selected).unwrap();
        // Then: the root request refuses it
        assert!(site.file("/").is_none());

        // When: a directory link replaces its parent
        fs::rename(&chapters, dir.path().join("saved-chapters")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("appendix"), &chapters).unwrap();
        // Then: the root request refuses this path too
        assert!(site.file("/").is_none());
    }

    /// Resolves a chapter link, its heading, and its embedded video.
    /// Given a chapter and video whose filenames contain spaces.
    /// When the reader follows the encoded link to a formatted heading.
    /// Then the heading has a target and the video has a readable address.
    /// Why it matters: documentation often uses filenames and headings with spaces.
    #[test]
    fn reads_a_linked_section_and_its_video() {
        // Given: a guide with a chapter, two section headings and a video
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let entry = root.join("index.md");
        let chapter = root.join("field notes.md");
        fs::write(&entry, "[Notes](field%20notes.md#first-look)").unwrap();
        fs::write(
            &chapter,
            "## First *look*\n\n## First look\n\n<video controls src='short%20clip.mp4'></video>",
        )
        .unwrap();
        fs::write(root.join("short clip.mp4"), b"video").unwrap();
        let served = Served::new(&entry, &ROSE_PINE).unwrap();
        // When: the reader opens the guide and follows the link
        let index = page(&served, &entry, &fs::read_to_string(&entry).unwrap());
        assert!(index.contains("href=\"/field%20notes.md#first-look\""));
        let (path, _, opened) = served.site.file("/field%20notes.md").unwrap();
        let chapter = page(&served, &path, &io::read_to_string(opened).unwrap());
        // Then: both headings have distinct targets and the video can be read
        assert!(chapter.contains("<h2 id=\"first-look\">First <em>look</em>"));
        assert!(chapter.contains("<h2 id=\"first-look-1\">"));
        assert!(chapter.contains("src='/short%20clip.mp4'"), "{chapter}");
        let (_, _, clip) = served.site.file("/short%20clip.mp4").unwrap();
        assert_eq!(io::read_to_string(clip).unwrap(), "video");
    }
}
