use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use pulldown_cmark::{Parser, html};
use pulldown_cmark_escape::escape_html;

use crate::document::markdown_options;
use crate::watch::{DEBOUNCE, watch_file};

/// Fixed, so a bookmark on a phone keeps working.
pub const DEFAULT_PORT: u16 = 4747;

/// Runs only the server's own script, so raw HTML in a Markdown file cannot run code in the
/// reader's browser, and lets that script reach only this server. `default-src` does not govern
/// the last three directives, so each closes on its own: a raw form that posts to another site, a
/// `<base>` that moves every link, and a frame on another site.
const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; connect-src 'self'; \
     form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

/// Fetches the page again on each save and swaps it in where the reader is.
const LIVE_SCRIPT: &str = include_str!("live.js");

/// A few readers on a few devices need one stream each, and every stream holds a thread and a file
/// descriptor for as long as its page stays open.
const MAX_EVENT_STREAMS: usize = 16;
/// How often an idle event stream checks that its reader is still there, so a closed page frees
/// its place without waiting for the next save.
const READER_CHECK: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct Streams {
    /// One for each open event stream. A send never blocks, so a slow reader never holds up the
    /// file watch.
    senders: Mutex<Vec<mpsc::Sender<()>>>,
    open: AtomicUsize,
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
pub fn serve(file: &Path, port: u16, announce: impl FnOnce(u16)) -> io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    announce(listener.local_addr()?.port());
    let title: Arc<str> = file
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        .into();
    let file: Arc<Path> = file.into();
    let streams = Arc::new(Streams::default());
    let _watch = watch_file(&file, DEBOUNCE, {
        let (streams, watched) = (Arc::clone(&streams), file.display().to_string());
        move |change| match change {
            Ok(()) => streams
                .senders
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|stream| stream.send(()).is_ok()),
            Err(error) => log(format_args!("cannot watch {watched}: {error}")),
        }
    })
    .map_err(io::Error::other)?;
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
        let (file, title, streams) = (Arc::clone(&file), Arc::clone(&title), Arc::clone(&streams));
        let spawned = thread::Builder::new().spawn(move || {
            if let Err(error) = answer(stream, &file, &title, &streams) {
                log(format_args!("cannot answer a request: {error}"));
            }
        });
        if let Err(error) = spawned {
            log(format_args!("cannot start a thread for a request: {error}"));
        }
    }
    Ok(())
}

fn answer(mut stream: TcpStream, file: &Path, title: &str, streams: &Streams) -> io::Result<()> {
    stream.set_write_timeout(Some(STALL_TIMEOUT))?;
    let Some(head) = read_head(&mut stream, Instant::now() + STALL_TIMEOUT)? else {
        return Ok(());
    };
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    if !matches!(request.parse(&head), Ok(httparse::Status::Complete(_))) {
        return respond(&mut stream, "400 Bad Request", &[], b"Bad request");
    }
    let host = request
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("host"))
        .and_then(|header| std::str::from_utf8(header.value).ok());
    if !host.is_some_and(is_local_name) {
        return respond(&mut stream, "403 Forbidden", &[], b"Forbidden");
    }
    if request.method != Some("GET") {
        return respond(&mut stream, "404 Not Found", &[], b"Not found");
    }
    match request.path {
        Some("/") => answer_page(&mut stream, file, title),
        Some("/live.js") => respond(
            &mut stream,
            "200 OK",
            &[("Content-Type", "text/javascript; charset=utf-8")],
            LIVE_SCRIPT.as_bytes(),
        ),
        Some("/events") => send_events(&mut stream, streams),
        _ => respond(&mut stream, "404 Not Found", &[], b"Not found"),
    }
}

fn answer_page(stream: &mut TcpStream, file: &Path, title: &str) -> io::Result<()> {
    match fs::read_to_string(file) {
        Ok(markdown) => respond(
            stream,
            "200 OK",
            &[
                ("Content-Type", "text/html; charset=utf-8"),
                ("Content-Security-Policy", PAGE_POLICY),
            ],
            page(title, &markdown).as_bytes(),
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

/// Holds the connection open and sends one `reload` event per save, until the reader leaves.
fn send_events(stream: &mut TcpStream, streams: &Streams) -> io::Result<()> {
    if streams.open.fetch_add(1, Ordering::SeqCst) >= MAX_EVENT_STREAMS {
        streams.open.fetch_sub(1, Ordering::SeqCst);
        return respond(
            stream,
            "503 Service Unavailable",
            &[],
            b"Too many open pages",
        );
    }
    let _place = Place(&streams.open);
    let (sender, saves) = mpsc::channel();
    // Joins before the head goes out, so a save made just after the reader connects still
    // reaches it.
    streams
        .senders
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(sender);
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
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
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

fn page(title: &str, markdown: &str) -> String {
    let mut out = String::from(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <script src=\"/live.js\" defer></script>\n<title>",
    );
    // A String never refuses a write, so the result carries no error.
    let _ = escape_html(&mut out, title);
    out.push_str("</title>\n</head>\n<body>\n");
    html::push_html(&mut out, Parser::new_ext(markdown, markdown_options()));
    out.push_str("</body>\n</html>\n");
    out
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

    use super::read_head;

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
}
