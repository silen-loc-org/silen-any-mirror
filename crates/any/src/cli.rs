use std::fmt;

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `any --help`.
    Help,
    /// `any` with no arguments: make sure the service runs, then open the TUI.
    Tui,
    /// `any service`: run the local service in the foreground.
    Service,
    /// `any stop`: stop the local service.
    Stop,
    /// `any leader`: run the leader on this machine (the VPS).
    Leader,
    /// `any auth <leader-url>`: save the leader address.
    Auth {
        /// Leader URL, for example `http://vps.example:7447`.
        leader: String,
    },
    /// `any sync`: sync with the leader now.
    Sync,
    /// `any --version`.
    Version,
    /// `any thread new --repo <repo> [--title <title>]`.
    ThreadNew {
        /// Repository URL or local path.
        repo: String,
        /// Title. Defaults to the last path segment of the repository.
        title: Option<String>,
    },
    /// `any thread list`.
    ThreadList,
    /// `any thread delete <id>`.
    ThreadDelete {
        /// Thread id.
        id: String,
    },
}

/// A command line that could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError {
    message: String,
}

impl UsageError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UsageError {}

/// Parses command-line arguments, not including the program name.
///
/// # Errors
///
/// Returns a usage error for unknown commands, missing values, or unknown flags.
pub fn parse(args: &[String]) -> Result<Command, UsageError> {
    match args {
        [] => Ok(Command::Tui),
        [service] if service == "service" => Ok(Command::Service),
        [leader] if leader == "leader" => Ok(Command::Leader),
        [stop] if stop == "stop" => Ok(Command::Stop),
        [auth, leader] if auth == "auth" => Ok(Command::Auth {
            leader: leader.clone(),
        }),
        [auth] if auth == "auth" => Err(UsageError::new("usage: any auth <leader-url>")),
        [sync] if sync == "sync" => Ok(Command::Sync),
        [flag] if flag == "--version" || flag == "-V" => Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => Ok(Command::Help),
        [thread, new, rest @ ..] if thread == "thread" && new == "new" => parse_new(rest),
        [thread, list] if thread == "thread" && list == "list" => Ok(Command::ThreadList),
        [thread, delete, id] if thread == "thread" && delete == "delete" => {
            Ok(Command::ThreadDelete { id: id.clone() })
        }
        [thread, delete] if thread == "thread" && delete == "delete" => {
            Err(UsageError::new("usage: any thread delete <id>"))
        }
        [other, ..] => Err(UsageError::new(format!(
            "unknown command `{other}`; try `any --help`"
        ))),
    }
}

fn parse_new(rest: &[String]) -> Result<Command, UsageError> {
    let mut repo = None;
    let mut title = None;
    let mut iter = rest.iter();
    while let Some(flag) = iter.next() {
        let slot = match flag.as_str() {
            "--repo" => &mut repo,
            "--title" => &mut title,
            other => {
                return Err(UsageError::new(format!(
                    "unknown flag `{other}` for `any thread new`"
                )));
            }
        };
        let value = iter
            .next()
            .ok_or_else(|| UsageError::new(format!("{flag} needs a value")))?;
        *slot = Some(value.clone());
    }
    let repo = repo.ok_or_else(|| UsageError::new("usage: any thread new --repo <repo>"))?;
    Ok(Command::ThreadNew { repo, title })
}

#[cfg(test)]
mod tests {
    use super::{Command, UsageError, parse};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_thread_new_with_title() -> Result<(), UsageError> {
        let command = parse(&args(&[
            "thread", "new", "--repo", "/srv/app", "--title", "fix",
        ]))?;
        assert_eq!(
            command,
            Command::ThreadNew {
                repo: "/srv/app".to_owned(),
                title: Some("fix".to_owned()),
            }
        );
        Ok(())
    }

    #[test]
    fn thread_new_requires_repo() {
        assert!(parse(&args(&["thread", "new"])).is_err());
        assert!(parse(&args(&["thread", "new", "--repo"])).is_err());
    }

    #[test]
    fn thread_new_rejects_unknown_flags() {
        assert!(parse(&args(&["thread", "new", "--repo", "x", "--bogus", "y"])).is_err());
    }

    #[test]
    fn parses_list_and_delete() -> Result<(), UsageError> {
        assert_eq!(parse(&args(&["thread", "list"]))?, Command::ThreadList);
        assert_eq!(
            parse(&args(&["thread", "delete", "abc"]))?,
            Command::ThreadDelete {
                id: "abc".to_owned()
            }
        );
        assert!(parse(&args(&["thread", "delete"])).is_err());
        Ok(())
    }

    #[test]
    fn no_arguments_opens_the_tui() -> Result<(), UsageError> {
        assert_eq!(parse(&[])?, Command::Tui);
        assert_eq!(parse(&args(&["service"]))?, Command::Service);
        assert_eq!(parse(&args(&["leader"]))?, Command::Leader);
        assert_eq!(parse(&args(&["stop"]))?, Command::Stop);
        assert_eq!(parse(&args(&["sync"]))?, Command::Sync);
        assert_eq!(
            parse(&args(&["auth", "http://vps:7447"]))?,
            Command::Auth {
                leader: "http://vps:7447".to_owned()
            }
        );
        assert!(parse(&args(&["auth"])).is_err());
        Ok(())
    }

    #[test]
    fn unknown_command_is_rejected() {
        assert!(parse(&args(&["bogus"])).is_err());
    }
}
