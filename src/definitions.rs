#![allow(
    non_snake_case,
    non_camel_case_types,
    unpredictable_function_pointer_comparisons
)]
// Port of src/definitions.h from GNU nano.
// C original: Copyright (C) 1999-2011, 2013-2026 Free Software Foundation, Inc.
//             Copyright (C) 2014-2017, 2020-2022, 2024 Benno Schulenberg

// ---------------------------------------------------------------------------
// Version constants
// ---------------------------------------------------------------------------

/// Authoritative bytes for one logical editor line.
///
/// Physical line endings are represented by links between `LineNode`s.  As in
/// GNU nano, an LF byte inside this value is the reversible stand-in for an
/// embedded NUL from the file.  Keeping this as bytes (instead of `String`) is
/// what lets the editor retain malformed UTF-8 without changing it on save.
#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub struct LineData(Vec<u8>);

impl LineData {
    #[inline]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// Construct document data from known-valid UI/configuration text.
    #[inline]
    pub fn from_utf8(text: &str) -> Self {
        Self::from_external(text.as_bytes())
    }

    /// Construct one already-split line from external bytes, encoding NUL as
    /// the internal LF sentinel used throughout nano's buffer machinery.
    pub fn from_external(bytes: &[u8]) -> Self {
        let mut data = bytes.to_vec();
        // Hardly any line contains a NUL, and looking for one is quick.
        if data.contains(&0) {
            for byte in data.iter_mut().filter(|byte| **byte == 0) {
                *byte = b'\n';
            }
        }
        Self(data)
    }

    /// Construct bytes already in nano's internal representation.
    #[inline]
    pub fn from_internal(bytes: Vec<u8>) -> Self {
        debug_assert!(!bytes.contains(&0));
        Self(bytes)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[inline]
    pub fn as_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    #[inline]
    pub fn split_off(&mut self, at: usize) -> Self {
        Self(self.0.split_off(at))
    }

    #[inline]
    pub fn extend_bytes(&mut self, bytes: &[u8]) {
        debug_assert!(!bytes.contains(&0));
        self.0.extend_from_slice(bytes);
    }

    #[inline]
    pub fn push_str<T: AsRef<[u8]> + ?Sized>(&mut self, value: &T) {
        self.extend_bytes(value.as_ref());
    }

    #[inline]
    pub fn extend_external(&mut self, bytes: &[u8]) {
        self.0.extend(
            bytes
                .iter()
                .map(|&byte| if byte == 0 { b'\n' } else { byte }),
        );
    }

    #[inline]
    pub fn insert_bytes(&mut self, at: usize, bytes: &[u8]) {
        debug_assert!(!bytes.contains(&0));
        self.0.splice(at..at, bytes.iter().copied());
    }

    #[inline]
    pub fn insert_str<T: AsRef<[u8]> + ?Sized>(&mut self, at: usize, value: &T) {
        self.insert_bytes(at, value.as_ref());
    }

    #[inline]
    pub fn insert_external(&mut self, at: usize, bytes: &[u8]) {
        self.0.splice(
            at..at,
            bytes
                .iter()
                .map(|&byte| if byte == 0 { b'\n' } else { byte }),
        );
    }

    #[inline]
    pub fn replace_range_bytes(&mut self, range: impl std::ops::RangeBounds<usize>, bytes: &[u8]) {
        debug_assert!(!bytes.contains(&0));
        self.0.splice(range, bytes.iter().copied());
    }

    #[inline]
    pub fn replace_range<T: AsRef<[u8]> + ?Sized>(
        &mut self,
        range: impl std::ops::RangeBounds<usize>,
        value: &T,
    ) {
        self.replace_range_bytes(range, value.as_ref());
    }

    #[inline]
    pub fn drain(&mut self, range: impl std::ops::RangeBounds<usize>) -> std::vec::Drain<'_, u8> {
        self.0.drain(range)
    }

    /// Buffer positions are byte offsets.  Unlike `String`, malformed UTF-8
    /// bytes are themselves valid character boundaries in nano.
    #[inline]
    pub fn is_char_boundary(&self, at: usize) -> bool {
        at <= self.0.len()
    }

    #[inline]
    pub fn push(&mut self, ch: char) {
        let mut encoded = [0u8; 4];
        self.extend_bytes(ch.encode_utf8(&mut encoded).as_bytes());
    }

    #[inline]
    pub fn remove(&mut self, at: usize) -> u8 {
        self.0.remove(at)
    }

    #[inline]
    pub fn push_byte(&mut self, byte: u8) {
        debug_assert_ne!(byte, 0);
        self.0.push(byte);
    }

    /// Iterate bytes in on-disk form, reversing the internal NUL sentinel.
    #[inline]
    pub fn external_bytes(&self) -> impl Iterator<Item = u8> + '_ {
        self.0
            .iter()
            .map(|&byte| if byte == b'\n' { 0 } else { byte })
    }
}

