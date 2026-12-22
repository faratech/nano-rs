#![allow(
    non_snake_case,
    non_camel_case_types,
    unpredictable_function_pointer_comparisons
)]
use crate::definitions::*;
use crate::global::STATE;

// utils.c -- utility functions for GNU nano (Rust port)
// Copyright (C) 1999-2011, 2013-2026 Free Software Foundation, Inc.
// Copyright (C) 2016, 2017, 2019, 2020, 2026 Benno Schulenberg

/* C: void get_homedir(void)
 * Set global `homedir` to the user's home directory.
 * First try $HOME; if that is unset or we are root, consult the passwd database.
 * On Windows there is no $HOME or passwd database, so fall back to the
 * standard %USERPROFILE% (then %HOMEDRIVE%%HOMEPATH%) variables. */
pub fn get_homedir() {
    let already_set = STATE.with(|s| s.borrow().homedir_raw.is_some());
    if already_set {
        return;
    }

    // Try $HOME first
    let mut homenv = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);

    // When $HOME is unset, or we are root (euid == 0), try the passwd database
    #[cfg(unix)]
    {
        let euid = unsafe { libc::geteuid() };
        if homenv.is_none() || euid == 0 {
            // Safety: getpwuid returns a pointer valid until the next call;
            // we copy pw_dir immediately.
            let pw = unsafe { libc::getpwuid(euid) };
            if !pw.is_null() {
                let dir = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) };
                if !dir.to_bytes().is_empty() {
                    use std::os::unix::ffi::OsStrExt;
                    homenv = Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
                        dir.to_bytes(),
                    )));
                }
            }
        }
    }

    // On Windows, $HOME is normally unset and there is no passwd database.
    // Resolve the home directory the way the platform expects: %USERPROFILE%
    // first, then the %HOMEDRIVE% + %HOMEPATH% pair.
    #[cfg(windows)]
    {
        if homenv.is_none() {
            homenv = std::env::var_os("USERPROFILE")
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from);
        }
        if homenv.is_none() {
            let drive = std::env::var_os("HOMEDRIVE").filter(|s| !s.is_empty());
            let path = std::env::var_os("HOMEPATH").filter(|s| !s.is_empty());
            if let (Some(drive), Some(path)) = (drive, path) {
                let mut joined = std::ffi::OsString::from(drive);
                joined.push(path);
                homenv = Some(std::path::PathBuf::from(joined));
            }
        }
    }

    if let Some(home) = homenv {
        STATE.with(|s| {
            let mut state = s.borrow_mut();
            state.homedir = Some(home.to_string_lossy().into_owned());
            state.homedir_raw = Some(home);
        });
    }
}

/* C: const char *tail(const char *path)
 * Return the filename part of the given path (everything after the last '/'). */
pub fn tail(path: &str) -> &str {
    match path.rfind(['/', '\\']) {
        None => path,
        Some(pos) => &path[pos + 1..],
    }
}

/* C: char *concatenate(const char *path, const char *name)
 * Return a copy of the two given strings welded together. */
pub fn concatenate(path: &str, name: &str) -> String {
    let mut result = String::with_capacity(path.len() + name.len());
    result.push_str(path);
    result.push_str(name);
    result
}

/* C: int digits(ssize_t n)
 * Return the number of decimal digits that the given integer n takes up.
 * The C version always returns at least 2; we preserve that behaviour. */
pub fn digits(n: isize) -> i32 {
    if n < 100_000 {
        if n < 1_000 {
            if n < 100 { 2 } else { 3 }
        } else if n < 10_000 {
            4
        } else {
            5
        }
    } else if n < 10_000_000 {
        if n < 1_000_000 { 6 } else { 7 }
    } else if n < 100_000_000 {
        8
    } else {
        9
    }
}

/* C: bool parse_num(const char *string, ssize_t *result)
 * Read a decimal integer from the given string.
 * Returns Some(value) on success, None on failure. */
