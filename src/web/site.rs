use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::pictures::find_on_site;
use crate::tree::is_markdown;
use crate::video::video_type;

/// Each kind of picture a browser shows, by extension, with its content type.
const PICTURES: [(&str, &str); 6] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
];

/// What a file the server answers for is to a browser.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Page,
    /// A picture or a video, with its content type.
    Media(&'static str),
}

/// The folder whose files the server answers for: the repository that holds the served file, or
/// the file's own folder outside one.
#[derive(Debug)]
pub(super) struct Site {
    root: PathBuf,
}

impl Site {
    pub(super) fn of(file: &Path) -> io::Result<Self> {
        let file = file.canonicalize()?;
        let folder = file.parent().unwrap_or(Path::new("/"));
        let root = folder
            .ancestors()
            .find(|candidate| candidate.join(".git").exists())
            .unwrap_or(folder);
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    /// The file a request path names, and its kind. The check runs on the path with every
    /// symlink and every `..` resolved, so neither a link inside the root nor an address can lead
    /// out of it.
    pub(super) fn file(&self, request_path: &str) -> Option<(PathBuf, Kind)> {
        let path = request_path.split('?').next()?.strip_prefix('/')?;
        let decoded = percent_decode(path)?;
        let file = self
            .root
            .join(Path::new(OsStr::from_bytes(&decoded)))
            .canonicalize()
            .ok()?;
        let kind = self.kind_of(&file)?;
        Some((file, kind))
    }

    /// The address under the root of the file that a picture or a link in a page in `base` names,
    /// found by the lookup rules of the terminal view. `None` when the server would not answer for
    /// that file.
    pub(super) fn address(&self, base: &Path, url: &str) -> Option<String> {
        let named = match url.strip_prefix('/') {
            Some(rooted) => find_on_site(base, rooted)?,
            None => base.join(url),
        };
        let file = named.canonicalize().ok()?;
        self.kind_of(&file)?;
        let relative = file.strip_prefix(&self.root).ok()?.to_str()?;
        Some(format!("/{relative}"))
    }

    /// A page, a picture or a video under the root that no hidden folder holds, so `.git/`, a
    /// `.env` and every other dotfile stay private.
    fn kind_of(&self, file: &Path) -> Option<Kind> {
        let relative = file.strip_prefix(&self.root).ok()?;
        let hidden = relative
            .components()
            .any(|component| component.as_os_str().as_bytes().starts_with(b"."));
        if hidden || !file.is_file() {
            return None;
        }
        if is_markdown(file) {
            return Some(Kind::Page);
        }
        picture_type(file)
            .or_else(|| video_type(file))
            .map(Kind::Media)
    }
}

fn picture_type(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?;
    PICTURES
        .iter()
        .find(|(picture, _)| extension.eq_ignore_ascii_case(picture))
        .map(|&(_, kind)| kind)
}

/// `None` for a `%` that two hex digits do not follow, which no browser sends.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex_digit(bytes.next()?)?;
            let low = hex_digit(bytes.next()?)?;
            decoded.push(high << 4 | low);
        } else {
            decoded.push(byte);
        }
    }
    Some(decoded)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}
