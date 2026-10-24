//! Terminal UI state, key handling, and rendering.
//!
//! Nothing here touches the terminal or the socket. The binary reads keys,
//! calls [`handle_key`], performs the returned [`Action`], and writes the
//! string from [`render`].
#![forbid(unsafe_code)]

use any_core::{Thread, ThreadStatus};

const LIST_MIN_WIDTH: usize = 20;
const LIST_MAX_WIDTH: usize = 48;
const SEPARATOR: &str = " │ ";
const HEADER_LINES: usize = 1;
const FOOTER_LINES: usize = 2;
const MIN_WIDTH: usize = 40;
const MIN_HEIGHT: usize = 8;
const BROWSE_HELP: &str = "j/k move  n new  R retry  d delete  s sync  r refresh  q quit";
const NEW_HELP: &str = "enter create  esc cancel";
const EMPTY_HINT: &str = "no threads yet. press n to create one.";

/// Which input the screen is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Moving through the list and pressing commands.
    Browse,
    /// Typing the repository for a new thread.
    NewThread {
        /// The text typed so far.
        repo: String,
    },
    /// Waiting for `y` to delete the selected thread.
    ConfirmDelete,
}

/// The state the screen is drawn from.
#[derive(Debug)]
pub struct App {
    threads: Vec<Thread>,
    selected: usize,
    status: String,
    mode: Mode,
    remote: String,
    owners: Vec<(String, String)>,
}

impl App {
    /// Creates the app with an initial thread list.
    #[must_use]
    pub const fn new(threads: Vec<Thread>) -> Self {
        Self {
            threads,
            selected: 0,
            status: String::new(),
            mode: Mode::Browse,
            remote: String::new(),
            owners: Vec::new(),
        }
    }

    /// Sets the leader summary shown in the header, and the names of known devices as `(id, name)`.
    pub fn set_remote(&mut self, remote: impl Into<String>, owners: Vec<(String, String)>) {
        self.remote = remote.into();
        self.owners = owners;
    }

    /// Returns the threads in display order.
    #[must_use]
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// Returns the selected thread, if the list is not empty.
    #[must_use]
    pub fn selected(&self) -> Option<&Thread> {
        self.threads.get(self.selected)
    }

    /// Returns the current input mode.
    #[must_use]
    pub const fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Replaces the thread list and keeps the selection in range.
    pub fn replace_threads(&mut self, threads: Vec<Thread>) {
        self.threads = threads;
        self.selected = self.selected.min(self.threads.len().saturating_sub(1));
    }

    /// Sets the one-line status message.
    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Returns the status message.
    #[must_use]
    pub fn status(&self) -> &str {
        &self.status
    }

    fn move_selection(&mut self, delta: isize) {
        let last = self.threads.len().saturating_sub(1);
        self.selected = if delta < 0 {
            self.selected.saturating_sub(1)
        } else {
            self.selected.saturating_add(1).min(last)
        };
    }
}

/// A key press, reduced to what the UI uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// A printable ASCII character, or a space.
    Char(char),
    /// Enter.
    Enter,
    /// Backspace.
    Backspace,
    /// Escape on its own.
    Escape,
    /// Ctrl-C.
    Interrupt,
    /// Anything else.
    Other,
}

/// What the event loop should do after a key or a timer tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Redraw only.
    None,
    /// Leave the UI.
    Quit,
    /// Reload the thread list from the service, then redraw.
    Refresh,
    /// Create a thread from `repo`, then reload.
    Create {
        /// Repository URL or local path.
        repo: String,
    },
    /// Delete the thread with this id, then reload.
    Delete {
        /// Thread id.
        id: String,
    },
    /// Sync with the leader, then reload.
    Sync,
    /// Clone a failed thread again, then reload.
    Retry {
        /// Thread id.
        id: String,
    },
}

/// Decodes the bytes from one terminal read into keys, in order.
///
/// One read can hold several keys, such as pasted text, so every key is decoded.
#[must_use]
pub fn parse_keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let (key, used) = parse_one(bytes.get(index..).unwrap_or_default());
        keys.push(key);
        index += used.max(1);
    }
    keys
}

