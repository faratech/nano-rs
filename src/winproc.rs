//! Running other programs on Windows: jobs, console modes, and ^C.
//!
//! GNU nano forks, and lets a signal handler kill the process group of the
//! command.  Here a job object stands in for the process group, and a console
//! control handler for the signal handler.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::{HANDLE, STATUS_CONTROL_C_EXIT};
use windows::Win32::System::Console::{
    CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT, ENABLE_PROCESSED_INPUT, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP,
    SetConsoleCtrlHandler, SetConsoleMode, SetConsoleOutputCP,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows::Win32::System::Threading::{CREATE_SUSPENDED, ResumeThread};
use windows::core::BOOL;

const UTF8_CODE_PAGE: u32 = 65001;

/// What ^C is for at the moment.  The system calls the control handler on a
/// thread of its own, so an ordinary lock will do.
static INTERRUPT: Mutex<Interrupt> = Mutex::new(Interrupt::Default);

enum Interrupt {
    /// No other program is running.
    Default,
    /// The program itself decides what ^C does.
    LeftToProgram,
    /// ^C ends the program that is in the job.
    Cancels {
        job: Option<Arc<OwnedHandle>>,
        cancelled: bool,
    },
}

fn interrupt() -> MutexGuard<'static, Interrupt> {
    INTERRUPT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cancel_requested() -> bool {
    matches!(
        &*interrupt(),
        Interrupt::Cancels {
            cancelled: true,
            ..
        }
    )
}

/// Kill all programs in the given job, however deeply they are nested.
fn terminate(job: &OwnedHandle) {
    let exit_code = STATUS_CONTROL_C_EXIT.0 as u32;
    let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), exit_code) };
}

unsafe extern "system" fn handle_console_event(event: u32) -> BOOL {
    let handled = match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => handle_interrupt(),
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => handle_closing(),
        _ => false,
    };
    handled.into()
}

/// The window is being closed.  Let the main thread save what was modified, and end
/// the program.  The system does that itself as soon as this returns, or when it has
/// taken some five seconds.
fn handle_closing() -> bool {
    // The main thread may be waiting for a program.
    if !handle_interrupt() {
        return false;
    }
    crate::nano::request_termination();
    loop {
        std::thread::park();
    }
}

/// Returns false when the event should do what it does by default: end nano.
fn handle_interrupt() -> bool {
    match &mut *interrupt() {
        // While editing, ^C is just a key; what still arrives here must not
        // end the editor.  Outside of that, let it do so, as it always does.
        Interrupt::Default => return crate::winio::terminal_is_active(),
        Interrupt::LeftToProgram => {}
        Interrupt::Cancels { job, cancelled } => {
            *cancelled = true;
            if let Some(job) = job {
                terminate(job);
            }
        }
    }
    true
}

/// Let nano, instead of the system, decide what ^C does.
pub fn install_console_handler() {
    unsafe {
        // Programs inherit it when their parent ignores ^C; undo that.
        let _ = SetConsoleCtrlHandler(None, false);
        let _ = SetConsoleCtrlHandler(Some(handle_console_event), true);
    }
}

fn console_mode(which: STD_HANDLE) -> Option<(HANDLE, CONSOLE_MODE)> {
    let mut mode = CONSOLE_MODE(0);
    let handle = unsafe { GetStdHandle(which) }.ok()?;
    unsafe { GetConsoleMode(handle, &mut mode) }.ok()?;
    Some((handle, mode))
}

/// The state of the console while another program is using it.
pub struct ConsoleSession {
    modes: [Option<(HANDLE, CONSOLE_MODE)>; 2],
    code_pages: (u32, u32),
    terminal_was_left: bool,
}

impl ConsoleSession {
    /// Prepare the console for a program that ^C will cancel.
    pub fn start(leave_terminal: bool) -> Self {
        Self::prepare(
            leave_terminal,
            Interrupt::Cancels {
                job: None,
                cancelled: false,
            },
        )
    }

    /// Leave the screen, the keyboard and ^C to an interactive program.
    pub fn hand_over() -> Self {
        Self::prepare(true, Interrupt::LeftToProgram)
    }

