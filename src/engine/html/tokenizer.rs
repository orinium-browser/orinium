//! HTML tokenizer. Converts raw HTML input into token stream.
//!
//! String payloads use [`Cow`] so that lexemes without escape sequences or
//! entity references are returned as zero-copy borrows of the input string
//! (`Cow::Borrowed`), while transformed values are heap-allocated
//! (`Cow::Owned`).

use std::borrow::Cow;

use super::util::{MAX_ENTITY_NAME_LEN, decode_entity};

/// Represents a single HTML attribute
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute<'a> {
    pub name: Cow<'a, str>,
    pub value: Cow<'a, str>,
}

/// HTML tokens emitted by the tokenizer
#[derive(Debug, Clone, PartialEq)]
pub enum Token<'a> {
    Doctype {
        name: Option<Cow<'a, str>>,
        public_id: Option<Cow<'a, str>>,
        system_id: Option<Cow<'a, str>>,
        force_quirks: bool,
    },
    StartTag {
        name: Cow<'a, str>,
        attributes: Vec<Attribute<'a>>,
        self_closing: bool,
    },
    EndTag {
        name: Cow<'a, str>,
    },
    Comment(Cow<'a, str>),
    Text(Cow<'a, str>),
}

impl<'a> Attribute<'a> {
    /// Converts all `Cow::Borrowed` payloads to `Cow::Owned`, making the token
    /// independent of the input string's lifetime.
    pub fn into_owned(self) -> Attribute<'a> {
        Attribute {
            name: Cow::Owned(self.name.into_owned()),
            value: Cow::Owned(self.value.into_owned()),
        }
    }

    /// Converts all `Cow::Borrowed` payloads to `Cow::Owned(String)`, producing
    /// an [`Attribute`] with a `'static` lifetime.
    pub fn into_owned_static(self) -> Attribute<'static> {
        Attribute {
            name: Cow::Owned(self.name.into_owned()),
            value: Cow::Owned(self.value.into_owned()),
        }
    }
}

impl<'a> Token<'a> {
    /// Converts all `Cow::Borrowed` payloads to `Cow::Owned`, making the token
    /// independent of the input string's lifetime.
    pub fn into_owned(self) -> Token<'a> {
        match self {
            Token::Doctype {
                name,
                public_id,
                system_id,
                force_quirks,
            } => Token::Doctype {
                name: name.map(|c| Cow::Owned(c.into_owned())),
                public_id: public_id.map(|c| Cow::Owned(c.into_owned())),
                system_id: system_id.map(|c| Cow::Owned(c.into_owned())),
                force_quirks,
            },
            Token::StartTag {
                name,
                attributes,
                self_closing,
            } => Token::StartTag {
                name: Cow::Owned(name.into_owned()),
                attributes: attributes.into_iter().map(|a| a.into_owned()).collect(),
                self_closing,
            },
            Token::EndTag { name } => Token::EndTag {
                name: Cow::Owned(name.into_owned()),
            },
            Token::Comment(c) => Token::Comment(Cow::Owned(c.into_owned())),
            Token::Text(t) => Token::Text(Cow::Owned(t.into_owned())),
        }
    }

    /// Converts all `Cow::Borrowed` payloads to `Cow::Owned(String)`, producing
    /// a [`Token`] with a `'static` lifetime that is fully independent of the
    /// input string. Useful when the token must outlive the tokenizer.
    pub fn into_owned_static(self) -> Token<'static> {
        match self {
            Token::Doctype {
                name,
                public_id,
                system_id,
                force_quirks,
            } => Token::Doctype {
                name: name.map(|c| Cow::Owned(c.into_owned())),
                public_id: public_id.map(|c| Cow::Owned(c.into_owned())),
                system_id: system_id.map(|c| Cow::Owned(c.into_owned())),
                force_quirks,
            },
            Token::StartTag {
                name,
                attributes,
                self_closing,
            } => Token::StartTag {
                name: Cow::Owned(name.into_owned()),
                attributes: attributes
                    .into_iter()
                    .map(|a| a.into_owned_static())
                    .collect(),
                self_closing,
            },
            Token::EndTag { name } => Token::EndTag {
                name: Cow::Owned(name.into_owned()),
            },
            Token::Comment(c) => Token::Comment(Cow::Owned(c.into_owned())),
            Token::Text(t) => Token::Text(Cow::Owned(t.into_owned())),
        }
    }
}

/// Represents the internal state of the tokenizer
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum TokenizerState {
    Data,
    ScriptData,
    StyleData,
    EscapeDecoding,
    AttributeEscapeDecoding,
    TagOpen,
    EndTagOpen,
    TagName,
    BeforeAttributeName,
    AttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    AttributeValueDoubleQuoted,
    AttributeValueSingleQuoted,
    AttributeValueUnquoted,
    SelfClosingStartTag,
    CommentStartDash,
    Comment,
    CommentEndDash,
    CommentEnd,
    BogusComment,
    Doctype,
    DoctypeName,
    BeforeDoctypePublicId,
    DoctypePublicIdWithSingleQuote,
    DoctypePublicIdWithDoubleQuote,
    AfterDoctypePublicId,
    DoctypeSystemId,
    BogusDoctype,
}