/// Like [`parse_keys`], for input that arrives in pieces. A multi-byte character cut at the end of
/// `bytes` is kept in `pending` and decoded with the next piece, so it is not lost.
#[must_use]
pub fn parse_keys_buffered(pending: &mut Vec<u8>, bytes: &[u8]) -> Vec<Key> {
    pending.extend_from_slice(bytes);
    let keep = incomplete_tail_len(pending);
    let complete = pending.len() - keep;
    let keys = parse_keys(pending.get(..complete).unwrap_or_default());
    pending.drain(..complete);
    keys
}

/// How many bytes at the end of `bytes` start a character that is not finished yet.
fn incomplete_tail_len(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let Some(&byte) = bytes.get(bytes.len() - back) else {
            break;
        };
        if (0x80..0xc0).contains(&byte) {
            continue;
        }
        return if utf8_len(byte) > back { back } else { 0 };
    }
    0
}

fn parse_one(rest: &[u8]) -> (Key, usize) {
    match rest {
        [0x1b, b'[' | b'O', b'A', ..] => (Key::Up, 3),
        [0x1b, b'[' | b'O', b'B', ..] => (Key::Down, 3),
        [0x1b, b'[', tail @ ..] => {
            let body = tail.iter().position(|byte| (0x40..=0x7e).contains(byte));
            (Key::Other, body.map_or(rest.len(), |at| at + 3))
        }
        [0x1b] => (Key::Escape, 1),
        [0x0d, ..] => (Key::Enter, 1),
        [0x7f | 0x08, ..] => (Key::Backspace, 1),
        [0x03, ..] => (Key::Interrupt, 1),
        [first, ..] => {
            let len = utf8_len(*first);
            let decoded = rest
                .get(..len)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .and_then(|text| text.chars().next());
            match decoded {
                Some(ch) if !ch.is_control() => (Key::Char(ch), len),
                _ => (Key::Other, len),
            }
        }
        [] => (Key::Other, 1),
    }
}

const fn utf8_len(first: u8) -> usize {
    match first {
        0xf0..=0xff => 4,
        0xe0..=0xef => 3,
        0xc0..=0xdf => 2,
        _ => 1,
    }
}

/// Applies one key to the app and says what the event loop should do next.
pub fn handle_key(app: &mut App, key: Key) -> Action {
    match app.mode.clone() {
        Mode::Browse => browse_key(app, key),
        Mode::NewThread { repo } => new_thread_key(app, key, repo),
        Mode::ConfirmDelete => confirm_delete_key(app, key),
    }
}

fn browse_key(app: &mut App, key: Key) -> Action {
    match key {
        Key::Up | Key::Char('k') => {
            app.move_selection(-1);
            Action::None
        }
        Key::Down | Key::Char('j') => {
            app.move_selection(1);
            Action::None
        }
        Key::Char('q') | Key::Interrupt => Action::Quit,
        Key::Char('r') => Action::Refresh,
        Key::Char('s') => Action::Sync,
        Key::Char('R') => match app.selected() {
            Some(thread) if thread.status == ThreadStatus::Failed => Action::Retry {
                id: thread.id.as_str().to_owned(),
            },
            Some(_) => {
                app.set_status("only a failed thread can be retried");
                Action::None
            }
            None => {
                app.set_status("no thread selected");
                Action::None
            }
        },
        Key::Char('n') => {
            app.mode = Mode::NewThread {
                repo: String::new(),
            };
            Action::None
        }
        Key::Char('d') => {
            if app.selected().is_some() {
                app.mode = Mode::ConfirmDelete;
            } else {
                app.set_status("no thread selected");
            }
            Action::None
        }
        Key::Enter | Key::Escape | Key::Backspace | Key::Char(_) | Key::Other => Action::None,
    }
}