pub fn parse_num(s: &str) -> Option<isize> {
    // Mirror C strtol semantics: skip LEADING whitespace, accept an optional sign
    // and a run of digits, and REJECT any leftover after the number (C's *excess
    // check).  So leading spaces are allowed but trailing ones (and any other
    // trailing junk) are not.
    let s = s.trim_start_matches(|c: char| c == ' ' || c == '\t');
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<isize>().ok()
}

/* C: bool parse_line_column(const char *string, ssize_t *line, ssize_t *column)
 * Read one number (or two separated by comma, period, or colon) from the string.
 * Returns (line, column); either or both may be None on failure.
 * The tuple second element is always None when there is only one number. */
pub fn parse_line_column(s: &str) -> (Option<isize>, Option<isize>) {
    // Skip leading spaces
    let s = s.trim_start_matches(' ');

    // Find separator: comma, period, or colon
    let sep_pos = s.find(|c| c == ',' || c == '.' || c == ':');

    match sep_pos {
        None => {
            // No separator — parse the whole string as line number
            (parse_num(s), None)
        }
        Some(pos) => {
            let after_sep = &s[pos + 1..];
            let col = parse_num(after_sep);

            if pos == 0 {
                // Separator at start: no line number given
                (None, col)
            } else {
                let line = parse_num(&s[..pos]);
                (line, col)
            }
        }
    }
}

/* C: void recode_NUL_to_LF(char *string, size_t length)
 * In the given byte slice, recode each embedded NUL (0x00) as a newline (0x0A). */
pub fn recode_NUL_to_LF(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        if *byte == 0 {
            *byte = b'\n';
        }
    }
}

/* C: size_t recode_LF_to_NUL(char *string)
 * In the given byte vector, recode each embedded newline (0x0A) as a NUL (0x00),
 * and return the number of bytes in the string up to (but not including) the
 * first NUL terminator, or the whole length if there is none. */
pub fn recode_LF_to_NUL(buf: &mut Vec<u8>) -> usize {
    let mut count = 0;
    for byte in buf.iter_mut() {
        if *byte == 0 {
            break;
        }
        if *byte == b'\n' {
            *byte = 0;
        }
        count += 1;
    }
    count
}

/* C: void free_chararray(char **array, size_t len)
 * Free the memory of the given array.  In Rust, just drop it. */
#[cfg(any(not(feature = "tiny"), feature = "tabcomp", feature = "browser"))]
pub fn free_chararray(array: Vec<String>) {
    drop(array);
}

/// The first `dir/program` that is an executable regular file, considering
/// only absolute directories.  Empty and relative directories (".", "bin",
/// or the empty entry a leading, trailing or doubled ':' in PATH produces)
/// would make the result depend on the current directory, which may be an
/// untrusted tree, so they are skipped.
#[cfg(any(
    feature = "speller",
    feature = "linter",
    feature = "formatter",
    not(windows)
))]
pub fn find_executable_in<I, P>(program: &str, dirs: I) -> Option<std::path::PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    let file_names = executable_file_names(program);
    dirs.into_iter()
        .filter(|dir| dir.as_ref().is_absolute())
        .find_map(|dir| find_first_executable(dir.as_ref(), &file_names))
}

#[cfg(any(
    feature = "speller",
    feature = "linter",
    feature = "formatter",
    not(windows)
))]
fn find_first_executable(
    dir: &std::path::Path,
    file_names: &[std::ffi::OsString],
) -> Option<std::path::PathBuf> {
    file_names
        .iter()
        .map(|file_name| dir.join(file_name))
        .find(|candidate| is_executable_file(candidate))
}

/// Find the program that the user configured as a tool: at the place that was
/// given, or else in the absolute directories of PATH.
#[cfg(all(
    windows,
    any(feature = "speller", feature = "linter", feature = "formatter")
))]
pub fn find_tool(program: &str) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(program);
    match (
        path.parent(),
        path.file_name().and_then(|name| name.to_str()),
    ) {
        (Some(folder), Some(name)) if !folder.as_os_str().is_empty() => {
            let folder = std::path::absolute(folder).ok()?;
            find_first_executable(&folder, &executable_file_names(name))
        }
        _ => std::env::var_os("PATH").and_then(|path| find_in_path_value(program, &path)),
    }
}