impl std::ops::Deref for LineData {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for LineData {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<&str> for LineData {
    #[inline]
    fn from(value: &str) -> Self {
        Self::from_utf8(value)
    }
}

impl From<String> for LineData {
    #[inline]
    fn from(value: String) -> Self {
        Self::from_external(value.as_bytes())
    }
}

impl PartialEq<&str> for LineData {
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<LineData> for &str {
    fn eq(&self, other: &LineData) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

/// The GNU nano release this port mirrors (shown as "GNU nano, version X" and
/// written into lock files / the credits screen for compatibility). This is
/// distinct from the nano-rs release version, which is the crate version
/// (`CARGO_PKG_VERSION`) and is what release tags and the self-updater track.
pub const GNU_NANO_VERSION: &str = "9.4";

// ---------------------------------------------------------------------------
// Platform / path constants
// ---------------------------------------------------------------------------

/// Default root UID (0 on POSIX; 65535 on Tandem NonStop).
pub const ROOT_UID: u32 = 0;

/// Maximum path length when the OS does not define one.
pub const PATH_MAX: usize = 4096;

// ---------------------------------------------------------------------------
// Boolean direction / mode helpers (C #define → typed const)
// ---------------------------------------------------------------------------

pub const BACKWARD: bool = false;
pub const FORWARD: bool = true;

pub const YESORNO: bool = false;
pub const YESORALLORNO: bool = true;

pub const YES: i32 = 1;
pub const ALL: i32 = 2;
pub const NO: i32 = 0;
pub const CANCEL: i32 = -1;

pub const BLIND: bool = false;
pub const VISIBLE: bool = true;

pub const JUSTFIND: i32 = 0;
pub const REPLACING: i32 = 1;
pub const INREGION: i32 = 2;

pub const NORMAL: bool = true;
pub const SPECIAL: bool = false;
pub const TEMPORARY: bool = false;

pub const NONOTES: bool = false;

pub const PRUNE_DUPLICATE: bool = true;
pub const IGNORE_DUPLICATES: bool = false;

// ---------------------------------------------------------------------------
// UTF-8 / character constants
// ---------------------------------------------------------------------------

/// Maximum byte length of a valid UTF-8 character (4 with UTF-8, 1 without).
#[cfg(feature = "utf8")]
pub const MAXCHARLEN: usize = 4;
#[cfg(not(feature = "utf8"))]
pub const MAXCHARLEN: usize = 1;

/// Default width (in columns) of a tab character.
pub const WIDTH_OF_TAB: usize = 8;

/// Default number of columns from end-of-line where soft-wrapping occurs.
pub const COLUMNS_FROM_EOL: usize = 8;

/// Number of columns the cursor should stay away from the edge (scrolling cushion).
pub const CUSHION: usize = 3;

/// The default comment character when a syntax does not specify any.
pub const GENERAL_COMMENT_CHARACTER: &str = "#";

/// The maximum number of search/replace history strings to keep.
pub const MAX_SEARCH_HISTORY: usize = 100;

/// The largest usize value that does not have its high bit set.
pub const HIGHEST_POSITIVE: usize = usize::MAX >> 1;

// ---------------------------------------------------------------------------
// Color-related constants
// ---------------------------------------------------------------------------

/// Represents the terminal's default color (no explicit color).
#[cfg(feature = "color")]
pub const THE_DEFAULT: i16 = -1;

/// Sentinel value for an invalid / unrecognised color.
#[cfg(feature = "color")]
pub const BAD_COLOR: i16 = -2;

/// Multiline-regex coverage flags — stored in `LineNode::multidata`.
/// The start/end regexes don't cover this line at all.
#[cfg(feature = "color")]
pub const NOTHING: i16 = 1 << 1;
/// The start regex matches on this line; the end regex on a later one.
#[cfg(feature = "color")]
pub const STARTSHERE: i16 = 1 << 2;
/// Start matches on an earlier line; end matches on a later one.
#[cfg(feature = "color")]
pub const WHOLELINE: i16 = 1 << 3;
/// Start matches on an earlier line; end matches on this line.
#[cfg(feature = "color")]
pub const ENDSHERE: i16 = 1 << 4;
/// Both start and end match within this line.
#[cfg(feature = "color")]
pub const JUSTONTHIS: i16 = 1 << 5;

// ---------------------------------------------------------------------------
// Basic control codes
// ---------------------------------------------------------------------------

pub const ESC_CODE: u32 = 0x1B;
pub const DEL_CODE: u32 = 0x7F;

// ---------------------------------------------------------------------------
// Modified / extended key codes (beyond ncurses KEY_MAX)
// ---------------------------------------------------------------------------

pub const CONTROL_LEFT: u32 = 0x401;
pub const CONTROL_RIGHT: u32 = 0x402;
pub const CONTROL_UP: u32 = 0x403;
pub const CONTROL_DOWN: u32 = 0x404;
pub const CONTROL_HOME: u32 = 0x405;
pub const CONTROL_END: u32 = 0x406;
pub const CONTROL_DELETE: u32 = 0x40D;

pub const SHIFT_CONTROL_LEFT: u32 = 0x411;
pub const SHIFT_CONTROL_RIGHT: u32 = 0x412;
pub const SHIFT_CONTROL_UP: u32 = 0x413;
pub const SHIFT_CONTROL_DOWN: u32 = 0x414;
pub const SHIFT_CONTROL_HOME: u32 = 0x415;
pub const SHIFT_CONTROL_END: u32 = 0x416;
pub const CONTROL_SHIFT_DELETE: u32 = 0x41D;

pub const ALT_LEFT: u32 = 0x421;
pub const ALT_RIGHT: u32 = 0x422;
pub const ALT_UP: u32 = 0x423;
pub const ALT_DOWN: u32 = 0x424;
pub const ALT_HOME: u32 = 0x425;
pub const ALT_END: u32 = 0x426;
pub const ALT_PAGEUP: u32 = 0x427;
pub const ALT_PAGEDOWN: u32 = 0x428;
pub const ALT_INSERT: u32 = 0x42C;
pub const ALT_DELETE: u32 = 0x42D;

pub const SHIFT_ALT_LEFT: u32 = 0x431;
pub const SHIFT_ALT_RIGHT: u32 = 0x432;
pub const SHIFT_ALT_UP: u32 = 0x433;
pub const SHIFT_ALT_DOWN: u32 = 0x434;

pub const SHIFT_UP: u32 = 0x453;
pub const SHIFT_DOWN: u32 = 0x454;
pub const SHIFT_HOME: u32 = 0x455;
pub const SHIFT_END: u32 = 0x456;
pub const SHIFT_PAGEUP: u32 = 0x457;
pub const SHIFT_PAGEDOWN: u32 = 0x458;
pub const SHIFT_DELETE: u32 = 0x45D;
pub const SHIFT_TAB: u32 = 0x45F;

pub const FOCUS_IN: u32 = 0x491;
pub const FOCUS_OUT: u32 = 0x499;

/// Start-of-bracketed-paste signal.
pub const START_OF_PASTE: u32 = 0x4B5;
/// End-of-bracketed-paste signal.
pub const END_OF_PASTE: u32 = 0x4BE;

/// A string bind has been partially planted or has an unpaired opening brace.
pub const MORE_PLANTS: u32 = 0x4EA;
/// A string bind has an unpaired opening brace.
pub const MISSING_BRACE: u32 = 0x4EB;
/// A function in a string bind needs to be executed.
pub const PLANTED_A_COMMAND: u32 = 0x4EC;
/// A specified function name in a string bind is invalid.
pub const NO_SUCH_FUNCTION: u32 = 0x4EF;

/// Ctrl + centre key on the numeric keypad.
#[cfg(not(feature = "tiny"))]
pub const KEY_CENTER: u32 = 0x4F0;

/// Synthetic keycode sent when a SIGWINCH (window resize) is received.
pub const THE_WINDOW_RESIZED: u32 = 0x4F7;

/// An unknown / unrecognised escape sequence was received.
pub const FOREIGN_SEQUENCE: u32 = 0x4FC;

/// A synthetic keycode for priming the input stream after suspension.
pub const KEY_FRESH: u32 = 0x4FE;

// ---------------------------------------------------------------------------
// Undo-record extra flags
// ---------------------------------------------------------------------------

#[cfg(not(feature = "tiny"))]
pub const WAS_BACKSPACE_AT_EOF: i32 = 1 << 1;
#[cfg(not(feature = "tiny"))]
pub const WAS_WHOLE_LINE: i32 = 1 << 2;
#[cfg(not(feature = "tiny"))]
pub const INCLUDED_LAST_LINE: i32 = 1 << 3;
#[cfg(not(feature = "tiny"))]
pub const MARK_WAS_SET: i32 = 1 << 4;
#[cfg(not(feature = "tiny"))]
pub const CURSOR_WAS_AT_HEAD: i32 = 1 << 5;
#[cfg(not(feature = "tiny"))]
pub const HAD_ANCHOR_AT_START: i32 = 1 << 6;

// ---------------------------------------------------------------------------
// Menu identifier bitmasks
// ---------------------------------------------------------------------------

pub const MMAIN: u32 = 1 << 0;
pub const MWHEREIS: u32 = 1 << 1;
pub const MREPLACE: u32 = 1 << 2;
pub const MREPLACEWITH: u32 = 1 << 3;
pub const MGOTOLINE: u32 = 1 << 4;
pub const MWRITEFILE: u32 = 1 << 5;
pub const MINSERTFILE: u32 = 1 << 6;
pub const MEXECUTE: u32 = 1 << 7;
pub const MHELP: u32 = 1 << 8;
pub const MSPELL: u32 = 1 << 9;
pub const MBROWSER: u32 = 1 << 10;
pub const MWHEREISFILE: u32 = 1 << 11;
pub const MGOTODIR: u32 = 1 << 12;
pub const MYESNO: u32 = 1 << 13;
pub const MLINTER: u32 = 1 << 14;
pub const MFINDINHELP: u32 = 1 << 15;

/// Abbreviation for all menus except Help, Browser, and YesNo.
pub const MMOST: u32 = MMAIN
    | MWHEREIS
    | MREPLACE
    | MREPLACEWITH
    | MGOTOLINE
    | MWRITEFILE
    | MINSERTFILE
    | MEXECUTE
    | MWHEREISFILE
    | MGOTODIR
    | MFINDINHELP
    | MSPELL
    | MLINTER;

/// Like MMOST but also includes the Browser menu (tiny: only MMAIN|MBROWSER).
#[cfg(not(feature = "tiny"))]
pub const MSOME: u32 = MMOST | MBROWSER;
#[cfg(feature = "tiny")]
pub const MSOME: u32 = MMAIN | MBROWSER;

// ---------------------------------------------------------------------------
// Enumeration types
// ---------------------------------------------------------------------------

/// The on-disk line-ending format of an open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatType {
    /// Not yet determined.
    Unspecified,
    /// Unix (LF) line endings.
    NixFile,
    /// DOS/Windows (CRLF) line endings.
    DosFile,
}

impl Default for FormatType {
    fn default() -> Self {
        FormatType::Unspecified
    }
}

/// Severity levels for status-bar messages.
/// C: typedef enum { VACUUM, HUSH, REMARK, INFO, NOTICE, AHEM, MILD, ALERT } message_type;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MessageType {
    Vacuum,
    Hush,
    Remark,
    Info,
    Notice,
    Ahem,
    Mild,
    Alert,
}

impl Default for MessageType {
    fn default() -> Self {
        MessageType::Vacuum
    }
}

/// How a file should be written.
/// C: typedef enum { OVERWRITE, APPEND, PREPEND, EMERGENCY } kind_of_writing_type;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindOfWritingType {
    Overwrite,
    Append,
    Prepend,
    Emergency,
}

impl Default for KindOfWritingType {
    fn default() -> Self {
        KindOfWritingType::Overwrite
    }
}

/// How the edit window should be refreshed after a cursor move.
/// C: typedef enum { CENTERING, FLOWING, STATIONARY } update_type;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateType {
    Centering,
    Flowing,
    Stationary,
}

