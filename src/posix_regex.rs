//! Compile POSIX extended regular expressions, as the C version of nano hands
//! them to regcomp(), with the `regex` crate.
//!
//! Known differences that remain: of several matches at the same position the
//! `regex` crate takes the first alternative instead of the longest, it has no
//! back-references inside a pattern, and it knows more escapes (such as `\d`).

use regex::bytes::{Regex, RegexBuilder};

/// Compile the given expression.  The error is a short description, fit for
/// the status bar.
pub fn compile(expression: &str, ignore_case: bool) -> Result<Regex, String> {
    let unicode = crate::chars::using_utf8();

    RegexBuilder::new(&translate(expression, ignore_case, unicode))
        .case_insensitive(ignore_case)
        .unicode(unicode)
        // An LF in the data of a line represents an embedded NUL, which is not
        // a line boundary, so a dot must be able to match it.
        .dot_matches_new_line(true)
        .build()
        .map_err(|error| describe(&error))
}

/// Put an error in the words that regerror() uses, when it has them.
fn describe(error: &regex::Error) -> String {
    if matches!(error, regex::Error::CompiledTooBig(_)) {
        return "Regular expression too big".into();
    }
    // Syntax errors span several lines, with the problem on the last.
    let text = error.to_string();
    let last = text.lines().last().unwrap_or_default();
    let problem = last.strip_prefix("error: ").unwrap_or(last);
    const WORDINGS: [(&str, &str); 11] = [
        ("unclosed character class", "Unmatched [, [^, [:, [., or [="),
        ("unclosed group", r"Unmatched ( or \("),
        ("unclosed counted", r"Unmatched \{"),
        ("repetition count", r"Invalid content of \{\}"),
        ("invalid repetition count", r"Invalid content of \{\}"),
        ("repetition quantifier", r"Invalid content of \{\}"),
        (
            "repetition operator",
            "Invalid preceding regular expression",
        ),
        ("invalid character class range", "Invalid range end"),
        ("incomplete escape", "Trailing backslash"),
        ("backreferences", "Back references are not supported"),
        ("Unicode", "Invalid character class name"),
    ];
    WORDINGS
        .iter()
        .find(|(start, _)| problem.starts_with(start))
        .map_or(problem, |(_, wording)| wording)
        .to_string()
}

/// Blank characters in glibc's UTF-8 locales; no-break spaces are not among them.
const BLANKS: &str = r"\t \x{1680}\x{2000}-\x{2006}\x{2008}-\x{200A}\x{205F}\x{3000}";
const SPACES: &str =
    r"\t-\r \x{1680}\x{2000}-\x{2006}\x{2008}-\x{200A}\x{2028}\x{2029}\x{205F}\x{3000}";

