use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pulldown_cmark::{Parser, html};
use pulldown_cmark_escape::escape_html;

use crate::document::markdown_options;

/// Fixed, so a bookmark on a phone keeps working.
pub const DEFAULT_PORT: u16 = 4747;

/// Forbids every script, so raw HTML in a Markdown file cannot run code in the reader's browser.
/// `default-src` does not govern the last three directives, so each closes on its own: a raw
/// form that posts to another site, a `<base>` that moves every link, and a frame on another site.
const PAGE_POLICY: &str =
    "default-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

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
        let (file, title) = (Arc::clone(&file), Arc::clone(&title));
        let spawned = thread::Builder::new().spawn(move || {
            if let Err(error) = answer(stream, &file, &title) {
                log(format_args!("cannot answer a request: {error}"));
            }
        });
        if let Err(error) = spawned {
            log(format_args!("cannot start a thread for a request: {error}"));
        }
    }
    Ok(())
}

fn answer(mut stream: TcpStream, file: &Path, title: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(STALL_TIMEOUT))?;
    stream.set_write_timeout(Some(STALL_TIMEOUT))?;
    let Some(head) = read_head(&mut stream)? else {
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
    if request.method != Some("GET") || request.path != Some("/") {
        return respond(&mut stream, "404 Not Found", &[], b"Not found");
    }
    match fs::read_to_string(file) {
        Ok(markdown) => respond(
            &mut stream,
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
                &mut stream,
                "500 Internal Server Error",
                &[],
                b"Cannot read the file",
            )
        }
    }
}

/// Reads up to the blank line that ends a request head. `None` means the client closed or fell
/// silent first, which leaves nobody to answer.
fn read_head(stream: &mut TcpStream) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::new();
    let mut chunk = [0; 2048];
    while head.len() < MAX_HEAD_BYTES {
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
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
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
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>",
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
