//! Parsing of top-level CSS `@import` statements.

/// Splits a stylesheet into the raw URLs of its top-level `@import` statements
/// and the remaining rule text with those statements removed.
///
/// Only real top-level at-rules count: `@import` inside a rule block, comment
/// or string is left untouched. The import statement itself (up to and
/// including its terminating `;`) is stripped from the returned body so the
/// flattening never re-processes it.
pub(super) fn split_css_imports(css: &str) -> (Vec<String>, String) {
    let bytes = css.as_bytes();
    let mut imports = Vec::new();
    let mut removed: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    let mut quote: Option<u8> = None;
    let mut in_comment = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_comment {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                in_comment = true;
                i += 2;
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = (depth - 1).max(0);
                i += 1;
            }
            b'@' if depth == 0 => {
                let tail = &bytes[i..];
                if tail.starts_with(b"@import")
                    && (tail.len() == 7
                        || !tail[7].is_ascii_alphanumeric() && tail[7] != b'_' && tail[7] != b'-')
                {
                    let (start, end) = import_statement_bounds(bytes, i);
                    if let Some(raw) = css_import_url(&css[start..end]) {
                        imports.push(raw);
                        removed.push((start, end));
                    }
                    i = end;
                    continue;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut body = String::with_capacity(css.len());
    let mut prev = 0;
    for (start, end) in removed {
        body.push_str(&css[prev..start]);
        prev = end;
    }
    body.push_str(&css[prev..]);
    (imports, body)
}

/// Returns `(start, end)` byte bounds of the `@import` statement beginning at
/// `at`, including its terminating `;`.
pub(super) fn import_statement_bounds(bytes: &[u8], at: usize) -> (usize, usize) {
    let mut j = at;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut parens: i32 = 0;
    while j < bytes.len() {
        let c = bytes[j];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => {
                quote = Some(c);
                j += 1;
            }
            b'(' => {
                parens += 1;
                j += 1;
            }
            b')' => {
                parens = (parens - 1).max(0);
                j += 1;
            }
            b';' if parens <= 0 => return (at, j + 1),
            _ => j += 1,
        }
    }
    (at, bytes.len())
}

/// Extracts the URL from an `@import` statement: either a string literal or a
/// `url(...)` function, each optionally followed by a media query list.
pub(super) fn css_import_url(stmt: &str) -> Option<String> {
    let rest = stmt.trim_start();
    let rest = rest.strip_prefix("@import")?;
    let rest = rest.trim_start();
    let bytes = rest.as_bytes();
    match bytes.first()? {
        b'"' | b'\'' => {
            let quote = bytes[0];
            let mut out = String::new();
            let mut i = 1;
            let mut escaped = false;
            while i < bytes.len() {
                let c = bytes[i];
                if escaped {
                    out.push(c as char);
                    escaped = false;
                } else if c == b'\\' {
                    escaped = true;
                } else if c == quote {
                    return Some(out);
                } else {
                    out.push(c as char);
                }
                i += 1;
            }
            None
        }
        _ => {
            let paren = rest.find('(')?;
            let func = rest[..paren].trim_end();
            if !func.eq_ignore_ascii_case("url") {
                return None;
            }
            let inner_start = paren + 1;
            let mut i = inner_start;
            let mut quote: Option<u8> = None;
            let mut escaped = false;
            while i < bytes.len() {
                let c = bytes[i];
                if let Some(q) = quote {
                    if escaped {
                        escaped = false;
                    } else if c == b'\\' {
                        escaped = true;
                    } else if c == q {
                        quote = None;
                    }
                } else {
                    match c {
                        b'"' | b'\'' => quote = Some(c),
                        b')' => {
                            let inner = rest[inner_start..i]
                                .trim()
                                .trim_matches(['"', '\''])
                                .to_string();
                            return Some(inner);
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
    }
}
