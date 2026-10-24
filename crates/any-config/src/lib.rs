//! Runtime configuration.
//!
//! Only three values are secrets: `API_KEY`, `OPENCODE_API_KEY`, and `TWIG_TOKEN`.
//! Everything else has a default. The leader address is the one value without
//! a default; it comes from `ANY_LEADER` or from `$ANY_HOME/config`, which
//! `any auth` writes.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Default listen address for the leader.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:7447";

const CONFIG_FILE: &str = "config";
const DATABASE_FILE: &str = "any.db";
const LEADER_DATABASE_FILE: &str = "leader.db";
const LEADER_LOCK_FILE: &str = "leader.lock";
const PID_FILE: &str = "any.pid";
const SOCKET_FILE: &str = "any.sock";
const LOCK_FILE: &str = "any.lock";
const CLONES_DIR: &str = "clones";

/// Errors while resolving configuration.
#[derive(Debug)]
pub enum ConfigError {
    /// Neither `ANY_HOME`, `XDG_DATA_HOME`, nor `HOME` is set.
    NoHome,
    /// The config file exists but cannot be read.
    Read(std::io::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => f.write_str("set ANY_HOME, or XDG_DATA_HOME or HOME"),
            Self::Read(err) => write!(f, "cannot read config file: {err}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Resolved configuration. Secrets are private and only reachable through accessors.
#[derive(Clone)]
pub struct Config {
    home: PathBuf,
    env_leader: Option<String>,
    listen: String,
    api_key: Option<String>,
    twig_token: Option<String>,
    opencode_api_key: Option<String>,
}

impl Config {
    /// Resolves configuration from the process environment and `$ANY_HOME/config`.
    ///
    /// # Errors
    ///
    /// Returns an error if no data directory can be found or the config file cannot be read.
    pub fn load() -> Result<Self, ConfigError> {
        Self::resolve(|key| std::env::var_os(key))
    }

    /// Resolves configuration from an arbitrary lookup. Used by `load` and by tests.
    ///
    /// # Errors
    ///
    /// Returns an error if no data directory can be found or the config file cannot be read.
    pub fn resolve(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, ConfigError> {
        let home = resolve_home(&lookup)?;
        Ok(Self {
            home,
            env_leader: non_empty(&lookup, "ANY_LEADER"),
            listen: non_empty(&lookup, "ANY_LISTEN").unwrap_or_else(|| DEFAULT_LISTEN.to_owned()),
            api_key: non_empty(&lookup, "API_KEY"),
            twig_token: non_empty(&lookup, "TWIG_TOKEN"),
            opencode_api_key: non_empty(&lookup, "OPENCODE_API_KEY"),
        })
    }

    /// The data directory holding the database, socket, and clones.
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Path of the device database.
    #[must_use]
    pub fn database_path(&self) -> PathBuf {
        self.home.join(DATABASE_FILE)
    }

    /// Path of the leader database. Used only by `any leader`.
    #[must_use]
    pub fn leader_database_path(&self) -> PathBuf {
        self.home.join(LEADER_DATABASE_FILE)
    }

    /// Path of the lock file that marks a running leader.
    #[must_use]
    pub fn leader_lock_path(&self) -> PathBuf {
        self.home.join(LEADER_LOCK_FILE)
    }

    /// Path of the file that holds the running service's process id.
    #[must_use]
    pub fn pid_path(&self) -> PathBuf {
        self.home.join(PID_FILE)
    }

    /// Path of the local service socket.
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.home.join(SOCKET_FILE)
    }

    /// Path of the lock file that marks a running service.
    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.home.join(LOCK_FILE)
    }

    /// Directory where thread clones are created.
    #[must_use]
    pub fn clones_dir(&self) -> PathBuf {
        self.home.join(CLONES_DIR)
    }

    /// Leader URL, if one is configured. `ANY_LEADER` wins; otherwise the config file is read now,
    /// so a change made by `any auth` is seen without restarting the service.
    ///
    /// # Errors
    ///
    /// Returns an error if the config file exists but cannot be read.
    pub fn leader(&self) -> Result<Option<String>, ConfigError> {
        if let Some(leader) = &self.env_leader {
            return Ok(Some(leader.clone()));
        }
        Ok(read_config_file(&self.home.join(CONFIG_FILE))?
            .into_iter()
            .find_map(|(key, value)| (key == "leader").then_some(value)))
    }

    /// Address the leader listens on.
    #[must_use]
    pub fn listen(&self) -> &str {
        &self.listen
    }

    /// Device-to-leader bearer token.
    #[must_use]
    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    /// Git host token used for clones.
    #[must_use]
    pub fn twig_token(&self) -> Option<&str> {
        self.twig_token.as_deref()
    }

    /// Model API key used by the agent.
    #[must_use]
    pub fn opencode_api_key(&self) -> Option<&str> {
        self.opencode_api_key.as_deref()
    }
}

/// Writes the leader address to `$ANY_HOME/config`, replacing any earlier value.
///
/// # Errors
///
/// Returns an error if the directory or file cannot be written.
pub fn write_leader(home: &Path, leader: &str) -> std::io::Result<()> {
    fs::create_dir_all(home)?;
    fs::write(home.join(CONFIG_FILE), format!("leader = \"{leader}\"\n"))
}

fn resolve_home(lookup: &impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, ConfigError> {
    if let Some(home) = non_empty_path(lookup, "ANY_HOME") {
        return Ok(home);
    }
    if let Some(data) = non_empty_path(lookup, "XDG_DATA_HOME") {
        return Ok(data.join("any"));
    }
    non_empty_path(lookup, "HOME")
        .map(|home| home.join(".local").join("share").join("any"))
        .ok_or(ConfigError::NoHome)
}

fn non_empty(lookup: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<String> {
    lookup(key)
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.trim().is_empty())
}

fn non_empty_path(lookup: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    lookup(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn read_config_file(path: &Path) -> Result<Vec<(String, String)>, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(ConfigError::Read(err)),
    };
    Ok(text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            (
                key.trim().to_owned(),
                value.trim().trim_matches('"').to_owned(),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::ffi::OsString;
    use std::fs;

    use super::{Config, ConfigError};

    type TestResult = Result<(), Box<dyn Error>>;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key| {
            owned
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn defaults_come_from_xdg_data_home() -> TestResult {
        let config = Config::resolve(env(&[("XDG_DATA_HOME", "/data")]))?;
        assert_eq!(config.home(), std::path::Path::new("/data/any"));
        assert_eq!(
            config.database_path(),
            std::path::Path::new("/data/any/any.db")
        );
        assert_eq!(
            config.clones_dir(),
            std::path::Path::new("/data/any/clones")
        );
        assert_eq!(config.listen(), "0.0.0.0:7447");
        assert!(config.leader()?.is_none());
        Ok(())
    }

    #[test]
    fn home_falls_back_to_home_dot_local() -> TestResult {
        let config = Config::resolve(env(&[("HOME", "/home/me")]))?;
        assert_eq!(
            config.home(),
            std::path::Path::new("/home/me/.local/share/any")
        );
        Ok(())
    }

    #[test]
    fn no_home_is_an_error() {
        let result = Config::resolve(env(&[]));
        assert!(matches!(result, Err(ConfigError::NoHome)));
    }

    #[test]
    fn empty_secrets_are_treated_as_unset() -> TestResult {
        let config = Config::resolve(env(&[("ANY_HOME", "/x"), ("API_KEY", "  ")]))?;
        assert!(config.api_key().is_none());
        Ok(())
    }

    #[test]
    fn leader_comes_from_config_file_and_env_overrides_it() -> TestResult {
        let dir = std::env::temp_dir().join(format!("any-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("config"), "leader = \"http://vps.example:7447\"\n")?;
        let home = dir.to_string_lossy().into_owned();

        let from_file = Config::resolve(env(&[("ANY_HOME", &home)]))?;
        assert_eq!(
            from_file.leader()?.as_deref(),
            Some("http://vps.example:7447")
        );

        let overridden = Config::resolve(env(&[
            ("ANY_HOME", &home),
            ("ANY_LEADER", "http://other:7447"),
        ]))?;
        assert_eq!(overridden.leader()?.as_deref(), Some("http://other:7447"));

        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