impl Default for UpdateType {
    fn default() -> Self {
        UpdateType::Centering
    }
}

/// The kinds of undo/redo actions.  ADD…REPLACE must come first.
/// C: typedef enum { ADD, ENTER, BACK, DEL, JOIN, REPLACE, … } undo_type;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoType {
    Add,
    Enter,
    Back,
    Del,
    Join,
    Replace,
    #[cfg(feature = "wrapping")]
    SplitBegin,
    #[cfg(feature = "wrapping")]
    SplitEnd,
    Indent,
    Unindent,
    #[cfg(feature = "comment")]
    Comment,
    #[cfg(feature = "comment")]
    Uncomment,
    #[cfg(feature = "comment")]
    Preflight,
    Zap,
    Cut,
    CutToEof,
    Copy,
    Paste,
    Insert,
    CoupleBegin,
    CoupleEnd,
    Other,
}

impl Default for UndoType {
    fn default() -> Self {
        UndoType::Other
    }
}

// ---------------------------------------------------------------------------
// Interface-element color indices
// ---------------------------------------------------------------------------

/// Index into the color-pair array for the title bar.
pub const TITLE_BAR: usize = 0;
/// Index for line numbers.
pub const LINE_NUMBER: usize = 1;
/// Index for the guide stripe.
pub const GUIDE_STRIPE: usize = 2;
/// Index for the "<" and ">" that mark text beyond the edges.
pub const SIDE_ARROW: usize = 3;
/// Index for the scroll bar.
pub const SCROLL_BAR: usize = 4;
/// Index for selected (marked) text.
pub const SELECTED_TEXT: usize = 5;
/// Index for spotlighted (found) text.
pub const SPOTLIGHTED: usize = 6;
/// Index for the mini info bar.
pub const MINI_INFOBAR: usize = 7;
/// Index for the prompt bar.
pub const PROMPT_BAR: usize = 8;
/// Index for the status bar.
pub const STATUS_BAR: usize = 9;
/// Index for error messages.
pub const ERROR_MESSAGE: usize = 10;
/// Index for key-combo display.
pub const KEY_COMBO: usize = 11;
/// Index for function-tag display.
pub const FUNCTION_TAG: usize = 12;
/// Total number of independently colorable interface elements.
pub const NUMBER_OF_ELEMENTS: usize = 13;

