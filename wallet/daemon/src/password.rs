use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::io::{self, BufRead, IsTerminal};

const PASSWORD_PROMPT: &str = "Enter wallet password: ";
const NO_PASSWORD_ERROR: &str = "no wallet password provided";
const INTERRUPTED_EXIT_CODE: i32 = 1;

#[derive(Debug, PartialEq)]
enum PasswordSource {
    CommandLine(String),
    HiddenPrompt,
    StdinLine,
}

#[derive(Debug, PartialEq)]
enum TypedPassword {
    Entered(String),
    Interrupted,
}

pub fn resolve_password(password: Option<String>) -> Result<String, String> {
    match password_source(password, io::stdin().is_terminal()) {
        PasswordSource::CommandLine(password) => Ok(password),
        PasswordSource::HiddenPrompt => prompt_hidden_password().map_err(read_error),
        PasswordSource::StdinLine => read_first_line(io::stdin().lock()),
    }
}

fn password_source(password: Option<String>, stdin_is_terminal: bool) -> PasswordSource {
    match password {
        Some(password) => PasswordSource::CommandLine(password),
        None if stdin_is_terminal => PasswordSource::HiddenPrompt,
        None => PasswordSource::StdinLine,
    }
}

fn prompt_hidden_password() -> io::Result<String> {
    eprint!("{PASSWORD_PROMPT}");
    terminal::enable_raw_mode()?;
    let typed = read_typed_password(event::read);
    terminal::disable_raw_mode()?;
    eprintln!();
    match typed? {
        TypedPassword::Entered(password) => Ok(password),
        TypedPassword::Interrupted => std::process::exit(INTERRUPTED_EXIT_CODE),
    }
}

fn read_typed_password(mut next_event: impl FnMut() -> io::Result<Event>) -> io::Result<TypedPassword> {
    let mut password = String::new();
    loop {
        let Event::Key(key) = next_event()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Enter, _) => return Ok(TypedPassword::Entered(password)),
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => return Ok(TypedPassword::Interrupted),
            (KeyCode::Char(_), KeyModifiers::CONTROL) => {}
            (KeyCode::Char(c), _) => password.push(c),
            (KeyCode::Backspace, _) => {
                password.pop();
            }
            _ => {}
        }
    }
}

fn read_first_line(mut reader: impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => Err(NO_PASSWORD_ERROR.to_string()),
        Ok(_) => {
            if line.ends_with('\n') {
                line.pop();
                if line.ends_with('\r') {
                    line.pop();
                }
            }
            Ok(line)
        }
        Err(err) => Err(read_error(err)),
    }
}

fn read_error(err: io::Error) -> String {
    format!("failed to read the wallet password: {}", err)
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

    fn type_keys(keys: Vec<KeyEvent>) -> TypedPassword {
        let mut keys = keys.into_iter();
        read_typed_password(|| Ok(Event::Key(keys.next().expect("keys end with Enter or Ctrl-C")))).unwrap()
    }

    #[test]
    fn command_line_password_is_used_on_any_stdin() {
        for stdin_is_terminal in [true, false] {
            assert_eq!(password_source(Some("given".into()), stdin_is_terminal), PasswordSource::CommandLine("given".into()));
        }
        assert_eq!(password_source(Some(String::new()), false), PasswordSource::CommandLine(String::new()));
    }

    #[test]
    fn missing_password_is_prompted_on_a_terminal_and_read_from_stdin_otherwise() {
        assert_eq!(password_source(None, true), PasswordSource::HiddenPrompt);
        assert_eq!(password_source(None, false), PasswordSource::StdinLine);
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
        assert_eq!(type_keys(keys), TypedPassword::Entered("pW".into()));
    }

    #[test]
    fn ctrl_c_interrupts_the_prompt() {
        assert_eq!(type_keys(vec![press(KeyCode::Char('p')), ctrl('c')]), TypedPassword::Interrupted);
    }

    #[test]
    fn key_releases_and_ctrl_chords_are_not_typed() {
        let release = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release);
        let alt_gr = KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT);
        let keys = vec![
            press(KeyCode::Char('p')),
            release(KeyCode::Char('p')),
            release(KeyCode::Enter),
            ctrl('u'),
            alt_gr,
            press(KeyCode::Enter),
        ];
        assert_eq!(type_keys(keys), TypedPassword::Entered("p@".into()));
    }

    #[test]
    fn stdin_password_is_the_first_line_without_its_line_ending() {
        let cases = [("secret\n", "secret"), ("secret\r\n", "secret"), ("secret", "secret"), ("secret\nnext\n", "secret"), ("\n", "")];
        for (input, password) in cases {
            assert_eq!(read_first_line(input.as_bytes()).unwrap(), password, "{input:?}");
        }
    }

    #[test]
    fn empty_stdin_is_refused() {
        assert_eq!(read_first_line(io::empty()).unwrap_err(), NO_PASSWORD_ERROR);
    }

    #[test]
    fn non_utf8_stdin_is_refused() {
        let err = read_first_line(&b"\xff\xfe\n"[..]).unwrap_err();
        assert!(err.starts_with("failed to read the wallet password: "), "{err}");
    }
}
