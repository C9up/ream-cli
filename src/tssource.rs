//! Just enough of a TypeScript scanner to edit `start/env.ts`: find a call in
//! CODE (never inside a string, a template or a comment), split a literal into
//! its top-level entries, and append to one.
//!
//! A port of `@c9up/ream`'s `src/codemods/source.ts`, which the configure
//! codemods use on the same file; both must read a schema the same way.
//! Upstream does this with a full AST (ts-morph); this binary ships no
//! compiler, and `start/env.ts` is one object literal.
//!
//! Indexes are byte offsets. Every character the scanner looks for is ASCII,
//! and no byte of a multi-byte UTF-8 character is ASCII, so an index it
//! returns always falls on a character boundary.
//!
//! Not handled: regular-expression literals (a quote inside one reads as the
//! start of a string). The file has no reason to contain one.

fn closer(byte: u8) -> Option<u8> {
    match byte {
        b'{' => Some(b'}'),
        b'[' => Some(b']'),
        b'(' => Some(b')'),
        _ => None,
    }
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// JavaScript's `\s` over ASCII (vertical tab included).
fn is_space(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == 0x0b
}

fn find_from(src: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    src.get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// The index just past the string, template or comment starting at `i`, or
/// `i` itself when none starts there. An unterminated one runs to the end.
fn skip_non_code(src: &[u8], i: usize) -> usize {
    let len = src.len();
    let at = |j: usize| src.get(j).copied();
    match (at(i), at(i + 1)) {
        (Some(b'/'), Some(b'/')) => find_from(src, i, b"\n").unwrap_or(len),
        (Some(b'/'), Some(b'*')) => find_from(src, i + 2, b"*/").map_or(len, |end| end + 2),
        (Some(quote @ (b'\'' | b'"')), _) => {
            let mut j = i + 1;
            while j < len && src[j] != quote && src[j] != b'\n' {
                j += if src[j] == b'\\' { 2 } else { 1 };
            }
            (j + 1).min(len)
        }
        (Some(b'`'), _) => {
            let mut j = i + 1;
            while j < len && src[j] != b'`' {
                if src[j] == b'\\' {
                    j += 2;
                } else if src[j] == b'$' && at(j + 1) == Some(b'{') {
                    j = match_close(src, j + 1).map_or(len, |close| close + 1);
                } else {
                    j += 1;
                }
            }
            (j + 1).min(len)
        }
        _ => i,
    }
}

/// Index of the bracket closing the one at `open`.
pub(crate) fn match_close(src: &[u8], open: usize) -> Option<usize> {
    let mut stack = vec![closer(*src.get(open)?)?];
    let mut i = open + 1;
    while i < src.len() {
        let skipped = skip_non_code(src, i);
        if skipped != i {
            i = skipped;
            continue;
        }
        let byte = src[i];
        if let Some(close) = closer(byte) {
            stack.push(close);
        } else if stack.last() == Some(&byte) {
            stack.pop();
            if stack.is_empty() {
                return Some(i);
            }
        } else if matches!(byte, b'}' | b']' | b')') {
            return None;
        }
        i += 1;
    }
    None
}

/// First code character at or after `i` (before `end`), skipping whitespace
/// and comments.
fn first_code(src: &[u8], i: usize, end: usize) -> usize {
    let mut j = i;
    while j < end {
        if is_space(src[j]) {
            j += 1;
        } else if src[j] == b'/' && matches!(src.get(j + 1), Some(b'/' | b'*')) {
            j = skip_non_code(src, j);
        } else {
            return j;
        }
    }
    end
}

/// One top-level entry of a literal: the text between two commas.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Segment {
    end: usize,
    /// First code character, or `end` when the entry is only trivia.
    code_start: usize,
    /// Just past the last code character (comments and whitespace excluded).
    code_end: usize,
}

/// Split `src[start..end]` on its top-level commas.
fn segments(src: &[u8], start: usize, end: usize) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut segment_start = start;
    let mut code_end = start;
    let mut depth: i64 = 0;
    let mut i = start;
    let close = |out: &mut Vec<Segment>, segment_start: usize, at: usize, code_end: usize| {
        let code_start = first_code(src, segment_start, at);
        out.push(Segment {
            end: at,
            code_start,
            code_end: code_end.max(code_start),
        });
    };
    while i < end {
        let byte = src[i];
        if byte == b'/' && matches!(src.get(i + 1), Some(b'/' | b'*')) {
            i = skip_non_code(src, i);
            continue;
        }
        let skipped = skip_non_code(src, i);
        if skipped != i {
            i = skipped;
            code_end = i;
            continue;
        }
        if byte == b',' && depth == 0 {
            close(&mut out, segment_start, i, code_end);
            segment_start = i + 1;
            code_end = i + 1;
            i += 1;
            continue;
        }
        if closer(byte).is_some() {
            depth += 1;
        } else if matches!(byte, b'}' | b']' | b')') {
            depth -= 1;
        }
        if !is_space(byte) {
            code_end = i + 1;
        }
        i += 1;
    }
    close(&mut out, segment_start, end, code_end);
    out
}