/// The names that `program` can have on disk.  On Windows the extension is often
/// left off; what npm installs is a ".cmd", for example.  The names come in the
/// order in which cmd.exe looks for them.
#[cfg(any(
    feature = "speller",
    feature = "linter",
    feature = "formatter",
    not(windows)
))]
fn executable_file_names(program: &str) -> Vec<std::ffi::OsString> {
    const EXTENSIONS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

    let has_extension = |extension: &&str| {
        let start = program.len().checked_sub(extension.len());
        start
            .and_then(|start| program.get(start..))
            .is_some_and(|end| end.eq_ignore_ascii_case(extension))
    };
    if cfg!(not(windows)) || EXTENSIONS.iter().any(has_extension) {
        return vec![program.into()];
    }
    EXTENSIONS
        .iter()
        .map(|extension| format!("{program}{extension}").into())
        .collect()
}

#[cfg(any(
    feature = "speller",
    feature = "linter",
    feature = "formatter",
    not(windows)
))]
fn is_executable_file(path: &std::path::Path) -> bool {
    match std::fs::metadata(path) {
        #[cfg(unix)]
        Ok(meta) => {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        Ok(meta) => meta.is_file(),
        Err(_) => false,
    }
}

/// Look `program` up in a PATH value the way execlp() would, but only in its
/// absolute directories (see `find_executable_in`).
#[cfg(any(
    feature = "speller",
    all(windows, any(feature = "linter", feature = "formatter"))
))]
pub fn find_in_path_value(program: &str, path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    find_executable_in(program, std::env::split_paths(path))
}

/* C: bool is_separate_word(size_t position, size_t length, const char *text)
 * Return TRUE when the word starting at position (of the given length) in text
 * is a separate word — not part of a longer word. */
#[cfg(feature = "speller")]
pub fn is_separate_word<T: AsRef<[u8]> + ?Sized>(position: usize, length: usize, text: &T) -> bool {
    use crate::chars::is_alpha_char;
    let bytes = text.as_ref();
    let before_pos = crate::chars::step_left(text, position);
    let before = &bytes[before_pos..];
    let after = &bytes[position + length..];

    let left_ok = position == 0 || !is_alpha_char(before);
    let right_ok = after.is_empty() || !is_alpha_char(after);

    left_ok && right_ok
}

/* C: const char *strstrwrapper(const char *haystack, const char *needle, const char *start)
 * Search for needle in haystack, respecting the USE_REGEXP, BACKWARDS_SEARCH, and
 * CASE_SENSITIVE flags stored in global state.  Returns the byte offset of the
 * match within `haystack`, or None. */
pub fn strstrwrapper<'a>(haystack: &'a str, needle: &str, start_offset: usize) -> Option<usize> {
    let use_regexp = STATE.with(|s| s.borrow().flag_isset(crate::definitions::USE_REGEXP));
    let backwards = STATE.with(|s| s.borrow().flag_isset(crate::definitions::BACKWARDS_SEARCH));
    let case_sensitive = STATE.with(|s| s.borrow().flag_isset(crate::definitions::CASE_SENSITIVE));

    if use_regexp {
        // Regex searching is handled via the compiled search_regexp stored in STATE.
        // We delegate to the state's compiled regex.
        let found = STATE.with(|s| {
            let st = s.borrow();
            if let Some(ref re) = st.search_regexp {
                if backwards {
                    // Find last match that starts at or before start_offset
                    let mut last: Option<usize> = None;
                    let mut search_from = 0;
                    while let Some(m) = re.find(&haystack.as_bytes()[search_from..]) {
                        let abs = search_from + m.start();
                        if abs > start_offset {
                            break;
                        }
                        last = Some(abs);
                        let next = search_from
                            + m.start()
                            + crate::chars::char_length(&haystack[search_from + m.start()..]);
                        if next >= haystack.len() {
                            break;
                        }
                        search_from = next;
                    }
                    last
                } else {
                    re.find(&haystack.as_bytes()[start_offset..])
                        .map(|m| start_offset + m.start())
                }
            } else {
                None
            }
        });
        return found;
    }

    if case_sensitive {
        if backwards {
            revstrstr(haystack, needle, start_offset)
        } else {
            haystack[start_offset..]
                .find(needle)
                .map(|p| start_offset + p)
        }
    } else if backwards {
        mbrevstrcasestr(haystack, needle, start_offset)
    } else {
        crate::chars::mbstrcasestr(&haystack[start_offset..], needle).map(|p| start_offset + p)
    }
}

