use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Page,
    /// A picture or a video, with its content type.
    Media(&'static str),
}

/// The files the server answers for: the served file, and each file under its root that a page
/// shown so far references. The root is the repository that holds the served file, or the file's
/// own folder outside one.
#[derive(Debug)]
pub(super) struct Site {
    root: PathBuf,
    /// A root can be as wide as a home folder that holds a dotfiles repository, so a file nobody
    /// references stays private even under the root. Only `address` adds a file, after its checks.
    referenced: Mutex<HashMap<PathBuf, Kind>>,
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
            referenced: Mutex::new(HashMap::from([(file.clone(), Kind::Page)])),
        })
    }

    /// The file a request path names, and its kind, when a page has referenced it. The path
    /// resolves every `..` and symlink first, so it matches the file a page referenced whatever
    /// way it spells it.
    pub(super) fn file(&self, request_path: &str) -> Option<(PathBuf, Kind)> {
        let path = request_path.split('?').next()?.strip_prefix('/')?;
        let decoded = percent_decode(path)?;
        let file = self
            .root
            .join(Path::new(OsStr::from_bytes(&decoded)))
            .canonicalize()
            .ok()?;
        let kind = *self.referenced().get(&file)?;
        Some((file, kind))
    }

    /// The address under the root of the file that a picture or a link in a page in `base` names,
    /// found by the lookup rules of the terminal view, from now on an address the server answers
    /// for. `None` when the server would not answer for that file.
    pub(super) fn address(&self, base: &Path, url: &str) -> Option<String> {
        let named = match url.strip_prefix('/') {
            Some(rooted) => find_on_site(base, rooted)?,
            None => base.join(url),
        };
        let file = named.canonicalize().ok()?;
        let (kind, address) = self.served_as(&file)?;
        self.referenced().insert(file, kind);
        Some(address)
    }

    fn referenced(&self) -> MutexGuard<'_, HashMap<PathBuf, Kind>> {
        self.referenced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The kind and the address of a file the server may answer for: a page, a picture or a video
    /// under the root that no hidden folder holds, so `.git/`, a `.env` and every other dotfile
    /// stay private. `file` has every symlink resolved, so a link inside the root that leads out
    /// of it fails here.
    fn served_as(&self, file: &Path) -> Option<(Kind, String)> {
        let relative = file.strip_prefix(&self.root).ok()?;
        let hidden = relative
            .components()
            .any(|component| component.as_os_str().as_bytes().starts_with(b"."));
        if hidden || !file.is_file() {
            return None;
        }
        let kind = if is_markdown(file) {
            Kind::Page
        } else {
            Kind::Media(picture_type(file).or_else(|| video_type(file))?)
        };
        Some((kind, format!("/{}", relative.to_str()?)))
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
