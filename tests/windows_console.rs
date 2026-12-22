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
const END: &str = "\x1b[F";
const ENTER: &str = "\r";
const SAVE: &str = "\x13";
const EXIT: &str = "\x18";
const EXECUTE: &str = "\x14";
const CANCEL: &str = "\x03";
const UNDO: &str = "\x1bu";
const REDO: &str = "\x1be";
const TO_NEW_BUFFER: &str = "\x1bf";
const MARK: &str = "\x1ba";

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

    /// Wait until nano is back after another program had the screen, and check that
    /// it has drawn all parts of its own.
    fn wait_for_repaint(&self) {
        self.wait_until("a complete screen", || {
            let screen = self.screen();
            let entries: Vec<&str> = screen.split("\x1b[?1049h").collect();
            entries.len() > 2
                && ["GNU nano-rs", "one", "^G"]
                    .iter()
                    .all(|part| entries.last().unwrap().contains(part))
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

/// What to start nano with.  In all but the text, "{folder}" stands for the folder
/// that the file is in.
struct Setup {
    text: String,
    arguments: Vec<String>,
    rcfile: Option<String>,
    environment: Vec<(&'static str, String)>,
    /// Files to create next to the one that gets edited.
    files: Vec<(&'static str, &'static str)>,
    /// Another way to name the folder in which nano starts.
    directory: Option<PathBuf>,
}

impl Setup {
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            arguments: Vec::new(),
            rcfile: None,
            environment: Vec::new(),
            files: Vec::new(),
            directory: None,
        }
    }

    fn start(self) -> Editor {
        let folder = tempfile::tempdir().unwrap();
        self.start_in(folder)
    }

    fn start_in(self, folder: tempfile::TempDir) -> Editor {
        std::fs::write(folder.path().join("file.txt"), self.text).unwrap();
        let expand = |text: &str| text.replace("{folder}", folder.path().to_str().unwrap());
        for (name, content) in &self.files {
            let path = folder.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, expand(content)).unwrap();
        }

        let executable =
            std::env::var_os("NANO_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_nano").into());
        assert!(
            Path::new(&executable).is_file(),
            "no such file: {executable:?}"
        );
        let mut command = CommandBuilder::new(executable);
        command.cwd(self.directory.as_deref().unwrap_or(folder.path()));
        command.env_remove("SHELL");
        command.env("NANO_NO_UPDATE_CHECK", "1");
        for (name, value) in &self.environment {
            command.env(name, expand(value));
        }
        match &self.rcfile {
            Some(content) => {
                std::fs::write(folder.path().join("nanorc"), expand(content)).unwrap();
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
fn check(text: &str, keys: &[&str], expected: &str) {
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

#[test]
fn a_filter_replaces_the_buffer() {
    // On some versions of Windows, sort.exe takes "b\na\n" for UTF-16.
    check(
        "second\nfirst\n",
        &[EXECUTE, "|sort", ENTER],
        "first\nsecond\n",
    );
}

#[test]
fn a_filter_gets_and_keeps_the_line_endings_of_the_file() {
    // Without a CR before each LF, findstr finds no ends of lines.
    check(
        "ab\r\ncd\r\neb\r\n",
        &[EXECUTE, "|findstr \"b$\"", ENTER],
        "ab\r\neb\r\n",
    );
}

#[test]
fn a_filter_can_be_undone_and_redone() {
    check(
        "b\r\na\r\n",
        &[EXECUTE, "|sort", ENTER, UNDO, "X"],
        "Xb\r\na\r\n",
    );
    check(
        "b\r\na\r\n",
        &[EXECUTE, "|sort", ENTER, UNDO, REDO],
        "a\r\nb\r\n",
    );
}

#[test]
fn a_filter_changes_only_the_selection() {
    check(
        "z\r\nc\r\nb\r\na\r\n",
        &[DOWN, MARK, DOWN, DOWN, EXECUTE, "|sort", ENTER],
        "z\r\nb\r\nc\r\na\r\n",
    );
}

#[test]
fn output_of_a_command_is_inserted() {
    check(
        "one\r\n",
        &[END, EXECUTE, "echo two& echo three>&2", ENTER],
        "onetwo\r\nthree\r\n\r\n",
    );
}

#[test]
fn accented_text_survives_in_both_directions() {
    check("\r\n", &[EXECUTE, "echo café", ENTER], "café\r\n\r\n");
    // Where sort.exe puts an accented letter depends on the version of Windows.
    check("bé\r\naé\r\n", &[EXECUTE, "|sort", ENTER], "aé\r\nbé\r\n");
}

#[test]
fn a_filter_can_fill_a_new_buffer() {
    let editor = Setup::new("second\nfirst\n").start();
    editor.press(&[
        EXECUTE,
        TO_NEW_BUFFER,
        "|sort",
        ENTER,
        SAVE,
        "sorted.txt",
        ENTER,
    ]);
    editor.wait_for_text("sorted.txt");
    let sorted = editor.folder.path().join("sorted.txt");
    editor.wait_until("sorted.txt", || {
        std::fs::read_to_string(&sorted)
            .is_ok_and(|text| text.replace('\r', "") == "first\nsecond\n")
    });
    assert_eq!(
        std::fs::read_to_string(editor.file()).unwrap(),
        "second\nfirst\n"
    );
    editor.press(&[EXIT]);
    editor.quit();
}

#[test]
fn a_large_text_goes_through_a_filter() {
    let lines: Vec<String> = (0..100_000).map(|n| format!("line {n:06}\r\n")).collect();
    let reversed: String = lines.iter().rev().map(String::as_str).collect();
    let editor = Setup::new(lines.concat()).start();
    editor.press(&[EXECUTE, r"|%SystemRoot%\System32\sort.exe /r", ENTER, SAVE]);
    editor.wait_until("the reversed text", || {
        std::fs::read(editor.file()).is_ok_and(|bytes| bytes == reversed.as_bytes())
    });
    editor.quit();
}

/// Check that a command complains, and leaves the text as it was.
#[track_caller]
fn check_failure(text: &str, command: &str, complaint: &str) {
    let editor = Setup::new(text).start();
    editor.press(&[EXECUTE, command, ENTER]);
    editor.wait_for_text(complaint);
    editor.press(&["X", SAVE]);
    editor.wait_for_file("file.txt", &format!("X{text}"));
    editor.quit();
}

#[test]
fn a_failing_command_leaves_the_text_alone() {
    check_failure(
        "one\r\n",
        "|echo changed& echo went wrong>&2& exit 3",
        "went wrong",
    );
    check_failure("one\r\n", "|no-such-program", "'no-such-program' is not");
    check_failure("one\r\n", "no-such-program", "'no-such-program' is not");
    check_failure(
        "one\r\n",
        "echo changed& echo oops& echo gave up& exit 1",
        "gave up",
    );
}

#[test]
fn a_filter_that_does_not_read_everything_leaves_the_text_alone() {
    check_failure(&"line\r\n".repeat(50_000), "|echo changed", "Piping failed");
}

/// Check that ^C ends the command soon, and that nano then works as before.
#[track_caller]
fn check_cancelling(command: &str) {
    let editor = Setup::new("one\r\n").start();
    editor.press(&[EXECUTE, command, ENTER]);
    editor.wait_for_text("Executing");
    std::thread::sleep(Duration::from_millis(700));
    let start = Instant::now();
    editor.press(&[CANCEL]);
    editor.wait_for_text("Cancelled");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    editor.press(&["X", RIGHT, "Y", SAVE]);
    editor.wait_for_file("file.txt", "XoYne\r\n");
    editor.quit();
}

#[test]
fn a_command_and_its_children_can_be_cancelled() {
    check_cancelling("cmd /c \"echo begun& ping -n 60 127.0.0.1\"");
}

#[test]
fn a_filter_and_its_children_can_be_cancelled() {
    check_cancelling("|cmd /c \"ping -n 60 127.0.0.1\" & sort");
}

#[test]
fn a_command_can_be_cancelled_when_the_parent_of_nano_ignores_interrupts() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    // Programs inherit this, also those that other tests start meanwhile.
    unsafe { SetConsoleCtrlHandler(None, true) }.unwrap();
    check_cancelling("ping -n 60 127.0.0.1");
    unsafe { SetConsoleCtrlHandler(None, false) }.unwrap();
}

#[test]
fn interrupts_do_not_end_the_editor() {
    let editor = Setup::new("one\r\n").start();
    editor.press(&["X"]);
    // The system throws away the keys that have not been read yet.
    editor.wait_for_text("Modified");
    // Ctrl+Break, in the notation that a pseudoconsole has for any key.
    editor.press(&["\x1b[3;70;3;1;8;1_\x1b[3;70;3;0;8;1_"]);
    std::thread::sleep(Duration::from_millis(500));
    editor.press(&["Y", SAVE]);
    editor.wait_for_file("file.txt", "XYone\r\n");
    editor.quit();
}

#[test]
fn text_can_be_piped_to_a_command_without_reading_its_output() {
    let editor = Setup::new("one\r\ntwo\r\n").start();
    editor.press(&[EXECUTE, "||findstr \"^\" >seen.txt", ENTER]);
    editor.wait_for_repaint();
    editor.press(&["X", SAVE]);
    editor.wait_for_file("seen.txt", "one\r\ntwo\r\n");
    editor.wait_for_file("file.txt", "Xone\r\ntwo\r\n");
    editor.quit();
}

#[test]
fn a_program_in_the_current_folder_does_not_shadow_a_real_one() {
    let mut setup = Setup::new("b\r\na\r\n");
    setup.files.push(("sort.bat", "@echo planted\r\n"));
    check_setup(setup, &[EXECUTE, "|sort", ENTER], "a\r\nb\r\n");
}

#[test]
fn the_shell_can_be_chosen() {
    let mut setup = Setup::new("b\r\na\r\n");
    let system = std::env::var("SystemRoot").unwrap();
    let powershell = format!(r"{system}\System32\WindowsPowerShell\v1.0\powershell.exe");
    setup.environment.push(("SHELL", powershell));
    check_setup(
        setup,
        &[
            EXECUTE,
            "|$input | Sort-Object | ForEach-Object { $_ + 'é' }",
            ENTER,
        ],
        "aé\r\nbé\r\n",
    );

    let bash = r"C:\Program Files\Git\usr\bin\bash";
    if !Path::new(bash).with_extension("exe").exists() {
        eprintln!("Git Bash is not installed, so it was not tested");
        return;
    }
    let mut setup = Setup::new("b\na\n");
    setup.environment.push(("SHELL", bash.to_string()));
    check_setup(
        setup,
        &[EXECUTE, "|while read -r x; do echo \"<$x>\"; done", ENTER],
        "<b>\n<a>\n",
    );
}

#[test]
fn cmd_is_refused_in_a_network_folder() {
    let folder = tempfile::tempdir().unwrap();
    let local = folder.path().to_str().unwrap().to_string();
    let (drive, rest) = local.split_once(':').unwrap();
    let remote = PathBuf::from(format!(r"\\localhost\{drive}${rest}"));
    if std::fs::read_dir(&remote).is_err() {
        eprintln!("{remote:?} is not accessible, so it was not tested");
        return;
    }
    let mut setup = Setup::new("one\r\n");
    setup.directory = Some(remote);
    let editor = setup.start_in(folder);
    editor.press(&[EXECUTE, "|sort", ENTER]);
    editor.wait_for_text("cannot run in a network folder");
    editor.press(&["X", SAVE]);
    editor.wait_for_file("file.txt", "Xone\r\n");
    editor.quit();
}

const FORMAT: &str = "\x14\x0f";
const LINT: &str = "\x14\x19";
const SPELL: &str = "\x1b[24~";

/// Prepare for running a tool that is defined in the nanorc.
fn with_tool(setting: &str, script: (&'static str, &'static str)) -> Setup {
    let mut setup = Setup::new("one\r\n");
    setup.rcfile = Some(format!("syntax text \"\\.txt$\"\n{setting}\n"));
    setup.files.push(script);
    setup
}

/// Check that a tool complains, and that it changes nothing.
#[track_caller]
fn check_tool_failure(setup: Setup, keys: &str, complaint: &str) {
    let editor = setup.start();
    editor.press(&[keys]);
    editor.wait_for_text(complaint);
    editor.press(&["X", SAVE]);
    editor.wait_for_file("file.txt", "Xone\r\n");
    editor.quit();
}

const REFORMAT: &str = "@echo now running\r\n@echo formatted %1>\"%~2\"\r\n";

#[test]
fn a_formatter_can_be_a_batch_file_in_a_folder_with_blanks() {
    let setup = with_tool(
        r#"formatter ""{folder}\my tools\re format.cmd" -i""#,
        ("my tools/re format.cmd", REFORMAT),
    );
    check_setup(setup, &[FORMAT], "formatted -i\r\n");

    let script = "@echo done>\"%~1\"\r\n";
    let setup = with_tool(
        r#"formatter "{folder}\my tools\re format.cmd""#,
        ("my tools/re format.cmd", script),
    );
    check_setup(setup, &[FORMAT], "done\r\n");
}

#[test]
fn a_formatter_is_found_in_the_path_without_its_extension() {
    let mut setup = with_tool("formatter re-format -i", ("tools/re-format.cmd", REFORMAT));
    let path = format!(r"{{folder}}\tools;{}", std::env::var("PATH").unwrap());
    setup.environment.push(("PATH", path));
    check_setup(setup, &[FORMAT], "formatted -i\r\n");
}

#[test]
fn a_formatter_can_be_an_executable() {
    let setup = with_tool(
        r"formatter powershell -NoProfile -ExecutionPolicy Bypass -File {folder}\format.ps1",
        ("format.ps1", "Set-Content $args[0] 'by a program'\r\n"),
    );
    check_setup(setup, &[FORMAT, UNDO, REDO], "by a program\r\n");
}

#[test]
fn a_formatter_that_fails_changes_nothing() {
    let crash = ("tool.cmd", "@echo bad>\"%~1\"\r\n@exit -1073741819\r\n");
    let setup = with_tool(r"formatter {folder}\tool.cmd", crash);
    check_tool_failure(setup, FORMAT, "Error invoking");

    let setup = with_tool("formatter no-such-tool", ("unused", ""));
    check_tool_failure(setup, FORMAT, "program not found");

    // A program in the current folder has to be asked for by its place.
    let setup = with_tool("formatter tool", ("tool.cmd", REFORMAT));
    check_tool_failure(setup, FORMAT, "program not found");
}

#[test]
fn a_formatter_can_be_cancelled() {
    let slow = (
        "tool.cmd",
        "@echo bad>\"%~1\"\r\n@ping -n 60 127.0.0.1 >nul\r\n",
    );
    let editor = with_tool(r"formatter {folder}\tool.cmd", slow).start();
    editor.press(&[FORMAT]);
    editor.wait_for_text("Invoking formatter");
    std::thread::sleep(Duration::from_millis(700));
    editor.press(&[CANCEL]);
    editor.wait_for_text("Cancelled");
    editor.press(&["X", SAVE]);
    editor.wait_for_file("file.txt", "Xone\r\n");
    editor.quit();
}

#[test]
fn a_linter_that_crashes_is_reported() {
    let crash = ("tool.cmd", "@exit -1073741819\r\n");
    let setup = with_tool(r"linter {folder}\tool.cmd", crash);
    check_tool_failure(setup, LINT, "Error invoking");
}

#[test]
fn a_linter_can_be_a_batch_file() {
    let script = ("tools/tidy.cmd", "@echo file.txt:2:3: missing dot\r\n");
    let mut setup = with_tool("linter tidy", script);
    setup.text = "one\r\ntwo\r\n".to_string();
    let path = format!(r"{{folder}}\tools;{}", std::env::var("PATH").unwrap());
    setup.environment.push(("PATH", path));
    let editor = setup.start();
    editor.press(&[LINT]);
    editor.wait_for_text("missing dot");
    editor.press(&[CANCEL, "X", SAVE]);
    editor.wait_for_file("file.txt", "one\r\ntwXo\r\n");
    editor.quit();
}

#[test]
fn an_interactive_speller_gets_the_keyboard_and_gives_it_back() {
    let script = "@echo off\r\nset /p word=Which word? \r\necho one %word%>\"%~1\"\r\n";
    let setup = with_tool(r"set speller {folder}\speller.cmd", ("speller.cmd", script));
    let editor = setup.start();
    editor.press(&[SPELL]);
    editor.wait_for_text("Which word?");
    editor.press(&["two", ENTER]);
    editor.wait_for_text("Finished checking spelling");
    editor.wait_for_repaint();
    // ^C would now end nano or do nothing, if the keyboard were not raw again.
    editor.press(&["X", CANCEL, "Y", SAVE]);
    editor.wait_for_file("file.txt", "XYone two\r\n");
    editor.quit();
}

/// Prepare for the ordinary spell check, with only these programs to be found.
fn with_programs(text: &str, programs: Vec<(&'static str, &'static str)>) -> Setup {
    let mut setup = Setup::new(text);
    setup.files = programs;
    let system = std::env::var("SystemRoot").unwrap();
    let path = format!(r"{{folder}}\tools;{system}\System32");
    setup.environment.push(("PATH", path));
    setup
}

#[test]
fn hunspell_is_used_when_it_is_installed() {
    // This one is there only when the arguments are right.
    let script = "@if \"%*\"==\"-l -i UTF-8\" (echo two& echo ONE& echo two)\r\n";
    let setup = with_programs("one two ONE two\r\n", vec![("tools/hunspell.cmd", script)]);
    let editor = setup.start();
    editor.press(&[SPELL]);
    editor.wait_for_text("Edit a replacement");
    editor.press(&["x", ENTER]);
    editor.wait_for_text("Replace this instance?");
    editor.press(&["a"]);
    editor.press(&["y", ENTER, "a"]);
    editor.wait_for_text("Finished checking spelling");
    editor.press(&[SAVE]);
    editor.wait_for_file("file.txt", "one twoy ONEx twoy\r\n");
    editor.quit();
}

#[test]
fn windows_checks_the_spelling_when_hunspell_is_absent_or_fails() {
    let failing = ("tools/hunspell.cmd", "@exit 1\r\n");
    for programs in [vec![], vec![failing]] {
        let editor = with_programs("A mispelled word.\r\n", programs).start();
        editor.press(&[SPELL]);
        let without_dictionary = || editor.screen().contains("Could not check spelling");
        editor.wait_until("an answer", || {
            without_dictionary() || editor.screen().contains("Edit a replacement")
        });
        if without_dictionary() {
            eprintln!("this Windows has no dictionary, so it was not tested");
            continue;
        }
        editor.press(&["\x7f".repeat(9).as_str(), "misspelled", ENTER]);
        editor.wait_for_text("Replace this instance?");
        editor.press(&["y"]);
        editor.wait_for_text("Finished checking spelling");
        editor.press(&[SAVE]);
        editor.wait_for_file("file.txt", "A misspelled word.\r\n");
        editor.quit();
    }
}

#[test]
fn a_spell_check_can_be_cancelled() {
    let slow = ("tools/hunspell.cmd", "@ping -n 60 127.0.0.1\r\n");
    let editor = with_programs("one\r\n", vec![slow]).start();
    editor.press(&[SPELL]);
    editor.wait_for_text("Invoking spell checker");
    std::thread::sleep(Duration::from_millis(700));
    editor.press(&[CANCEL]);
    editor.wait_for_text("Cancelled");
    editor.press(&["X", SAVE]);
    editor.wait_for_file("file.txt", "Xone\r\n");
    editor.quit();
}

impl Editor {
    /// Close the window, and check which emergency copy that leaves behind.
    fn close_window(mut self, expected: Option<&str>) {
        // This may wait for nano to end, and that waits for its output to be read.
        drop(self.master.take());
        let start = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "nano did not exit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let copy = std::fs::read_to_string(self.folder.path().join("file.txt.save"));
        assert_eq!(copy.ok().as_deref(), expected);
        assert_eq!(std::fs::read_to_string(self.file()).unwrap(), "one\r\n");
    }
}

#[test]
fn closing_the_window_saves_what_was_modified() {
    let editor = Setup::new("one\r\n").start();
    editor.press(&["X"]);
    editor.wait_for_text("Modified");
    editor.close_window(Some("Xone\r\n"));

    let editor = Setup::new("one\r\n").start();
    editor.close_window(None);
}

#[test]
fn closing_the_window_saves_also_at_a_prompt_and_during_a_command() {
    let editor = Setup::new("one\r\n").start();
    editor.press(&["X", "\x17"]);
    editor.wait_for_text("Search");
    editor.close_window(Some("Xone\r\n"));

    for command in [
        "ping -n 60 127.0.0.1",
        "|ping -n 60 127.0.0.1",
        "||ping -n 60 127.0.0.1",
    ] {
        let editor = Setup::new("one\r\n").start();
        editor.press(&["X", EXECUTE, command, ENTER]);
        editor.wait_for_text("Executing");
        std::thread::sleep(Duration::from_millis(700));
        editor.close_window(Some("Xone\r\n"));
    }
}