impl TokenizerState {
    /// Returns true if the current state is a doctype-related state
    fn is_doctype(&self) -> bool {
        matches!(
            self,
            TokenizerState::Doctype
                | TokenizerState::DoctypeName
                | TokenizerState::BeforeDoctypePublicId
                | TokenizerState::DoctypePublicIdWithSingleQuote
                | TokenizerState::DoctypePublicIdWithDoubleQuote
                | TokenizerState::AfterDoctypePublicId
                | TokenizerState::DoctypeSystemId
                | TokenizerState::BogusDoctype
        )
    }

    /// Returns true if the current state is a comment-related state
    fn is_comment(&self) -> bool {
        matches!(
            self,
            TokenizerState::Comment
                | TokenizerState::CommentStartDash
                | TokenizerState::CommentEndDash
                | TokenizerState::CommentEnd
                | TokenizerState::BogusComment
        )
    }
}

/// HTML tokenizer implementation
pub struct Tokenizer<'a> {
    input: &'a str,
    pos: usize,
    token: Option<Token<'a>>,
    state: TokenizerState,
    current_token: Option<Token<'a>>,
    current_attribute: Option<Attribute<'a>>,
    buffer: String,
    escape_return_state: TokenizerState,
}

impl<'a> Default for Tokenizer<'a> {
    fn default() -> Self {
        Self::new("")
    }
}

