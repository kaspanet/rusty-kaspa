use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::io::{self, Write};

const PASSWORD_PROMPT: &str = "Enter wallet password: ";
const NO_PASSWORD_ERROR: &str = "no wallet password provided";

pub fn resolve_password(password: Option<String>) -> Result<String, String> {
    if let Some(password) = password {
        return Ok(password);
    }
    prompt_hidden_password()
}

fn prompt_hidden_password() -> Result<String, String> {
    terminal::enable_raw_mode().map_err(|_| NO_PASSWORD_ERROR.to_string())?;
    let _ = write!(io::stderr(), "{PASSWORD_PROMPT}");
    let typed = read_typed_password(event::read);
    terminal::disable_raw_mode().map_err(read_error)?;
    let _ = writeln!(io::stderr());
    typed
}

fn read_typed_password(mut next_event: impl FnMut() -> io::Result<Event>) -> Result<String, String> {
    let mut password = String::new();
    loop {
        let Event::Key(key) = next_event().map_err(read_error)? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let shortcut = key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter => return Ok(password),
            KeyCode::Char('c') if shortcut => return Err(read_error(io::ErrorKind::Interrupted.into())),
            KeyCode::Char('d') if shortcut && password.is_empty() => return Err(NO_PASSWORD_ERROR.to_string()),
            KeyCode::Char(_) if shortcut => {}
            KeyCode::Char(c) => password.push(c),
            KeyCode::Backspace => {
                password.pop();
            }
            _ => {}
        }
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

    fn type_keys(keys: Vec<KeyEvent>) -> Result<String, String> {
        let mut keys = keys.into_iter();
        read_typed_password(|| Ok(Event::Key(keys.next().expect("keys end with Enter, Ctrl-C or Ctrl-D"))))
    }

    #[test]
    fn given_password_is_returned_without_prompting() {
        assert_eq!(resolve_password(Some("given".into())), Ok("given".into()));
        assert_eq!(resolve_password(Some(String::new())), Ok(String::new()));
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
        assert_eq!(type_keys(keys), Ok("pW".into()));
    }

    #[test]
    fn ctrl_c_interrupts_the_prompt() {
        assert_eq!(
            type_keys(vec![press(KeyCode::Char('p')), ctrl('c')]),
            Err("failed to read the wallet password: operation interrupted".into())
        );
    }

    #[test]
    fn ctrl_d_ends_an_empty_prompt_and_is_ignored_after_characters() {
        assert_eq!(type_keys(vec![ctrl('d')]), Err(NO_PASSWORD_ERROR.into()));
        assert_eq!(type_keys(vec![press(KeyCode::Char('p')), ctrl('d'), press(KeyCode::Enter)]), Ok("p".into()));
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
        assert_eq!(type_keys(keys), Ok("p@".into()));
    }
}