/* Helper: reverse strstr — find last occurrence of needle in haystack that
 * starts at or before start_offset. */
pub fn revstrstr(haystack: &str, needle: &str, start_offset: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(start_offset);
    }
    let needle_len = needle.len();
    let hay_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();

    // Start scanning from `start_offset`, going backwards
    let max_start = start_offset.min(haystack.len().saturating_sub(needle_len));
    // We scan from max_start down to 0
    let mut pos = max_start as isize;
    while pos >= 0 {
        let p = pos as usize;
        if p + needle_len <= hay_bytes.len() && &hay_bytes[p..p + needle_len] == needle_bytes {
            return Some(p);
        }
        pos -= 1;
    }
    None
}

/* Helper: reverse case-insensitive strstr for multibyte strings. */
pub fn mbrevstrcasestr(haystack: &str, needle: &str, start_offset: usize) -> Option<usize> {
    // Single shared implementation lives in chars.rs (issue #76: the two
    // copies had diverged from C's byte-based rewind).
    crate::chars::mbrevstrcasestr(haystack, needle, start_offset)
}

/* C: void *nmalloc(size_t howmuch)
 * Allocate `howmuch` bytes.  In Rust, allocation is managed automatically;
 * this function is provided for API compatibility and returns a Vec<u8>. */
pub fn nmalloc(howmuch: usize) -> Vec<u8> {
    vec![0u8; howmuch]
}

/* C: void *nrealloc(void *section, size_t howmuch)
 * Resize a Vec<u8> to `howmuch` bytes. */
pub fn nrealloc(mut v: Vec<u8>, howmuch: usize) -> Vec<u8> {
    v.resize(howmuch, 0u8);
    v
}

/* C: char *mallocstrcpy(char *dest, const char *src)
 * Overwrite `dest` with a copy of `src`. */
pub fn mallocstrcpy(dest: &mut String, src: &str) {
    dest.clear();
    dest.push_str(src);
}

/* C: char *measured_copy(const char *string, size_t count)
 * Return an allocated copy of the first `count` bytes of `string`. */
pub fn measured_copy<T: AsRef<[u8]> + ?Sized>(s: &T, count: usize) -> LineData {
    let bytes = s.as_ref();
    LineData::from_internal(bytes[..count.min(bytes.len())].to_vec())
}

/* C: char *copy_of(const char *string)
 * Return an allocated copy of the given string. */
pub fn copy_of(s: &str) -> String {
    s.to_string()
}

/* C: char *free_and_assign(char *dest, char *src)
 * Free `dest` and return `src`.  In Rust: just return `src` (drop is automatic). */
pub fn free_and_assign(_dest: String, src: String) -> String {
    src
}

/* C: size_t get_page_start(size_t column)
 * Return the column number of the first character displayed in the edit window
 * when the cursor is at the given column.  Used for horizontal scrolling. */
