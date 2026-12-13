//! Small source-to-source lowering for async functions and async arrows.
//!
//! The interpreter has no coroutine support: `await` compiles to a call of the
//! host-supplied `__pixi_await`, which only drains microtasks and returns the
//! pending promise. To let an async function actually suspend, this pass
//! rewrites its body into Promise continuations:
//!
//! - `const x = await expr;` / `let` / `var`
//! - bare `await expr;` statements
//! - comma expressions whose first element is awaited: `await a(), b()`
//! - `try { ... } catch (e) { ... }` bodies that contain awaits
//! - `for (const x of expr) { ... }` loops whose body contains awaits
//!
//! A rewritten function returns a promise that settles after its last
//! continuation. The pass is intentionally conservative: anything it cannot
//! rewrite is left untouched, so the function keeps its current (synchronous)
//! behaviour instead of being rewritten incorrectly.

use crate::lexer::{Lexer, Token, TokenKind};

pub(crate) fn lower_async_await(source: &str) -> String {
    let tokens: Vec<Token> = Lexer::new(source).filter_map(Result::ok).collect();
    if tokens.is_empty() {
        return source.to_string();
    }
    let byte_at = byte_offsets(source);
    let mut replacements = Vec::new();
    let mut index = 0;
    while index + 1 < tokens.len() {
        if !matches!(tokens[index].kind, TokenKind::Async) {
            index += 1;
            continue;
        }
        let Some((open, close)) = async_body_range(&tokens, index) else {
            index += 1;
            continue;
        };
        let body_start = byte_at[tokens[open].span.end];
        let body_end = byte_at[tokens[close].span.start];
        let body = &source[body_start..body_end];
        match lower_body(body).or_else(|| wrap_awaitless_body(body)) {
            Some(lowered) => replacements.push((body_start, body_end, lowered)),
            None => {}
        }
        index = close + 1;
    }
    if replacements.is_empty() {
        return source.to_string();
    }
    let mut output = source.to_string();
    for (start, end, replacement) in replacements.into_iter().rev() {
        output.replace_range(start..end, &replacement);
    }
    output
}

/// Wraps a body that has no `await` at all so the function still returns a
/// promise: the pass only rewrites awaited constructs, and an async function
/// must resolve to a promise even when it completes synchronously.
fn wrap_awaitless_body(body: &str) -> Option<String> {
    let tokens: Vec<Token> = Lexer::new(body).filter_map(Result::ok).collect();
    if tokens
        .iter()
        .any(|token| matches!(token.kind, TokenKind::Await))
    {
        // Bodies with awaits are the continuation pass's job; leaving them
        // untouched keeps the current (conservative) behaviour.
        return None;
    }
    Some(format!(
        "return Promise.resolve().then(() => {{{body}}});"
    ))
}

/// Byte offset of every character index (plus the source length).
fn byte_offsets(source: &str) -> Vec<usize> {
    source
        .char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(source.len()))
        .collect()
}

/// Locates the body braces of `async function ...`, `async ( ... ) => { ... }`
/// and `async name => { ... }`.
///
/// Concise (expression) arrow bodies are not returned: the continuation pass
/// only rewrites statement lists, so those keep their current behaviour.
fn async_body_range(tokens: &[Token], async_at: usize) -> Option<(usize, usize)> {
    let mut i = async_at + 1;
    match tokens.get(i)?.kind {
        TokenKind::Function => {
            i += 1;
            if matches!(tokens.get(i)?.kind, TokenKind::Star) {
                i += 1;
            }
            if matches!(tokens.get(i)?.kind, TokenKind::Identifier(_)) {
                i += 1;
            }
            if !matches!(tokens.get(i)?.kind, TokenKind::LeftParen) {
                return None;
            }
            i = matching_paren(tokens, i)? + 1;
        }
        TokenKind::Identifier(_) => {
            i += 1;
            if !matches!(tokens.get(i)?.kind, TokenKind::Arrow) {
                return None;
            }
            i += 1;
        }
        TokenKind::LeftParen => {
            i = matching_paren(tokens, i)? + 1;
            if !matches!(tokens.get(i)?.kind, TokenKind::Arrow) {
                return None;
            }
            i += 1;
        }
        _ => return None,
    }
    if !matches!(tokens.get(i)?.kind, TokenKind::LeftBrace) {
        return None;
    }
    Some((i, matching_brace(tokens, i)?))
}

