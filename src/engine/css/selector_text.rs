//! Parse CSSOM selector lists without discarding invalid alternatives in
//! forgiving functional pseudo-classes. Matching is handled by the style parser.

pub(crate) struct SelectorText {
    pub text: String,
    /// False when parsing succeeded only because of a forgiving selector list.
    pub supported: bool,
}

#[derive(Clone, Copy, Default)]
struct Context {
    compound: bool,
    in_has: bool,
    after_part: bool,
    depth: usize,
}

/// Locate the end of a balanced block, respecting escapes and quoted strings.
fn block_end(source: &str) -> Option<usize> {
    let mut stack = Vec::new();
    let mut quote = None;
    let mut chars = source.char_indices();
    while let Some((index, c)) = chars.next() {
        if c == '\\' {
            chars.next()?;
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if matches!(c, '\r' | '\n') {
                return None;
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '(' => stack.push(')'),
                '[' => stack.push(']'),
                ')' | ']' => {
                    if stack.pop()? != c {
                        return None;
                    }
                    if stack.is_empty() {
                        return Some(index);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

pub(crate) fn parse_selector_text(source: &str) -> Option<SelectorText> {
    parse_list(source, Context::default(), false)
}

fn parse_list(source: &str, ctx: Context, forgiving: bool) -> Option<SelectorText> {
    if ctx.depth > 64 {
        return None;
    }
    let mut supported = true;
    let mut items = Vec::new();
    let mut rest = source;
    loop {
        let mut index = 0;
        while index < rest.len() {
            let ch = rest[index..].chars().next()?;
            match ch {
                ',' => break,
                '(' | '[' => index += block_end(&rest[index..])? + 1,
                ')' | ']' | '{' | '}' | ';' => return None,
                '\\' => index += 1 + rest[index + 1..].chars().next()?.len_utf8(),
                _ => index += ch.len_utf8(),
            }
        }
        let item = rest[..index].trim();
        match parse_item(item, ctx) {
            Some(parsed) if parsed.supported => items.push(parsed.text),
            Some(parsed) => {
                supported = false;
                items.push(parsed.text);
            }
            None if forgiving => {
                supported = false;
                items.push(item.to_owned());
            }
            None => return None,
        }
        if index == rest.len() {
            break;
        }
        rest = &rest[index + 1..];
    }
    Some(SelectorText {
        text: items.join(", "),
        supported,
    })
}

fn parse_item(item: &str, mut ctx: Context) -> Option<SelectorText> {
    if item.is_empty() || item.ends_with(['>', '+', '~']) {
        return None;
    }
    if ctx.after_part && !item.starts_with(':') {
        return None;
    }
    let mut supported = true;
    let mut text = String::new();
    let mut rest = item;
    while let Some(c) = rest.chars().next() {
        match c {
            '\\' => {
                let escaped = rest[1..].chars().next()?;
                text.push(c);
                text.push(escaped);
                rest = &rest[1 + escaped.len_utf8()..];
            }
            '[' | '(' => {
                let end = block_end(rest)?;
                let inner = &rest[1..end];
                let name = text
                    .rsplit_once(':')
                    .map(|(_, s)| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if c == '('
                    && matches!(
                        name.as_str(),
                        "is" | "where" | "not" | "host" | "host-context" | "has"
                    )
                {
                    if ctx.in_has && name == "has" {
                        return None;
                    }
                    let nested = Context {
                        depth: ctx.depth + 1,
                        compound: ctx.compound || matches!(name.as_str(), "host" | "host-context"),
                        in_has: ctx.in_has || name == "has",
                        ..ctx
                    };
                    let parsed =
                        parse_list(inner, nested, matches!(name.as_str(), "is" | "where"))?;
                    supported &= parsed.supported;
                    text.push('(');
                    text.push_str(&parsed.text);
                    text.push(')');
                } else {
                    if name == "part" && c == '(' {
                        ctx.after_part = true;
                    }
                    text.push_str(&rest[..=end]);
                }
                rest = &rest[end + 1..];
            }
            ':' if ctx.depth > 0 && rest.starts_with("::") => return None,
            '>' | '~' | '+' if ctx.compound => return None,
            ch if ctx.compound && ch.is_ascii_whitespace() => return None,
            _ => {
                text.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    Some(SelectorText { text, supported })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forgiving_lists_preserve_invalid_branches_but_do_not_claim_support() {
        let selector = parse_selector_text(":host(:where( .item , .foo+.bar, ))").unwrap();
        assert_eq!(selector.text, ":host(:where(.item, .foo+.bar, ))");
        assert!(!selector.supported);
        assert!(
            parse_selector_text(":is([data-label='a,b'], :where(div > span))")
                .unwrap()
                .supported
        );
        assert!(parse_selector_text(":is(.a, [broken)").is_none());
    }
}