/// Rewrite a POSIX extended regular expression, with the GNU extensions, in the
/// syntax of the `regex` crate.
fn translate(expression: &str, ignore_case: bool, unicode: bool) -> String {
    let chars: Vec<char> = expression.chars().collect();
    let mut out = String::with_capacity(expression.len() + 8);
    // Where the still open groups start, and where the last atom does.
    let mut groups: Vec<usize> = Vec::new();
    let mut atom = 0;
    let mut quantified = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        i += 1;

        if matches!(c, '*' | '+' | '?' | '{') {
            // A second quantifier applies to the whole of what precedes it; it
            // does not make the first one lazy.
            if quantified {
                out.insert_str(atom, "(?:");
                out.push(')');
            }
            out.push(c);
            if c == '{' {
                if chars.get(i) == Some(&',') {
                    out.push('0');
                }
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == ',') {
                    out.push(chars[i]);
                    i += 1;
                }
                if chars.get(i) == Some(&'}') {
                    out.push('}');
                    i += 1;
                }
            }
            quantified = true;
            continue;
        }

        quantified = false;
        if c != ')' || groups.is_empty() {
            atom = out.len();
        }

        match c {
            '\\' => {
                let Some(&escaped) = chars.get(i) else {
                    out.push('\\');
                    break;
                };
                i += 1;
                match escaped {
                    '`' => out.push_str(r"\A"),
                    '\'' => out.push_str(r"\z"),
                    's' if unicode => out.push_str(&format!("[{SPACES}]")),
                    'S' if unicode => out.push_str(&format!("[^{SPACES}]")),
                    // An escape that has no meaning stands for the character itself.
                    _ if !escaped.is_ascii()
                        || escaped.is_ascii_alphabetic()
                            && !"aftnrvdDsSwWbBAzxuUpP".contains(escaped) =>
                    {
                        out.push(escaped)
                    }
                    _ => out.extend(['\\', escaped]),
                }
            }
            '[' => match translate_bracket(&chars[i..], ignore_case, unicode) {
                Some((class, length)) => {
                    out.push_str(&class);
                    i += length;
                }
                // Let the compilation fail.
                None => {
                    out.push('[');
                    break;
                }
            },
            '(' => {
                groups.push(out.len());
                out.push('(');
            }
            ')' => match groups.pop() {
                Some(start) => {
                    atom = start;
                    out.push(')');
                }
                // Without a matching parenthesis, it is an ordinary character.
                None => out.push_str(r"\)"),
            },
            _ => out.push(c),
        }
    }

    out
}

/// Rewrite the bracket expression that follows an opening bracket.  Return the
/// result and how many characters were used, or None when it is not terminated.
///
/// In a POSIX bracket expression, a backslash is an ordinary character, and so
/// are a closing bracket in first position, an opening one, and the `&&`, `--`
/// and `~~` that are operators for the `regex` crate.
fn translate_bracket(chars: &[char], ignore_case: bool, unicode: bool) -> Option<(String, usize)> {
    let mut class = String::from("[");
    let mut i = 0;

    if chars.first() == Some(&'^') {
        class.push('^');
        i += 1;
    }

    let first = i;
    loop {
        let c = *chars.get(i)?;
        if c == ']' && i > first {
            class.push(']');
            return Some((class, i + 1));
        }

        if c == '[' && chars.get(i + 1) == Some(&':') {
            if let Some((name, length)) = delimited(&chars[i..], ':') {
                class.push_str(&named_class(&name, ignore_case, unicode));
                i += length;
                continue;
            }
        }

        let (start, length) = member(&chars[i..]);
        i += length;
        push_literal(&mut class, start, unicode);
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|&next| next != ']') {
            let (end, length) = member(&chars[i + 1..]);
            i += 1 + length;
            class.push('-');
            push_literal(&mut class, end, unicode);
        }
    }
}

/// Return the text between `[:` and `:]`, or likewise for another delimiter,
/// and the length of the whole.
fn delimited(chars: &[char], delimiter: char) -> Option<(String, usize)> {
    let end = (2..chars.len().saturating_sub(1))
        .find(|&i| chars[i] == delimiter && chars[i + 1] == ']')?;
    Some((chars[2..end].iter().collect(), end + 2))
}

/// Return the next single character of a bracket expression, which may be
/// written as `[.x.]` or `[=x=]`, and the length of its notation.
fn member(chars: &[char]) -> (char, usize) {
    if let ['[', delimiter @ ('.' | '='), only, second, ']', ..] = *chars {
        if second == delimiter {
            return (only, 5);
        }
    }
    (chars[0], 1)
}

fn push_literal(class: &mut String, c: char, unicode: bool) {
    if !unicode && !c.is_ascii() {
        // Outside of a UTF-8 locale, each byte is a character.
        for byte in c.encode_utf8(&mut [0; 4]).bytes() {
            class.push_str(&format!(r"\x{byte:02X}"));
        }
        return;
    }
    if matches!(c, '\\' | '[' | ']' | '^' | '-' | '&' | '~') {
        class.push('\\');
    }
    class.push(c);
}