// ---------------------------------------------------------------------------
// Runtime flags (stored in the flags[] array).
// Each constant is the bit position; use the FLAGS/FLAGMASK logic in global.rs.
// ---------------------------------------------------------------------------

pub const DONTUSE: u32 = 0;
// The thirteen flags that can be toggled come first, in the order in which
// the help viewer shows them.
pub const ZERO: u32 = 1;
pub const NO_HELP: u32 = 2;
pub const CONSTANT_SHOW: u32 = 3;
pub const LINE_NUMBERS: u32 = 4;
pub const WHITESPACE_DISPLAY: u32 = 5;
pub const NO_SYNTAX: u32 = 6;
pub const SOFTWRAP: u32 = 7;
pub const BREAK_LONG_LINES: u32 = 8;
pub const TABS_TO_SPACES: u32 = 9;
pub const AUTOINDENT: u32 = 10;
pub const SMART_HOME: u32 = 11;
pub const CUT_FROM_CURSOR: u32 = 12;
pub const USE_MOUSE: u32 = 13;

pub const CASE_SENSITIVE: u32 = 14;
pub const USE_REGEXP: u32 = 15;
pub const BACKWARDS_SEARCH: u32 = 16;
pub const COLON_PARSING: u32 = 17;
pub const NOREAD_MODE: u32 = 18;
pub const LOCKING: u32 = 19;
pub const RESTRICTED: u32 = 20;
pub const VIEW_MODE: u32 = 21;
pub const USE_MAGIC: u32 = 22;
pub const NEW_BUFFER: u32 = 23;
pub const NO_CONVERT: u32 = 24;
pub const NO_NEWLINES: u32 = 25;
pub const HISTORYLOG: u32 = 26;
pub const POSITIONLOG: u32 = 27;
pub const MAKE_BACKUP: u32 = 28;
pub const INSECURE_BACKUP: u32 = 29;
pub const SAVE_ON_EXIT: u32 = 30;
pub const MAKE_IT_UNIX: u32 = 31;
pub const PRESERVE: u32 = 32;
pub const REBIND_DELETE: u32 = 33;
pub const RAW_SEQUENCES: u32 = 34;
pub const MODERN_BINDINGS: u32 = 35;
pub const LET_THEM_ZAP: u32 = 36;
pub const AFTER_ENDS: u32 = 37;
pub const WORD_BOUNDS: u32 = 38;
pub const AT_BLANKS: u32 = 39;
pub const TRIM_BLANKS: u32 = 40;
pub const BOOKSTYLE: u32 = 41;
pub const NO_WRAP: u32 = 42;
pub const JUMPY_SCROLLING: u32 = 43;
pub const SOLO_SIDESCROLL: u32 = 44;
pub const QUICK_BLANK: u32 = 45;
pub const SHOW_CURSOR: u32 = 46;
pub const BOLD_TEXT: u32 = 47;
pub const EMPTY_LINE: u32 = 48;
pub const INDICATOR: u32 = 49;
pub const STATEFLAGS: u32 = 50;
pub const MINIBAR: u32 = 51;

// ---------------------------------------------------------------------------
// Linked-list type aliases
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Line storage: runtime-checked Rc/Weak handles.
//
// Each line owns its allocation, so growing the buffer cannot invalidate a live
// borrow.  RefCell guards enforce shared/mutable exclusivity, while weak back-links
// avoid reference cycles.  The small wrappers preserve the port's existing
// pointer-identity helpers without exposing the inner Rc.
// ---------------------------------------------------------------------------

/// A strong, refcounted handle to a `LineNode`.
#[derive(Clone)]
pub struct LinePtr(std::rc::Rc<std::cell::RefCell<LineNode>>);

/// A weak (non-owning) handle used for back-links.
#[derive(Clone)]
pub struct LineWeak(std::rc::Weak<std::cell::RefCell<LineNode>>);

impl LinePtr {
    #[inline(always)]
    pub fn borrow(&self) -> std::cell::Ref<'_, LineNode> {
        self.0.borrow()
    }
    #[inline(always)]
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, LineNode> {
        self.0.borrow_mut()
    }
    /// Stable allocation identity, used only for pointer equality.
    #[inline(always)]
    pub fn as_ptr(&self) -> *const std::cell::RefCell<LineNode> {
        std::rc::Rc::as_ptr(&self.0)
    }
    /// Create a non-owning back-link handle.
    #[inline(always)]
    pub fn downgrade(this: &LinePtr) -> LineWeak {
        LineWeak(std::rc::Rc::downgrade(&this.0))
    }
    /// Whether two strong handles point at the same node.
    #[inline(always)]
    pub fn ptr_eq(a: &LinePtr, b: &LinePtr) -> bool {
        std::rc::Rc::ptr_eq(&a.0, &b.0)
    }
}

impl PartialEq for LinePtr {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other)
    }
}
impl Eq for LinePtr {}
impl std::hash::Hash for LinePtr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_ptr().hash(state);
    }
}
impl std::fmt::Debug for LinePtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LinePtr").field(&self.as_ptr()).finish()
    }
}

impl LineWeak {
    /// Try to obtain a strong handle; returns None after the last owner drops.
    #[inline(always)]
    pub fn upgrade(&self) -> Option<LinePtr> {
        self.0.upgrade().map(LinePtr)
    }
}
impl PartialEq for LineWeak {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Weak::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for LineWeak {}
impl std::hash::Hash for LineWeak {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.as_ptr().hash(state);
    }
}
impl std::fmt::Debug for LineWeak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LineWeak").field(&self.0.as_ptr()).finish()
    }
}

/// Allocation facade retained on AppState so existing construction sites stay
/// centralized.  Ownership and borrow tracking live in each returned LinePtr.
#[derive(Debug, Default)]
pub struct LineArena;

impl LineArena {
    pub const fn new() -> Self {
        LineArena
    }

    /// Allocate an independently owned, runtime-borrow-checked line.
    #[inline]
    pub fn alloc(&mut self, node: LineNode) -> LinePtr {
        LinePtr(std::rc::Rc::new(std::cell::RefCell::new(node)))
    }

    /// Rc allocations are independent, so there is no backing Vec to reserve.
    #[inline(always)]
    pub fn reserve(&mut self, _additional: usize) {}
}

#[cfg(test)]
mod line_handle_tests {
    use super::{LineArena, LineData, LineNode, LinePtr};
    use proptest::prelude::*;