pub fn get_page_start(column: usize) -> usize {
    #[cfg(not(feature = "tiny"))]
    {
        let (united, brink, editwincols, jumpy, softwrap, cushion) = STATE.with(|s| {
            let st = s.borrow();
            (
                st.united_sidescroll,
                st.openfile_brink(),
                st.editwincols.max(0) as usize,
                st.flag_isset(crate::definitions::JUMPY_SCROLLING),
                st.flag_isset(crate::definitions::SOFTWRAP),
                crate::definitions::CUSHION,
            )
        });

        if united {
            if column < cushion {
                return 0;
            } else if column < brink + cushion {
                if jumpy {
                    return if column > editwincols / 2 {
                        column - editwincols / 2
                    } else {
                        0
                    };
                } else {
                    return column - cushion;
                }
            } else if column > brink + editwincols.saturating_sub(cushion + 1) {
                let pad = if jumpy { editwincols / 2 } else { cushion };
                return (column + pad + 1).saturating_sub(editwincols);
            } else {
                return brink;
            }
        }

        let softwrap_flag = softwrap;
        let editwincols_val = editwincols;

        let ecols = editwincols_val.max(2) as usize; // guard against <=0 editwincols
        if column == 0 || column + 2 < ecols || softwrap_flag {
            return 0;
        } else if ecols > 8 {
            return column.saturating_sub(6) - column.saturating_sub(6) % (ecols - 8);
        } else {
            return column.saturating_sub(ecols.saturating_sub(2));
        }
    }

    #[cfg(feature = "tiny")]
    {
        let (editwincols, softwrap) = STATE.with(|s| {
            let st = s.borrow();
            (
                st.editwincols.max(0) as usize,
                st.flag_isset(crate::definitions::SOFTWRAP),
            )
        });
        // Very narrow terminals are valid (the one-line layout can be only a
        // single column wide).  Use the same guarded arithmetic as the full
        // build instead of subtracting 2 or 8 from an undersized width.
        let ecols = editwincols.max(2);
        if column == 0 || column.saturating_add(2) < ecols || softwrap {
            0
        } else if ecols > 8 {
            let shifted = column.saturating_sub(6);
            shifted - shifted % (ecols - 8)
        } else {
            column.saturating_sub(ecols.saturating_sub(2))
        }
    }
}

/* C: size_t xplustabs(void)
 * Return the zero-based column position of the cursor in the current line. */
pub fn xplustabs() -> usize {
    STATE.with(|s| {
        let st = s.borrow();
        let line = st.openfile.as_ref().and_then(|of| of.current.as_ref());
        line.map_or(0, |line| wideness(&line.borrow().data, st.current_x()))
    })
}

/* C: size_t actual_x(const char *text, size_t column)
 * Return the byte index in `text` of the character that, when displayed,
 * will not overshoot the given column. */
pub fn actual_x<T: AsRef<[u8]> + ?Sized>(text: &T, column: usize) -> usize {
    let bytes = text.as_ref();
    let mut width: usize = 0;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        let run = crate::chars::printable_run(&bytes[pos..], column - width);
        if run > 0 {
            pos += run;
            width += run;
            continue;
        }
        let charlen = crate::chars::advance_over(&bytes[pos..], &mut width);
        if width > column {
            break;
        }
        pos += charlen;
    }

    pos
}

/* C: size_t wideness(const char *text, size_t maxlen)
 * How many columns wide are the first `maxlen` bytes of `text`? */
pub fn wideness<T: AsRef<[u8]> + ?Sized>(text: &T, maxlen: usize) -> usize {
    let bytes = text.as_ref();
    if maxlen == 0 {
        return 0;
    }

    let mut width: usize = 0;
    let mut remaining = maxlen;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        let run = crate::chars::printable_run(&bytes[pos..], remaining);
        if run > 0 {
            width += run;
            pos += run;
            remaining -= run;
            if remaining == 0 {
                break;
            }
            continue;
        }
        let charlen = crate::chars::advance_over(&bytes[pos..], &mut width);
        if remaining <= charlen {
            break;
        }
        remaining -= charlen;
        pos += charlen;
    }

    width
}

/* C: size_t breadth(const char *text)
 * Return the number of columns that the given text occupies. */
pub fn breadth<T: AsRef<[u8]> + ?Sized>(text: &T) -> usize {
    let bytes = text.as_ref();
    let mut span: usize = 0;
    let mut pos: usize = 0;

    while pos < bytes.len() {
        let run = crate::chars::printable_run(&bytes[pos..], usize::MAX);
        if run > 0 {
            span += run;
            pos += run;
            continue;
        }
        let charlen = crate::chars::advance_over(&bytes[pos..], &mut span);
        pos += charlen;
    }

    span
}

/* C: void new_magicline(void)
 * Append a new empty magic line to the end of the buffer. */
pub fn new_magicline() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.append_magicline();
    });
}

/* C: void remove_magicline(void)
 * Remove the magic line from the end of the buffer if there is one and
 * it is not the only line. */
