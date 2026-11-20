use super::{Result, safe};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone)]
pub(super) enum Target {
    Sql,
    Parameters,
    StorageOperation,
    Field {
        server: bool,
        key: String,
        plain: bool,
    },
    Outcome,
    Quit,
    Reload(bool),
}

pub(super) struct Editor {
    pub title: String,
    pub target: Target,
    pub text: String,
    pub cursor: usize,
    pub multiline: bool,
}

pub(super) enum Action {
    Continue,
    Apply,
    Cancel,
}

impl Editor {
    pub fn new(title: &str, target: Target, text: String, multiline: bool) -> Self {
        Self {
            title: title.into(),
            target,
            cursor: text.len(),
            text,
            multiline,
        }
    }

    pub fn insert(&mut self, text: &str) -> Result<()> {
        if self.text.len().saturating_add(text.len()) > super::config::MAX_TEXT {
            return Err("Editor exceeds the 1 MiB limit".into());
        }
        if text
            .chars()
            .any(|c| c.is_control() && c != '\t' && !(self.multiline && c == '\n'))
        {
            return Err("Unsupported control character in pasted text".into());
        }
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        Ok(())
    }

    pub fn position(&self) -> (usize, usize) {
        let prefix = &self.text[..self.cursor];
        (
            prefix.bytes().filter(|byte| *byte == b'\n').count(),
            safe(prefix.rsplit('\n').next().unwrap_or("")).len(),
        )
    }

    pub fn key(&mut self, key: KeyEvent) -> Result<Action> {
        use KeyCode::*;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                Char('g') => return Ok(Action::Apply),
                Char('c') => return Ok(Action::Cancel),
                Char('u') => {
                    self.text.clear();
                    self.cursor = 0;
                }
                Char('a') => {
                    self.cursor = self.text[..self.cursor]
                        .rfind('\n')
                        .map_or(0, |index| index + 1)
                }
                Char('e') => {
                    self.cursor = self.text[self.cursor..]
                        .find('\n')
                        .map_or(self.text.len(), |index| self.cursor + index)
                }
                _ => {}
            }
            return Ok(Action::Continue);
        }
        match key.code {
            Esc => return Ok(Action::Cancel),
            Enter if !self.multiline => return Ok(Action::Apply),
            Enter => self.insert("\n")?,
            Tab => self.insert("\t")?,
            Char(c) if !key.modifiers.contains(KeyModifiers::ALT) => self.insert(&c.to_string())?,
            Left | Backspace if self.cursor > 0 => {
                let previous = self.text[..self.cursor]
                    .char_indices()
                    .next_back()
                    .unwrap()
                    .0;
                if key.code == Backspace {
                    self.text.drain(previous..self.cursor);
                }
                self.cursor = previous;
            }
            Right | Delete if self.cursor < self.text.len() => {
                let next =
                    self.cursor + self.text[self.cursor..].chars().next().unwrap().len_utf8();
                if key.code == Delete {
                    self.text.drain(self.cursor..next);
                } else {
                    self.cursor = next;
                }
            }
            Home => {
                self.cursor = self.text[..self.cursor]
                    .rfind('\n')
                    .map_or(0, |index| index + 1)
            }
            End => {
                self.cursor = self.text[self.cursor..]
                    .find('\n')
                    .map_or(self.text.len(), |index| self.cursor + index)
            }
            Up | Down => {
                let start = self.text[..self.cursor]
                    .rfind('\n')
                    .map_or(0, |index| index + 1);
                let column = self.text[start..self.cursor].chars().count();
                let target = if key.code == Up && start > 0 {
                    self.text[..start - 1]
                        .rfind('\n')
                        .map_or(0, |index| index + 1)
                } else if key.code == Down {
                    self.text[self.cursor..]
                        .find('\n')
                        .map_or(start, |index| self.cursor + index + 1)
                } else {
                    start
                };
                self.cursor = target
                    + self.text[target..]
                        .split('\n')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(column)
                        .map(char::len_utf8)
                        .sum::<usize>();
            }
            _ => {}
        }
        Ok(Action::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_editing_preserves_utf8_and_cancel_never_applies() {
        let mut editor = Editor::new("SQL", Target::Sql, "SELECT 'é界'".into(), true);
        editor
            .key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
        editor
            .key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(editor.text, "SELECT 'é'");
        assert!(matches!(
            editor
                .key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
                .unwrap(),
            Action::Cancel
        ));
        assert!(editor.insert("\x1b[2J").is_err());
        assert!(
            editor
                .insert(&"a".repeat(super::super::config::MAX_TEXT))
                .is_err()
        );
    }

    #[test]
    fn multiline_navigation_and_apply_keep_the_literal_statement() {
        let mut editor = Editor::new("SQL", Target::Sql, "SELECT\n'one'".into(), true);
        editor
            .key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(&editor.text[..editor.cursor], "SELEC");
        editor
            .key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(editor.cursor, editor.text.len());
        assert!(matches!(
            editor
                .key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL))
                .unwrap(),
            Action::Apply
        ));
        assert_eq!(editor.text, "SELECT\n'one'");
    }
}
