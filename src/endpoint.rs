//! opi-hub endpoint from key file and URL, else URL, else discovery file

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use opi_client::{HUB_URL_VARIABLE, KEY_FILE_VARIABLE};
use opi_protocol::{HostOs, HubPaths, NoUserDirectory};

/// opi-hub data directory variable as opi-hub reads it
pub const DATA_DIR_VARIABLE: &str = "OPI_HUB_DATA_DIR";

/// opi-hub endpoint, read again at every connect
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// URL from flag or variable, with a named key file and its saved pins
    KeyFile {
        /// opi-hub URL
        url: String,
        /// Key file the user named
        key_file: PathBuf,
        /// Pin store folder
        state_dir: PathBuf,
    },
    /// URL from flag or variable, with the key in the hub run directory
    Url {
        /// opi-hub URL
        url: String,
        /// Run directory holding the hub key
        run_dir: PathBuf,
    },
    /// Run directory whose discovery file names opi-hub URL
    Discovered(PathBuf),
}

/// Why no endpoint could be chosen
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChooseError {
    /// Variables and flags that do not fit together, text for the user
    Usage(&'static str),
    /// No run directory for this user
    NoRunDir(NoUserDirectory),
    /// No pin store folder for this user
    NoStateDir(NoUserDirectory),
}

const KEY_FILE_NEEDS_URL: &str =
    "OPI_HUB_KEY_FILE needs opi-hub's URL: give --hub <wss://host:port> or set OPI_HUB_URL";

impl Endpoint {
    /// Choose endpoint from hub flag and environment
    pub fn choose(
        hub: Option<String>,
        environment: &BTreeMap<String, OsString>,
    ) -> Result<Self, ChooseError> {
        let url = hub.or_else(|| opi_client::hub_url_from(environment.get(HUB_URL_VARIABLE)));
        let key_file = set(environment, KEY_FILE_VARIABLE).map(PathBuf::from);
        match (url, key_file) {
            (Some(url), Some(key_file)) => {
                let state_dir = HubPaths::default_state_dir(environment, HostOs::current())
                    .map_err(ChooseError::NoStateDir)?;
                Ok(Self::KeyFile {
                    url,
                    key_file,
                    state_dir: absolute(state_dir),
                })
            }
            (None, Some(_)) => Err(ChooseError::Usage(KEY_FILE_NEEDS_URL)),
            (Some(url), None) => Ok(Self::Url {
                url,
                run_dir: user_paths(environment)
                    .map_err(ChooseError::NoRunDir)?
                    .run_dir,
            }),
            (None, None) => Ok(Self::Discovered(
                user_paths(environment)
                    .map_err(ChooseError::NoRunDir)?
                    .run_dir,
            )),
        }
    }
}

impl fmt::Display for ChooseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(text) => formatter.write_str(text),
            Self::NoRunDir(cause) => {
                write!(formatter, "cannot find opi-hub's run directory: {cause}")
            }
            Self::NoStateDir(cause) => {
                write!(formatter, "cannot find the pin store folder: {cause}")
            }
        }
    }
}

/// Absolute opi-hub log directory by the same rule as discovery
pub fn log_dir(environment: &BTreeMap<String, OsString>) -> Result<PathBuf, String> {
    user_paths(environment)
        .map(|paths| paths.log_dir)
        .map_err(|error| error.to_string())
}

// Absolute opi-hub paths from data directory variable, else per user
fn user_paths(environment: &BTreeMap<String, OsString>) -> Result<HubPaths, NoUserDirectory> {
    let data_dir = set(environment, DATA_DIR_VARIABLE).map(PathBuf::from);
    let paths = HubPaths::for_user(data_dir.as_deref(), environment, HostOs::current())?;
    Ok(HubPaths {
        run_dir: absolute(paths.run_dir),
        log_dir: absolute(paths.log_dir),
    })
}

// Absolute path, else the path as given
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyFile { url, key_file, .. } => {
                write!(formatter, "{url} with the key file {}", key_file.display())
            }
            Self::Url { url, .. } => write!(formatter, "{url}"),
            Self::Discovered(run_dir) => write!(
                formatter,
                "opi-hub named in {}",
                opi_protocol::discovery_path_in(run_dir).display()
            ),
        }
    }
}

// Variable value, empty counts as unset
fn set<'a>(environment: &'a BTreeMap<String, OsString>, name: &str) -> Option<&'a OsString> {
    environment.get(name).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests;
