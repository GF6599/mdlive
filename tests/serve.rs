#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Runs `mdlive --serve` and kills it when the test ends, pass or fail.
struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn start(file: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mdlive"));
        command.args(["--serve", "--port", "0"]).arg(file);
        Self::spawn(&mut command).0
    }

    /// Runs the server with `config_home` as its config folder.
    fn start_with_config(file: &Path, config_home: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mdlive"));
        command
            .args(["--serve", "--port", "0"])
            .arg(file)
            .env("XDG_CONFIG_HOME", config_home);
        Self::spawn(&mut command).0
    }

    /// Runs the server under a limit of open file descriptors, with its stderr on a pipe.
    fn start_with_descriptor_limit(file: &Path, limit: u32) -> (Self, BufReader<ChildStderr>) {
        let mut command = Command::new("sh");
        command
            .args(["-c", r#"ulimit -n "$1" && exec "$0" --serve --port 0 "$2""#])
            .arg(env!("CARGO_BIN_EXE_mdlive"))
            .arg(limit.to_string())
            .arg(file);
        Self::spawn(&mut command)
    }

    fn spawn(command: &mut Command) -> (Self, BufReader<ChildStderr>) {
        // A config folder that does not exist gives the default theme, whatever the machine holds.
        if !command
            .get_envs()
            .any(|(name, _)| name == "XDG_CONFIG_HOME")
        {
            command.env("XDG_CONFIG_HOME", "/nonexistent/mdlive-test-config");
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let Some(line) = BufReader::new(stdout).lines().next() else {
            let output = child.wait_with_output().unwrap();
            panic!(
                "server exited before announcing its address ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let line = line.unwrap();
        let address = line
            .split("http://")
            .nth(1)
            .unwrap_or_else(|| panic!("no address in {line:?}"));
        let port = address
            .trim_end_matches('/')
            .rsplit(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        (Server { child, port }, BufReader::new(stderr))
    }

    fn get(&self, target: &str) -> (String, String) {
        self.get_as(target, "localhost")
    }

    fn get_as(&self, target: &str, host: &str) -> (String, String) {
        self.try_get_as(target, host).unwrap()
    }

    /// Sends a GET with `headers`, each line ending in CRLF, and answers the head and the raw body.
    fn get_bytes(&self, target: &str, headers: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: localhost:{}\r\n{headers}Connection: close\r\n\r\n",
            self.port
        )
        .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let end = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no head in {response:?}"));
        let head = String::from_utf8(response[..end].to_vec()).unwrap();
        (head, response[end + 4..].to_vec())
    }

    fn try_get_as(&self, target: &str, host: &str) -> io::Result<(String, String)> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))?;
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: {host}:{}\r\nConnection: close\r\n\r\n",
            self.port
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        let (head, body) = response
            .split_once("\r\n\r\n")
            .ok_or_else(|| io::Error::other(format!("no head in {response:?}")))?;
        Ok((head.to_owned(), body.to_owned()))
    }
}

/// Opens the event stream and answers its head, with the stream positioned at its first event.
fn open_events(port: u16) -> (String, BufReader<TcpStream>) {
    page_events(port, "/events")
}

fn page_events(port: u16, route: &str) -> (String, BufReader<TcpStream>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "GET {route} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/event-stream\r\n\r\n"
    )
    .unwrap();
    let mut events = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        events.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            return (head, events);
        }
        head.push_str(&line);
    }
}

/// Answers the data of the next event, or `None` when no event arrives within `wait`.
fn next_event(events: &mut BufReader<TcpStream>, wait: Duration) -> Option<String> {
    events.get_ref().set_read_timeout(Some(wait)).unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        match events.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                if let Some(data) = line.strip_prefix("data:") {
                    return Some(data.trim().to_owned());
                }
            }
        }
    }
}

fn header_value(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        field
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Serves the file as HTML at `/`, and reads it again for each request.
///
/// Why it matters: the reader on a phone reloads to see the last save, so a page rendered once at
/// startup would show a stale file.
#[test]
fn serves_the_file_as_html_and_reads_it_again_for_each_request() {
    // Given: a server for a Markdown file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Hello web\n\nSome *text*.\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (head, body) = server.get("/");
    // Then: the answer is the Markdown as HTML
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.to_lowercase().contains("content-type: text/html"),
        "{head}"
    );
    assert!(
        body.contains("<h1 id=\"hello-web\">Hello web</h1>"),
        "{body}"
    );
    assert!(body.contains("<em>text</em>"), "{body}");
    assert!(body.contains("<title>doc.md</title>"), "{body}");

    // When: the file changes and the browser asks again
    fs::write(&file, "# Saved again\n").unwrap();
    let (_, body) = server.get("/");
    // Then: the page shows the new content
    assert!(
        body.contains("<h1 id=\"saved-again\">Saved again</h1>"),
        "{body}"
    );
}

