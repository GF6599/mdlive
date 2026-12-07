#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Runs `mdlive --serve` and kills it when the test ends, pass or fail.
struct Server {
    child: Child,
    port: u16,
}

impl Server {
    fn start(file: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mdlive"))
            .args(["--serve", "--port", "0"])
            .arg(file)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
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
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }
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

/// Forbids every script and every request to another site in the page.
///
/// Why it matters: a cloned repository can carry a `<script>` in its Markdown, and the HTML
/// writer passes raw HTML through to a browser on the local network.
#[test]
fn forbids_scripts_in_the_page() {
    // Given: a server for a file with a raw script tag
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.md");
    fs::write(&file, "# Title\n\n<script>alert(1)</script>\n").unwrap();
    let server = Server::start(&file);

    // When: the browser asks for the page
    let (head, _) = server.get("/");
    // Then: the security policy allows no script source
    let policy = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-security-policy")
                .then(|| value.trim().to_owned())
        })
        .unwrap_or_else(|| panic!("no policy in {head}"));
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(!policy.contains("script-src"), "{policy}");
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