/// Rewrites the first rewritable construct of a statement list.
///
/// Only constructs at the top level of `body` are considered; anything nested
/// in a block is handled by the recursive call for that block.
fn lower_body(body: &str) -> Option<String> {
    let tokens: Vec<Token> = Lexer::new(body).filter_map(Result::ok).collect();
    let byte_at = byte_offsets(body);

    let mut braces = 0usize;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        match token.kind {
            TokenKind::LeftBrace => {
                braces += 1;
                continue;
            }
            TokenKind::RightBrace => {
                braces = braces.saturating_sub(1);
                continue;
            }
            TokenKind::LeftParen => {
                parens += 1;
                continue;
            }
            TokenKind::RightParen => {
                parens = parens.saturating_sub(1);
                continue;
            }
            TokenKind::LeftBracket => {
                brackets += 1;
                continue;
            }
            TokenKind::RightBracket => {
                brackets = brackets.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if braces != 0 || parens != 0 || brackets != 0 {
            continue;
        }
        match token.kind {
            TokenKind::Try => return lower_try_catch(body, &tokens, &byte_at),
            TokenKind::For => {
                if let Some(lowered) = lower_for_of(body, &tokens, &byte_at, i) {
                    return Some(lowered);
                }
            }
            TokenKind::Await => {
                if let Some(lowered) = lower_await(body, &tokens, &byte_at, i) {
                    return Some(lowered);
                }
            }
            _ => {}
        }
    }
    None
}

/// Rewrites `await` into a promise continuation.
///
/// Supports the declaration form (`const x = await expr;`) and a bare
/// `await expr;` statement.
fn lower_await(body: &str, tokens: &[Token], byte_at: &[usize], await_at: usize) -> Option<String> {
    if let Some(start) = await_at.checked_sub(3) {
        let binding = match (
            &tokens[start].kind,
            &tokens.get(start + 1)?.kind,
            &tokens.get(start + 2)?.kind,
        ) {
            (TokenKind::Const, TokenKind::Identifier(name), TokenKind::Eq) => {
                Some(("const", name.clone()))
            }
            (TokenKind::Let, TokenKind::Identifier(name), TokenKind::Eq) => {
                Some(("let", name.clone()))
            }
            (TokenKind::Var, TokenKind::Identifier(name), TokenKind::Eq) => {
                Some(("var", name.clone()))
            }
            _ => None,
        };
        if let Some((kind, name)) = binding {
            let end = statement_end(tokens, await_at)?;
            let prefix = &body[..byte_at[tokens[start].span.start]];
            let expr =
                body[byte_at[tokens[await_at].span.end]..byte_at[tokens[end].span.start]].trim();
            if expr.is_empty() {
                return None;
            }
            let rest = &body[byte_at[tokens[end].span.end]..];
            let suffix = lower_body(rest).unwrap_or_else(|| rest.to_string());
            let temp = format!("__pixi_await_value_{}", tokens[await_at].span.start);
            return Some(format!(
                "{prefix}return Promise.resolve({expr}).then(function({temp}) {{ {kind} {name} = {temp}; {suffix} }});"
            ));
        }
    }

    // A bare `await expr;` must start its own statement, otherwise the
    // enclosing expression (`return await x`, `f(await x)`, …) would be split
    // apart.
    let at_statement_start = await_at == 0
        || matches!(
            tokens[await_at - 1].kind,
            TokenKind::Semicolon | TokenKind::LeftBrace | TokenKind::RightBrace
        );
    if !at_statement_start {
        return None;
    }

    let scan = scan_statement(tokens, await_at);
    let prefix = &body[..byte_at[tokens[await_at].span.start]];

    if scan.commas.is_empty() {
        // Plain `await expr;`. The terminating `;` is required here: without
        // one, the end of the statement cannot be told apart from the start of
        // the next one.
        if !scan.semicolon {
            return None;
        }
        let expr =
            body[byte_at[tokens[await_at].span.end]..byte_at[tokens[scan.end].span.start]].trim();
        if expr.is_empty() {
            return None;
        }
        let rest = &body[byte_at[tokens[scan.end].span.end]..];
        let suffix = lower_body(rest).unwrap_or_else(|| rest.to_string());
        return Some(format!(
            "{prefix}return Promise.resolve({expr}).then(function() {{ {suffix} }});"
        ));
    }

    // `await a(), b(), …`: the source awaits the whole comma expression, which
    // only waits for its last value while running the other elements eagerly.
    // Awaiting the first element instead and letting the rest run afterwards is
    // the shape the lowering needs, so the remaining elements are turned back
    // into statements and lowered again.
    if scan.statement_like {
        return None;
    }
    let expr =
        body[byte_at[tokens[await_at].span.end]..byte_at[tokens[scan.commas[0]].span.start]].trim();
    if expr.is_empty() {
        return None;
    }

    let mut continuation = String::new();
    let mut first = scan.commas[0] + 1;
    for &end in scan.commas[1..].iter().chain(std::iter::once(&scan.end)) {
        if first >= end {
            return None;
        }
        let text = &body[byte_at[tokens[first].span.start]..byte_at[tokens[end - 1].span.end]];
        if matches!(tokens[first].kind, TokenKind::Await) {
            continuation.push_str(text);
            continuation.push(';');
        } else {
            // A bare element that starts with `function`/`class`/`async` would
            // be a declaration as a statement, so parenthesize every element.
            continuation.push('(');
            continuation.push_str(text);
            continuation.push_str(");");
        }
        continuation.push('\n');
        first = end + 1;
    }
    if scan.semicolon {
        continuation.push_str(&body[byte_at[tokens[scan.end].span.end]..]);
    }
    let suffix = lower_body(&continuation).unwrap_or(continuation);
    Some(format!(
        "{prefix}return Promise.resolve({expr}).then(function() {{ {suffix} }});"
    ))
}

/// The depth-0 extent of the statement that starts at `from`.
struct StatementScan {
    /// Depth-0 commas of the statement, in source order.
    commas: Vec<usize>,
    /// Index of the terminating `;`, or the end of input.
    end: usize,
    /// Whether `end` points at a `;`.
    semicolon: bool,
    /// Whether a statement keyword follows the first comma. Such an element
    /// cannot be moved into a continuation as an expression, and reading up to
    /// the next `;` would swallow the statement after it.
    statement_like: bool,
}

fn scan_statement(tokens: &[Token], from: usize) -> StatementScan {
    let mut scan = StatementScan {
        commas: Vec::new(),
        end: tokens.len(),
        semicolon: false,
        statement_like: false,
    };
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(from + 1) {
        match token.kind {
            TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => {
                depth += 1;
                continue;
            }
            TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => {
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        match token.kind {
            TokenKind::Eof => {
                scan.end = i;
                return scan;
            }
            TokenKind::Comma => scan.commas.push(i),
            TokenKind::Semicolon => {
                scan.end = i;
                scan.semicolon = true;
                return scan;
            }
            _ => {
                if !scan.commas.is_empty() && is_statement_keyword(&token.kind) {
                    scan.statement_like = true;
                }
            }
        }
    }
    scan
}

/// Keywords that can only start a statement, so they cannot appear at the top
/// level of a comma element.
fn is_statement_keyword(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Return
            | TokenKind::Var
            | TokenKind::Let
            | TokenKind::Const
            | TokenKind::If
            | TokenKind::For
            | TokenKind::While
            | TokenKind::Do
            | TokenKind::Switch
            | TokenKind::Try
            | TokenKind::Throw
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Class
            | TokenKind::Import
            | TokenKind::Export
            | TokenKind::With
            | TokenKind::Debugger
    )
}

/// Rewrites `for (const x of expr) { body }` into a recursive promise chain.
///
/// Each iteration runs in its own task, so the host can commit and paint the
/// DOM between iterations.
fn lower_for_of(body: &str, tokens: &[Token], byte_at: &[usize], for_at: usize) -> Option<String> {
    if !matches!(tokens.get(for_at + 1)?.kind, TokenKind::LeftParen) {
        return None;
    }
    let close_paren = matching_paren(tokens, for_at + 1)?;
    if for_at + 5 >= close_paren {
        return None;
    }
    let (kind, name) = match (
        &tokens[for_at + 2].kind,
        &tokens[for_at + 3].kind,
        &tokens[for_at + 4].kind,
    ) {
        (TokenKind::Const, TokenKind::Identifier(name), TokenKind::Of) => ("const", name.clone()),
        (TokenKind::Let, TokenKind::Identifier(name), TokenKind::Of) => ("let", name.clone()),
        (TokenKind::Var, TokenKind::Identifier(name), TokenKind::Of) => ("var", name.clone()),
        _ => return None,
    };

    let body_open = (close_paren + 1..tokens.len())
        .find(|&i| matches!(tokens[i].kind, TokenKind::LeftBrace))?;
    let body_close = matching_brace(tokens, body_open)?;
    let inner = &tokens[body_open + 1..body_close];
    if !inner
        .iter()
        .any(|token| matches!(token.kind, TokenKind::Await))
    {
        return None;
    }
    // `return`/`break`/`continue` would change meaning inside the generated
    // continuation functions.
    if inner.iter().any(|token| {
        matches!(
            token.kind,
            TokenKind::Return | TokenKind::Break | TokenKind::Continue
        )
    }) {
        return None;
    }

    let iter_expr = body
        [byte_at[tokens[for_at + 5].span.start]..byte_at[tokens[close_paren].span.start]]
        .trim();
    if iter_expr.is_empty() {
        return None;
    }

    let id = tokens[for_at].span.start;
    let step = format!("__pixi_step_{id}");
    let index_var = format!("__pixi_index_{id}");
    let seq_var = format!("__pixi_seq_{id}");

    let loop_body =
        &body[byte_at[tokens[body_open].span.end]..byte_at[tokens[body_close].span.start]];
    let with_next = format!("{loop_body}\nreturn {step}({index_var} + 1);");
    let lowered_body = lower_body(&with_next)?;

    let rest = &body[byte_at[tokens[body_close].span.end]..];
    let lowered_rest = if rest.trim().is_empty() {
        String::new()
    } else {
        lower_body(rest).unwrap_or_else(|| rest.to_string())
    };
    let prefix = &body[..byte_at[tokens[for_at].span.start]];

    Some(format!(
        "{prefix}return (function ({seq_var}) {{\n\
         function {step}({index_var}) {{\n\
         if ({index_var} >= {seq_var}.length) {{ {lowered_rest} return; }}\n\
         {kind} {name} = {seq_var}[{index_var}];\n\
         return Promise.resolve().then(function () {{ {lowered_body} }});\n\
         }}\n\
         return {step}(0);\n\
         }})({iter_expr});"
    ))
}

fn lower_try_catch(body: &str, tokens: &[Token], byte_at: &[usize]) -> Option<String> {
    let try_at = tokens
        .iter()
        .position(|token| matches!(token.kind, TokenKind::Try))?;
    let try_open =
        (try_at + 1..tokens.len()).find(|&i| matches!(tokens[i].kind, TokenKind::LeftBrace))?;
    let try_close = matching_brace(tokens, try_open)?;

    // Moving a try body into a Promise callback changes the target of
    // `break`/`continue` when the try statement is nested inside a loop. Keep
    // such bodies in place so their abrupt completion remains in its original
    // iteration context.
    if tokens[try_open + 1..try_close]
        .iter()
        .any(|token| matches!(token.kind, TokenKind::Break | TokenKind::Continue))
    {
        return None;
    }

    let mut cursor = try_close + 1;
    let mut catch: Option<(String, String)> = None;
    if matches!(tokens.get(cursor).map(|t| &t.kind), Some(TokenKind::Catch)) {
        let catch_at = cursor;
        let catch_open = (catch_at + 1..tokens.len())
            .find(|&i| matches!(tokens[i].kind, TokenKind::LeftBrace))?;
        let catch_close = matching_brace(tokens, catch_open)?;
        let catch_body =
            &body[byte_at[tokens[catch_open].span.end]..byte_at[tokens[catch_close].span.start]];
        let catch_name = if matches!(
            tokens.get(catch_at + 1).map(|t| &t.kind),
            Some(TokenKind::LeftParen)
        ) {
            tokens
                .get(catch_at + 2)
                .and_then(|token| match &token.kind {
                    TokenKind::Identifier(name) => Some(name.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "error".to_string())
        } else {
            "error".to_string()
        };
        catch = Some((catch_name, catch_body.to_string()));
        cursor = catch_close + 1;
    }

    let mut finally_body: Option<String> = None;
    if matches!(
        tokens.get(cursor).map(|t| &t.kind),
        Some(TokenKind::Finally)
    ) {
        let finally_at = cursor;
        let finally_open = (finally_at + 1..tokens.len())
            .find(|&i| matches!(tokens[i].kind, TokenKind::LeftBrace))?;
        let finally_close = matching_brace(tokens, finally_open)?;
        finally_body = Some(
            body[byte_at[tokens[finally_open].span.end]..byte_at[tokens[finally_close].span.start]]
                .to_string(),
        );
        cursor = finally_close + 1;
    }

    if catch.is_none() && finally_body.is_none() {
        return None;
    }

    let try_body = lower_body(
        &body[byte_at[tokens[try_open].span.end]..byte_at[tokens[try_close].span.start]],
    )?;
    let prefix = &body[..byte_at[tokens[try_at].span.start]];
    let suffix = if cursor < tokens.len() {
        &body[byte_at[tokens[cursor].span.start]..]
    } else {
        ""
    };
    let suffix = lower_body(suffix).unwrap_or_else(|| suffix.to_string());

    let mut chain = format!("return Promise.resolve().then(function() {{ {try_body} }})");
    if let Some((catch_name, catch_body)) = catch {
        chain.push_str(&format!(
            ".catch(function({catch_name}) {{ if (typeof __orinium_trace_caught_error === \"function\") __orinium_trace_caught_error({catch_name}, \"{catch_name}\"); {catch_body}}})"
        ));
    }
    if let Some(finally_body) = finally_body {
        chain.push_str(&format!(".finally(function() {{ {finally_body}}})"));
    }
    // The statements after the try must run once the chain settles. Keeping
    // them as a separate statement would place them after a `return` and turn
    // them into dead code, so chain them instead.
    if !suffix.trim().is_empty() {
        chain.push_str(&format!(".then(function() {{ {suffix} }})"));
    }
    Some(format!("{prefix}{chain};"))
}

/// Index of the `;` that terminates the statement containing `from`.
fn statement_end(tokens: &[Token], from: usize) -> Option<usize> {
    let mut p = 0usize;
    let mut b = 0usize;
    let mut c = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(from + 1) {
        match token.kind {
            TokenKind::LeftParen => p += 1,
            TokenKind::RightParen => p = p.saturating_sub(1),
            TokenKind::LeftBracket => b += 1,
            TokenKind::RightBracket => b = b.saturating_sub(1),
            TokenKind::LeftBrace => c += 1,
            TokenKind::RightBrace => c = c.saturating_sub(1),
            TokenKind::Semicolon if p == 0 && b == 0 && c == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn matching_paren(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (index, token) in tokens.iter().enumerate().skip(open + 1) {
        match token.kind {
            TokenKind::LeftParen => depth += 1,
            TokenKind::RightParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn matching_brace(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (index, token) in tokens.iter().enumerate().skip(open + 1) {
        match token.kind {
            TokenKind::LeftBrace => depth += 1,
            TokenKind::RightBrace => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::lower_async_await;

    /// The generated continuations carry offset-derived names and arbitrary
    /// formatting; collapse both so the golden strings stay stable.
    fn normalize(source: &str) -> String {
        let chars: Vec<char> = source.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_whitespace() {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
                i += 1;
                continue;
            }
            if chars[i..].starts_with(&['_', '_', 'p', 'i', 'x', 'i', '_']) {
                let mut j = i;
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let ident: String = chars[i..j].iter().collect();
                out.push_str(ident.trim_end_matches(|c: char| c.is_ascii_digit()));
                out.push('N');
                i = j;
                continue;
            }
            out.push(chars[i]);
            i += 1;
        }
        out.trim().to_string()
    }

    /// `(input, expected output)` pairs. Expected output is the normalized
    /// form of the rewritten source.
    const CASES: &[(&str, &str)] = &[
        (
            "async function load() { const text = await fetchText(); show(text); }",
            r#"async function load() { return Promise.resolve(fetchText()).then(function(__pixi_await_value_N) { const text = __pixi_await_value_N; show(text); });}"#,
        ),
        (
            "const run = async () => { tick(); await wait(); done(); };",
            r#"const run = async () => { tick(); return Promise.resolve(wait()).then(function() { done(); });};"#,
        ),
        (
            "const run = async (items) => { for (const item of items) { try { await check(item); } catch (e) { fail(e); } await wait(); } finish(); };",
            r#"const run = async (items) => { return (function (__pixi_seq_N) { function __pixi_step_N(__pixi_index_N) { if (__pixi_index_N >= __pixi_seq_N.length) { finish(); return; } const item = __pixi_seq_N[__pixi_index_N]; return Promise.resolve().then(function () { return Promise.resolve().then(function() { return Promise.resolve(check(item)).then(function() { }); }).catch(function(e) { if (typeof __orinium_trace_caught_error === "function") __orinium_trace_caught_error(e, "e"); fail(e); }).then(function() { return Promise.resolve(wait()).then(function() { return __pixi_step_N(__pixi_index_N + 1); }); }); }); } return __pixi_step_N(0); })(items);};"#,
        ),
        (
            "async function f() { try { await save(); } catch (e) { log(e); } after(); }",
            r#"async function f() { return Promise.resolve().then(function() { return Promise.resolve(save()).then(function() { }); }).catch(function(e) { if (typeof __orinium_trace_caught_error === "function") __orinium_trace_caught_error(e, "e"); log(e); }).then(function() { after(); });}"#,
        ),
        (
            "const tick = async x => { await step(x); };",
            r#"const tick = async x => { return Promise.resolve(step(x)).then(function() { });};"#,
        ),
        (
            "async function f() { await a(), b(); }",
            r#"async function f() { return Promise.resolve(a()).then(function() { (b()); });}"#,
        ),
        // The pixiv shape: several comma elements, the awaited one first, with
        // no terminating semicolon because the expression ends the body.
        (
            "async function g(){await o()(),await r(lang),function(){x()}(),function(){y()}()}",
            r#"async function g(){return Promise.resolve(o()()).then(function() { return Promise.resolve(r(lang)).then(function() { (function(){x()}()); (function(){y()}()); }); });}"#,
        ),
        // A comma element holding a statement keyword cannot be moved into a
        // continuation, and the statement must stay untouched.
        (
            "async function f() { await a(), b()\nreturn c; }",
            "async function f() { await a(), b() return c; }",
        ),
        // Without a comma the terminating `;` is still required.
        (
            "async function f() { await a() }",
            "async function f() { await a() }",
        ),
        // Unsupported shapes must be left byte-identical rather than rewritten
        // into something that behaves differently.
        ("const f = async () => g();", "const f = async () => g();"),
        (
            "async function f() { return await g(); }",
            "async function f() { return await g(); }",
        ),
        // `await` after a preceding comma element stays unsupported.
        (
            "async function f() { tick(), await g(); }",
            "async function f() { tick(), await g(); }",
        ),
        (
            "async function f(xs) { for (const x of xs) { if (x) { break; } await use(x); } }",
            "async function f(xs) { for (const x of xs) { if (x) { break; } await use(x); } }",
        ),
        ("function f() { return 1; }", "function f() { return 1; }"),
    ];

    #[test]
    fn lowers_supported_async_shapes_to_promise_continuations() {
        let mut failures = Vec::new();
        for (source, expected) in CASES {
            let actual = normalize(&lower_async_await(source));
            if actual != *expected {
                failures.push(format!(
                    "input: {source}\n  actual:   {actual}\n  expected: {expected}"
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
    }
}