/// Forbids every script from the Markdown and every request to another site in the page.
///
/// Why it matters: a cloned repository can carry a `<script>` in its Markdown, and the HTML
/// writer passes raw HTML through to a browser on the local network.
#[test]
fn forbids_scripts_from_the_markdown() {
    // Given: a server for a file with a raw script tag
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Title\n\n<script>alert(1)</script>\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (head, _) = server.get("/");
    // Then: scripts run only from the server's own files, never inline or through eval
    let policy = header_value(&head, "content-security-policy")
        .unwrap_or_else(|| panic!("no policy in {head}"));
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(policy.contains("script-src 'self'"), "{policy}");
    assert!(!policy.contains("unsafe-inline"), "{policy}");
    assert!(!policy.contains("unsafe-eval"), "{policy}");
    // And: the browser never runs a served file as a script because of its content
    assert_eq!(
        header_value(&head, "x-content-type-options").as_deref(),
        Some("nosniff"),
        "{head}"
    );
    // And: the directives that `default-src` does not govern are closed too
    for directive in [
        "form-action 'none'",
        "base-uri 'none'",
        "frame-ancestors 'none'",
    ] {
        assert!(policy.contains(directive), "{directive}: {policy}");
    }
}

/// Answers a browser that reached the server by an address or a local name, and refuses one that
/// came by any other domain name.
///
/// Why it matters: a web page on the internet can point its own domain at the address of this
/// machine, a DNS rebinding, and its script could then read the served file.
#[test]
fn refuses_a_browser_that_came_by_another_domain_name() {
    // Given: a server for a Markdown file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Private notes\n").unwrap();
    let server = Server::start(&file);

    for host in [
        "localhost",
        "127.0.0.1",
        "192.168.1.20",
        "[::1]",
        "studio.local",
    ] {
        // When: the browser came by an address or a local name
        let (head, body) = server.get_as("/", host);
        // Then: it gets the page
        assert!(head.starts_with("HTTP/1.1 200"), "{host}: {head}");
        assert!(body.contains("Private notes"), "{host}: {body}");
    }

    for host in ["rebind.example", "192.168.1.20.nip.io", "localhost.example"] {
        // When: the browser came by another domain name
        let (head, body) = server.get_as("/", host);
        // Then: it is refused and sees nothing of the file
        assert!(head.starts_with("HTTP/1.1 403"), "{host}: {head}");
        assert!(!body.contains("Private notes"), "{host}: {body}");
    }
}

/// A repository with a page in `docs/`, its pictures by each lookup rule, a video, a linked page,
/// files that must stay private, and a file outside the repository.
struct Repository {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    outside: std::path::PathBuf,
}