    fn prepare(leave_terminal: bool, purpose: Interrupt) -> Self {
        *interrupt() = purpose;
        let session = Self {
            modes: [
                console_mode(STD_INPUT_HANDLE),
                console_mode(STD_OUTPUT_HANDLE),
            ],
            code_pages: unsafe { (GetConsoleCP(), GetConsoleOutputCP()) },
            terminal_was_left: leave_terminal,
        };
        if leave_terminal {
            crate::nano::restore_terminal();
        }
        unsafe {
            // Programs look at these to know which encoding to use in a pipe.
            // It has to be done here: cmd.exe reads its command line with the
            // code page that is active when it starts.
            let _ = SetConsoleCP(UTF8_CODE_PAGE);
            let _ = SetConsoleOutputCP(UTF8_CODE_PAGE);
            // In raw mode ^C is a key press instead of an event.
            if let Some((input, mode)) = console_mode(STD_INPUT_HANDLE) {
                let _ = SetConsoleMode(input, mode | ENABLE_PROCESSED_INPUT);
            }
        }
        session
    }

    /// Whether the user pressed ^C since the start of the session.
    pub fn was_cancelled(&self) -> bool {
        cancel_requested()
    }
}

impl Drop for ConsoleSession {
    fn drop(&mut self) {
        if self.terminal_was_left {
            crate::nano::terminal_init();
            // The alternate screen starts out empty.
            crate::winio::titlebar(None);
            crate::global::state_mut().refresh_needed = true;
        }
        unsafe {
            let _ = SetConsoleCP(self.code_pages.0);
            let _ = SetConsoleOutputCP(self.code_pages.1);
            // The program may have changed these, and not have put them back.
            for (handle, mode) in self.modes.iter().flatten() {
                let _ = SetConsoleMode(*handle, *mode);
            }
        }
        *interrupt() = Interrupt::Default;
    }
}

/// Start a program inside a job, so that ^C ends it together with everything
/// that it started.  Programs that it leaves behind when it ends by itself
/// keep running, as they do elsewhere.
pub fn spawn_in_job(command: &mut Command) -> io::Result<Child> {
    let job = unsafe { CreateJobObjectW(None, None) }?;
    let job = Arc::new(unsafe { OwnedHandle::from_raw_handle(job.0) });

    // The program must not get to start others before it is in the job.
    let mut child = command.creation_flags(CREATE_SUSPENDED.0).spawn()?;
    let started = (|| {
        unsafe {
            AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))?;
        }
        if let Interrupt::Cancels {
            job: current,
            cancelled,
        } = &mut *interrupt()
        {
            if *cancelled {
                terminate(&job);
            }
            *current = Some(Arc::clone(&job));
        }
        match unsafe { ResumeThread(HANDLE(child.main_thread_handle().as_raw_handle())) } {
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    })();
    if let Err(error) = started {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}

/// Whether the current directory is on another computer.  cmd.exe cannot work
/// there: it goes to the Windows directory instead, and carries on.
pub fn in_network_folder() -> bool {
    std::env::current_dir().is_ok_and(|folder| is_network_path(&folder))
}

