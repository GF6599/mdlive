use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use pulldown_cmark::Event;
use rustix::fs::{Mode, OFlags, openat};

use super::{reference, web_events};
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
    directory: File,
    entry: PathBuf,
    shown: Mutex<HashSet<PathBuf>>,
}

impl Site {
    pub(super) fn of(file: &Path) -> io::Result<Self> {
        let entry = file.canonicalize()?;
        let folder = entry.parent().unwrap_or(Path::new("/"));
        let root = folder
            .ancestors()
            .find(|p| p.join(".git").exists())
            .unwrap_or(folder);
        let mut directory = File::open("/")?;
        for component in root.components() {
            if let Component::Normal(name) = component {
                directory = File::from(openat(
                    &directory,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )?);
            }
        }
        let site = Self {
            root: root.to_owned(),
            directory,
            entry,
            shown: Mutex::default(),
        };
        site.open(&site.entry)?;
        Ok(site)
    }

    /// Each component is opened relative to a directory already held. A rename between
    /// resolving a reference and reading it cannot redirect an open through a symlink.
    pub(super) fn open(&self, path: &Path) -> io::Result<File> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let relative = path.strip_prefix(&self.root).map_err(|_| denied())?;
        let mut directory = None;
        let mut components = relative.components().peekable();
        while let Some(Component::Normal(name)) = components.next() {
            if name.as_bytes().starts_with(b".") {
                return Err(denied());
            }
            let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            if components.peek().is_some() {
                flags |= OFlags::DIRECTORY;
            }
            let opened = File::from(openat(
                directory.as_ref().unwrap_or(&self.directory),
                name,
                flags,
                Mode::empty(),
            )?);
            if components.peek().is_none() && opened.metadata()?.is_file() {
                return Ok(opened);
            }
            directory = Some(opened);
        }
        Err(denied())
    }

    pub(super) fn mark_shown(&self, path: &Path) {
        self.shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned());
    }

    /// Follows current links through pages a reader has opened. Cycles do not grant
    /// access after their last link from the starting page is removed.
    pub(super) fn find<T>(&self, mut visit: impl FnMut(&Path, Kind) -> Option<T>) -> Option<T> {
        let shown = self
            .shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut seen = HashSet::new();
        let mut pending = vec![(self.entry.clone(), Kind::Page)];
        while let Some((path, kind)) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(result) = visit(&path, kind) {
                return Some(result);
            }
            if kind != Kind::Page || !shown.contains(&path) {
                continue;
            }
            let Some(markdown) = self.open(&path).and_then(io::read_to_string).ok() else {
                continue;
            };
            let base = path.parent()?;
            for event in web_events(&markdown) {
                if let Some(target) = reference(&event).and_then(|url| self.resolve(base, url))
                    && (!matches!(event, Event::Html(_) | Event::InlineHtml(_))
                        || video_type(&target.0).is_some())
                {
                    pending.push(target);
                }
            }
        }
        None
    }

    pub(super) fn file(&self, request_path: &str) -> Option<(PathBuf, Kind, File)> {
        let path = request_path.split('?').next()?.strip_prefix('/')?;
        let target = if path.is_empty() {
            self.entry.clone()
        } else {
            let decoded = percent_decode(path)?;
            self.root
                .join(Path::new(OsStr::from_bytes(&decoded)))
                .canonicalize()
                .ok()?
        };
        if !target.starts_with(&self.root) {
            return None;
        }
        self.find(|file, kind| {
            if file != target {
                return None;
            }
            self.open(file)
                .ok()
                .map(|opened| (target.clone(), kind, opened))
        })
    }

    pub(super) fn address(&self, base: &Path, url: &str) -> Option<String> {
        let (file, _) = self.resolve(base, url)?;
        let mut address = String::from("/");
        for &byte in file.strip_prefix(&self.root).ok()?.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                address.push(char::from(byte));
            } else {
                let _ = write!(address, "%{byte:02X}");
            }
        }
        Some(address)
    }

    fn resolve(&self, base: &Path, url: &str) -> Option<(PathBuf, Kind)> {
        let url = url.split(['#', '?']).next()?;
        if url.is_empty() || url.starts_with("//") || crate::scheme_of(url).is_some() {
            return None;
        }
        let decoded = percent_decode(url)?;
        let path = Path::new(OsStr::from_bytes(&decoded));
        let named = if let Ok(rooted) = path.strip_prefix("/") {
            find_on_site(base, rooted.to_str()?)?
        } else {
            base.join(path)
        };
        let file = named.canonicalize().ok()?;
        let relative = file.strip_prefix(&self.root).ok()?;
        if relative
            .components()
            .any(|c| c.as_os_str().as_bytes().starts_with(b"."))
            || !file.is_file()
        {
            return None;
        }
        let kind = if is_markdown(&file) {
            Kind::Page
        } else {
            Kind::Media(picture_type(&file).or_else(|| video_type(&file))?)
        };
        Some((file, kind))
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