    fn node(data: &str) -> LineNode {
        LineNode {
            data: LineData::from_utf8(data),
            lineno: 1,
            next: None,
            prev: None,
            #[cfg(feature = "color")]
            multidata: Vec::new(),
            has_anchor: false,
        }
    }

    /// Run `job` with a stack that recursion over a long chain would overflow.
    fn with_a_small_stack(job: fn()) {
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(job)
            .unwrap()
            .join()
            .unwrap();
    }

    const CHAIN_LENGTH: usize = if cfg!(miri) { 2_000 } else { 100_000 };

    #[test]
    fn dropping_a_long_line_chain_does_not_recurse() {
        with_a_small_stack(|| {
            let head = LineArena::new().alloc(node("head"));
            let mut tail = head.clone();
            for _ in 0..CHAIN_LENGTH {
                let next = LineArena::new().alloc(node("x"));
                next.borrow_mut().prev = Some(LinePtr::downgrade(&tail));
                tail.borrow_mut().next = Some(next.clone());
                tail = next;
            }
            // A line that something still refers to must survive with the rest.
            let kept = tail.borrow().prev.as_ref().unwrap().upgrade().unwrap();
            drop(head);
            assert_eq!(kept.borrow().data, "x");
            assert!(kept.borrow().next.is_some());
        });
    }

    #[test]
    fn dropping_a_long_undo_chain_does_not_recurse() {
        with_a_small_stack(|| {
            let mut stack: Option<Box<super::UndoStruct>> = None;
            for _ in 0..CHAIN_LENGTH {
                let mut item = Box::new(super::UndoStruct::default());
                item.next = stack.take();
                stack = Some(item);
            }
            drop(stack);
        });
    }

    #[test]
    fn line_data_round_trips_every_external_byte() {
        // A LineData is one already-split logical line, so a physical LF is
        // structural and cannot occur in this input.  NUL remains data and is
        // represented internally by nano's LF sentinel.
        let external: Vec<u8> = (0..=255).filter(|byte| *byte != b'\n').collect();
        let data = LineData::from_external(&external);
        assert!(!data.as_bytes().contains(&0));
        assert_eq!(data.external_bytes().collect::<Vec<_>>(), external);
    }

    fn external_line_byte() -> impl Strategy<Value = u8> {
        any::<u8>().prop_filter("physical LF separates logical lines", |byte| *byte != b'\n')
    }

    fn property_config() -> ProptestConfig {
        let mut config = ProptestConfig::with_cases(if cfg!(miri) { 4 } else { 256 });
        if cfg!(miri) {
            config.failure_persistence = None;
        }
        config
    }

    proptest! {
        #![proptest_config(property_config())]

        #[test]
        fn arbitrary_external_line_data_round_trips(
            external in prop::collection::vec(
                external_line_byte(),
                0..if cfg!(miri) { 64 } else { 8192 },
            ),
        ) {
            let data = LineData::from_external(&external);
            prop_assert!(!data.as_bytes().contains(&0));
            prop_assert_eq!(data.external_bytes().collect::<Vec<_>>(), external);
        }

        #[test]
        fn byte_edit_operations_match_a_vec_reference_model(
            operations in prop::collection::vec(
                (0u8..4, any::<usize>(), any::<usize>(), 1u8..=u8::MAX),
                0..if cfg!(miri) { 32 } else { 512 },
            ),
        ) {
            let mut actual = LineData::empty();
            let mut model = Vec::new();

            for (kind, first, second, byte) in operations {
                match kind {
                    0 => {
                        let at = first % (model.len() + 1);
                        actual.insert_bytes(at, &[byte]);
                        model.insert(at, byte);
                    }
                    1 if !model.is_empty() => {
                        let at = first % model.len();
                        actual.drain(at..=at);
                        model.remove(at);
                    }
                    2 => {
                        let at = first % (model.len() + 1);
                        let suffix = actual.split_off(at);
                        actual.extend_bytes(suffix.as_bytes());
                    }
                    _ => {
                        let left = first % (model.len() + 1);
                        let right = second % (model.len() + 1);
                        let range = left.min(right)..left.max(right);
                        actual.replace_range_bytes(range.clone(), &[byte]);
                        model.splice(range, [byte]);
                    }
                }

                prop_assert_eq!(actual.as_bytes(), model.as_slice());
                prop_assert_eq!(
                    actual.external_bytes().collect::<Vec<_>>(),
                    model
                        .iter()
                        .map(|&value| if value == b'\n' { 0 } else { value })
                        .collect::<Vec<_>>(),
                );
            }
        }
    }

    #[test]
    fn valid_replacement_and_private_use_scalars_are_not_escape_markers() {
        let text = "\u{FFFD}\u{E000}\u{F8FF}\u{10FFFF}";
        let data = LineData::from_utf8(text);
        assert_eq!(data.as_utf8(), Some(text));
        assert_eq!(data.external_bytes().collect::<Vec<_>>(), text.as_bytes());
    }

    #[test]
    fn allocation_cannot_invalidate_a_live_line_borrow() {
        let mut arena = LineArena::new();
        let first = arena.alloc(node("stable"));
        let held = first.borrow();
        let data = held.data.as_bytes();

        for index in 0..256 {
            let _ = arena.alloc(node(&index.to_string()));
        }

        assert_eq!(data, b"stable");
    }

    #[test]
    fn duplicate_mutable_line_borrows_are_rejected() {
        let mut arena = LineArena::new();
        let line = arena.alloc(node("before"));
        let mut first = line.borrow_mut();

        let overlap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = line.borrow_mut();
        }));
        assert!(
            overlap.is_err(),
            "overlapping line mutation must be rejected"
        );

        first.data = LineData::from_utf8("after");
        drop(first);
        assert_eq!(line.borrow().data.as_bytes(), b"after");
    }

    #[test]
    fn weak_line_handle_expires_with_the_last_owner() {
        let mut arena = LineArena::new();
        let line = arena.alloc(node("temporary"));
        let weak = LinePtr::downgrade(&line);
        drop(line);
        assert!(weak.upgrade().is_none());
    }
}

// ---------------------------------------------------------------------------
// Structure types
// ---------------------------------------------------------------------------

// --- color / syntax structures (ENABLE_COLOR) ---

