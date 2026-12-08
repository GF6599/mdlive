#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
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
        Self::spawn(command.stderr(Stdio::null()))
    }

    /// Runs the server under a limit of open file descriptors, with its stderr on a pipe.
    fn start_with_descriptor_limit(file: &Path, limit: u32) -> (Self, BufReader<ChildStderr>) {
        let mut command = Command::new("sh");
        command
            .args(["-c", r#"ulimit -n "$1" && exec "$0" --serve --port 0 "$2""#])
            .arg(env!("CARGO_BIN_EXE_mdlive"))
            .arg(limit.to_string())
            .arg(file);
        let mut server = Self::spawn(command.stderr(Stdio::piped()));
        let stderr = server.child.stderr.take().unwrap();
        (server, BufReader::new(stderr))
    }

    fn spawn(command: &mut Command) -> Self {
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let line = BufReader::new(stdout).lines().next().unwrap().unwrap();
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
        Server { child, port }
    }

    fn get(&self, target: &str) -> (String, String) {
        self.get_as(target, "localhost")
    }

    fn get_as(&self, target: &str, host: &str) -> (String, String) {
        self.try_get_as(target, host).unwrap()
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
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "GET /events HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/event-stream\r\n\r\n"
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
    assert!(body.contains("<h1>Hello web</h1>"), "{body}");
    assert!(body.contains("<em>text</em>"), "{body}");
    assert!(body.contains("<title>doc.md</title>"), "{body}");

    // When: the file changes and the browser asks again
    fs::write(&file, "# Saved again\n").unwrap();
    let (_, body) = server.get("/");
    // Then: the page shows the new content
    assert!(body.contains("<h1>Saved again</h1>"), "{body}");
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

/// Answers 404 for every path but `/`, so the server shows only the file it was given.
#[test]
fn answers_not_found_for_any_other_path() {
    // Given: a server for a file next to another file
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Title\n").unwrap();
    fs::write(dir.path().join("secret.md"), "# Secret\n").unwrap();
    let server = Server::start(&file);

    for target in ["/secret.md", "/doc.md", "/../secret.md"] {
        // When: the browser asks for another path
        let (head, body) = server.get(target);
        // Then: the answer is 404 and shows no file
        assert!(head.starts_with("HTTP/1.1 404"), "{target}: {head}");
        assert!(!body.contains("Secret"), "{target}: {body}");
    }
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
    assert!(body.contains("<h1>First</h1>"), "{body}");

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
    assert!(script.contains("new EventSource(\"/events\")"), "{script}");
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
