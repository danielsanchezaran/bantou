//! The monitor runs in a pseudo-terminal inside the desk's chat pane.
//!
//! The desk is only its terminal: it passes the keys on and draws the screen the program writes.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Lines kept above the screen, for scrolling back.
const SCROLLBACK: usize = 5000;

/// A program running in a pseudo-terminal, and its screen.
pub struct Chat {
    program: String,
    parser: Arc<Mutex<vt100::Parser>>,
    /// Set by the reader when the screen changed since it was last drawn.
    changed: Arc<AtomicBool>,
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    size: (u16, u16),
}

impl Chat {
    /// Starts `argv` with the extra environment `env` in a pseudo-terminal of `rows` by `cols`.
    pub fn spawn(argv: &[String], env: &[(&str, &str)], rows: u16, cols: u16) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .context("could not open a pseudo-terminal")?;
        let mut command = CommandBuilder::new(&argv[0]);
        command.args(&argv[1..]);
        command.cwd(std::env::current_dir()?);
        for (name, value) in env {
            command.env(name, value);
        }
        let child = pair.slave.spawn_command(command).with_context(|| format!("could not start `{}`", argv[0]))?;
        drop(pair.slave);
        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK)));
        let changed = Arc::new(AtomicBool::new(true));
        let mut reader = pair.master.try_clone_reader()?;
        let (screen, flag) = (Arc::clone(&parser), Arc::clone(&changed));
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            // The read ends with an error or 0 when the program exits.
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                screen.lock().expect("screen lock").process(&buffer[..count]);
                flag.store(true, Ordering::Release);
            }
            flag.store(true, Ordering::Release);
        });
        Ok(Self {
            program: argv[0].clone(),
            parser,
            changed,
            writer: pair.master.take_writer()?,
            master: pair.master,
            child,
            size: (rows, cols),
        })
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    /// Gives the program a new screen size; nothing happens when it is the current one.
    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        if (rows, cols) == self.size || rows == 0 || cols == 0 {
            return Ok(());
        }
        self.size = (rows, cols);
        self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
        self.parser.lock().expect("screen lock").screen_mut().set_size(rows, cols);
        Ok(())
    }

    /// Passes a key to the program and goes back to the newest lines.
    pub fn key(&mut self, key: KeyEvent) -> Result<()> {
        let application_cursor = {
            let mut parser = self.parser.lock().expect("screen lock");
            parser.screen_mut().set_scrollback(0);
            parser.screen().application_cursor()
        };
        self.send(&key_bytes(key, application_cursor))
    }

    /// Passes pasted text to the program, marked as a paste when the program asked for that.
    pub fn paste(&mut self, text: &str) -> Result<()> {
        if self.parser.lock().expect("screen lock").screen().bracketed_paste() {
            self.send(format!("\x1b[200~{text}\x1b[201~").as_bytes())
        } else {
            self.send(text.as_bytes())
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.changed.store(true, Ordering::Release);
        if bytes.is_empty() || self.ended() {
            return Ok(());
        }
        self.writer.write_all(bytes)?;
        Ok(self.writer.flush()?)
    }

    /// Scrolls the view by `lines`: positive goes back in time.
    pub fn scroll(&mut self, lines: isize) {
        let mut parser = self.parser.lock().expect("screen lock");
        let current = parser.screen().scrollback();
        parser.screen_mut().set_scrollback(current.saturating_add_signed(lines));
        self.changed.store(true, Ordering::Release);
    }

    /// Whether the screen changed since the last call.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// Whether the program has exited.
    pub fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Runs `draw` with the program's screen.
    pub fn with_screen<T>(&self, draw: impl FnOnce(&vt100::Screen) -> T) -> T {
        draw(self.parser.lock().expect("screen lock").screen())
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        // The program must not outlive the desk that is its terminal.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The bytes a terminal sends for a key.
pub fn key_bytes(key: KeyEvent, application_cursor: bool) -> Vec<u8> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let arrow = |letter: char| if application_cursor { format!("\x1bO{letter}") } else { format!("\x1b[{letter}") };
    let text = match key.code {
        KeyCode::Char(c) if control && c.is_ascii() => ((c.to_ascii_uppercase() as u8) & 0x1f) as char,
        KeyCode::Char(c) => c,
        // Shift+Enter and Alt+Enter mean a new line in the prompt, sent as escape + return.
        KeyCode::Enter if key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => return b"\x1b\r".to_vec(),
        KeyCode::Enter => '\r',
        KeyCode::Tab => '\t',
        KeyCode::Backspace => '\x7f',
        KeyCode::Esc => '\x1b',
        other => {
            let sequence = match other {
                KeyCode::BackTab => "\x1b[Z".to_string(),
                KeyCode::Up => arrow('A'),
                KeyCode::Down => arrow('B'),
                KeyCode::Right => arrow('C'),
                KeyCode::Left => arrow('D'),
                KeyCode::Home => arrow('H'),
                KeyCode::End => arrow('F'),
                KeyCode::Insert => "\x1b[2~".to_string(),
                KeyCode::Delete => "\x1b[3~".to_string(),
                KeyCode::PageUp => "\x1b[5~".to_string(),
                KeyCode::PageDown => "\x1b[6~".to_string(),
                _ => String::new(),
            };
            return sequence.into_bytes();
        }
    };
    let mut bytes = if alt { vec![0x1b] } else { Vec::new() };
    bytes.extend(text.encode_utf8(&mut [0; 4]).as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn keys_become_the_bytes_a_terminal_sends() {
        assert_eq!(key_bytes(key(KeyCode::Char('é'), KeyModifiers::NONE), false), "é".as_bytes());
        assert_eq!(key_bytes(key(KeyCode::Char('c'), KeyModifiers::CONTROL), false), [0x03]);
        assert_eq!(key_bytes(key(KeyCode::Char('b'), KeyModifiers::ALT), false), b"\x1bb");
        assert_eq!(key_bytes(key(KeyCode::Enter, KeyModifiers::NONE), false), b"\r");
        assert_eq!(key_bytes(key(KeyCode::Enter, KeyModifiers::SHIFT), false), b"\x1b\r");
        assert_eq!(key_bytes(key(KeyCode::Up, KeyModifiers::NONE), false), b"\x1b[A");
        assert_eq!(key_bytes(key(KeyCode::Up, KeyModifiers::NONE), true), b"\x1bOA");
        assert_eq!(key_bytes(key(KeyCode::BackTab, KeyModifiers::SHIFT), false), b"\x1b[Z");
        assert!(key_bytes(key(KeyCode::F(5), KeyModifiers::NONE), false).is_empty());
    }

    fn wait_for(chat: &Chat, wanted: &str) -> String {
        let start = Instant::now();
        loop {
            let text = chat.with_screen(|screen| screen.contents());
            if text.contains(wanted) || start.elapsed() > Duration::from_secs(5) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_program_in_the_pane_gets_the_keys_the_size_and_the_environment() {
        let script = "printf 'role=%s\\n' \"$BANTOU_ROLE\"; read line; echo \"got $line\"; stty size";
        let argv = ["sh".to_string(), "-c".to_string(), script.to_string()];
        let mut chat = Chat::spawn(&argv, &[("BANTOU_ROLE", "monitor")], 10, 40).unwrap();
        assert!(wait_for(&chat, "role=monitor").contains("role=monitor"));
        chat.resize(12, 50).unwrap();
        for c in "hi".chars() {
            chat.key(key(KeyCode::Char(c), KeyModifiers::NONE)).unwrap();
        }
        chat.key(key(KeyCode::Enter, KeyModifiers::NONE)).unwrap();
        let text = wait_for(&chat, "12 50");
        assert!(text.contains("got hi") && text.contains("12 50"), "{text}");
        let start = Instant::now();
        while !chat.ended() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(chat.ended());
    }
}