/// One foreground/background color pair plus the regexes that trigger it.
/// C: typedef struct colortype { … } colortype;
#[cfg(feature = "color")]
#[derive(Debug)]
pub struct ColorType {
    /// Ordinal number (for multiline regex pairs).
    pub id: i16,
    /// Foreground color index.
    pub fg: i16,
    /// Background color index.
    pub bg: i16,
    /// The ncurses/crossterm color-pair number for this combination.
    pub pairnum: i16,
    /// Pair number and brightness composed into ready-to-use attributes.
    pub attributes: i32,
    /// The compiled start regex (or the only regex for single-line rules).
    pub start: Option<regex::bytes::Regex>,
    /// The compiled end regex (for multiline rules), if any.
    pub end: Option<regex::bytes::Regex>,
    /// Next color combination in the syntax's list.
    pub next: Option<Box<ColorType>>,
}

#[cfg(feature = "color")]
impl Default for ColorType {
    fn default() -> Self {
        ColorType {
            id: 0,
            fg: THE_DEFAULT,
            bg: THE_DEFAULT,
            pairnum: 0,
            attributes: 0,
            start: None,
            end: None,
            next: None,
        }
    }
}

/// One regex used to recognise which files a syntax applies to.
/// C: typedef struct regexlisttype { … } regexlisttype;
#[cfg(feature = "color")]
#[derive(Debug)]
pub struct RegexListType {
    /// A compiled regex to match things that imply a certain syntax.
    pub one_rgx: Option<regex::bytes::Regex>,
    /// The next regex in the list.
    pub next: Option<Box<RegexListType>>,
}

#[cfg(feature = "color")]
impl Default for RegexListType {
    fn default() -> Self {
        RegexListType {
            one_rgx: None,
            next: None,
        }
    }
}

/// One `extendsyntax` command recorded for deferred application.
/// C: typedef struct augmentstruct { … } augmentstruct;
#[cfg(feature = "color")]
#[derive(Debug)]
pub struct AugmentStruct {
    /// The file in which this `extendsyntax` command appears.
    pub filename: String,
    /// The line number of the command within that file.
    pub lineno: isize,
    /// The full text of the command line.
    pub data: String,
    /// Next augmentation node.
    pub next: Option<Box<AugmentStruct>>,
}

#[cfg(feature = "color")]
impl Default for AugmentStruct {
    fn default() -> Self {
        AugmentStruct {
            filename: String::new(),
            lineno: 0,
            data: String::new(),
            next: None,
        }
    }
}

/// A complete syntax definition (colors, file matchers, lint/format commands).
/// C: typedef struct syntaxtype { … } syntaxtype;
#[cfg(feature = "color")]
#[derive(Debug)]
pub struct SyntaxType {
    /// The name of this syntax (e.g. `"c"`, `"python"`).
    pub name: String,
    /// File from which this syntax was loaded, or empty if built-in.
    pub filename: String,
    /// The line number of the `syntax` command in `filename`.
    pub lineno: usize,
    /// List of deferred `extendsyntax` commands.
    pub augmentations: Option<Box<AugmentStruct>>,
    /// File-extension regexes that select this syntax.
    pub extensions: Option<Box<RegexListType>>,
    /// Header-line regexes that select this syntax.
    pub headers: Option<Box<RegexListType>>,
    /// libmagic-result regexes that select this syntax.
    pub magics: Option<Box<RegexListType>>,
    /// The linter command for this file type.
    pub linter: Option<String>,
    /// The formatter command for this file type.
    pub formatter: Option<String>,
    /// What the Tab key should insert; `None` means use the global default.
    pub tabstring: Option<String>,
    /// The line-comment prefix (and optional postfix) for this file type.
    #[cfg(feature = "comment")]
    pub comment: Option<String>,
    /// The list of color rules for this syntax.
    pub color: Option<Box<ColorType>>,
    /// How many multiline regex strings this syntax has.
    pub multiscore: i16,
    /// Next syntax in the global list.
    pub next: Option<Box<SyntaxType>>,
}

#[cfg(feature = "color")]
impl Default for SyntaxType {
    fn default() -> Self {
        SyntaxType {
            name: String::new(),
            filename: String::new(),
            lineno: 0,
            augmentations: None,
            extensions: None,
            headers: None,
            magics: None,
            linter: None,
            formatter: None,
            tabstring: None,
            #[cfg(feature = "comment")]
            comment: None,
            color: None,
            multiscore: 0,
            next: None,
        }
    }
}

/// One entry in the linter's list of errors/warnings.
/// C: typedef struct lintstruct { … } lintstruct;
#[cfg(feature = "color")]
#[derive(Debug)]
pub struct LintStruct {
    /// Line number of the diagnostic.
    pub lineno: isize,
    /// Column number of the diagnostic.
    pub colno: isize,
    /// Human-readable error/warning message.
    pub msg: String,
    /// The file to which this diagnostic belongs.
    pub filename: String,
    /// Next diagnostic.
    pub next: Option<Box<LintStruct>>,
    /// Previous diagnostic (back-link; raw pointer to avoid Rc cycle in a
    /// simple doubly-linked list; callers must uphold validity).
    pub prev: *mut LintStruct,
}

#[cfg(feature = "color")]
impl Default for LintStruct {
    fn default() -> Self {
        LintStruct {
            lineno: 0,
            colno: 0,
            msg: String::new(),
            filename: String::new(),
            next: None,
            prev: std::ptr::null_mut(),
        }
    }
}

// --- core buffer line ---

/// One line in the text buffer (doubly-linked list with Rc/Weak).
/// C: typedef struct linestruct { … } linestruct;
#[derive(Debug)]
pub struct LineNode {
    /// The text content of this line (without the newline terminator).
    pub data: LineData,
    /// 1-based line number within the file.
    pub lineno: isize,
    /// Owned forward link to the next line.
    pub next: Option<LinePtr>,
    /// Weak back-link to the previous line (avoids reference cycles).
    pub prev: Option<LineWeak>,
    /// Per-line coverage flags for each multiline color regex.
    #[cfg(feature = "color")]
    pub multidata: Vec<i16>,
    /// Whether the user has placed an anchor on this line.
    pub has_anchor: bool,
}

/// Free the lines after this one in a loop.  The compiler would do it by
/// recursion, which overflows the stack for a chain of very many lines.
impl Drop for LineNode {
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(line) = next {
            // Stop at a line that something else still refers to.
            let Some(node) = std::rc::Rc::into_inner(line.0) else {
                break;
            };
            next = node.into_inner().next.take();
        }
    }
}

impl Default for LineNode {
    fn default() -> Self {
        LineNode {
            data: LineData::empty(),
            lineno: 0,
            next: None,
            prev: None,
            #[cfg(feature = "color")]
            multidata: Vec::new(),
            has_anchor: false,
        }
    }
}

