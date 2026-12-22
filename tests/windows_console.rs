//! Drive nano.exe with real keystrokes in a pseudoconsole, and compare the files
//! that it saves.  Unit tests cannot see what a console does to key presses, to
//! ^C, and to the input mode while another program is running.
//!
//! NANO_EXE names another executable to test.  That makes it possible to run the
//! tests from WSL, where the path that Cargo compiled in means nothing.
#![cfg(windows)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

const PATIENCE: Duration = Duration::from_secs(20);

const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";
const SAVE: &str = "\x13";
const EXIT: &str = "\x18";
const UNDO: &str = "\x1bu";
const REDO: &str = "\x1be";

struct Editor {
    child: Box<dyn Child + Send + Sync>,
    // Dropping this closes the pseudoconsole, like closing the window does.
    master: Option<Box<dyn MasterPty + Send>>,
    keyboard: Arc<Mutex<Box<dyn Write + Send>>>,
    shown: Arc<Mutex<Vec<u8>>>,
    folder: tempfile::TempDir,
}

impl Editor {
    fn file(&self) -> PathBuf {
        self.folder.path().join("file.txt")
    }

    /// Send keys.  The console holds on to them until nano is ready for them.
    fn press(&self, keys: &[&str]) {
        let mut keyboard = self.keyboard.lock().unwrap();
        for key in keys {
            keyboard.write_all(key.as_bytes()).unwrap();
        }
        keyboard.flush().unwrap();
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().unwrap()).into_owned()
    }

    fn wait_until(&self, what: &str, condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < PATIENCE,
                "waited in vain for {what}; the file holds {:?}; the terminal got {:?}",
                std::fs::read(self.file())
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
                self.screen(),
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_file(&self, name: &str, expected: &str) {
        let path = self.folder.path().join(name);
        self.wait_until(&format!("{name} to hold {expected:?}"), || {
            std::fs::read(&path).is_ok_and(|bytes| bytes == expected.as_bytes())
        });
    }

    fn wait_for_text(&self, text: &str) {
        self.wait_until(&format!("{text:?} on the screen"), || {
            self.screen().contains(text)
        });
    }

    /// Leave the editor, which proves that it still listens to the keyboard.
    fn quit(mut self) {
        self.press(&[EXIT]);
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                start.elapsed() < PATIENCE,
                "nano did not exit: {:?}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        drop(self.master.take());
    }
}

/// What to start nano with.
struct Setup {
    text: &'static str,
    arguments: Vec<String>,
    rcfile: Option<String>,
    environment: Vec<(&'static str, String)>,
    /// Files to create next to the one that gets edited.
    files: Vec<(&'static str, &'static str)>,
}

impl Setup {
    fn new(text: &'static str) -> Self {
        Self {
            text,
            arguments: Vec::new(),
            rcfile: None,
            environment: Vec::new(),
            files: Vec::new(),
        }
    }

    fn start(self) -> Editor {
        let folder = tempfile::tempdir().unwrap();
        self.start_in(folder)
    }

    fn start_in(self, folder: tempfile::TempDir) -> Editor {
        std::fs::write(folder.path().join("file.txt"), self.text).unwrap();
        for (name, content) in &self.files {
            std::fs::write(folder.path().join(name), content).unwrap();
        }

        let executable =
            std::env::var_os("NANO_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_nano").into());
        assert!(
            Path::new(&executable).is_file(),
            "no such file: {executable:?}"
        );
        let mut command = CommandBuilder::new(executable);
        command.cwd(folder.path());
        command.env_remove("SHELL");
        for (name, value) in &self.environment {
            command.env(name, value);
        }
        match &self.rcfile {
            Some(content) => {
                std::fs::write(folder.path().join("nanorc"), content).unwrap();
                command.arg("--rcfile=nanorc");
            }
            None => command.arg("--ignorercfiles"),
        }
        command.args(&self.arguments);
        command.arg("file.txt");

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut output = pair.master.try_clone_reader().unwrap();
        let keyboard = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let child = pair.slave.spawn_command(command).unwrap();

        let shown = Arc::new(Mutex::new(Vec::new()));
        {
            let shown = Arc::clone(&shown);
            let keyboard = Arc::clone(&keyboard);
            std::thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(amount @ 1..) = output.read(&mut chunk) {
                    // The pseudoconsole starts by asking where the cursor is,
                    // and passes nothing on until it gets an answer.
                    if chunk[..amount]
                        .windows(4)
                        .any(|window| window == b"\x1b[6n")
                    {
                        let mut keyboard = keyboard.lock().unwrap();
                        let _ = keyboard.write_all(b"\x1b[1;1R");
                        let _ = keyboard.flush();
                    }
                    shown.lock().unwrap().extend_from_slice(&chunk[..amount]);
                }
            });
        }

        let editor = Editor {
            child,
            master: Some(pair.master),
            keyboard,
            shown,
            folder,
        };
        editor.wait_for_text("file.txt");
        editor
    }
}

/// Edit the text with the given keys, save it, and check what ended up on disk.
#[track_caller]
fn check(text: &'static str, keys: &[&str], expected: &str) {
    check_setup(Setup::new(text), keys, expected);
}

#[track_caller]
fn check_setup(setup: Setup, keys: &[&str], expected: &str) {
    let editor = setup.start();
    editor.press(keys);
    editor.press(&[SAVE]);
    editor.wait_for_file("file.txt", expected);
    editor.quit();
}

#[test]
fn typing_undoing_and_saving() {
    check(
        "one\r\ntwo\r\n",
        &[DOWN, "X", "Y", UNDO, REDO, RIGHT, "Z"],
        "one\r\nXYtZwo\r\n",
    );
}