impl Repository {
    fn new() -> Self {
        // The default name starts with a dot, and a hidden folder around the outside files would
        // keep them private for the wrong reason.
        let dir = tempfile::Builder::new().prefix("serve-").tempdir().unwrap();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside");
        for folder in [".git", "docs/img", "public/diagrams", "shared", "src"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            root.join("docs/doc.md"),
            "# Guide\n\n![beside](img/a.png)\n\n![site root](/diagrams/b.svg)\n\n\
             ![above](../shared/c.gif)\n\n![clip](clip.mp4)\n\n[next](other.md#part)\n\n\
             ![linked out](link.png)\n\n[outside](../../outside/outside.md)\n\n\
             [notes](../.git/notes.md) [env](../.env) [code](../src/main.rs)\n",
        )
        .unwrap();
        fs::write(root.join("docs/other.md"), "# Other page\n").unwrap();
        fs::write(root.join("docs/img/a.png"), b"\x89PNG picture a").unwrap();
        fs::write(root.join("docs/img/holiday.png"), b"secret-unreferenced").unwrap();
        fs::write(root.join("docs/draft.md"), "# secret-draft\n").unwrap();
        fs::write(
            root.join("public/diagrams/b.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        )
        .unwrap();
        fs::write(root.join("shared/c.gif"), b"GIF89a picture c").unwrap();
        fs::write(root.join("docs/clip.mp4"), b"0123456789").unwrap();
        fs::write(root.join(".env"), "TOKEN=secret-token\n").unwrap();
        fs::write(root.join(".git/config"), "[secret-config]\n").unwrap();
        fs::write(root.join(".git/notes.md"), "# secret-notes\n").unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {} // secret-source\n").unwrap();
        fs::write(outside.join("outside.md"), "# secret-outside\n").unwrap();
        fs::write(outside.join("outside.png"), "secret-outside-picture").unwrap();
        std::os::unix::fs::symlink(outside.join("outside.png"), root.join("docs/link.png"))
            .unwrap();
        Self {
            _dir: dir,
            root,
            outside,
        }
    }

    fn page(&self) -> std::path::PathBuf {
        self.root.join("docs/doc.md")
    }
}

/// Shows each picture the terminal view would find, from its address under the repository, and
/// keeps every file a runnable document.
///
/// Why it matters: a page on a phone that cannot load the pictures beside the Markdown shows a
/// different document from the one in the terminal.
#[test]
fn shows_the_pictures_the_terminal_view_finds() {
    // Given: a server for a page with a picture beside it, one at the site root, and one above it
    let repository = Repository::new();
    let server = Server::start(&repository.page());

    // When: the browser asks for the page
    let (head, body) = server.get("/");
    // Then: each picture points at its file under the repository
    for address in [
        "src=\"/docs/img/a.png\"",
        "src=\"/public/diagrams/b.svg\"",
        "src=\"/shared/c.gif\"",
    ] {
        assert!(body.contains(address), "{address}: {body}");
    }
    // And: the page may load pictures from the server only
    let policy = header_value(&head, "content-security-policy").unwrap();
    assert!(policy.contains("img-src 'self'"), "{policy}");

    for (address, kind, file) in [
        ("/docs/img/a.png", "image/png", "docs/img/a.png"),
        (
            "/public/diagrams/b.svg",
            "image/svg+xml",
            "public/diagrams/b.svg",
        ),
        ("/shared/c.gif", "image/gif", "shared/c.gif"),
    ] {
        // When: the browser asks for the picture
        let (head, bytes) = server.get_bytes(address, "");
        // Then: it gets the file as that kind of picture
        assert!(head.starts_with("HTTP/1.1 200"), "{address}: {head}");
        assert_eq!(header_value(&head, "content-type").as_deref(), Some(kind));
        assert_eq!(bytes, fs::read(repository.root.join(file)).unwrap());
        // And: the file runs no script when a reader opens it on its own
        let policy = header_value(&head, "content-security-policy").unwrap();
        assert!(policy.contains("sandbox"), "{address}: {policy}");
    }
}

/// Opens a linked Markdown file as a page of its own.
///
/// Why it matters: documentation spreads over several files, and a reader on a phone follows its
/// links the way the terminal view does.
#[test]
fn opens_a_linked_markdown_file_as_a_page() {
    // Given: a server for a page that links to the page beside it
    let repository = Repository::new();
    let server = Server::start(&repository.page());

    // When: the browser asks for the page
    let (_, body) = server.get("/");
    // Then: the link points at the other page under the repository, with its fragment
    assert!(body.contains("href=\"/docs/other.md#part\""), "{body}");

    // When: the reader follows the link
    let (head, body) = server.get("/docs/other.md");
    // Then: the other file shows as a page
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        body.contains("<h1 id=\"other-page\">Other page</h1>"),
        "{body}"
    );
    assert!(body.contains("<title>other.md</title>"), "{body}");
}

/// Answers 404 for every file no page references, every address outside the repository, every
/// hidden file, every file that is neither a page nor a picture nor a video, and every address
/// that does not decode.
///
/// Why it matters: anybody on the network can ask for any address, and a key, a `.env`, a source
/// file or a photo the documents never show must stay on the machine.
#[test]
fn refuses_every_file_outside_the_repository_or_of_another_kind() {
    // Given: a server for a page in a repository that holds private files
    let repository = Repository::new();
    let server = Server::start(&repository.page());
    let outside = repository.outside.join("outside.md");
    // And: a reader who has loaded the page, so every file it references is known
    server.get("/");

    let leaked = [
        "/../outside/outside.md".to_owned(),
        "/%2e%2e/outside/outside.md".to_owned(),
        "/docs/%2E%2E/%2e%2e/outside/outside.md".to_owned(),
        format!("/{}", outside.display()),
        format!("/{}", outside.display().to_string().replace('/', "%2F")),
        "/docs/link.png".to_owned(),
        "/.env".to_owned(),
        "/.git/config".to_owned(),
        "/.git/notes.md".to_owned(),
        "/src/main.rs".to_owned(),
        "/docs/%zz.md".to_owned(),
        "/docs/missing.md".to_owned(),
        "/docs/img/holiday.png".to_owned(),
        "/docs/draft.md".to_owned(),
        "/docs".to_owned(),
    ]
    .iter()
    .filter_map(|target| {
        // When: a client asks for the address
        let (head, body) = server.get_bytes(target, "");
        let leaked =
            !head.starts_with("HTTP/1.1 404") || String::from_utf8_lossy(&body).contains("secret");
        leaked.then(|| format!("{target}: {}", head.lines().next().unwrap_or_default()))
    })
    .collect::<Vec<_>>();
    // Then: each gets 404 and nothing of any file
    assert!(leaked.is_empty(), "{leaked:#?}");
}

/// Plays a video in the page, and sends it in the byte ranges a browser asks for.
///
/// Why it matters: Safari on the iPhone plays a video only from a server that answers byte ranges.
#[test]
fn plays_a_video_in_byte_ranges() {
    // Given: a server for a page with a ten-byte video
    let repository = Repository::new();
    let server = Server::start(&repository.page());

    // When: the browser asks for the page
    let (head, body) = server.get("/");
    // Then: the page plays the video from its address under the repository
    assert!(
        body.contains("<video controls preload=\"metadata\" src=\"/docs/clip.mp4\""),
        "{body}"
    );
    let policy = header_value(&head, "content-security-policy").unwrap();
    assert!(policy.contains("media-src 'self'"), "{policy}");

    // When: the browser asks for the whole video
    let (head, bytes) = server.get_bytes("/docs/clip.mp4", "");
    // Then: it gets every byte, and learns that it may ask for ranges
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header_value(&head, "content-type").as_deref(),
        Some("video/mp4")
    );
    assert_eq!(
        header_value(&head, "accept-ranges").as_deref(),
        Some("bytes")
    );
    assert_eq!(bytes, b"0123456789");

