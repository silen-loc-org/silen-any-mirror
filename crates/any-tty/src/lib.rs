//! Raw terminal mode and window size for the TUI.
//!
//! This is the only crate that calls termios and ioctl. The struct layout and
//! constants match Linux with glibc (`x86_64` and `aarch64`).
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{c_int, c_ulong};
use std::io;
use std::os::fd::RawFd;

const NCCS: usize = 32;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHONL: u32 = 0o100;
const ISIG: u32 = 0o1;
const IEXTEN: u32 = 0o100_000;
const ICRNL: u32 = 0o400;
const IXON: u32 = 0o2000;
const VTIME: usize = 5;
const VMIN: usize = 6;
const TCSANOW: c_int = 0;
const TIOCGWINSZ: c_ulong = 0x5413;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; NCCS],
    ispeed: u32,
    ospeed: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Winsize {
    row: u16,
    col: u16,
    xpixel: u16,
    ypixel: u16,
}

unsafe extern "C" {
    fn tcgetattr(fd: c_int, termios: *mut Termios) -> c_int;
    fn tcsetattr(fd: c_int, optional_actions: c_int, termios: *const Termios) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

/// Puts a terminal into raw mode. Dropping it restores the original settings.
pub struct RawMode {
    fd: RawFd,
    original: Termios,
}

impl RawMode {
    /// Switches `fd` to raw mode: no line buffering, no echo, no signals from keys.
    ///
    /// # Errors
    ///
    /// Returns an error if `fd` is not a terminal or the settings cannot be changed.
    pub fn enable(fd: RawFd) -> io::Result<Self> {
        let original = get_attributes(fd)?;
        let mut raw = original;
        raw.lflag &= !(ICANON | ECHO | ECHONL | ISIG | IEXTEN);
        raw.iflag &= !(IXON | ICRNL);
        raw.cc[VMIN] = 1;
        raw.cc[VTIME] = 0;
        set_attributes(fd, &raw)?;
        Ok(Self { fd, original })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        set_attributes(self.fd, &self.original).ok();
    }
}

/// Returns the terminal size as `(columns, rows)`.
///
/// # Errors
///
/// Returns an error if `fd` is not a terminal or reports a zero size.
pub fn window_size(fd: RawFd) -> io::Result<(u16, u16)> {
    let mut size = Winsize::default();
    // SAFETY: TIOCGWINSZ writes a `struct winsize` to the pointer. `size` is a
    // valid, writable `Winsize` with the same layout for the duration of the call.
    let code = unsafe { ioctl(fd, TIOCGWINSZ, &raw mut size) };
    if code != 0 {
        return Err(io::Error::last_os_error());
    }
    if size.col == 0 || size.row == 0 {
        return Err(io::Error::other("terminal reports a zero size"));
    }
    Ok((size.col, size.row))
}

fn get_attributes(fd: RawFd) -> io::Result<Termios> {
    let mut termios = Termios::default();
    // SAFETY: tcgetattr writes a `struct termios` to the pointer. `termios` is a
    // valid, writable value with the same layout for the duration of the call.
    let code = unsafe { tcgetattr(fd, &raw mut termios) };
    if code == 0 {
        Ok(termios)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn set_attributes(fd: RawFd, termios: &Termios) -> io::Result<()> {
    // SAFETY: tcsetattr reads a `struct termios` from the pointer. `termios` is a
    // valid reference to a value with the same layout for the duration of the call.
    let code = unsafe { tcsetattr(fd, TCSANOW, termios) };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::os::fd::AsRawFd;

    use super::{RawMode, window_size};

    #[test]
    fn raw_mode_refuses_a_pipe() -> Result<(), Box<dyn Error>> {
        let (reader, _writer) = std::io::pipe()?;
        assert!(RawMode::enable(reader.as_raw_fd()).is_err());
        Ok(())
    }

    #[test]
    fn window_size_refuses_a_pipe() -> Result<(), Box<dyn Error>> {
        let (reader, _writer) = std::io::pipe()?;
        assert!(window_size(reader.as_raw_fd()).is_err());
        Ok(())
    }
}