fn new_thread_key(app: &mut App, key: Key, mut repo: String) -> Action {
    match key {
        Key::Char(ch) => {
            repo.push(ch);
            app.mode = Mode::NewThread { repo };
            Action::None
        }
        Key::Backspace => {
            repo.pop();
            app.mode = Mode::NewThread { repo };
            Action::None
        }
        Key::Escape | Key::Interrupt => {
            app.mode = Mode::Browse;
            app.set_status("cancelled");
            Action::None
        }
        Key::Enter => {
            app.mode = Mode::Browse;
            if repo.trim().is_empty() {
                app.set_status("type a repository path or URL first");
                Action::None
            } else {
                Action::Create {
                    repo: repo.trim().to_owned(),
                }
            }
        }
        Key::Up | Key::Down | Key::Other => {
            app.mode = Mode::NewThread { repo };
            Action::None
        }
    }
}

fn confirm_delete_key(app: &mut App, key: Key) -> Action {
    app.mode = Mode::Browse;
    if let (Key::Char('y'), Some(thread)) = (key, app.selected()) {
        return Action::Delete {
            id: thread.id.as_str().to_owned(),
        };
    }
    app.set_status("delete cancelled");
    Action::None
}

/// Renders one frame for a terminal of `width` by `height` cells.
///
/// Lines are joined with `\r\n` so the frame works in raw mode.
#[must_use]
pub fn render(app: &App, width: u16, height: u16) -> String {
    let width = usize::from(width).max(MIN_WIDTH);
    let height = usize::from(height).max(MIN_HEIGHT);
    let list_width = (width / 3).clamp(LIST_MIN_WIDTH, LIST_MAX_WIDTH);
    let detail_width = width.saturating_sub(list_width + SEPARATOR.chars().count());
    let body_height = height - HEADER_LINES - FOOTER_LINES;

    let list = list_lines(app);
    let detail = detail_lines(app);
    let mut lines = Vec::with_capacity(height);
    lines.push(fit(&header_line(app), width));
    for row in 0..body_height {
        let left = list.get(row).map_or("", String::as_str);
        let right = detail.get(row).map_or("", String::as_str);
        lines.push(format!(
            "{}{SEPARATOR}{}",
            fit(left, list_width),
            fit(right, detail_width)
        ));
    }
    lines.push(fit(&prompt_line(app), width));
    lines.push(fit(app.status(), width));
    lines.join("\r\n")
}

fn header_line(app: &App) -> String {
    let count = format!("any — {} thread(s)", app.threads().len());
    if app.remote.is_empty() {
        count
    } else {
        format!("{count} — {}", app.remote)
    }
}

fn owner_label(app: &App, owner: &str) -> String {
    app.owners
        .iter()
        .find(|(id, _)| id == owner)
        .map_or_else(|| owner.to_owned(), |(_, name)| name.clone())
}

fn prompt_line(app: &App) -> String {
    match app.mode() {
        Mode::Browse => BROWSE_HELP.to_owned(),
        Mode::NewThread { repo } => format!("new thread, repo path or URL: {repo}_   {NEW_HELP}"),
        Mode::ConfirmDelete => app.selected().map_or_else(String::new, |thread| {
            format!("delete \"{}\"? press y to confirm", thread.title)
        }),
    }
}

fn list_lines(app: &App) -> Vec<String> {
    app.threads()
        .iter()
        .enumerate()
        .map(|(index, thread)| {
            let marker = if index == app.selected { "▸ " } else { "  " };
            format!("{marker}{}", thread.title)
        })
        .collect()
}

fn detail_lines(app: &App) -> Vec<String> {
    let Some(thread) = app.selected() else {
        return vec![EMPTY_HINT.to_owned()];
    };
    vec![
        format!("title   {}", thread.title),
        format!("id      {}", thread.id),
        format!("status  {}", thread.status.as_str()),
        format!("repo    {}", thread.repo),
        format!("clone   {}", thread.clone_path),
        format!("owner   {}", owner_label(app, thread.owner.as_str())),
    ]
}