    for (range, content_range, part) in [
        ("bytes=2-5", "bytes 2-5/10", &b"2345"[..]),
        ("bytes=7-", "bytes 7-9/10", &b"789"[..]),
        ("bytes=-3", "bytes 7-9/10", &b"789"[..]),
        ("bytes=8-99", "bytes 8-9/10", &b"89"[..]),
    ] {
        // When: the browser asks for a range
        let (head, bytes) = server.get_bytes("/docs/clip.mp4", &format!("Range: {range}\r\n"));
        // Then: it gets those bytes and where they sit in the file
        assert!(head.starts_with("HTTP/1.1 206"), "{range}: {head}");
        assert_eq!(
            header_value(&head, "content-range").as_deref(),
            Some(content_range),
            "{range}"
        );
        assert_eq!(bytes, part, "{range}");
    }

    // When: the browser asks for a range past the end
    let (head, _) = server.get_bytes("/docs/clip.mp4", "Range: bytes=10-\r\n");
    // Then: it learns the size and gets no bytes
    assert!(head.starts_with("HTTP/1.1 416"), "{head}");
    assert_eq!(
        header_value(&head, "content-range").as_deref(),
        Some("bytes */10")
    );
}

/// Refuses a folder for `--serve`, with a message that names the problem.
#[test]
fn refuses_to_serve_a_folder() {
    // Given: a folder
    let dir = tempfile::tempdir().unwrap();

    // When: mdlive is asked to serve it
    let output = Command::new(env!("CARGO_BIN_EXE_mdlive"))
        .args(["--serve", "--port", "0"])
        .arg(dir.path())
        .output()
        .unwrap();
    // Then: it stops with an error that names the problem
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("--serve takes a Markdown file"),
        "{message}"
    );
}

/// Keeps serving when nothing reads its output any more.
///
/// Why it matters: `mdlive --serve doc.md | head -1`, or a terminal that closes, made the first
/// print fail, and the server died with the reader's connections still open.
#[test]
fn keeps_serving_when_its_output_is_closed() {
    // Given: a free port, and output pipes that nobody reads
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Still here\n").unwrap();
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (reader, writer) = io::pipe().unwrap();
    let (error_reader, error_writer) = io::pipe().unwrap();
    drop((reader, error_reader));

    // When: mdlive serves the file with those pipes as its output
    let child = Command::new(env!("CARGO_BIN_EXE_mdlive"))
        .args(["--serve", "--port", &port.to_string()])
        .arg(&file)
        .stdout(writer)
        .stderr(error_writer)
        .spawn()
        .unwrap();
    let mut server = Server { child, port };

    // Then: it answers with the page once it listens
    // One accepted connection on this port does not prove that this server listens, so only the
    // page itself counts.
    let deadline = Instant::now() + Duration::from_secs(5);
    let head = loop {
        if let Ok((head, body)) = server.try_get_as("/", "localhost")
            && body.contains("Still here")
        {
            break head;
        }
        assert!(
            server.child.try_wait().unwrap().is_none(),
            "the server ended"
        );
        assert!(
            Instant::now() < deadline,
            "the server never answered with the page"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
}

/// Answers a request that is not HTTP with 400, and goes on serving the next browser.
///
/// Why it matters: anything on the network can connect and send bytes, and one bad request must
/// not end the server for everybody else.
#[test]
fn answers_a_malformed_request_and_goes_on_serving() {
    // Given: a server for a Markdown file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Still served\n").unwrap();
    let server = Server::start(&file);

    // When: a client sends bytes that are not an HTTP request
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .write_all(b"\x16\x03\x01 not http at all\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    // Then: it gets 400
    assert!(response.starts_with("HTTP/1.1 400"), "{response:?}");

    // When: a browser asks for the page after that
    let (head, body) = server.get("/");
    // Then: it still gets the page
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("Still served"), "{body}");
}

/// Serves again once file descriptors free up, after a flood of connections used them all.
///
/// Why it matters: a browser on the network that opens connections until the process runs out of
/// descriptors must cost a short wait, not end the server for everybody.
#[test]
fn serves_again_after_running_out_of_file_descriptors() {
    // Given: a server that may hold only a few open files
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Back again\n").unwrap();
    let (server, mut stderr) = Server::start_with_descriptor_limit(&file, 16);

    // When: clients hold more connections open than it has descriptors for
    let flood: Vec<TcpStream> = (0..32)
        .map(|_| TcpStream::connect(("127.0.0.1", server.port)).unwrap())
        .collect();
    let mut line = String::new();
    while !line.contains("cannot accept a connection") {
        line.clear();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0, "the server ended");
    }
    // And: they close them again
    drop(flood);

    // Then: it answers with the page again
    let deadline = Instant::now() + Duration::from_secs(5);
    let head = loop {
        if let Ok((head, body)) = server.try_get_as("/", "localhost")
            && body.contains("Back again")
        {
            break head;
        }
        assert!(Instant::now() < deadline, "the server never answered again");
        thread::sleep(Duration::from_millis(50));
    };
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
}

/// Gives a heading with maths, inline HTML or a footnote reference the anchor that the terminal
/// view follows, and a repeated heading the next free suffix.
///
/// Why it matters: a `#link` written for one view must reach the same heading in the other.
#[test]
fn gives_each_heading_the_anchor_the_terminal_view_follows() {
    // Given: a page whose headings hold maths, inline HTML, a footnote reference, and a repeat
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(
        &file,
        "## Energy $E = mc^2$\n\n## Press <kbd>Ctrl</kbd> now\n\n## Note[^n] here\n\n\
         ## Intro\n\n## Intro\n\n[^n]: A note.\n",
    )
    .unwrap();
    let server = Server::start(&file);

    // When: a browser asks for the page
    let (_, body) = server.get("/");

    // Then: each heading has the anchor of its text, and the repeat has a suffix
    for id in [
        "energy-e--mc²",
        "press-ctrl-now",
        "note¹-here",
        "intro",
        "intro-1",
    ] {
        assert!(body.contains(&format!("<h2 id=\"{id}\">")), "{id}: {body}");
    }
}

/// Sends an event to an open page on each save, while other pages still load.
///
/// Why it matters: the reader on a phone sees each save without a reload, and an event stream
/// that holds the server would stop every later page load.
#[test]
fn sends_an_event_on_each_save_while_pages_still_load() {
    // Given: a server, and a browser that listens on the event stream
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# First\n").unwrap();
    let server = Server::start(&file);
    let (head, mut events) = open_events(server.port);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header_value(&head, "content-type").as_deref(),
        Some("text/event-stream"),
        "{head}"
    );
    // A file watch can replay the write made before it started, at any delay, so the stream
    // settles before the save it waits for.
    while next_event(&mut events, Duration::from_millis(600)).is_some() {}

    // When: another browser asks for the page while the stream is open
    let (head, body) = server.get("/");
    // Then: it gets the page
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("<h1 id=\"first\">First</h1>"), "{body}");

    // When: the file is saved
    fs::write(&file, "# Second\n").unwrap();
    // Then: the open stream gets a reload event
    assert_eq!(
        next_event(&mut events, Duration::from_secs(5)).as_deref(),
        Some("reload")
    );
}