pub fn remove_magicline() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.remove_magicline_if_empty();
    });
}

/* C: bool mark_is_before_cursor(void)
 * Return TRUE when the mark is before or at the cursor. */
pub fn mark_is_before_cursor() -> bool {
    STATE.with(|s| {
        let st = s.borrow();
        st.mark_is_before_cursor()
    })
}

/* C: void get_region(linestruct **top, ..., linestruct **bot, ...)
 * Return the start and end coordinates of the marked region as byte offsets
 * and line references (encoded as line numbers here for portability). */
pub fn get_region() -> (usize, usize, usize, usize) {
    // Returns (top_lineno, top_x, bot_lineno, bot_x)
    STATE.with(|s| {
        let st = s.borrow();
        st.get_region_coords()
    })
}

/* C: void get_range(linestruct **top, linestruct **bot)
 * Get the set of lines to work on — either just the current line or the
 * first-to-last lines of the marked region (excluding the last line if the
 * cursor is at its start). */
pub fn get_range() -> (usize, usize) {
    // Returns (top_lineno, bot_lineno)
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.get_range_linenos()
    })
}

/* C: linestruct *line_from_number(ssize_t number)
 * Return the line that has the given line number, walking from the
 * current line in whichever direction is closer.  Returns None when
 * the number is out of range (where C would walk off the list). */
pub fn line_from_number(number: isize) -> Option<LinePtr> {
    let mut line = STATE.with(|s| s.borrow().openfile.as_ref().and_then(|f| f.current.clone()))?;

    if line.borrow().lineno > number {
        while line.borrow().lineno != number {
            let prev = line.borrow().prev.as_ref().and_then(|w| w.upgrade());
            line = prev?;
        }
    } else {
        while line.borrow().lineno != number {
            let next = line.borrow().next.clone();
            line = next?;
        }
    }

    Some(line)
}

/* C: size_t number_of_characters_in(const linestruct *begin, const linestruct *end)
 * Count the number of characters from `begin` to `end` (inclusive),
 * adding one for each newline between lines but not counting the final newline. */
pub fn number_of_characters_in(lines: &[String], begin: usize, end: usize) -> usize {
    // `lines` is a slice of line data strings; begin/end are indices into that slice.
    let mut count: usize = 0;
    for i in begin..=end {
        count += crate::chars::mbstrlen(&lines[i]) + 1;
    }
    // Do not count the final newline
    count.saturating_sub(1)
}