// --- undo structures (not NANO_TINY) ---

/// A group of lines that were indented/unindented together.
/// C: typedef struct groupstruct { … } groupstruct;
#[derive(Debug)]
pub struct GroupStruct {
    /// The 1-based line number of the first line in the group.
    pub top_line: isize,
    /// The 1-based line number of the last line in the group.
    pub bottom_line: isize,
    /// The saved indentation strings, one per affected line.
    pub indentations: Vec<LineData>,
    /// The next group record, if any.
    pub next: Option<Box<GroupStruct>>,
}

impl Default for GroupStruct {
    fn default() -> Self {
        GroupStruct {
            top_line: 0,
            bottom_line: 0,
            indentations: Vec::new(),
            next: None,
        }
    }
}

/// One item in the undo/redo history stack.
/// C: typedef struct undostruct { … } undostruct;
#[derive(Debug)]
pub struct UndoStruct {
    /// The type of operation this record covers.
    pub r#type: UndoType,
    /// Extra flags for corner-case handling (WAS_BACKSPACE_AT_EOF, etc.).
    pub xflags: i32,
    /// Line number where the operation began or ended.
    pub head_lineno: isize,
    /// X position where the operation began or ended.
    pub head_x: usize,
    /// Raw document bytes needed to restore the affected line.
    pub payload: Option<LineData>,
    /// Human-readable action description used by undo status messages.
    pub description: Option<String>,
    /// File size before the action.
    pub wassize: usize,
    /// File size after the action.
    pub newsize: usize,
    /// Undo info for groups of lines (indent/unindent).
    pub grouping: Option<Box<GroupStruct>>,
    /// A copy of the cut buffer at the time of the action.
    pub cutbuffer: Option<LinePtr>,
    /// Line number of the current line (or context-dependent value).
    pub tail_lineno: isize,
    /// X position corresponding to `tail_lineno`.
    pub tail_x: usize,
    /// Link to the undo item for the preceding action.
    pub next: Option<Box<UndoStruct>>,
}

/// Free the older undo items in a loop, for the same reason as for LineNode.
impl Drop for UndoStruct {
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(mut item) = next {
            next = item.next.take();
        }
    }
}

impl Default for UndoStruct {
    fn default() -> Self {
        UndoStruct {
            r#type: UndoType::Other,
            xflags: 0,
            head_lineno: 0,
            head_x: 0,
            payload: None,
            description: None,
            wassize: 0,
            newsize: 0,
            grouping: None,
            cutbuffer: None,
            tail_lineno: 0,
            tail_x: 0,
            next: None,
        }
    }
}

// --- position history (ENABLE_HISTORIES) ---

/// Saved cursor position for a previously visited file.
/// C: typedef struct positionstruct { … } positionstruct;
#[cfg(feature = "histories")]
#[derive(Debug)]
pub struct PositionStruct {
    /// The full path of the file.
    pub filename: String,
    /// The line number where the cursor was when the file was closed.
    pub linenumber: isize,
    /// The column number where the cursor was.
    pub columnnumber: isize,
    /// Anchor line numbers serialised to a string (e.g. `"3,17,42"`).
    pub anchors: Option<String>,
    /// Next entry in the positions register.
    pub next: Option<Box<PositionStruct>>,
}

#[cfg(feature = "histories")]
impl Default for PositionStruct {
    fn default() -> Self {
        PositionStruct {
            filename: String::new(),
            linenumber: 0,
            columnnumber: 0,
            anchors: None,
            next: None,
        }
    }
}

// --- file metadata ---

/// Cross-platform file stat information (replacing libc::stat).
#[derive(Debug, Clone)]
pub struct FileStat {
    /// Time of last modification (seconds since epoch).
    pub st_mtime: i64,
    /// Device ID.
    pub st_dev: u64,
    /// Inode number.
    pub st_ino: u64,
    /// User ID (Unix only).
    #[cfg(unix)]
    pub st_uid: u32,
    /// Group ID (Unix only).
    #[cfg(unix)]
    pub st_gid: u32,
    /// File mode (permissions + type) (Unix only).
    #[cfg(unix)]
    pub st_mode: u32,
    /// Time of last access (Unix only).
    #[cfg(unix)]
    pub st_atime: i64,
    /// Nanoseconds of last access (Unix only).
    #[cfg(unix)]
    pub st_atime_nsec: i64,
    /// Nanoseconds of last modification (Unix only).
    #[cfg(unix)]
    pub st_mtime_nsec: i64,
}

// --- open file (buffer) ---

/// All the state associated with one open file / buffer.
/// C: typedef struct openfilestruct { … } openfilestruct;
#[derive(Debug)]
pub struct OpenFileStruct {
    /// Lossy, printable form of the file's name (empty for an unsaved buffer).
    pub filename: String,
    /// Authoritative operating-system path.  Filesystem operations must use
    /// this value; `filename` is only for prompts and diagnostics.
    pub filename_path: std::path::PathBuf,
    /// The canonical, absolute path of the file, if there is one.
    pub fullname: Option<std::path::PathBuf>,
    /// The first line of the buffer.
    pub filetop: Option<LinePtr>,
    /// The last line of the buffer.
    pub filebot: Option<LinePtr>,
    /// The line currently at the top of the edit window.
    pub edittop: Option<LinePtr>,
    /// The currently active line (where the cursor is).
    pub current: Option<LinePtr>,
    /// Total number of characters in the buffer.
    pub totsize: usize,
    /// Starting display column of the top line (non-zero only in softwrap mode).
    pub firstcolumn: usize,
    /// The cursor's byte offset within `current`.
    pub current_x: usize,
    /// The preferred display column for the cursor (used by vertical movement).
    pub placewewant: usize,
    /// The column from which the edit window is drawn when panning.
    pub brink: usize,
    /// The row within the edit window that the cursor occupies.
    pub cursor_row: isize,
    /// File metadata from the last open or save (used for change detection).
    pub statinfo: Option<FileStat>,
    /// The line used to prepend overflow text during hard-wrapping.
    #[cfg(feature = "wrapping")]
    pub spillage_line: Option<LinePtr>,
    /// The line where the mark anchor is set; `None` if no mark.
    pub mark: Option<LinePtr>,
    /// The byte offset of the mark within `mark`.
    pub mark_x: usize,
    /// Whether the marked region was created by holding Shift.
    pub softmark: bool,
    /// The line-ending format of this file.
    pub fmt: FormatType,
    /// Path of the lockfile we created for this buffer (if any).
    pub lock_filename: Option<String>,
    /// Authoritative lockfile path corresponding to `lock_filename`.
    pub lock_path: Option<std::path::PathBuf>,
    /// The exclusively acquired lock descriptor.  Keeping it open makes later
    /// modified-state updates target the same object instead of reopening a
    /// potentially replaced pathname.
    #[cfg(not(feature = "tiny"))]
    pub lock_file: Option<std::fs::File>,
    /// The top of the undo list for this buffer.
    pub undotop: Option<Box<UndoStruct>>,
    /// The current (next available) undo level.
    ///
    /// This is an identity cursor into `undotop`'s Box chain.  Any cursor that
    /// will be used for mutation must be obtained through `as_deref_mut()` (or
    /// through an existing cursor with mutable provenance), never by casting a
    /// shared `&UndoStruct`.  Removing records must re-resolve the retained
    /// cursor through the owned mutable chain before storing it here.
    pub current_undo: *mut UndoStruct,
    /// The undo item at which the buffer was last saved (identity comparison
    /// only; this pointer is never dereferenced).
    pub last_saved: *mut UndoStruct,
    /// The type of the last action performed by the user.
    pub last_action: UndoType,
    /// Whether this buffer has unsaved changes.
    pub modified: bool,
    /// The syntax definition that applies to this file (if any).
    #[cfg(feature = "color")]
    pub syntax: Option<*mut SyntaxType>,
    /// An ALERT-level message that occurred when the file was opened.
    #[cfg(feature = "multibuffer")]
    pub errormessage: Option<String>,
    /// Creation order; the oldest surviving buffer plays the role of C's
    /// `startfile` for [n/total] buffer numbering.  (The circular list
    /// itself is AppState.openfile + AppState.buffer_ring.)
    #[cfg(feature = "multibuffer")]
    pub seq: usize,
}