/// Loads the reload script from the server, and only from there.
///
/// Why it matters: the page reloads by a script the server owns, so the policy can keep every
/// script from the Markdown blocked.
#[test]
fn loads_the_reload_script_from_the_server() {
    // Given: a server for a Markdown file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Title\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (_, body) = server.get("/");
    // Then: the page names the script by its path on the server
    assert!(
        body.contains("<script src=\"/live.js\" defer></script>"),
        "{body}"
    );

    // When: the browser asks for that script
    let (head, script) = server.get("/live.js");
    // Then: it is JavaScript that listens on the event stream
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header_value(&head, "content-type").as_deref(),
        Some("text/javascript; charset=utf-8"),
        "{head}"
    );
    assert!(
        script.contains("new EventSource(\"/events?\" + location.pathname)"),
        "{script}"
    );
}

/// Refuses event streams past a limit while pages still load, and frees a stream's place when its
/// reader leaves.
///
/// Why it matters: an event stream stays open for as long as its page, so a client that opens
/// stream after stream would otherwise take every file descriptor of the server.
#[test]
fn limits_open_event_streams_and_frees_the_place_of_a_reader_that_left() {
    // Given: a server for a Markdown file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Still open\n").unwrap();
    let server = Server::start(&file);

    // When: a client opens event streams until one is refused
    let mut open = Vec::new();
    let refused = loop {
        assert!(open.len() < 100, "no stream was refused");
        let (head, events) = open_events(server.port);
        if !head.starts_with("HTTP/1.1 200") {
            break head;
        }
        open.push(events);
    };
    // Then: the refusal says the server is busy
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    // And: pages still load
    let (head, body) = server.get("/");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("Still open"), "{body}");

    // When: one reader sends a stray byte and leaves
    let mut leaving = open.pop().unwrap().into_inner();
    leaving.write_all(b"x").unwrap();
    drop(leaving);
    // Then: a new reader gets a stream soon after
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (head, events) = open_events(server.port);
        if head.starts_with("HTTP/1.1 200") {
            drop(events);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the place never came free: {head}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Colours code by the theme, from a stylesheet the server sends, and never by a style attribute.
///
/// Why it matters: code reads as it does in the terminal, while the policy still refuses every
/// style that the Markdown itself could carry.
#[test]
fn colours_code_with_the_theme() {
    // Given: a server for a file with a Rust block, under the default theme
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "```rust,ignore\nfn main() {}\n```\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (head, body) = server.get("/");
    // Then: the code carries classes and the page links the stylesheet
    assert!(body.contains("<pre class=\"code\">"), "{body}");
    assert!(body.contains("<span class=\""), "{body}");
    assert!(!body.contains("style="), "{body}");
    assert!(
        body.contains("<link rel=\"stylesheet\" href=\"/style.css\">"),
        "{body}"
    );
    let policy = header_value(&head, "content-security-policy").unwrap();
    assert!(policy.contains("style-src 'self'"), "{policy}");

    // When: the browser asks for the stylesheet
    let (head, css) = server.get("/style.css");
    // Then: it holds the keyword colour of the theme
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header_value(&head, "content-type").as_deref(),
        Some("text/css; charset=utf-8")
    );
    assert!(css.to_lowercase().contains("#31748f"), "{css}");
}

