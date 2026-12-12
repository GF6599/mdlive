use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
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
/// own folder outside one. The site holds the root open and takes its path from it on each
/// request, so a rename of the root moves the site with it.
#[derive(Debug)]
pub(super) struct Site {
    directory: File,
    /// Relative to the root, as is each shown page.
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
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let site = Self {
            directory,
            entry: entry.strip_prefix(root).map_err(|_| denied())?.to_owned(),
            shown: Mutex::default(),
        };
        site.open(&site.root().ok_or_else(denied)?.join(&site.entry))?;
        Ok(site)
    }

    fn root(&self) -> Option<PathBuf> {
        held_path(&self.directory).ok()
    }

    /// Each component is opened relative to a directory already held. A rename between
    /// resolving a reference and reading it cannot redirect an open through a symlink.
    pub(super) fn open(&self, path: &Path) -> io::Result<File> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let root = self.root().ok_or_else(denied)?;
        let relative = path.strip_prefix(&root).map_err(|_| denied())?;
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
        let Some(root) = self.root() else {
            return;
        };
        if let Ok(relative) = path.strip_prefix(root) {
            self.shown
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(relative.to_owned());
        }
    }

    /// Follows current links through pages a reader has opened. Cycles do not grant
    /// access after their last link from the starting page is removed.
    pub(super) fn find<T>(&self, mut visit: impl FnMut(&Path, Kind) -> Option<T>) -> Option<T> {
        let shown = self
            .shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let root = self.root()?;
        let mut seen = HashSet::new();
        let mut pending = vec![(root.join(&self.entry), Kind::Page)];
        let mut folders = Folders::default();
        while let Some((path, kind)) = pending.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(result) = visit(&path, kind) {
                return Some(result);
            }
            if kind != Kind::Page
                || !path
                    .strip_prefix(&root)
                    .is_ok_and(|relative| shown.contains(relative))
            {
                continue;
            }
            let Some(markdown) = self.open(&path).and_then(io::read_to_string).ok() else {
                continue;
            };
            let base = path.parent()?;
            for event in web_events(&markdown) {
                if let Some(target) = reference(&event)
                    .and_then(|url| self.resolve(&root, base, url, Some(&mut folders)))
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
        let root = self.root()?;
        let target = if path.is_empty() {
            root.join(&self.entry)
        } else {
            let decoded = percent_decode(path)?;
            root.join(Path::new(OsStr::from_bytes(&decoded)))
                .canonicalize()
                .ok()?
        };
        if !target.starts_with(&root) {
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
        let root = self.root()?;
        let (file, _) = self.resolve(&root, base, url, None)?;
        let mut address = String::from("/");
        for &byte in file.strip_prefix(&root).ok()?.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                address.push(char::from(byte));
            } else {
                let _ = write!(address, "%{byte:02X}");
            }
        }
        Some(address)
    }

    fn resolve(
        &self,
        root: &Path,
        base: &Path,
        url: &str,
        folders: Option<&mut Folders>,
    ) -> Option<(PathBuf, Kind)> {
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
        let plain = !decoded.ends_with(b"/")
            && path.components().all(|c| matches!(c, Component::Normal(_)));
        let listed = folders.filter(|_| plain).and_then(|f| f.file(root, &named));
        let (file, regular) = match listed {
            Some(file) => (file, true),
            None => (named.canonicalize().ok()?, false),
        };
        let relative = file.strip_prefix(root).ok()?;
        if relative
            .components()
            .any(|c| c.as_os_str().as_bytes().starts_with(b"."))
            || !(regular || file.is_file())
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

#[cfg(target_os = "linux")]
fn held_path(directory: &File) -> io::Result<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

#[cfg(target_vendor = "apple")]
fn held_path(directory: &File) -> io::Result<PathBuf> {
    let path = rustix::fs::getpath(directory)?;
    Ok(PathBuf::from(OsStr::from_bytes(path.as_bytes())))
}

/// The folders one walk has listed, each with its canonical path and the regular files in it. A
/// walk lists each folder once, and the next walk lists it again. A link that names no listed
/// file by its exact name, such as a symlink or a name in another case, is canonicalized in full.
#[derive(Debug, Default)]
struct Folders(HashMap<PathBuf, Option<(PathBuf, HashSet<OsString>)>>);

impl Folders {
    fn file(&mut self, root: &Path, named: &Path) -> Option<PathBuf> {
        let folder = named.parent()?;
        let (canonical, files) = self
            .0
            .entry(folder.to_owned())
            .or_insert_with(|| list(root, folder))
            .as_ref()?;
        let name = named.file_name()?;
        files.contains(name).then(|| canonical.join(name))
    }
}

fn list(root: &Path, folder: &Path) -> Option<(PathBuf, HashSet<OsString>)> {
    let canonical = folder.canonicalize().ok().filter(|c| c.starts_with(root))?;
    let files = fs::read_dir(&canonical)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.file_name())
        .collect();
    Some((canonical, files))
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