impl<'a> Tokenizer<'a> {
    /// Creates a new tokenizer for the given input
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            token: None,
            state: TokenizerState::Data,
            current_token: None,
            current_attribute: None,
            buffer: String::new(),
            escape_return_state: TokenizerState::Data,
        }
    }

    /// Returns the next character from input and advances the position
    fn next_char(&mut self) -> Option<char> {
        if self.pos >= self.input.len() {
            None
        } else {
            let c = self.input[self.pos..].chars().next().unwrap();
            self.pos += c.len_utf8();
            Some(c)
        }
    }

    /// The entity candidate held in `buffer`, i.e. everything after the leading
    /// `&` that entered an escape state. Any further `&` belongs to the raw
    /// text and stays part of the candidate, so it survives a failed decode.
    fn buffered_entity(&self) -> String {
        self.buffer
            .strip_prefix('&')
            .unwrap_or(&self.buffer)
            .to_string()
    }

    /// Emits the current token and clears the buffer.
    fn commit_token(&mut self) {
        self.token = self.current_token.take();
        self.buffer.clear();
    }

    /// Pushes the current attribute to the start tag if exists
    fn push_current_attribute(&mut self) {
        if let (Some(attr), Some(Token::StartTag { attributes, .. })) =
            (self.current_attribute.take(), &mut self.current_token)
        {
            attributes.push(attr);
        }
    }

    fn handle_special_tag_state_transition(&mut self, token: &Token) {
        if let Token::StartTag { name, .. } = token {
            // Switch to ScriptData or StyleData state if we encounter <script> or <style> start tags
            match name.to_lowercase().as_str() {
                "script" => self.state = TokenizerState::ScriptData,
                "style" => self.state = TokenizerState::StyleData,
                _ => self.state = TokenizerState::Data,
            }
        } else {
            // Do nothing. We only switch to ScriptData or StyleData on StartTag, and we return to Data on EndTag.
        }
    }

    /// Debug log for emitted tokens
    #[inline(always)]
    fn debug_emit(&self, _token: &Token) {
        #[cfg(debug_assertions)]
        match _token {
            Token::StartTag { name, .. } => {
                log::debug!(target:"HtmlTokenizer::EmitToken::TagStart", "Emitting token: {name}, Pos: {}", self.pos)
            }
            Token::EndTag { name } => {
                log::debug!(target:"HtmlTokenizer::EmitToken::TagEnd", "Emitting token: {name}, Pos: {}", self.pos)
            }
            Token::Comment(comment) => {
                log::debug!(target:"HtmlTokenizer::EmitToken::Comment", "Emitting token: {}, Pos: {}", comment, self.pos)
            }
            Token::Text(text) => {
                log::debug!(target:"HtmlTokenizer::EmitToken::Text", "Emitting token: `{text}`, Pos: {}", self.pos)
            }
            _ => {}
        }
    }

    /// Returns the next token if available
    pub fn next_token(&mut self) -> Option<Token<'_>> {
        while let Some(c) = self.next_char() {
            log::debug!(target:"HtmlTokenizer::Char", "State: {:?}, Char: '{}'", self.state, c);

            match self.state {
                TokenizerState::Data | TokenizerState::StyleData | TokenizerState::ScriptData => {
                    self.state_data(c)
                }
                TokenizerState::EscapeDecoding => self.state_escape_decoding(c),
                TokenizerState::AttributeEscapeDecoding => self.state_attribute_escape_decoding(c),
                _ if self.state.is_doctype() => self.state_doctype(c),
                TokenizerState::TagOpen => self.state_tag_open(c),
                TokenizerState::TagName => self.state_tag_name(c),
                TokenizerState::BeforeAttributeName => self.state_before_attribute_name(c),
                TokenizerState::AttributeName => self.state_attribute_name(c),
                TokenizerState::BeforeAttributeValue => self.state_before_attribute_value(c),
                TokenizerState::AttributeValueDoubleQuoted
                | TokenizerState::AttributeValueSingleQuoted => {
                    self.state_attribute_value_quoted(c)
                }
                TokenizerState::AfterAttributeName => self.state_after_attribute_name(c),
                TokenizerState::AttributeValueUnquoted => self.state_attribute_value_unquoted(c),
                TokenizerState::SelfClosingStartTag => self.state_self_closing_start_tag(c),
                TokenizerState::EndTagOpen => self.state_end_tag_open(c),
                _ if self.state.is_comment() => self.state_comment(c),
                _ => {
                    log::error!(target:"HtmlTokenizer::State", "Unimplemented state: {:?}, returning to Data state", self.state);
                    self.state = TokenizerState::Data;
                }
            }

            if let Some(token) = self.token.take() {
                self.debug_emit(&token);
                self.handle_special_tag_state_transition(&token);
                return Some(token);
            }
        }

        // End of input: a pending entity candidate (unterminated `&…`) was only
        // collected in `buffer`, so flush it before committing the token.
        if !self.buffer.is_empty() {
            match self.state {
                TokenizerState::EscapeDecoding => {
                    let text = std::mem::take(&mut self.buffer);
                    match &mut self.current_token {
                        Some(Token::Text(t)) => t.to_mut().push_str(&text),
                        _ => self.current_token = Some(Token::Text(Cow::Owned(text))),
                    }
                }
                TokenizerState::AttributeEscapeDecoding => {
                    let text = std::mem::take(&mut self.buffer);
                    if let Some(attr) = &mut self.current_attribute {
                        attr.value.to_mut().push_str(&text);
                    }
                }
                _ => {}
            }
        }

        // End of input: commit remaining current_token if exists
        if self.current_token.is_some() {
            self.commit_token();
            return self.token.take();
        }

        // Emit BogusComment if input ended while in comment
        if self.state.is_comment() {
            self.state = TokenizerState::BogusComment;
            self.commit_token();
            return self.token.take();
        }

        None
    }

    // --- State handlers ---
    fn state_data(&mut self, c: char) {
        match c {
            '<' => {
                // In raw-text states (<script>, <style>) only the matching end
                // tag (`</script` / `</style`) closes the element. Every other
                // `<` — including `</b>` inside a JS string — is literal text,
                // and must not drop the script text out of raw-text mode (doing
                // so re-enabled entity decoding and turned `&&` into `&`).
                let raw_text = matches!(
                    self.state,
                    TokenizerState::ScriptData | TokenizerState::StyleData
                );
                if raw_text && !self.at_raw_text_end_tag() {
                    self.buffer.push('<');
                    match &mut self.current_token {
                        Some(Token::Text(text)) => text.to_mut().push('<'),
                        _ => self.current_token = Some(Token::Text(Cow::Owned("<".to_string()))),
                    }
                } else {
                    self.commit_token();
                    self.state = TokenizerState::TagOpen;
                }
            }
            // Handle escape entities only in Data. Not in ScriptData, and StyleData states.
            '&' if self.state == TokenizerState::Data => {
                // Reset the buffer so it holds only the entity being decoded;
                // it may still contain the preceding text characters, whose
                // length would otherwise trip the MAX_ENTITY_NAME_LEN check
                // mid-entity and mangle the entity.
                self.buffer.clear();
                self.buffer.push('&');
                self.state = TokenizerState::EscapeDecoding;
            }
            _ => {
                self.buffer.push(c);
                match &mut self.current_token {
                    Some(Token::Text(text)) => text.to_mut().push(c),
                    _ => self.current_token = Some(Token::Text(Cow::Owned(c.to_string()))),
                }
            }
        }
    }

    /// True when the input at `pos` starts the end tag that closes the current
    /// raw-text element: `</script` in script data, `</style` in style data.
    ///
    /// The name must be followed by whitespace, `/`, `>` or end of input, so a
    /// string like `'</scripture>'` inside a script stays literal.
    fn at_raw_text_end_tag(&self) -> bool {
        let name = match self.state {
            TokenizerState::ScriptData => "script",
            TokenizerState::StyleData => "style",
            _ => return false,
        };
        let Some(rest) = self.input[self.pos..].strip_prefix('/') else {
            return false;
        };
        let Some(head) = rest.get(..name.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(name) {
            return false;
        }
        match rest[name.len()..].chars().next() {
            None => true,
            Some(c) => c.is_ascii_whitespace() || matches!(c, '/' | '>'),
        }
    }

    fn state_escape_decoding(&mut self, c: char) {
        if c == ';' {
            // The buffer holds `&` plus everything after it; a later `&` is
            // ordinary text, so the whole remainder is the entity candidate
            // (splitting on the last `&` used to drop earlier ones: `&&` → `&`).
            let entity = self.buffered_entity();

            let decoded = decode_entity(&entity).unwrap_or_else(|| format!("&{};", entity));

            match &mut self.current_token {
                Some(Token::Text(text)) => text.to_mut().push_str(&decoded),
                _ => self.current_token = Some(Token::Text(Cow::Owned(decoded))),
            }

            self.buffer.clear();
            self.state = TokenizerState::Data;
        } else if self.buffer.len() > MAX_ENTITY_NAME_LEN || self.input[self.pos..].starts_with('<')
        {
            let entity = self.buffered_entity();
            // `c` has already been consumed, but is not part of `buffer`.
            // Preserve it when the next input character starts a tag (e.g.
            // the final `t` in `Runtime Test</title>`).
            let decoded = format!("&{}{}", entity, c);

            match &mut self.current_token {
                Some(Token::Text(text)) => text.to_mut().push_str(&decoded),
                _ => self.current_token = Some(Token::Text(Cow::Owned(decoded))),
            }

            self.buffer.clear();
            self.state = TokenizerState::Data;
        } else {
            self.buffer.push(c);
        }
    }

    fn state_tag_open(&mut self, c: char) {
        match c {
            '/' => self.state = TokenizerState::EndTagOpen,
            '!' => {
                if self.input[self.pos..].starts_with('-') {
                    self.pos += 1;
                    self.state = TokenizerState::CommentStartDash;
                } else if self.input[self.pos..].to_lowercase().starts_with("doctype") {
                    self.pos += 7;
                    self.state = TokenizerState::Doctype;
                    self.current_token = Some(Token::Doctype {
                        name: None,
                        public_id: None,
                        system_id: None,
                        force_quirks: false,
                    });
                } else {
                    self.state = TokenizerState::BogusComment;
                }
            }
            c if c.is_ascii_alphabetic() => {
                self.state = TokenizerState::TagName;
                self.buffer.push(c);
                self.current_token = Some(Token::StartTag {
                    name: Cow::Owned(c.to_string()),
                    attributes: Vec::new(),
                    self_closing: false,
                });
            }
            _ => {
                self.buffer.push('<');
                self.buffer.push(c);
                match &mut self.current_token {
                    Some(Token::Text(text)) => {
                        text.to_mut().push('<');
                        text.to_mut().push(c);
                    }
                    _ => self.current_token = Some(Token::Text(Cow::Owned(format!("<{c}")))),
                }
                self.state = TokenizerState::Data;
            }
        }
    }

    fn state_tag_name(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => self.state = TokenizerState::BeforeAttributeName,
            '/' => self.state = TokenizerState::SelfClosingStartTag,
            '>' => {
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':' => {
                self.buffer.push(c);
                match &mut self.current_token {
                    Some(Token::StartTag { name, .. }) => name.to_mut().push(c),
                    Some(Token::EndTag { name }) => name.to_mut().push(c),
                    _ => {}
                }
            }
            _ => {
                self.commit_token();
                self.state = TokenizerState::Data;
            }
        }
    }

    fn state_before_attribute_name(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => {}
            '/' => self.state = TokenizerState::SelfClosingStartTag,
            '>' => {
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            c if c.is_ascii_alphanumeric() => {
                self.state = TokenizerState::AttributeName;
                self.buffer.push(c);
                self.current_attribute = Some(Attribute {
                    name: Cow::Owned(c.to_string()),
                    value: Cow::Owned(String::new()),
                });
            }
            _ => {}
        }
    }

    fn state_attribute_name(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => self.state = TokenizerState::AfterAttributeName,
            '=' => self.state = TokenizerState::BeforeAttributeValue,
            '/' => {
                self.push_current_attribute();
                self.state = TokenizerState::SelfClosingStartTag;
            }
            '>' => {
                self.push_current_attribute();
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':' => {
                self.buffer.push(c);
                if let Some(attr) = &mut self.current_attribute {
                    attr.name.to_mut().push(c);
                }
            }
            _ => {}
        }
    }

    fn state_before_attribute_value(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => {}
            '"' => self.state = TokenizerState::AttributeValueDoubleQuoted,
            '\'' => self.state = TokenizerState::AttributeValueSingleQuoted,
            '>' => {
                self.push_current_attribute();
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            _ => {
                self.state = TokenizerState::AttributeValueUnquoted;
                self.state_attribute_value_unquoted(c);
            }
        }
    }

    fn state_attribute_value_quoted(&mut self, c: char) {
        match (&self.state, c) {
            (&TokenizerState::AttributeValueDoubleQuoted, '"')
            | (&TokenizerState::AttributeValueSingleQuoted, '\'') => {
                self.push_current_attribute();
                self.state = TokenizerState::AfterAttributeName;
            }
            (_, '&') => self.start_attribute_escape(),
            _ => {
                if let Some(attr) = &mut self.current_attribute {
                    attr.value.to_mut().push(c);
                }
            }
        }
    }

    fn state_after_attribute_name(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => {}
            '/' => {
                self.push_current_attribute();
                self.state = TokenizerState::SelfClosingStartTag;
            }
            '=' => self.state = TokenizerState::BeforeAttributeValue,
            '>' => {
                self.push_current_attribute();
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            c if c.is_ascii_alphanumeric() => {
                self.push_current_attribute();
                self.state = TokenizerState::AttributeName;
                self.buffer.push(c);
                self.current_attribute = Some(Attribute {
                    name: Cow::Owned(c.to_string()),
                    value: Cow::Owned(String::new()),
                });
            }
            _ => {}
        }
    }

    fn state_attribute_value_unquoted(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => {
                self.push_current_attribute();
                self.state = TokenizerState::BeforeAttributeName;
            }
            '>' => {
                self.push_current_attribute();
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            '&' => self.start_attribute_escape(),
            _ => {
                if let Some(attr) = &mut self.current_attribute {
                    attr.value.to_mut().push(c);
                }
            }
        }
    }

    /// Begins decoding a character reference inside an attribute value. The
    /// entity is buffered and decoded on `;` (or flushed literally when the
    /// following character cannot be part of an entity name), then control
    /// returns to the attribute-value state that was active before the `&`.
    fn start_attribute_escape(&mut self) {
        self.buffer.clear();
        self.buffer.push('&');
        self.escape_return_state = self.state;
        self.state = TokenizerState::AttributeEscapeDecoding;
    }

    fn state_attribute_escape_decoding(&mut self, c: char) {
        if c == ';' {
            let entity = self.buffered_entity();
            let decoded = decode_entity(&entity).unwrap_or_else(|| format!("&{};", entity));
            if let Some(attr) = &mut self.current_attribute {
                attr.value.to_mut().push_str(&decoded);
            }
            self.buffer.clear();
            self.state = std::mem::replace(&mut self.escape_return_state, TokenizerState::Data);
        } else if !(c.is_ascii_alphanumeric() || matches!(c, '#' | 'x' | 'X'))
            || self.buffer.len() > MAX_ENTITY_NAME_LEN
            || self.input[self.pos..].starts_with('<')
        {
            // Not part of an entity name (or the entity ran too long): flush
            // the literal `&…` text and reconsume this character so the
            // active attribute-value state can handle it (closing quote, `>`,
            // whitespace, …).
            let entity = self.buffered_entity();
            if let Some(attr) = &mut self.current_attribute {
                attr.value.to_mut().push_str(&format!("&{}", entity));
            }
            self.buffer.clear();
            self.pos -= c.len_utf8();
            self.state = std::mem::replace(&mut self.escape_return_state, TokenizerState::Data);
        } else {
            self.buffer.push(c);
        }
    }

    fn state_self_closing_start_tag(&mut self, c: char) {
        match c {
            '>' => {
                if let Some(Token::StartTag { self_closing, .. }) = &mut self.current_token {
                    *self_closing = true;
                }
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            _ => self.state = TokenizerState::Data,
        }
    }

    fn state_end_tag_open(&mut self, c: char) {
        match c {
            c if c.is_ascii_alphabetic() => {
                self.state = TokenizerState::TagName;
                self.buffer.push(c);
                self.current_token = Some(Token::EndTag {
                    name: Cow::Owned(c.to_string()),
                });
            }
            _ => self.state = TokenizerState::Data,
        }
    }

    fn state_comment(&mut self, c: char) {
        match self.state {
            TokenizerState::CommentStartDash => {
                if c == '-' {
                    self.state = TokenizerState::Comment;
                    self.current_token = Some(Token::Comment(Cow::Owned(String::new())));
                } else {
                    self.state = TokenizerState::BogusComment;
                }
            }
            TokenizerState::Comment => {
                if c == '-' {
                    self.state = TokenizerState::CommentEndDash;
                } else if let Some(Token::Comment(comment)) = &mut self.current_token {
                    self.buffer.push(c);
                    comment.to_mut().push(c);
                }
            }
            TokenizerState::CommentEndDash => {
                if c == '-' {
                    self.state = TokenizerState::CommentEnd;
                } else {
                    self.state = TokenizerState::Comment;
                    if let Some(Token::Comment(comment)) = &mut self.current_token {
                        self.buffer.push('-');
                        self.buffer.push(c);
                        comment.to_mut().push('-');
                        comment.to_mut().push(c);
                    }
                }
            }
            TokenizerState::CommentEnd => {
                if c == '>' {
                    self.commit_token();
                    self.state = TokenizerState::Data;
                } else {
                    self.state = TokenizerState::Comment;
                    if let Some(Token::Comment(comment)) = &mut self.current_token {
                        self.buffer.push_str("--");
                        self.buffer.push(c);
                        comment.to_mut().push_str("--");
                        comment.to_mut().push(c);
                    }
                }
            }
            _ => {}
        }
    }

    /// Returns whether the remaining input at the current position starts with
    /// `keyword`, compared ASCII case-insensitively without allocating.
    fn peek_starts_with_ascii_ci(&self, keyword: &str) -> bool {
        self.input[self.pos..]
            .get(..keyword.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(keyword))
    }

    fn state_doctype(&mut self, c: char) {
        match c {
            c if c.is_whitespace() => match self.state {
                TokenizerState::Doctype => self.state = TokenizerState::DoctypeName,
                TokenizerState::DoctypeName
                    if (self.peek_starts_with_ascii_ci("public")
                        || self.peek_starts_with_ascii_ci("system")) =>
                {
                    self.pos += 6;
                    self.state = TokenizerState::BeforeDoctypePublicId;
                }
                TokenizerState::AfterDoctypePublicId => {
                    self.state = TokenizerState::DoctypeSystemId;
                }
                _ => {}
            },
            '>' => {
                if let Some(Token::Doctype { force_quirks, .. }) = &mut self.current_token
                    && self.state == TokenizerState::BogusDoctype
                {
                    *force_quirks = true;
                }
                self.commit_token();
                self.state = TokenizerState::Data;
            }
            _ => {
                self.buffer.push(c);
                match self.state {
                    TokenizerState::Doctype => self.state = TokenizerState::BogusDoctype,
                    TokenizerState::DoctypeName => {
                        if let Some(Token::Doctype { name, .. }) = &mut self.current_token {
                            if name.is_none() {
                                *name = Some(Cow::Owned(c.to_string()));
                            } else if let Some(n) = name {
                                n.to_mut().push(c);
                            }
                        }
                    }
                    TokenizerState::BeforeDoctypePublicId => {
                        match c {
                            '"' => self.state = TokenizerState::DoctypePublicIdWithDoubleQuote,
                            '\'' => self.state = TokenizerState::DoctypePublicIdWithSingleQuote,
                            _ if c.is_whitespace() => {}
                            _ => self.state = TokenizerState::BogusDoctype,
                        }
                        if let Some(Token::Doctype { public_id, .. }) = &mut self.current_token {
                            *public_id = Some(Cow::Owned(c.to_string()));
                        }
                    }
                    TokenizerState::DoctypePublicIdWithSingleQuote
                    | TokenizerState::DoctypePublicIdWithDoubleQuote => {
                        if let Some(Token::Doctype { public_id, .. }) = &mut self.current_token
                            && let Some(pid) = public_id
                        {
                            pid.to_mut().push(c);
                        }
                        if (self.state == TokenizerState::DoctypePublicIdWithSingleQuote
                            && c == '\'')
                            || (self.state == TokenizerState::DoctypePublicIdWithDoubleQuote
                                && c == '"')
                        {
                            self.state = TokenizerState::AfterDoctypePublicId;
                        }
                    }
                    TokenizerState::DoctypeSystemId => {
                        if let Some(Token::Doctype { system_id, .. }) = &mut self.current_token {
                            if system_id.is_none() {
                                *system_id = Some(Cow::Owned(c.to_string()));
                            } else if let Some(sid) = system_id {
                                sid.to_mut().push(c);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_tokens(input: &str) -> Vec<Token<'static>> {
        let mut tokenizer = Tokenizer::new(input);
        let mut tokens = Vec::new();
        while let Some(token) = tokenizer.next_token() {
            tokens.push(token.into_owned_static());
        }
        tokens
    }

    #[test]
    fn test_text_node() {
        let input = "Hello, world!";
        let tokens = collect_tokens(input);
        assert_eq!(tokens, vec![Token::Text(Cow::Borrowed("Hello, world!"))]);
    }

    #[test]
    fn test_script_data_less_than_is_literal() {
        // A lone `<` inside a <script> body (e.g. `'di<v'` in a JS string) must
        // stay as text; only `</` opens a tag.
        let input = r#"<script>test('di<v');</script>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("script"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::Text(Cow::Borrowed("test('di<v');")),
                Token::EndTag {
                    name: Cow::Borrowed("script")
                }
            ]
        );
    }

    #[test]
    fn test_script_data_keeps_markup_and_double_ampersand() {
        // A JS string containing `</b>` must stay inside script data: only
        // `</script` closes the element, and the text must not fall back to
        // data mode where `&&` would be entity-decoded down to `&`.
        let body = "\nvar s = \"<b id='inside'></b>\";\nvar v = \"B\" && \"C\";\n";
        let input = format!("<script>{body}</script>");
        let tokens = collect_tokens(&input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("script"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::Text(Cow::Owned(body.to_string())),
                Token::EndTag {
                    name: Cow::Borrowed("script")
                }
            ]
        );
    }

    #[test]
    fn test_script_data_end_tag_must_match() {
        let input = "<script>a('</scripture>');</script>";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("script"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::Text(Cow::Borrowed("a('</scripture>');")),
                Token::EndTag {
                    name: Cow::Borrowed("script")
                }
            ]
        );
    }

    #[test]
    fn test_invalid_entity_keeps_every_ampersand() {
        // `&&` is not an entity: both `&` must survive the failed decode.
        assert_eq!(
            collect_tokens("a && b"),
            vec![Token::Text(Cow::Borrowed("a && b"))]
        );
        assert_eq!(
            collect_tokens("x && y;"),
            vec![Token::Text(Cow::Borrowed("x && y;"))]
        );
    }

    #[test]
    fn test_named_and_numeric_entities_still_decode() {
        assert_eq!(
            collect_tokens("a &amp; b"),
            vec![Token::Text(Cow::Borrowed("a & b"))]
        );
        assert_eq!(
            collect_tokens("&#65;"),
            vec![Token::Text(Cow::Borrowed("A"))]
        );
    }

    #[test]
    fn test_simple_tag() {
        let input = "<div></div>";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("div"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::EndTag {
                    name: Cow::Borrowed("div")
                }
            ]
        );
    }

    #[test]
    fn test_tag_with_attributes() {
        let input = r#"<a href="https://example.com" target='_blank'>Link</a>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("a"),
                    attributes: vec![
                        Attribute {
                            name: Cow::Borrowed("href"),
                            value: Cow::Borrowed("https://example.com")
                        },
                        Attribute {
                            name: Cow::Borrowed("target"),
                            value: Cow::Borrowed("_blank")
                        },
                    ],
                    self_closing: false
                },
                Token::Text(Cow::Borrowed("Link")),
                Token::EndTag {
                    name: Cow::Borrowed("a")
                }
            ]
        );
    }

    #[test]
    fn test_boolean_attributes() {
        let input = r#"<script async defer src="script.js"></script>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("script"),
                    attributes: vec![
                        Attribute {
                            name: Cow::Borrowed("async"),
                            value: Cow::Owned(String::new()),
                        },
                        Attribute {
                            name: Cow::Borrowed("defer"),
                            value: Cow::Owned(String::new()),
                        },
                        Attribute {
                            name: Cow::Borrowed("src"),
                            value: Cow::Borrowed("script.js"),
                        },
                    ],
                    self_closing: false,
                },
                Token::EndTag {
                    name: Cow::Borrowed("script"),
                },
            ]
        );
    }

    #[test]
    fn test_self_closing_tag() {
        let input = "<img src='image.png'/>";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![Token::StartTag {
                name: Cow::Borrowed("img"),
                attributes: vec![Attribute {
                    name: Cow::Borrowed("src"),
                    value: Cow::Borrowed("image.png")
                }],
                self_closing: true
            }]
        );
    }

    #[test]
    fn test_comment() {
        let input = "<!-- This is a comment -->";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![Token::Comment(Cow::Borrowed(" This is a comment "))]
        );
    }

    #[test]
    fn test_doctype() {
        let input = "<!DOCTYPE html>";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![Token::Doctype {
                name: Some(Cow::Borrowed("html")),
                public_id: None,
                system_id: None,
                force_quirks: false
            }]
        );
    }

    #[test]
    fn doctype_public_keyword_is_detected_case_insensitively() {
        // A miss would leave the keyword appended to the name instead.
        let tokens = collect_tokens(r#"<!DOCTYPE html PuBlIc "x">"#);
        match &tokens[..] {
            [
                Token::Doctype {
                    name, public_id, ..
                },
            ] => {
                assert_eq!(name.as_deref(), Some("html"));
                assert!(public_id.as_deref().is_some_and(|id| id.contains('x')));
            }
            other => panic!("unexpected tokens: {other:?}"),
        }
    }

    #[test]
    fn peek_starts_with_ascii_ci_avoids_boundary_panics() {
        let mut tokenizer = Tokenizer::new("html sYsTeM");
        tokenizer.pos = 5;
        assert!(tokenizer.peek_starts_with_ascii_ci("system"));
        assert!(!tokenizer.peek_starts_with_ascii_ci("public"));

        // A non-ASCII input at the boundary must not panic.
        let tokenizer = Tokenizer::new("é");
        assert!(!tokenizer.peek_starts_with_ascii_ci("public"));
    }

    #[test]
    fn test_escape_entity() {
        let input = "Hello &amp; goodbye";
        let tokens = collect_tokens(input);
        assert_eq!(tokens, vec![Token::Text(Cow::Borrowed("Hello & goodbye"))]);
    }

    #[test]
    fn attribute_values_decode_character_references() {
        let input = r#"<img src="https://x.example/a.png?w=1&amp;h=2&amp;s=&quot;q&quot;" alt='it&#39;s &apos;x&apos;'>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![Token::StartTag {
                name: Cow::Borrowed("img"),
                attributes: vec![
                    Attribute {
                        name: Cow::Borrowed("src"),
                        value: Cow::Borrowed("https://x.example/a.png?w=1&h=2&s=\"q\""),
                    },
                    Attribute {
                        name: Cow::Borrowed("alt"),
                        value: Cow::Borrowed("it's 'x'"),
                    },
                ],
                self_closing: false,
            }]
        );
    }

    #[test]
    fn attribute_entities_close_normally_without_a_semicolon() {
        // `&amp` with no `;` before the closing quote must flush literally and
        // still let the quote terminate the attribute.
        let input = r#"<a href="?a=1&amp">link</a>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens[0],
            Token::StartTag {
                name: Cow::Borrowed("a"),
                attributes: vec![Attribute {
                    name: Cow::Borrowed("href"),
                    value: Cow::Borrowed("?a=1&amp"),
                }],
                self_closing: false,
            }
        );
        assert_eq!(tokens[1], Token::Text(Cow::Borrowed("link")));
    }

    #[test]
    fn attribute_entity_at_start_of_unquoted_value() {
        let input = r#"<a href=&amp;x>link</a>"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens[0],
            Token::StartTag {
                name: Cow::Borrowed("a"),
                attributes: vec![Attribute {
                    name: Cow::Borrowed("href"),
                    value: Cow::Borrowed("&x"),
                }],
                self_closing: false,
            }
        );
    }

    #[test]
    fn bare_ampersand_in_attribute_is_kept_literal() {
        // `&` that does not begin a valid reference (e.g. the separator in a
        // query string written raw) stays as-is.
        let input = r#"<img src="https://x.example/a.png?a=1&b=2">"#;
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens[0],
            Token::StartTag {
                name: Cow::Borrowed("img"),
                attributes: vec![Attribute {
                    name: Cow::Borrowed("src"),
                    value: Cow::Borrowed("https://x.example/a.png?a=1&b=2"),
                }],
                self_closing: false,
            }
        );
    }

    /// Entities must decode regardless of how much text precedes them: the
    /// tokenizer's internal buffer also carries the preceding text, so a
    /// MAX_ENTITY_NAME_LEN check against the unprefixed buffer used to fire
    /// mid-entity and mangle it (e.g. `&quot;` → `&uot;`).
    #[test]
    fn entity_after_long_text_still_decodes() {
        for n in [26, 27, 30, 50, 100, 400] {
            let input = format!("{} &quot;Q&quot; and &#39;9&#39; end", "x".repeat(n));
            let tokens = collect_tokens(&input);
            assert_eq!(
                tokens,
                vec![Token::Text(Cow::Owned(format!(
                    "{} \"Q\" and '9' end",
                    "x".repeat(n)
                )))],
                "failed with {n} leading chars"
            );
        }
    }

    #[test]
    fn malformed_ampersand_preserves_final_character_before_tag() {
        let input = "<title>React & Tailwind CSS Runtime Test</title>";
        assert_eq!(
            collect_tokens(input),
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("title"),
                    attributes: vec![],
                    self_closing: false,
                },
                Token::Text(Cow::Owned("React & Tailwind CSS Runtime Test".to_string())),
                Token::EndTag {
                    name: Cow::Borrowed("title")
                },
            ]
        );
    }

    #[test]
    fn test_nested_tags() {
        let input = "<div><span>Text</span></div>";
        let tokens = collect_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::StartTag {
                    name: Cow::Borrowed("div"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::StartTag {
                    name: Cow::Borrowed("span"),
                    attributes: vec![],
                    self_closing: false
                },
                Token::Text(Cow::Borrowed("Text")),
                Token::EndTag {
                    name: Cow::Borrowed("span")
                },
                Token::EndTag {
                    name: Cow::Borrowed("div")
                },
            ]
        );
    }
}