/// Index of the `(` of the first call to `callee` in code. A mention inside a
/// string or a comment, or as the tail of a longer name (`MyEnv.create`),
/// does not count.
fn find_call(src: &[u8], callee: &str) -> Option<usize> {
    let callee = callee.as_bytes();
    let mut i = 0;
    while i < src.len() {
        let skipped = skip_non_code(src, i);
        if skipped != i {
            i = skipped;
            continue;
        }
        let before = i.checked_sub(1).map(|b| src[b]);
        if src[i..].starts_with(callee)
            && !before.is_some_and(|b| is_identifier_byte(b) || b == b'.')
        {
            let paren = first_code(src, i + callee.len(), src.len());
            if src.get(paren) == Some(&b'(') {
                return Some(paren);
            }
        }
        i += 1;
    }
    None
}

/// A `key: value` entry of an object literal.
#[derive(Debug, PartialEq)]
pub(crate) struct Property {
    pub(crate) key: String,
    pub(crate) value_start: usize,
    pub(crate) value_end: usize,
}

/// The length of the `key` (identifier or quoted) and the `:` after it at the
/// start of `text`, with the key itself.
fn property_key(text: &[u8]) -> Option<(String, usize)> {
    let (key, mut i) = match text.first()? {
        quote @ (b'\'' | b'"') => {
            let close = text[1..]
                .iter()
                .position(|b| b == quote || *b == b'\\' || *b == b'\n')?
                + 1;
            if text[close] != *quote {
                return None;
            }
            (&text[1..close], close + 1)
        }
        first if first.is_ascii_alphabetic() || *first == b'_' || *first == b'$' => {
            let len = text.iter().take_while(|b| is_identifier_byte(**b)).count();
            (&text[..len], len)
        }
        _ => return None,
    };
    while text.get(i).is_some_and(|b| is_space(*b)) {
        i += 1;
    }
    if text.get(i) != Some(&b':') {
        return None;
    }
    Some((String::from_utf8_lossy(key).into_owned(), i + 1))
}

/// The `key: value` entries of the object literal `src[open..=close]`.
pub(crate) fn properties(src: &[u8], open: usize, close: usize) -> Vec<Property> {
    segments(src, open + 1, close)
        .into_iter()
        .filter(|segment| segment.code_start < segment.end)
        .filter_map(|segment| {
            let (key, length) = property_key(&src[segment.code_start..segment.end])?;
            Some(Property {
                key,
                value_start: first_code(src, segment.code_start + length, segment.end),
                value_end: segment.code_end,
            })
        })
        .collect()
}

/// Where the line holding `index` starts.
fn line_start(src: &[u8], index: usize) -> usize {
    src[..index]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1)
}

/// Leading whitespace of the line holding `index`.
fn line_indent(src: &str, index: usize) -> &str {
    let start = line_start(src.as_bytes(), index);
    let rest = &src[start..];
    let width = rest
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &rest[..width]
}

fn only_indent(text: &[u8]) -> bool {
    text.iter().all(|b| *b == b' ' || *b == b'\t')
}

/// Append entries to the literal `src[open..=close]` and return the new text.
///
/// `build` receives the indentation of the existing entries (or one level
/// deeper than the closing bracket when there are none) and returns the lines
/// to add, each already ending with its comma. `blank_line` separates the new
/// entries from existing ones. A missing comma after the last existing entry
/// is added.
pub(crate) fn append_to_literal(
    src: &str,
    open: usize,
    close: usize,
    eol: &str,
    build: impl Fn(&str) -> Vec<String>,
    blank_line: bool,
) -> String {
    let bytes = src.as_bytes();
    let all = segments(bytes, open + 1, close);
    let entries: Vec<Segment> = all
        .iter()
        .copied()
        .filter(|s| s.code_start < s.end)
        .collect();
    let close_indent = line_indent(src, close);
    let indent = match entries.first() {
        Some(first)
            if only_indent(&bytes[line_start(bytes, first.code_start)..first.code_start]) =>
        {
            line_indent(src, first.code_start).to_string()
        }
        _ => format!("{close_indent}  "),
    };
    let lines = build(&indent).join(eol);
    let separator = if blank_line && !entries.is_empty() {
        eol
    } else {
        ""
    };

    let close_line_start = line_start(bytes, close);
    let mut out = if only_indent(&bytes[close_line_start..close]) {
        format!(
            "{}{separator}{lines}{eol}{}",
            &src[..close_line_start],
            &src[close_line_start..]
        )
    } else {
        // `{ A: a }`: the space before `}` would end up trailing a line.
        format!(
            "{}{eol}{separator}{lines}{eol}{close_indent}{}",
            src[..close].trim_end_matches([' ', '\t']),
            &src[close..]
        )
    };

    // The comma goes in last, as it sits before every insertion point above.
    // No comma after the last entry when it is also the last segment.
    if let Some(last) = entries.last() {
        if all.last() == Some(last) {
            out.insert(last.code_end, ',');
        }
    }
    out
}