/// Shows maths as Unicode text, and reads two prices in a sentence as text, as the terminal does.
///
/// Why it matters: the page loads no maths script from the web, and the reader on a phone sees
/// the formula the terminal shows.
#[test]
fn shows_maths_as_text() {
    // Given: a server for a file with inline maths, two prices and a display formula
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(
        &file,
        "Area $x^2$. Re-reads cost $3.93 in all ($0.31 each).\n\n$$\\alpha + \\beta$$\n",
    )
    .unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (_, body) = server.get("/");
    // Then: the formulas show as text and the prices stay prices
    assert!(body.contains("x²"), "{body}");
    assert!(body.contains("$3.93 in all ($0.31 each)"), "{body}");
    assert!(
        body.contains("<span class=\"math display\">α + β</span>"),
        "{body}"
    );
}

/// Styles the page in the colours of the theme that the config file names.
///
/// Why it matters: the page on the phone reads in the same colours as the terminal.
#[test]
fn styles_the_page_in_the_configured_theme() {
    // Given: a server whose config file names the Nord theme
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Notes\n").unwrap();
    let server = Server::start_with_config(&file, &config_naming(dir.path(), "nord"));

    // When: the browser asks for the stylesheet
    let (_, css) = server.get("/style.css");

    // Then: the page colours are the Nord colours, not the Rose Pine ones
    let css = css.to_lowercase();
    assert!(css.contains("--base: #2e3440;"), "{css}");
    assert!(!css.contains("#191724"), "{css}");
}

/// Draws each diagram in the colours of the theme that the config file names.
///
/// Why it matters: a diagram reads as part of the page, not as a grey box from another design.
#[test]
fn draws_diagrams_in_the_configured_theme() {
    // Given: a server whose config file names the Nord theme, for a file with a diagram
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(
        &file,
        "```mermaid\ngraph TD\n  A[Start] --> B[Finish]\n```\n",
    )
    .unwrap();
    let server = Server::start_with_config(&file, &config_naming(dir.path(), "nord"));

    // When: the browser asks for the page and then for its diagram
    let (_, body) = server.get("/");
    let address = body
        .split("<img class=\"diagram\" src=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no diagram in {body}"));
    let (_, svg) = server.get(address);

    // Then: the boxes take the surface colour of Nord
    assert!(svg.to_lowercase().contains("#3b4252"), "{svg}");
}

/// Sends the Agave font with the page, so a device without it shows the headings and code in it.
///
/// Why it matters: a phone has no Agave, and the page loads nothing from the web.
#[test]
fn sends_the_agave_font() {
    // Given: a server for a file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Notes\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page and its stylesheet
    let (head, _) = server.get("/");
    let (_, css) = server.get("/style.css");

    // Then: the policy lets the page load a font from the server
    let policy = header_value(&head, "content-security-policy").unwrap();
    assert!(policy.contains("font-src 'self'"), "{policy}");
    // And: the stylesheet names a regular and a bold font face
    let faces: Vec<(&str, &str)> = css
        .split("@font-face")
        .skip(1)
        .map(|rest| {
            let face = rest.split('}').next().unwrap();
            let address = face
                .split("url(\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .unwrap_or_else(|| panic!("no font address in {face}"));
            let weight = face
                .split("font-weight:")
                .nth(1)
                .and_then(|rest| rest.split(';').next())
                .unwrap_or_else(|| panic!("no font weight in {face}"))
                .trim();
            (weight, address)
        })
        .collect();
    let mut weights: Vec<&str> = faces.iter().map(|(weight, _)| *weight).collect();
    weights.sort_unstable();
    assert_eq!(weights, ["400", "700"], "{css}");

    for (weight, address) in faces {
        // When: the browser asks for the font of that face
        let (head, font) = server.get_bytes(address, "");

        // Then: it is a TrueType font
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "{weight} {address}: {head}"
        );
        assert_eq!(
            header_value(&head, "content-type").as_deref(),
            Some("font/ttf"),
            "{weight} {address}"
        );
        assert!(
            font.starts_with(&[0x00, 0x01, 0x00, 0x00]),
            "{weight} {address}: {head}"
        );
    }
}

/// Aligns each table column by a class, because the policy refuses a style attribute.
///
/// Why it matters: a column of numbers lines up on the right, as its Markdown asks.
#[test]
fn aligns_table_columns_by_class() {
    // Given: a server for a file with a table whose second column aligns right
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "| Site | kWh |\n|:--|--:|\n| Shed | 9.2 |\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (_, body) = server.get("/");

    // Then: each aligned cell names its side in a class, and no cell carries a style
    assert!(
        body.contains("<th class=\"align-right\">kWh</th>"),
        "{body}"
    );
    assert!(
        body.contains("<td class=\"align-right\">9.2</td>"),
        "{body}"
    );
    assert!(
        body.contains("<td class=\"align-left\">Shed</td>"),
        "{body}"
    );
    assert!(!body.contains("style="), "{body}");
}

