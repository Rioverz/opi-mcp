//! File reads for the flash and symbol tools, inside given folders

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use opi_protocol::{ImageFormat, MAX_REQUEST_MESSAGE_BYTES};

/// Request bytes kept free for the JSON around the file
const REQUEST_ROOM_BYTES: usize = 4096;
/// Largest file one request carries (3 bytes are 4 in base64)
///
/// opi-client refuses more, which reads as a lost connection
pub(crate) const MAX_IMAGE_FILE_BYTES: u64 =
    ((MAX_REQUEST_MESSAGE_BYTES - REQUEST_ROOM_BYTES) / 4 * 3) as u64;
/// Largest ELF file the symbol tool reads, debug info makes it large
pub(crate) const MAX_ELF_FILE_BYTES: u64 = 256 * 1024 * 1024;

const ELF_MAGIC: &[u8] = b"\x7fELF";
const RAW_EXTENSION: &str = "bin";

/// Folders the flash and symbol tools may read (resolved at start)
#[derive(Debug, Clone)]
pub struct ReadFolders(Arc<[PathBuf]>);

impl ReadFolders {
    /// Each given folder as its real path, or the usage error text
    pub fn resolve(given: &[PathBuf]) -> Result<Self, String> {
        let mut folders = Vec::with_capacity(given.len());
        for folder in given {
            let resolved = std::fs::canonicalize(folder)
                .map_err(|error| format!("--allow-read {}: {error}", folder.display()))?;
            if !resolved.is_dir() {
                return Err(format!("--allow-read {}: not a folder", folder.display()));
            }
            folders.push(resolved);
        }
        Ok(Self(folders.into()))
    }

    /// The folders as one line, or how to give one
    pub fn describe(&self) -> String {
        if self.0.is_empty() {
            return "none; start the server with --allow-read <folder>".to_owned();
        }
        self.0
            .iter()
            .map(|folder| folder.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The file bytes when it passes the check, the bound and the kind rule
    pub fn read_blocking(&self, path: &str, kind: FileKind) -> Result<Vec<u8>, ReadError> {
        read_checked(self, path, kind, kind.limit())
    }

    /// The same read on a blocking thread
    pub async fn read(&self, path: &str, kind: FileKind) -> Result<Vec<u8>, ReadError> {
        let folders = self.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || folders.read_blocking(&path, kind))
            .await
            .map_err(ReadError::Stopped)?
    }

    fn holds(&self, resolved: &Path) -> bool {
        self.0.iter().any(|folder| resolved.starts_with(folder))
    }

    fn refusal(&self) -> ReadError {
        ReadError::NotAllowed {
            folders: self.describe(),
        }
    }
}

/// The same check with a test bound in place of the kind limit
#[cfg(test)]
fn read_limited(
    folders: &ReadFolders,
    path: &str,
    kind: FileKind,
    limit: u64,
) -> Result<Vec<u8>, ReadError> {
    read_checked(folders, path, kind, limit)
}

fn read_checked(
    folders: &ReadFolders,
    path: &str,
    kind: FileKind,
    limit: u64,
) -> Result<Vec<u8>, ReadError> {
    // One refusal for missing, outside and not a regular file
    let resolved = match std::fs::canonicalize(path) {
        Ok(resolved) if resolved.is_file() && folders.holds(&resolved) => resolved,
        _ => return Err(folders.refusal()),
    };
    read_opened(folders, path, &resolved, kind, limit)
}

// The steps after the path check, tests call it to reach the open
fn read_opened(
    folders: &ReadFolders,
    path: &str,
    resolved: &Path,
    kind: FileKind,
    limit: u64,
) -> Result<Vec<u8>, ReadError> {
    let unreadable = |source| ReadError::Unreadable {
        path: path.to_owned(),
        source,
    };
    let file = open_nonblocking(resolved).map_err(unreadable)?;
    // The opened file is checked again so a swapped in device is not read
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(folders.refusal());
    }
    if metadata.len() > limit {
        return Err(ReadError::TooLarge {
            size: Some(metadata.len()),
            limit,
        });
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > limit {
        return Err(ReadError::TooLarge { size: None, limit });
    }
    kind.check(resolved, &bytes)?;
    Ok(bytes)
}

// A FIFO swapped in after the check must not block the open
#[cfg(unix)]
fn open_nonblocking(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_nonblocking(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).open(path)
}

/// What a file is read as, which sets its limit and kind rule
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image(ImageFormat),
    SymbolElf,
}

impl FileKind {
    /// Largest file of this kind
    fn limit(self) -> u64 {
        match self {
            Self::Image(_) => MAX_IMAGE_FILE_BYTES,
            Self::SymbolElf => MAX_ELF_FILE_BYTES,
        }
    }

    // The ELF parse checks a symbol file, so it has no rule here
    fn check(self, resolved: &Path, bytes: &[u8]) -> Result<(), ReadError> {
        let Self::Image(format) = self else {
            return Ok(());
        };
        let fits = match format {
            ImageFormat::Elf => bytes.starts_with(ELF_MAGIC),
            ImageFormat::Hex => {
                bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b':')
            }
            ImageFormat::Raw => resolved
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case(RAW_EXTENSION)),
        };
        if fits {
            Ok(())
        } else {
            Err(ReadError::WrongKind(format))
        }
    }
}

/// Why a local file was not read
#[derive(Debug)]
pub enum ReadError {
    /// One text for every cause so a refusal hides whether a path exists
    NotAllowed { folders: String },
    /// None when the file grew past the limit while it was read
    TooLarge { size: Option<u64>, limit: u64 },
    /// The path as the agent gave it
    Unreadable {
        path: String,
        source: std::io::Error,
    },
    /// The format whose rule failed
    WrongKind(ImageFormat),
    /// The blocking read task stopped
    Stopped(tokio::task::JoinError),
}

impl ReadError {
    /// Name a script can branch on
    pub fn name(&self) -> &'static str {
        match self {
            Self::NotAllowed { .. } => "not_allowed",
            Self::TooLarge { .. } => "too_large",
            Self::Unreadable { .. } | Self::Stopped(_) => "unreadable_file",
            // Never shown, no rule for a symbol file
            Self::WrongKind(_) => "wrong_kind",
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAllowed { folders } => write!(
                f,
                "not a file inside the folders this server may read ({folders})"
            ),
            Self::TooLarge {
                size: Some(size),
                limit,
            } => write!(f, "the file is {size} bytes, over the {limit}-byte limit"),
            Self::TooLarge { size: None, limit } => {
                write!(f, "the file is over the {limit}-byte limit")
            }
            Self::Unreadable { path, source } => write!(f, "cannot read {path}: {source}"),
            Self::WrongKind(ImageFormat::Elf) => {
                f.write_str("not an elf image: it does not start with the ELF magic")
            }
            Self::WrongKind(ImageFormat::Hex) => f.write_str(
                "not a hex image: its first character that is not white space is not ':'",
            ),
            Self::WrongKind(ImageFormat::Raw) => {
                f.write_str("a raw image must be a file named .bin")
            }
            Self::Stopped(error) => write!(f, "the read stopped: {error}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable { source, .. } => Some(source),
            Self::Stopped(error) => Some(error),
            Self::NotAllowed { .. } | Self::TooLarge { .. } | Self::WrongKind(_) => None,
        }
    }
}

#[cfg(test)]
mod tests;
