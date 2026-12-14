use crate::args::Args;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::fmt;
use std::io::{self, BufRead, Write};
use thiserror::Error;

const PASSWORD_PROMPT: &str = "Enter wallet password: ";
const MAX_PASSWORD_LEN: usize = 1024;

#[derive(Error)]
pub enum PasswordError {
    #[error("password entry was interrupted")]
    Interrupted,
    #[error("failed to read the wallet password: {0}")]
    Input(#[from] io::Error),
    #[error("the value exceeds the maximum allowed password length")]
    TooLong,
    #[error("no terminal to prompt for the wallet password; use --password-stdin or --password: {0}")]
    NoTerminal(#[source] io::Error),
    #[error("no wallet password on stdin")]
    NoInput,
}

impl fmt::Debug for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

struct RawModeGuard;

impl RawModeGuard {
    fn enable() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        Ok(Self)
    }

    fn disable(self) -> io::Result<()> {
        std::mem::forget(self);
        terminal::disable_raw_mode()
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

pub fn resolve_password(args: &Args) -> Result<String, PasswordError> {
    let password = match &args.password {
        Some(password) => password.clone(),
        None if args.password_stdin => read_password_from_stdin(io::stdin().lock())?,
        None => prompt_hidden_password()?,
    };
    validate(password)
}

fn validate(password: String) -> Result<String, PasswordError> {
    if password.len() > MAX_PASSWORD_LEN {
        return Err(PasswordError::TooLong);
    }
    Ok(password)
}

fn read_password_from_stdin(input: impl BufRead) -> Result<String, PasswordError> {
    let mut line = Vec::with_capacity(MAX_PASSWORD_LEN.saturating_add(2));
    if input.take((MAX_PASSWORD_LEN as u64).saturating_add(2)).read_until(b'\n', &mut line)? == 0 {
        return Err(PasswordError::NoInput);
    }
    while matches!(line.last(), Some(b'\r' | b'\n')) {
        line.pop();
    }
    if line.len() > MAX_PASSWORD_LEN {
        return Err(PasswordError::TooLong);
    }
    String::from_utf8(line)
        .map_err(|_| PasswordError::Input(io::Error::new(io::ErrorKind::InvalidData, "stream did not contain valid UTF-8")))
}

fn prompt_hidden_password() -> Result<String, PasswordError> {
    let raw_mode_guard = RawModeGuard::enable().map_err(PasswordError::NoTerminal)?;
    let _ = write!(io::stderr(), "{PASSWORD_PROMPT}");
    let typed = read_typed_password(event::read);
    raw_mode_guard.disable()?;
    let _ = writeln!(io::stderr());
    typed
}

fn read_typed_password(mut next_event: impl FnMut() -> io::Result<Event>) -> Result<String, PasswordError> {
    let mut password = String::new();
    loop {
        let Event::Key(key) = next_event()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let shortcut = key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter => return Ok(password),
            KeyCode::Char('c') if shortcut => return Err(PasswordError::Interrupted),
            KeyCode::Char('d') if shortcut && password.is_empty() => return Err(PasswordError::Interrupted),
            KeyCode::Char(_) if shortcut => {}
            KeyCode::Char(c) => password.push(c),
            KeyCode::Backspace => {
                password.pop();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_keys(keys: Vec<KeyEvent>) -> Result<String, PasswordError> {
        let mut keys = keys.into_iter();
        read_typed_password(|| Ok(Event::Key(keys.next().expect("keys end with Enter, Ctrl-C or Ctrl-D"))))
    }

    fn args(cli: &[&str]) -> Args {
        let argv = std::iter::once("kaspa-wallet-daemon").chain(cli.iter().copied()).chain(["--network-id", "mainnet"]);
        Args::try_parse_from(argv).unwrap()
    }

    #[test]
    fn given_password_is_returned_without_prompting() {
        assert!(matches!(resolve_password(&args(&["-p", "given"])).as_deref(), Ok("given")));
        let mut empty = args(&[]);
        empty.password = Some(String::new());
        assert!(matches!(resolve_password(&empty).as_deref(), Ok("")));
    }

    #[test]
    fn given_password_over_the_limit_is_refused() {
        let mut long = args(&[]);
        long.password = Some("a".repeat(MAX_PASSWORD_LEN + 1));
        assert!(matches!(resolve_password(&long), Err(PasswordError::TooLong)));
    }

    #[test]
    fn password_line_ends_at_the_first_line_break() {
        for input in ["secret\n", "secret\r\n", "secret", "secret\nnext\n"] {
            let result = read_password_from_stdin(input.as_bytes());
            assert!(matches!(result.as_deref(), Ok("secret")), "input {input:?}: {result:?}");
        }
    }

    #[test]
    fn missing_password_line_is_refused_and_an_empty_line_is_an_empty_password() {
        let result = read_password_from_stdin(&b""[..]);
        assert!(matches!(result, Err(PasswordError::NoInput)), "{result:?}");
        for (input, expected) in [("\n", ""), ("\r\n", ""), ("   \n", "   ")] {
            let result = read_password_from_stdin(input.as_bytes());
            assert!(matches!(result.as_deref(), Ok(password) if password == expected), "input {input:?}: {result:?}");
        }
    }

    #[test]
    fn password_line_length_is_limited() {
        let max = "a".repeat(MAX_PASSWORD_LEN);
        for input in [max.clone(), format!("{max}\n"), format!("{max}\r\n")] {
            let result = read_password_from_stdin(input.as_bytes()).and_then(validate);
            assert!(matches!(result.as_deref(), Ok(password) if password == max), "{result:?}");
        }
        let over = "a".repeat(MAX_PASSWORD_LEN + 1);
        for input in [over.clone(), format!("{over}\n"), "a".repeat(1 << 20)] {
            let result = read_password_from_stdin(input.as_bytes()).and_then(validate);
            assert!(matches!(result, Err(PasswordError::TooLong)), "{result:?}");
        }
    }

    #[test]
    fn over_long_multibyte_line_is_a_length_error() {
        for input in [format!("{}\u{e9}\n", "a".repeat(1025)), format!("{}\u{20ac}\n", "a".repeat(1024))] {
            let result = read_password_from_stdin(input.as_bytes());
            assert!(matches!(result, Err(PasswordError::TooLong)), "{result:?}");
        }
        let at_limit = format!("{}\u{e9}", "a".repeat(MAX_PASSWORD_LEN - 2));
        let result = read_password_from_stdin(format!("{at_limit}\n").as_bytes()).and_then(validate);
        assert!(matches!(result.as_deref(), Ok(password) if password == at_limit), "{result:?}");
    }

    #[test]
    fn unreadable_password_line_is_a_read_error() {
        let result = read_password_from_stdin(&b"\xff\n"[..]);
        assert!(matches!(&result, Err(PasswordError::Input(err)) if err.kind() == io::ErrorKind::InvalidData), "{result:?}");
    }

    #[test]
    fn typed_password_ends_at_enter_and_backspace_erases() {
        let keys = vec![
            press(KeyCode::Backspace),
            press(KeyCode::Char('p')),
            press(KeyCode::Char('x')),
            press(KeyCode::Backspace),
            KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT),
            press(KeyCode::Enter),
        ];
        assert!(matches!(type_keys(keys).as_deref(), Ok("pW")));
    }

    #[test]
    fn ctrl_c_interrupts_the_prompt() {
        assert!(matches!(type_keys(vec![press(KeyCode::Char('p')), ctrl('c')]), Err(PasswordError::Interrupted)));
    }

    #[test]
    fn ctrl_d_ends_an_empty_prompt_and_is_ignored_after_characters() {
        assert!(matches!(type_keys(vec![ctrl('d')]), Err(PasswordError::Interrupted)));
        assert!(matches!(type_keys(vec![press(KeyCode::Char('p')), ctrl('d'), press(KeyCode::Enter)]).as_deref(), Ok("p")));
    }

    #[test]
    fn key_releases_and_ctrl_chords_are_not_typed() {
        let release = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release);
        let ctrl_shift = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        let alt_gr = KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        let keys = vec![
            press(KeyCode::Char('p')),
            release(KeyCode::Char('p')),
            release(KeyCode::Enter),
            ctrl('u'),
            ctrl_shift,
            alt_gr,
            press(KeyCode::Enter),
        ];
        assert!(matches!(type_keys(keys).as_deref(), Ok("p@")));
    }

    #[test]
    fn event_read_error_is_an_input_error() {
        let result = read_typed_password(|| Err(io::ErrorKind::BrokenPipe.into()));
        assert!(matches!(&result, Err(PasswordError::Input(err)) if err.kind() == io::ErrorKind::BrokenPipe), "{result:?}");
    }
}