impl Default for OpenFileStruct {
    fn default() -> Self {
        OpenFileStruct {
            filename: String::new(),
            filename_path: std::path::PathBuf::new(),
            fullname: None,
            filetop: None,
            filebot: None,
            edittop: None,
            current: None,
            totsize: 0,
            firstcolumn: 0,
            current_x: 0,
            placewewant: 0,
            brink: 0,
            cursor_row: 0,
            statinfo: None,
            #[cfg(feature = "wrapping")]
            spillage_line: None,
            mark: None,
            mark_x: 0,
            softmark: false,
            fmt: FormatType::Unspecified,
            lock_filename: None,
            lock_path: None,
            #[cfg(not(feature = "tiny"))]
            lock_file: None,
            undotop: None,
            current_undo: std::ptr::null_mut(),
            last_saved: std::ptr::null_mut(),
            last_action: UndoType::Other,
            modified: false,
            #[cfg(feature = "color")]
            syntax: None,
            #[cfg(feature = "multibuffer")]
            errormessage: None,
            #[cfg(feature = "multibuffer")]
            seq: 0,
        }
    }
}

// --- nanorc option descriptor ---

/// One option entry from the nanorc parser.
/// C: typedef struct rcoption { … } rcoption;
#[cfg(feature = "nanorc")]
#[derive(Debug, Clone)]
pub struct RcOption {
    /// The name of the rcfile option (e.g. `"autoindent"`).
    pub name: &'static str,
    /// The flag constant associated with this option (0 if it has none).
    pub flag: i64,
}

#[cfg(feature = "nanorc")]
impl Default for RcOption {
    fn default() -> Self {
        RcOption { name: "", flag: 0 }
    }
}

// --- key binding ---

/// Function pointer type for editor commands.
pub type FuncPtr = fn();

/// One keystroke binding in nano's shortcut system.
/// C: typedef struct keystruct { … } keystruct;
#[derive(Debug, Clone)]
pub struct KeyStruct {
    /// Human-readable description of the keystroke, e.g. `"^C"` or `"M-R"`.
    pub keystr: &'static str,
    /// The integer keycode (together with the meta flag) identifying this stroke.
    pub keycode: i32,
    /// Bitmask of the menus in which this binding is active.
    pub menus: i32,
    /// The function to invoke when this key is pressed.
    pub func: Option<FuncPtr>,
    /// If this is a toggle, which flag it toggles.
    #[cfg(not(feature = "tiny"))]
    pub toggle: i32,
    /// The string of keycodes to which this shortcut expands (string binds).
    #[cfg(feature = "nanorc")]
    pub expansion: Option<String>,
    /// Next keystruct in the binding list.
    pub next: Option<Box<KeyStruct>>,
}

impl Default for KeyStruct {
    fn default() -> Self {
        KeyStruct {
            keystr: "",
            keycode: 0,
            menus: 0,
            func: None,
            #[cfg(not(feature = "tiny"))]
            toggle: 0,
            #[cfg(feature = "nanorc")]
            expansion: None,
            next: None,
        }
    }
}

/// One entry in the list of all bindable editor functions.
/// C: typedef struct funcstruct { … } funcstruct;
#[derive(Debug, Clone)]
pub struct FuncStruct {
    /// The function itself.
    pub func: Option<FuncPtr>,
    /// The short label shown in the help bar, e.g. `"Where Is"`.
    pub tag: &'static str,
    /// The longer description shown in the help viewer.
    #[cfg(feature = "help")]
    pub phrase: &'static str,
    /// Whether to add a blank line after this entry in the help viewer.
    #[cfg(feature = "help")]
    pub blank_after: bool,
    /// Bitmask of the menus where this function is applicable.
    pub menus: i32,
    /// Next funcstruct in the global list.
    pub next: Option<Box<FuncStruct>>,
}

impl Default for FuncStruct {
    fn default() -> Self {
        FuncStruct {
            func: None,
            tag: "",
            #[cfg(feature = "help")]
            phrase: "",
            #[cfg(feature = "help")]
            blank_after: false,
            menus: 0,
            next: None,
        }
    }
}

// --- word-completion ---

/// One candidate word in the completion list.
/// C: typedef struct completionstruct { … } completionstruct;
#[cfg(feature = "wordcomp")]
#[derive(Debug)]
pub struct CompletionStruct {
    /// The candidate completion string.
    pub word: String,
    /// Next candidate.
    pub next: Option<Box<CompletionStruct>>,
}

#[cfg(feature = "wordcomp")]
impl Default for CompletionStruct {
    fn default() -> Self {
        CompletionStruct {
            word: String::new(),
            next: None,
        }
    }
}