fn is_network_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// The shell that $SHELL names, when that is something that Windows can run.
/// Git Bash leaves the ".exe" off.
fn preferred_shell(wanted: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let path = PathBuf::from(wanted?);
    if !path.is_absolute() {
        return None;
    }
    let mut with_suffix = path.clone().into_os_string();
    with_suffix.push(".exe");
    [path, with_suffix.into()]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// A command that lets the user's shell run the given line.
pub fn shell_command(line: &str) -> io::Result<Command> {
    let shell = preferred_shell(std::env::var_os("SHELL"));
    let is_cmd = shell.as_ref().is_none_or(|path| {
        path.file_stem()
            .is_some_and(|name| name.eq_ignore_ascii_case("cmd"))
    });
    let shell = shell
        .or_else(|| preferred_shell(std::env::var_os("ComSpec")))
        .unwrap_or_else(|| "cmd.exe".into());

    let mut command = Command::new(shell);
    if is_cmd {
        if in_network_folder() {
            return Err(io::Error::other("cmd.exe cannot run in a network folder"));
        }
        // With /s, cmd.exe takes off the outer quotes and leaves the rest be.
        command.args(["/d", "/s", "/c"]);
        command.raw_arg(format!("\"{line}\""));
    } else {
        command.args(["-c", line]);
    }
    keep_out_of_current_folder(&mut command);
    Ok(command)
}

/// Without this, cmd.exe looks for programs in the current directory first, where
/// an untrusted project may have planted a "sort.exe" or a "node.exe".
fn keep_out_of_current_folder(command: &mut Command) {
    command.env("NoDefaultCurrentDirectoryInExePath", "1");
}

/// A command for a speller, linter or formatter.
#[cfg(any(feature = "speller", feature = "linter", feature = "formatter"))]
pub fn tool_command(program: &str) -> io::Result<Command> {
    let path = crate::utils::find_tool(program)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "program not found"))?;
    let is_batch_file = path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
    });
    if is_batch_file && in_network_folder() {
        return Err(io::Error::other(
            "batch files cannot run in a network folder",
        ));
    }
    let mut command = Command::new(path);
    keep_out_of_current_folder(&mut command);
    Ok(command)
}