fn named_class(name: &str, ignore_case: bool, unicode: bool) -> String {
    let name = match name {
        "upper" | "lower" if ignore_case => "alpha",
        _ => name,
    };
    match name {
        "alpha" if unicode => r"\p{Alphabetic}".into(),
        "alnum" if unicode => r"\p{Alphabetic}\p{Nd}".into(),
        "upper" if unicode => r"\p{Uppercase}".into(),
        "lower" if unicode => r"\p{Lowercase}".into(),
        "punct" if unicode => r"\p{P}\p{S}\p{M}\x{A0}\x{2007}\x{202F}".into(),
        "graph" if unicode => format!(r"[^{SPACES}\p{{Cc}}\p{{Cn}}]"),
        "print" if unicode => r"[^\p{Zl}\p{Zp}\p{Cc}\p{Cn}]".into(),
        "blank" if unicode => BLANKS.into(),
        "space" if unicode => SPACES.into(),
        "alpha" | "alnum" | "upper" | "lower" | "punct" | "graph" | "print" | "blank" | "space"
        | "digit" | "cntrl" | "xdigit" => format!("[:{name}:]"),
        // Let the compilation fail, as it does in regcomp().
        _ => r"\p{unknown class}".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(expression: &str, text: &str) -> Option<(usize, usize)> {
        compile(expression, false)
            .unwrap_or_else(|problem| panic!("{expression:?}: {problem}"))
            .find(text.as_bytes())
            .map(|found| (found.start(), found.end()))
    }

    #[test]
    fn bracket_expressions_follow_posix() {
        assert_eq!(found("[]a]+", "x]a"), Some((1, 3)));
        assert_eq!(found("[^][]", "[]x"), Some((2, 3)));
        assert_eq!(found(r"[^\]", r"\x"), Some((1, 2)));
        assert_eq!(found(r"[\d]+", r"5d\"), Some((1, 3)));
        assert_eq!(found("[a&&b]+", "c&ab"), Some((1, 4)));
        assert_eq!(found("[+--]+", "a+,-"), Some((1, 4)));
        assert_eq!(found("[a~~b-]+", "c~-b"), Some((1, 4)));
        assert_eq!(found("[[.-.]a]+", "b-a"), Some((1, 3)));
        assert_eq!(found("[[:digit:]x]+", "a1x"), Some((1, 3)));
    }

    #[test]
    fn errors_are_worded_as_by_regerror() {
        for (expression, problem) in [
            ("[a", "Unmatched [, [^, [:, [., or [="),
            ("(a", r"Unmatched ( or \("),
            ("*a", "Invalid preceding regular expression"),
            (r"a\", "Trailing backslash"),
            ("[b-a]", "Invalid range end"),
            ("a{2,1}", r"Invalid content of \{\}"),
            ("[[:foo:]]", "Invalid character class name"),
        ] {
            assert_eq!(compile(expression, false).unwrap_err(), problem);
        }
    }

    #[test]
    fn repeated_quantifiers_are_not_lazy() {
        assert_eq!(found("xa+?", "xaaa"), Some((0, 4)));
        assert_eq!(found("(ab)*?c", "ababc"), Some((0, 5)));
        assert_eq!(found("x[ab]{2}*", "xababa"), Some((0, 5)));
        assert_eq!(found("a{,2}b", "aaab"), Some((1, 4)));
    }

    #[test]
    fn gnu_escapes_and_stray_parentheses() {
        assert_eq!(found(r"\`b", "bb"), Some((0, 1)));
        assert_eq!(found(r"b\'", "bb"), Some((1, 2)));
        assert_eq!(found(r"\<b\>", "ab b"), Some((3, 4)));
        assert_eq!(found(r"a\e", "ae"), Some((0, 2)));
        assert_eq!(found("a)", "(a)"), Some((1, 3)));
        assert_eq!(found("(a))", "(a))"), Some((1, 3)));
    }
}
