//! Fresh git clones for threads. Each thread gets its own clone, so threads on
//! the same repository never share a working tree or a branch.
#![forbid(unsafe_code)]

use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Errors from clone operations.
#[derive(Debug)]
pub enum WorkspaceError {
    /// Starting or waiting on `git` failed.
    Io(io::Error),
    /// `git` ran and failed. `stderr` is its message.
    Git {
        /// Exit code, if the process exited normally.
        status: Option<i32>,
        /// Trimmed standard error from git.
        stderr: String,
    },
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "cannot run git: {err}"),
            Self::Git {
                status: Some(code),
                stderr,
            } => write!(f, "git exited with {code}: {stderr}"),
            Self::Git {
                status: None,
                stderr,
            } => write!(f, "git was terminated: {stderr}"),
        }
    }
}

impl std::error::Error for WorkspaceError {}

impl From<io::Error> for WorkspaceError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Clones `repo` into `dest` and creates and checks out `branch` there.
///
/// `twig_token`, when set, is sent as a bearer header, and only to the origin
/// of `repo`. It goes through `GIT_CONFIG_*` environment variables, so it never
/// appears in argv.
///
/// # Errors
///
/// Returns an error if git cannot run or either git step fails.
pub fn clone_thread(
    repo: &str,
    dest: &Path,
    branch: &str,
    twig_token: Option<&str>,
) -> Result<(), WorkspaceError> {
    let mut clone = git();
    clone
        .args(["clone", "--quiet", "--no-hardlinks", "--"])
        .arg(repo)
        .arg(dest);
    if let (Some(token), Some(origin)) = (twig_token, origin_of(repo)) {
        clone
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{origin}.extraHeader"))
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {token}"),
            );
    }
    run(clone)?;

    let mut switch = git();
    switch
        .arg("-C")
        .arg(dest)
        .args(["switch", "--quiet", "--create", branch]);
    run(switch)
}

/// Removes a clone directory. A missing directory is not an error.
///
/// # Errors
///
/// Returns an error if the directory exists but cannot be removed.
pub fn remove_clone(dest: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(dest) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn git() -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn run(mut command: Command) -> Result<(), WorkspaceError> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(WorkspaceError::Git {
        status: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

/// Returns `scheme://host[:port]` for http(s) URLs, and `None` for anything else.
fn origin_of(repo: &str) -> Option<String> {
    let (scheme, rest) = repo.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{clone_thread, origin_of, remove_clone};

    type TestResult = Result<(), Box<dyn Error>>;

    fn scratch(name: &str) -> Result<PathBuf, Box<dyn Error>> {
        let dir = std::env::temp_dir().join(format!("any-workspace-{name}-{}", std::process::id()));
        remove_clone(&dir)?;
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn make_repo(root: &Path) -> Result<(), Box<dyn Error>> {
        std::fs::create_dir_all(root)?;
        let script = "git init -q -b main . \
            && git -c user.name=test -c user.email=test@example.invalid commit -q --allow-empty -m init";
        let status = Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(root)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err("could not create the fixture repository".into())
        }
    }

    #[test]
    fn each_thread_gets_its_own_clone_and_branch() -> TestResult {
        let root = scratch("fresh")?;
        let repo = root.join("repo");
        make_repo(&repo)?;
        let repo_text = repo.to_string_lossy().into_owned();

        let first = root.join("clone-a");
        let second = root.join("clone-b");
        clone_thread(&repo_text, &first, "any/a", None)?;
        clone_thread(&repo_text, &second, "any/b", None)?;

        assert!(first.join(".git").is_dir());
        assert!(second.join(".git").is_dir());
        let branch = |dir: &Path| -> Result<String, Box<dyn Error>> {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .output()?;
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        assert_eq!(branch(&first)?, "any/a");
        assert_eq!(branch(&second)?, "any/b");

        remove_clone(&root)?;
        Ok(())
    }

    #[test]
    fn missing_repo_is_a_git_error() -> TestResult {
        let root = scratch("missing")?;
        let result = clone_thread(
            &root.join("does-not-exist").to_string_lossy(),
            &root.join("clone"),
            "any/x",
            None,
        );
        assert!(result.is_err());
        remove_clone(&root)?;
        Ok(())
    }

    #[test]
    fn remove_clone_ignores_missing_directory() -> TestResult {
        remove_clone(Path::new("/definitely/not/here/any-test"))?;
        Ok(())
    }

    #[test]
    fn token_origin_is_only_the_repo_host() {
        assert_eq!(
            origin_of("https://twig.example:8443/team/app.git").as_deref(),
            Some("https://twig.example:8443")
        );
        assert_eq!(origin_of("/srv/repos/app"), None);
        assert_eq!(origin_of("git@github.com:me/app.git"), None);
    }
}