/// Pads or cuts `text` to exactly `width` characters.
fn fit(text: &str, width: usize) -> String {
    let mut out: String = text.chars().take(width).collect();
    let used = out.chars().count();
    out.extend(std::iter::repeat_n(' ', width.saturating_sub(used)));
    out
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use any_core::{DeviceId, Thread, ThreadId, ThreadStatus};

    use super::{Action, App, Key, Mode, handle_key, parse_keys, render};

    type TestResult = Result<(), Box<dyn Error>>;

    fn thread(title: &str, fill: char) -> Result<Thread, Box<dyn Error>> {
        Ok(Thread {
            id: ThreadId::parse(&fill.to_string().repeat(32))?,
            repo: "/srv/app".to_owned(),
            title: title.to_owned(),
            clone_path: "/clones/x".to_owned(),
            status: ThreadStatus::Ready,
            owner: DeviceId::parse(&"d".repeat(32))?,
            deleted: false,
        })
    }

    fn selected_title(app: &App) -> Option<&str> {
        app.selected().map(|thread| thread.title.as_str())
    }

    fn type_text(app: &mut App, text: &str) -> Action {
        let mut last = Action::None;
        for ch in text.chars() {
            last = handle_key(app, Key::Char(ch));
        }
        last
    }

    #[test]
    fn arrow_keys_and_jk_move_the_selection_within_bounds() -> TestResult {
        let mut app = App::new(vec![thread("one", 'a')?, thread("two", 'b')?]);
        assert_eq!(selected_title(&app), Some("one"));
        handle_key(&mut app, Key::Down);
        assert_eq!(selected_title(&app), Some("two"));
        handle_key(&mut app, Key::Char('j'));
        assert_eq!(selected_title(&app), Some("two"));
        handle_key(&mut app, Key::Up);
        handle_key(&mut app, Key::Char('k'));
        assert_eq!(selected_title(&app), Some("one"));
        Ok(())
    }

    #[test]
    fn q_quits_r_refreshes_and_s_syncs() {
        let mut app = App::new(Vec::new());
        assert_eq!(handle_key(&mut app, Key::Char('q')), Action::Quit);
        assert_eq!(handle_key(&mut app, Key::Interrupt), Action::Quit);
        assert_eq!(handle_key(&mut app, Key::Char('r')), Action::Refresh);
        assert_eq!(handle_key(&mut app, Key::Char('s')), Action::Sync);
        assert_eq!(handle_key(&mut app, Key::Other), Action::None);
    }

    #[test]
    fn n_then_text_then_enter_creates_a_thread() {
        let mut app = App::new(Vec::new());
        handle_key(&mut app, Key::Char('n'));
        type_text(&mut app, "/srv/a b");
        handle_key(&mut app, Key::Backspace);
        let action = handle_key(&mut app, Key::Enter);
        assert_eq!(
            action,
            Action::Create {
                repo: "/srv/a".to_owned()
            }
        );
        assert_eq!(app.mode(), &Mode::Browse);
    }

    #[test]
    fn enter_on_an_empty_repo_creates_nothing() {
        let mut app = App::new(Vec::new());
        handle_key(&mut app, Key::Char('n'));
        assert_eq!(handle_key(&mut app, Key::Enter), Action::None);
        assert!(app.status().contains("type a repository"));
    }

    #[test]
    fn escape_cancels_new_thread() {
        let mut app = App::new(Vec::new());
        handle_key(&mut app, Key::Char('n'));
        handle_key(&mut app, Key::Char('x'));
        assert_eq!(handle_key(&mut app, Key::Escape), Action::None);
        assert_eq!(app.mode(), &Mode::Browse);
    }

    #[test]
    fn d_then_y_deletes_the_selected_thread() -> TestResult {
        let mut app = App::new(vec![thread("one", 'a')?]);
        handle_key(&mut app, Key::Char('d'));
        assert_eq!(app.mode(), &Mode::ConfirmDelete);
        assert_eq!(
            handle_key(&mut app, Key::Char('y')),
            Action::Delete { id: "a".repeat(32) }
        );
        Ok(())
    }

    #[test]
    fn d_then_any_other_key_cancels() -> TestResult {
        let mut app = App::new(vec![thread("one", 'a')?]);
        handle_key(&mut app, Key::Char('d'));
        assert_eq!(handle_key(&mut app, Key::Char('n')), Action::None);
        assert_eq!(app.mode(), &Mode::Browse);
        assert_eq!(app.status(), "delete cancelled");
        Ok(())
    }

    #[test]
    fn d_on_an_empty_list_does_nothing() {
        let mut app = App::new(Vec::new());
        handle_key(&mut app, Key::Char('d'));
        assert_eq!(app.mode(), &Mode::Browse);
        assert_eq!(app.status(), "no thread selected");
    }

    #[test]
    fn escape_sequences_and_control_bytes_decode() {
        assert_eq!(parse_keys(b"\x1b[A"), [Key::Up]);
        assert_eq!(parse_keys(b"\x1bOB"), [Key::Down]);
        assert_eq!(parse_keys(b"\r"), [Key::Enter]);
        assert_eq!(parse_keys(b"\x7f"), [Key::Backspace]);
        assert_eq!(parse_keys(b"\x1b"), [Key::Escape]);
        assert_eq!(parse_keys(b"\x03"), [Key::Interrupt]);
        assert_eq!(parse_keys(b" "), [Key::Char(' ')]);
        assert_eq!(parse_keys(b"x"), [Key::Char('x')]);
    }

    #[test]
    fn one_read_with_several_keys_yields_each_key_in_order() {
        assert_eq!(
            parse_keys(b"ab\x1b[B\r"),
            [Key::Char('a'), Key::Char('b'), Key::Down, Key::Enter]
        );
        assert_eq!(
            parse_keys("é/".as_bytes()),
            [Key::Char('é'), Key::Char('/')]
        );
        assert_eq!(parse_keys(b"\x1b[3~"), [Key::Other]);
    }

    #[test]
    fn render_shows_title_and_selection_marker() -> TestResult {
        let app = App::new(vec![thread("fix login", 'a')?]);
        let frame = render(&app, 80, 12);
        assert!(frame.contains("▸ fix login"), "frame was:\n{frame}");
        assert!(frame.contains("1 thread(s)"));
        Ok(())
    }

    #[test]
    fn render_shows_the_prompt_while_typing_a_repo() {
        let mut app = App::new(Vec::new());
        handle_key(&mut app, Key::Char('n'));
        type_text(&mut app, "/srv/app");
        let frame = render(&app, 100, 12);
        assert!(
            frame.contains("repo path or URL: /srv/app_"),
            "frame was:\n{frame}"
        );
    }

    #[test]
    fn render_lines_are_exactly_the_terminal_width() -> TestResult {
        let app = App::new(vec![thread("a title that is long enough to be cut", 'a')?]);
        for line in render(&app, 60, 10).split("\r\n") {
            assert_eq!(line.chars().count(), 60, "bad line: {line:?}");
        }
        Ok(())
    }

    #[test]
    fn empty_list_shows_a_hint() {
        let frame = render(&App::new(Vec::new()), 100, 10);
        assert!(frame.contains("press n to create one"));
    }

    #[test]
    fn a_character_split_across_reads_is_not_lost() {
        let bytes = "é!".as_bytes();
        let mut pending = Vec::new();
        assert_eq!(super::parse_keys_buffered(&mut pending, &bytes[..1]), []);
        assert_eq!(
            super::parse_keys_buffered(&mut pending, &bytes[1..]),
            [Key::Char('é'), Key::Char('!')]
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn capital_r_retries_only_a_failed_thread() -> TestResult {
        let mut failed = thread("broken", 'a')?;
        failed.status = ThreadStatus::Failed;
        let mut app = App::new(vec![thread("fine", 'b')?, failed]);
        assert_eq!(handle_key(&mut app, Key::Char('R')), Action::None);
        assert!(app.status().contains("only a failed thread"));
        handle_key(&mut app, Key::Down);
        assert_eq!(
            handle_key(&mut app, Key::Char('R')),
            Action::Retry { id: "a".repeat(32) }
        );
        Ok(())
    }

    #[test]
    fn owner_shows_the_device_name_when_known() -> TestResult {
        let mut app = App::new(vec![thread("one", 'a')?]);
        assert!(render(&app, 100, 12).contains(&format!("owner   {}", "d".repeat(32))));
        app.set_remote("synced 3s ago", vec![("d".repeat(32), "laptop".to_owned())]);
        let frame = render(&app, 100, 12);
        assert!(frame.contains("owner   laptop"), "frame was:\n{frame}");
        assert!(frame.contains("synced 3s ago"));
        Ok(())
    }
}