/// Find the misspelled words in the text with the spell checker that is part of
/// Windows, in the language of the user, or else in English.  ^C ends it early when
/// there is a session that it cancels.
#[cfg(feature = "speller")]
pub fn find_misspellings(text: String) -> io::Result<Vec<String>> {
    use windows::Win32::Globalization::{
        CORRECTIVE_ACTION_DELETE, GetUserDefaultLocaleName, ISpellChecker, ISpellCheckerFactory,
        SpellCheckerFactory,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::core::HSTRING;

    fn create_checker() -> windows::core::Result<ISpellChecker> {
        let mut name = [0; 85];
        let length = unsafe { GetUserDefaultLocaleName(&mut name) };
        let length = usize::try_from(length - 1).unwrap_or(0);
        let language = HSTRING::from_wide(&name[..length]);
        unsafe {
            let factory: ISpellCheckerFactory =
                CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER)?;
            if factory.IsSupported(&language)?.as_bool() {
                factory.CreateSpellChecker(&language)
            } else {
                factory.CreateSpellChecker(&HSTRING::from("en-US"))
            }
        }
    }

    fn check(text: &str) -> windows::core::Result<Vec<String>> {
        let checker = create_checker()?;
        let mut words = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            if cancel_requested() {
                break;
            }
            // A null character would hide the rest of the line.
            let line: Vec<u16> = line.replace('\0', " ").encode_utf16().collect();
            let mistakes = unsafe { checker.Check(&HSTRING::from_wide(&line)) }?;
            let mut mistake = None;
            while unsafe { mistakes.Next(&mut mistake) }.is_ok() {
                let Some(found) = mistake.take() else { break };
                let (start, length, action) = unsafe {
                    (
                        found.StartIndex()? as usize,
                        found.Length()? as usize,
                        found.CorrectiveAction()?,
                    )
                };
                // A word that occurs twice in a row is not a misspelled one.
                if action != CORRECTIVE_ACTION_DELETE {
                    if let Some(word) = line.get(start..start + length) {
                        words.push(String::from_utf16_lossy(word));
                    }
                }
            }
        }
        Ok(words)
    }

    // Use a thread, so as not to decide on the COM apartment of the main one.
    std::thread::spawn(move || {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        let result = check(&text);
        unsafe { CoUninitialize() };
        Ok(result?)
    })
    .join()
    .unwrap_or_else(|_| Err(io::Error::other("the spell checker crashed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{Duration, Instant};

    /// There is only one console, so only one test at a time can use it.
    static CONSOLE: Mutex<()> = Mutex::new(());

    fn cmd(line: &str) -> Command {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/s", "/c"]);
        command.raw_arg(format!("\"{line}\""));
        command.stdin(std::process::Stdio::null());
        command
    }

    #[test]
    fn cancelling_ends_the_programs_that_a_program_started() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let session = ConsoleSession::start(false);
        let (mut reader, writer) = io::pipe().unwrap();
        let mut command = cmd("cmd /c \"echo begun & ping -n 30 127.0.0.1\"");
        command.stdout(writer);
        let start = Instant::now();
        let mut child = spawn_in_job(&mut command).unwrap();
        drop(command);
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert!(!session.was_cancelled());

        assert!(unsafe { handle_console_event(CTRL_C_EVENT) }.as_bool());

        // The pipe reaches its end only when the innermost program is gone.
        reader.read_to_end(&mut Vec::new()).unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(session.was_cancelled());
    }

    #[test]
    fn cancelling_before_the_program_runs_ends_it_too() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let session = ConsoleSession::start(false);
        assert!(unsafe { handle_console_event(CTRL_C_EVENT) }.as_bool());
        let start = Instant::now();
        let mut child = spawn_in_job(&mut cmd("ping -n 30 127.0.0.1 >nul")).unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(session.was_cancelled());
    }

    #[test]
    fn an_interactive_program_keeps_running_after_an_interrupt() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        *interrupt() = Interrupt::LeftToProgram;
        let mut child = spawn_in_job(&mut cmd("ping -n 2 127.0.0.1 >nul")).unwrap();
        assert!(unsafe { handle_console_event(CTRL_C_EVENT) }.as_bool());
        assert!(child.wait().unwrap().success());
        *interrupt() = Interrupt::Default;
    }

    #[test]
    fn an_interrupt_ends_nano_only_when_it_is_not_editing() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        // The terminal has not been initialized in the tests.
        assert!(!unsafe { handle_console_event(CTRL_C_EVENT) }.as_bool());
    }

    #[test]
    fn programs_that_are_left_behind_keep_running() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = tempfile::tempdir().unwrap();
        let _session = ConsoleSession::start(false);
        let mut command = cmd("start /b cmd /c \"ping -n 3 127.0.0.1 >nul & echo done>marker\"");
        command.current_dir(folder.path());
        assert!(
            spawn_in_job(&mut command)
                .unwrap()
                .wait()
                .unwrap()
                .success()
        );
        assert!(!folder.path().join("marker").exists());
        let start = Instant::now();
        while !folder.path().join("marker").exists() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(50));
        }
        // Let the program end before its folder gets removed.
        std::thread::sleep(Duration::from_millis(500));
    }

    #[test]
    fn a_session_restores_the_code_pages() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let before = unsafe { (GetConsoleCP(), GetConsoleOutputCP()) };
        let session = ConsoleSession::start(false);
        if before.1 != 0 {
            assert_eq!(unsafe { GetConsoleOutputCP() }, UTF8_CODE_PAGE);
        }
        drop(session);
        assert_eq!(unsafe { (GetConsoleCP(), GetConsoleOutputCP()) }, before);
    }

    #[cfg(feature = "speller")]
    #[test]
    fn the_spell_checker_of_windows_reports_only_misspellings() {
        let _guard = CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let text = "This is is a mispelled word.\r\n\r\nAnd here\0are qwrtzx teh others.\n";
        match find_misspellings(text.to_string()) {
            Ok(words) => assert_eq!(words, ["mispelled", "qwrtzx", "teh"]),
            // Some editions of Windows come without a dictionary.
            Err(error) => eprintln!("not tested: {error}"),
        }
    }

    #[test]
    fn network_folders_are_recognized() {
        for path in [
            r"\\server\share\folder",
            r"\\?\UNC\server\share",
            "//server/share",
        ] {
            assert!(is_network_path(Path::new(path)), "{path}");
        }
        for path in [r"C:\folder", r"\\?\C:\folder", r"\folder", "folder"] {
            assert!(!is_network_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn only_an_existing_program_becomes_the_shell() {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("bash.exe");
        std::fs::write(&program, b"MZ").unwrap();

        for wanted in [program.clone(), folder.path().join("bash")] {
            assert_eq!(preferred_shell(Some(wanted.into())), Some(program.clone()));
        }
        assert_eq!(preferred_shell(Some("/usr/bin/bash".into())), None);
        assert_eq!(preferred_shell(Some("bash.exe".into())), None);
        assert_eq!(
            preferred_shell(Some(folder.path().join("zsh").into())),
            None
        );
        assert_eq!(preferred_shell(None), None);
    }
}
