use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::Path;

use pulldown_cmark::{Parser, html};
use pulldown_cmark_escape::escape_html;
use tiny_http::{Header, Method, Request, Response, Server};

use crate::document::markdown_options;

/// Fixed, so a bookmark on a phone keeps working.
pub const DEFAULT_PORT: u16 = 4747;

/// Forbids every script, so raw HTML in a Markdown file cannot run code in the reader's browser.
/// `default-src` does not govern the last three directives, so each closes on its own: a raw
/// form that posts to another site, a `<base>` that moves every link, and a frame on another site.
const PAGE_POLICY: &str =
    "default-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

/// `announce` receives the bound port once the socket listens, which differs from `port` when
/// `port` is 0.
pub fn serve(file: &Path, port: u16, announce: impl FnOnce(u16)) -> io::Result<()> {
    let server = Server::http(("0.0.0.0", port)).map_err(io::Error::other)?;
    let bound = server
        .server_addr()
        .to_ip()
        .map_or(port, |address| address.port());
    announce(bound);
    let title = file
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    for request in server.incoming_requests() {
        let answered = answer(request, file, &title);
        if let Err(error) = answered {
            log(format_args!("cannot answer a request: {error}"));
        }
    }
    Ok(())
}

fn answer(request: Request, file: &Path, title: &str) -> io::Result<()> {
    if !came_by_local_name(&request) {
        return request.respond(Response::from_string("Forbidden").with_status_code(403));
    }
    if *request.method() != Method::Get || request.url() != "/" {
        return request.respond(Response::from_string("Not found").with_status_code(404));
    }
    match fs::read_to_string(file) {
        Ok(markdown) => request.respond(
            Response::from_string(page(title, &markdown))
                .with_header(header("Content-Type", "text/html; charset=utf-8"))
                .with_header(header("Content-Security-Policy", PAGE_POLICY)),
        ),
        Err(error) => {
            log(format_args!("cannot read {}: {error}", file.display()));
            request.respond(Response::from_string("Cannot read the file").with_status_code(500))
        }
    }
}

/// Admits a browser that reached the server by an IP address, `localhost` or an mDNS `.local`
/// name. A DNS rebinding arrives under a domain name its attacker controls, which none of these
/// is.
fn came_by_local_name(request: &Request) -> bool {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Host"))
        .is_some_and(|header| {
            let name = host_name(header.value.as_str()).to_ascii_lowercase();
            name == "localhost" || name.ends_with(".local") || name.parse::<IpAddr>().is_ok()
        })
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

fn header(name: &str, value: &str) -> Header {
    // Both parts are ASCII constants of this module, which `from_bytes` always accepts.
    Header::from_bytes(name.as_bytes(), value.as_bytes())
        .unwrap_or_else(|()| unreachable!("invalid header {name}: {value}"))
}

/// A closed stderr, as a closed terminal leaves, must not stop the server, and `eprintln!` panics
/// on one.
fn log(message: fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr(), "mdlive: {message}");
}