/// Puts each table inside its own scroll wrapper, so the table keeps its table display.
///
/// Why it matters: a wide table scrolls sideways on a phone, and a screen reader still reads it
/// as a table.
#[test]
fn puts_each_table_inside_a_scroll_wrapper() {
    // Given: a server for a file with two tables
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(
        &file,
        "| Site | kWh |\n|--|--|\n| Shed | 9.2 |\n\nBetween.\n\n| Day |\n|--|\n| Monday |\n",
    )
    .unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (_, body) = server.get("/");

    // Then: each table opens just inside a wrapper and the wrapper closes just after the table
    let wrapper = "<div class=\"table-scroll\">";
    assert_eq!(body.matches("<table>").count(), 2, "{body}");
    assert_eq!(body.matches(wrapper).count(), 2, "{body}");
    for inside in body.split(wrapper).skip(1) {
        assert!(inside.trim_start().starts_with("<table>"), "{body}");
        let (_, after) = inside.split_once("</table>").unwrap();
        assert!(after.trim_start().starts_with("</div>"), "{body}");
    }
}

/// Draws a Mermaid block as an SVG picture from the server, and shows a block that does not
/// parse as its source.
///
/// Why it matters: a diagram is the point of many design documents, and a picture keeps the
/// diagram's own styles without letting any style or script into the page.
#[test]
fn draws_a_mermaid_diagram_as_a_picture() {
    // Given: a server for a file with a diagram and a block that is no diagram
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(
        &file,
        "```mermaid\ngraph TD\n  A[Start] --> B[Finish]\n```\n\n\
         ```mermaid\nthis is no diagram\n```\n",
    )
    .unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (_, body) = server.get("/");
    // Then: the diagram is a picture from the server
    let address = body
        .split("<img class=\"diagram\" src=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no diagram in {body}"));
    assert!(address.starts_with("/.mdlive/diagram/"), "{address}");
    // And: the block that is no diagram shows as its source
    assert!(body.contains("this is no diagram"), "{body}");

    // When: the browser asks for the picture
    let (head, svg) = server.get(address);
    // Then: it gets the drawn diagram, which runs no script
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(
        header_value(&head, "content-type").as_deref(),
        Some("image/svg+xml")
    );
    assert!(svg.contains("<svg") && svg.contains("Finish"), "{svg}");
    let policy = header_value(&head, "content-security-policy").unwrap();
    assert!(policy.contains("sandbox"), "{policy}");
}

/// Writes a config file that names `theme` under `dir`, and answers the config folder.
fn config_naming(dir: &Path, theme: &str) -> PathBuf {
    let config_home = dir.join("config");
    fs::create_dir_all(config_home.join("mdlive")).unwrap();
    fs::write(
        config_home.join("mdlive").join("config.toml"),
        format!("theme = \"{theme}\"\n"),
    )
    .unwrap();
    config_home
}

/// Shares a picture while an open chapter still links to it.
/// Given two chapters that show the same picture.
/// When the author removes each reference in turn.
/// Then the picture remains available until the last link disappears.
/// Why it matters: a withdrawn illustration can contain unpublished work.
#[test]
fn withdraws_a_picture_after_its_last_reachable_reference() {
    // Given: a reader who opened both chapters
    let dir = tempfile::tempdir().unwrap();
    let start = dir.path().join("start.md");
    let chapter = dir.path().join("chapter.md");
    fs::write(&start, "[Chapter](chapter.md)\n\n![Chart](chart.png)").unwrap();
    fs::write(&chapter, "[Start](start.md)\n\n![Chart](chart.png)").unwrap();
    fs::write(dir.path().join("chart.png"), b"Chart").unwrap();
    let server = Server::start(&start);
    server.get("/");
    server.get("/chapter.md");
    assert_eq!(server.get("/chart.png").1, "Chart");

    // When: only the linked chapter still shows the picture
    fs::write(&start, "[Chapter](chapter.md)").unwrap();
    // Then: its address still works
    assert_eq!(server.get("/chart.png").1, "Chart");

    // When: the author withdraws the chapter from the starting page
    fs::write(&start, "# Start").unwrap();
    // Then: both direct requests see the saved change
    for path in ["/chapter.md", "/chart.png"] {
        assert!(server.get(path).0.starts_with("HTTP/1.1 404"), "{path}");
    }
}

/// Reloads a linked chapter when an editor replaces its file.
/// Given a reader on a chapter below the starting folder.
/// When an editor saves that chapter by rename.
/// Then the reader receives a reload and can fetch the replacement.
/// Why it matters: the chapter can change without a save to the starting file.
#[test]
fn reloads_a_linked_chapter_on_save() {
    // Given: a reader on a linked chapter
    let repo = Repository::new();
    let server = Server::start(&repo.page());
    server.get("/");
    let (head, mut events) = page_events(server.port, "/events?/docs/other.md");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    while next_event(&mut events, Duration::from_millis(600)).is_some() {}
    // When: an editor replaces the chapter
    let saved = repo.root.join("docs/chapter-save");
    fs::write(&saved, "Chapter revision").unwrap();
    fs::rename(saved, repo.root.join("docs/other.md")).unwrap();
    // Then: the reader gets the event and the saved text
    assert_eq!(
        next_event(&mut events, Duration::from_secs(5)).as_deref(),
        Some("reload")
    );
    assert!(server.get("/docs/other.md").1.contains("Chapter revision"));
}