/// Drop the " (os error N)" that Rust adds to the system's description of an
/// error, as the user has no use for it.
pub fn without_error_number(message: &str) -> std::borrow::Cow<'_, str> {
    const START: &str = " (os error ";
    if let Some((before, after)) = message.split_once(START) {
        let rest = after.trim_start_matches(|c: char| c == '-' || c.is_ascii_digit());
        if let Some(rest) = rest.strip_prefix(')') {
            return format!("{before}{rest}").into();
        }
    }
    message.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measuring_in_runs_agrees_with_measuring_each_character() {
        crate::chars::remember_utf8(true);
        STATE.with(|s| s.borrow_mut().tabsize = 8);
        let long = "plain text ".repeat(9);
        for text in [
            "",
            "a",
            "\t",
            "a\tb",
            "é",
            "aé日本b\x01c",
            "ab\u{300}c\td",
            &long,
        ] {
            let bytes = text.as_bytes();
            // The width up to and including each character, one by one.
            let (mut widths, mut width, mut pos) = (vec![(0, 0)], 0, 0);
            while pos < bytes.len() {
                pos += crate::chars::advance_over(&bytes[pos..], &mut width);
                widths.push((pos, width));
            }
            assert_eq!(breadth(text), width, "{text:?}");
            for &(end, columns) in &widths {
                assert_eq!(wideness(text, end), columns, "{text:?} up to {end}");
            }
            for column in 0..width + 2 {
                let end = widths.iter().take_while(|entry| entry.1 <= column).last();
                assert_eq!(
                    actual_x(text, column),
                    end.unwrap().0,
                    "{text:?} at {column}"
                );
            }
        }
    }

    #[test]
    fn the_number_of_a_system_error_is_not_shown() {
        let error = std::io::Error::from_raw_os_error(2);
        let shown = without_error_number(&format!("Error reading x: {error}.")).into_owned();
        assert!(!shown.contains("os error"), "{shown:?}");
        assert!(shown.starts_with("Error reading x: ") && shown.ends_with('.'));
        assert_eq!(without_error_number("a (os error x)"), "a (os error x)");
    }

    #[test]
    fn page_start_is_safe_for_zero_and_one_column_windows() {
        for width in 0..=2 {
            STATE.with(|state| {
                let state = &mut *state.borrow_mut();
                state.editwincols = width;
                state.united_sidescroll = false;
                state.flags[crate::global::flag_index(SOFTWRAP)] &=
                    !crate::global::flag_mask(SOFTWRAP);
            });

            let start = get_page_start(10);
            assert!(start <= 10, "width {width} produced {start}");
        }
    }

    #[cfg(unix)]
    fn plant_executable(dir: &std::path::Path, name: &str, mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn executables_are_found_only_in_absolute_directories() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::create_dir(first.join("tool")).unwrap(); // a directory, not a program
        plant_executable(&first, "plain", 0o644); // not executable
        let wanted = plant_executable(&second, "tool", 0o755);

        assert_eq!(find_executable_in("tool", [&first, &second]), Some(wanted));
        assert_eq!(find_executable_in("plain", [&first, &second]), None);
        // Relative directories are never consulted, whatever the CWD holds.
        assert_eq!(find_executable_in("tool", [".", "second", ""]), None);
    }

    #[cfg(all(unix, feature = "speller"))]
    #[test]
    fn path_lookup_skips_empty_and_relative_entries() {
        let root = tempfile::tempdir().unwrap();
        let wanted = plant_executable(root.path(), "hunspell", 0o755);
        let path = format!(":.:bin::{}:", root.path().display());

        assert_eq!(
            find_in_path_value("hunspell", std::ffi::OsStr::new(&path)),
            Some(wanted)
        );
        assert_eq!(
            find_in_path_value("hunspell", std::ffi::OsStr::new(":.:bin:")),
            None
        );
    }

    #[cfg(all(windows, feature = "speller"))]
    #[test]
    fn windows_lookup_adds_the_usual_extensions() {
        let root = tempfile::tempdir().unwrap();
        let plant = |name: &str| {
            let path = root.path().join(name);
            std::fs::write(&path, b"MZ").unwrap();
            path
        };
        let hunspell = plant("hunspell.exe");
        // npm installs these two, of which Windows can run only the second.
        plant("prettier");
        let prettier = plant("prettier.cmd");
        let versioned = plant("clang-format-20.1.exe");
        plant("notes.txt");

        for (program, expected) in [
            ("hunspell", Some(&hunspell)),
            ("hunspell.exe", Some(&hunspell)),
            ("HUNSPELL.EXE", Some(&hunspell)),
            ("prettier", Some(&prettier)),
            ("prettier.cmd", Some(&prettier)),
            ("clang-format-20.1", Some(&versioned)),
            ("hunspell.com", None),
            ("notes.txt", None),
        ] {
            let found = find_executable_in(program, [root.path()]);
            assert_eq!(
                found.map(|path| path.to_string_lossy().to_lowercase()),
                expected.map(|path| path.to_string_lossy().to_lowercase()),
                "{program}"
            );
        }
        assert_eq!(find_executable_in("hunspell", ["."]), None);

        // A program that is given with its folder is not looked for elsewhere.
        let given = root.path().join("prettier");
        assert_eq!(find_tool(given.to_str().unwrap()), Some(prettier));
        assert_eq!(find_tool(root.path().join("cmd").to_str().unwrap()), None);
        assert!(find_tool("cmd").is_some());
    }

    #[test]
    fn tail_accepts_both_native_separator_styles() {
        assert_eq!(tail("/usr/bin/nano"), "nano");
        assert_eq!(tail(r"C:\\Tools\\nano.exe"), "nano.exe");
    }
}