/// The `{` and `}` of the schema object passed to `Env.create`; the errors
/// are upstream's `CodemodException` messages.
pub(crate) fn locate_env_schema(src: &str) -> Result<(usize, usize), String> {
    let bytes = src.as_bytes();
    let call =
        find_call(bytes, "Env.create").and_then(|paren| Some((paren, match_close(bytes, paren)?)));
    let Some((paren, paren_close)) = call else {
        return Err("Cannot find Env.create statement in the file.".to_string());
    };
    segments(bytes, paren + 1, paren_close)
        .get(1)
        .map(|second| second.code_start)
        .filter(|open| bytes.get(*open) == Some(&b'{'))
        .and_then(|open| Some((open, match_close(bytes, open)?)))
        .ok_or_else(|| "The second argument of Env.create is not an object literal.".to_string())
}

/// The line ending most of `src` uses: a stray CRLF in an LF file does not
/// flip the insertion to CRLF.
pub(crate) fn line_ending(src: &str) -> &'static str {
    let crlf = src.matches("\r\n").count();
    let lf = src.matches('\n').count() - crlf;
    if crlf > lf {
        "\r\n"
    } else {
        "\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_keys(src: &str) -> Vec<String> {
        let (open, close) = locate_env_schema(src).expect("a schema");
        properties(src.as_bytes(), open, close)
            .into_iter()
            .map(|p| p.key)
            .collect()
    }

    #[test]
    fn the_schema_is_found_past_strings_and_comments_that_mention_it() {
        let src = "// Env.create('x', { NOPE: 1 })\n\
                   const s = 'Env.create(1, { NOPE: 2 })'\n\
                   const t = `${MyEnv.create(1, { NOPE: 3 })}`\n\
                   export default await Env.create(new URL('../', import.meta.url), {\n  \
                   A: Env.schema.string({ message: 'a, b } c' }),\n  \
                   'B': Env.schema.number(), // trailing, comment }\n  \
                   /* C: nope, */ D: Env.schema.enum(['x', \"y\"] as const),\n})\n";
        assert_eq!(schema_keys(src), ["A", "B", "D"]);
    }

    #[test]
    fn a_property_value_spans_to_its_last_code_character() {
        let src = "Env.create(u, {\n  A: Env.schema.string( { x: 1 } ) /* c */,\n})";
        let (open, close) = locate_env_schema(src).unwrap();
        let props = properties(src.as_bytes(), open, close);
        assert_eq!(
            &src[props[0].value_start..props[0].value_end],
            "Env.schema.string( { x: 1 } )"
        );
    }

    #[test]
    fn a_missing_call_or_a_non_literal_schema_is_refused() {
        assert!(locate_env_schema("export default {}").is_err());
        assert!(locate_env_schema("Env.create(u, schema)").is_err());
        assert!(locate_env_schema("Env.create(u)").is_err());
        assert!(locate_env_schema("Env.create(u, {").is_err());
    }

    #[test]
    fn appending_keeps_the_indent_and_adds_the_missing_comma() {
        let src = "Env.create(u, {\n    A: Env.schema.string()\n})\n";
        let (open, close) = locate_env_schema(src).unwrap();
        let out = append_to_literal(src, open, close, "\n", |i| vec![format!("{i}B: x,")], true);
        assert_eq!(
            out,
            "Env.create(u, {\n    A: Env.schema.string(),\n\n    B: x,\n})\n"
        );
    }

    #[test]
    fn appending_after_a_trailing_comment_puts_the_comma_before_it() {
        let src = "Env.create(u, {\n  A: a, // one\n  B: b // two\n})";
        let (open, close) = locate_env_schema(src).unwrap();
        let out = append_to_literal(src, open, close, "\n", |i| vec![format!("{i}C: c,")], false);
        assert_eq!(
            out,
            "Env.create(u, {\n  A: a, // one\n  B: b, // two\n  C: c,\n})"
        );
    }

    #[test]
    fn appending_to_an_inline_or_empty_literal() {
        let src = "Env.create(u, { A: a })";
        let (open, close) = locate_env_schema(src).unwrap();
        let out = append_to_literal(src, open, close, "\n", |i| vec![format!("{i}B: b,")], false);
        assert_eq!(out, "Env.create(u, { A: a,\n  B: b,\n})");

        let src = "  Env.create(u, {})";
        let (open, close) = locate_env_schema(src).unwrap();
        let out = append_to_literal(src, open, close, "\n", |i| vec![format!("{i}B: b,")], true);
        assert_eq!(out, "  Env.create(u, {\n    B: b,\n  })");
    }

    #[test]
    fn the_majority_line_ending_wins() {
        assert_eq!(line_ending("a\r\nb\r\nc\n"), "\r\n");
        assert_eq!(line_ending("a\nb\nc\r\n"), "\n");
        assert_eq!(line_ending(""), "\n");
    }
}