/// Serves a linked page, and a reload on each save, from the served folder after it is renamed.
///
/// Why it matters: a folder renamed during a preview must not leave the reader on a dead site.
#[test]
fn follows_the_served_folder_after_a_rename() {
    // Given: a reader on a page that links to a chapter, in a folder that then moves
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("guide");
    let moved = dir.path().join("published");
    fs::create_dir(&original).unwrap();
    fs::write(original.join("index.md"), "[Chapter](chapter.md)").unwrap();
    fs::write(original.join("chapter.md"), "# Chapter\n").unwrap();
    let server = Server::start(&original.join("index.md"));
    server.get("/");
    fs::rename(&original, &moved).unwrap();

    // When: the reader follows the link
    let (head, body) = server.get("/chapter.md");
    // Then: the chapter comes from the renamed folder
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("<h1 id=\"chapter\">Chapter</h1>"), "{body}");

    // When: the reader listens for saves and the author saves the chapter
    let (head, mut events) = page_events(server.port, "/events?/chapter.md");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    while next_event(&mut events, Duration::from_millis(600)).is_some() {}
    fs::write(moved.join("chapter.md"), "# Revised\n").unwrap();
    // Then: the reader gets the event and the saved text
    assert_eq!(
        next_event(&mut events, Duration::from_secs(5)).as_deref(),
        Some("reload")
    );
    assert!(server.get("/chapter.md").1.contains("Revised"));
}

/// Serves a picture linked through a symlink under its own address, and refuses one that a symlink
/// leads out of the folder or that a hidden name keeps private.
///
/// Why it matters: a link through a symlink must grant the file the link leads to, and never a
/// file outside the folder or a hidden one.
#[test]
fn follows_symlinks_inside_the_served_folder_only() {
    // Given: a page that links a picture by a symlinked name, by a symlinked folder, by a folder
    // symlinked outside, and by a hidden name
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("guide");
    let outside = dir.path().join("outside");
    fs::create_dir_all(root.join("img")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        root.join("index.md"),
        "![alias](alias.png)\n\n![through](linked/b.png)\n\n![away](away/c.png)\n\n\
         ![hidden](img/.d.png)\n",
    )
    .unwrap();
    fs::write(root.join("img/a.png"), b"A").unwrap();
    fs::write(root.join("img/b.png"), b"B").unwrap();
    fs::write(root.join("img/.d.png"), b"secret-hidden").unwrap();
    fs::write(outside.join("c.png"), b"secret-outside").unwrap();
    std::os::unix::fs::symlink("img/a.png", root.join("alias.png")).unwrap();
    std::os::unix::fs::symlink("img", root.join("linked")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("away")).unwrap();
    let server = Server::start(&root.join("index.md"));

    // When: the browser asks for the page
    let (_, body) = server.get("/");
    // Then: each picture inside the folder has the address of the file it leads to
    assert!(body.contains("src=\"/img/a.png\""), "{body}");
    assert!(body.contains("src=\"/img/b.png\""), "{body}");
    // And: the picture outside and the hidden one have no address
    assert!(!body.contains("src=\"/away/c.png\""), "{body}");
    assert!(!body.contains("src=\"/img/.d.png\""), "{body}");

    // When: the browser asks for each picture
    // Then: it gets the two inside the folder and nothing of the others
    assert_eq!(server.get("/img/a.png").1, "A");
    assert_eq!(server.get("/img/b.png").1, "B");
    for path in ["/away/c.png", "/img/.d.png"] {
        let (head, body) = server.get(path);
        assert!(head.starts_with("HTTP/1.1 404"), "{path}: {head}");
        assert!(!body.contains("secret"), "{path}: {body}");
    }
}

/// Serves a picture whose link spells its name in another case, on a file system that ignores
/// case, under the address of the name on the disk.
///
/// Why it matters: a link that opens in the terminal view on a Mac must not break in the browser.
#[test]
fn serves_a_picture_linked_in_another_case() {
    // Given: a page that links a picture in capitals
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("guide");
    fs::create_dir_all(root.join("img")).unwrap();
    fs::write(root.join("index.md"), "![chart](IMG/CHART.PNG)\n").unwrap();
    fs::write(root.join("img/chart.png"), b"Chart").unwrap();
    // A file system that keeps case apart has no file of that name to link.
    if fs::metadata(root.join("IMG/CHART.PNG")).is_err() {
        return;
    }
    let server = Server::start(&root.join("index.md"));

    // When: the browser asks for the page and then the picture
    let (_, body) = server.get("/");
    // Then: the picture has the address of the name on the disk, and that address serves it
    assert!(body.contains("src=\"/img/chart.png\""), "{body}");
    assert_eq!(server.get("/img/chart.png").1, "Chart");
}
