//! Clean-room pure safe-Rust OpenUSD ASCII (`.usda`) parser with 1-based line and column tracking.
use formora_core::error::{Code, Error};
use std::collections::BTreeMap;

/// Maximum prim hierarchy nesting depth.
pub const MAX_DEPTH: usize = 64;
/// Maximum total vertices permitted across all meshes in a stage.
pub const MAX_VERTICES: usize = 2_000_000;
/// Maximum nesting depth for inline value tuples, arrays, and metadata dictionaries.
const MAX_VALUE_DEPTH: usize = 64;

/// A parsed USDA stage.
#[derive(Debug, Clone)]
pub struct UsdStage {
    pub default_prim: Option<String>,
    pub meters_per_unit: f64,
    pub up_axis: String,
    pub metadata: BTreeMap<String, UsdValue>,
    pub prims: Vec<UsdPrim>,
}

/// A parsed USDA prim block (`def`, `over`, or `class`).
#[derive(Debug, Clone)]
pub struct UsdPrim {
    pub specifier: String,
    pub kind: String,
    pub name: String,
    pub path: String,
    pub metadata: BTreeMap<String, UsdValue>,
    pub attributes: Vec<UsdAttribute>,
    pub relationships: Vec<UsdRelationship>,
    pub children: Vec<UsdPrim>,
    pub line: usize,
    pub column: usize,
}

/// A parsed prim attribute or attribute declaration/connection.
#[derive(Debug, Clone)]
pub struct UsdAttribute {
    pub is_custom: bool,
    pub is_uniform: bool,
    pub type_name: String,
    pub name: String,
    pub value: Option<UsdValue>,
    pub metadata: BTreeMap<String, UsdValue>,
    pub is_connection: bool,
    pub line: usize,
    pub column: usize,
}

/// A parsed prim relationship (`rel ... = <target>`).
#[derive(Debug, Clone)]
pub struct UsdRelationship {
    pub name: String,
    pub targets: Vec<String>,
    pub line: usize,
    pub column: usize,
}

/// A parsed USDA value literal.
#[derive(Debug, Clone, PartialEq)]
pub enum UsdValue {
    Number(f64),
    String(String),
    Asset(String),
    Path(String),
    Ident(String),
    Tuple(Vec<UsdValue>),
    Array(Vec<UsdValue>),
    Dict(BTreeMap<String, UsdValue>),
}

impl UsdValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::Ident(s) | Self::Asset(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_path(&self) -> Option<&str> {
        match self {
            Self::Path(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[UsdValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_tuple(&self) -> Option<&[UsdValue]> {
        match self {
            Self::Tuple(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_vec2(&self) -> Option<[f64; 2]> {
        let items = self.as_tuple()?;
        if items.len() != 2 {
            return None;
        }
        Some([items[0].as_f64()?, items[1].as_f64()?])
    }

    pub fn as_vec3(&self) -> Option<[f64; 3]> {
        let items = self.as_tuple()?;
        if items.len() != 3 {
            return None;
        }
        Some([items[0].as_f64()?, items[1].as_f64()?, items[2].as_f64()?])
    }

    pub fn as_vec4(&self) -> Option<[f64; 4]> {
        let items = self.as_tuple()?;
        if items.len() != 4 {
            return None;
        }
        Some([
            items[0].as_f64()?,
            items[1].as_f64()?,
            items[2].as_f64()?,
            items[3].as_f64()?,
        ])
    }
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    line: usize,
    col: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum TokKind {
    Word(String),
    Str(String),
    Asset(String),
    Path(String),
    Punct(char),
}

fn parse_err(err_path: &str, line: usize, col: usize, msg: impl Into<String>) -> Error {
    Error::new(
        Code::UsdParseError,
        err_path,
        format!("line {line}, column {col}: {}", msg.into()),
    )
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    err_path: &'a str,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str, err_path: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            err_path,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.src[self.pos..].starts_with(pat)
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), Error> {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some('#') {
                while let Some(c) = self.bump() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.starts_with("/*") {
                let (line, col) = (self.line, self.col);
                self.bump();
                self.bump();
                let mut closed = false;
                while self.pos < self.bytes.len() {
                    if self.starts_with("*/") {
                        self.bump();
                        self.bump();
                        closed = true;
                        break;
                    }
                    self.bump();
                }
                if !closed {
                    return Err(parse_err(
                        self.err_path,
                        line,
                        col,
                        "unclosed block comment",
                    ));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn read_escape(&mut self, start_line: usize, start_col: usize) -> Result<char, Error> {
        let esc = self.bump().ok_or_else(|| {
            parse_err(
                self.err_path,
                start_line,
                start_col,
                "unterminated escape sequence",
            )
        })?;
        match esc {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            '\\' => Ok('\\'),
            '"' => Ok('"'),
            '\'' => Ok('\''),
            'x' => {
                let h1 = self.bump().ok_or_else(|| {
                    parse_err(self.err_path, self.line, self.col, "truncated \\x escape")
                })?;
                let h2 = self.bump().ok_or_else(|| {
                    parse_err(self.err_path, self.line, self.col, "truncated \\x escape")
                })?;
                let mut hex = String::with_capacity(2);
                hex.push(h1);
                hex.push(h2);
                let byte = u8::from_str_radix(&hex, 16).map_err(|_| {
                    parse_err(
                        self.err_path,
                        self.line,
                        self.col,
                        format!("invalid hex escape \\x{hex}"),
                    )
                })?;
                Ok(char::from(byte))
            }
            other => Err(parse_err(
                self.err_path,
                self.line,
                self.col,
                format!("unknown escape sequence \\{other}"),
            )),
        }
    }

    fn read_string(&mut self, quote: char) -> Result<String, Error> {
        let (start_line, start_col) = (self.line, self.col);
        let triple = (quote == '"' && self.starts_with("\"\"\""))
            || (quote == '\'' && self.starts_with("'''"));
        if triple {
            let delim = if quote == '"' { "\"\"\"" } else { "'''" };
            self.bump();
            self.bump();
            self.bump();
            let mut value = String::new();
            while self.pos < self.bytes.len() {
                if self.starts_with(delim) {
                    self.bump();
                    self.bump();
                    self.bump();
                    return Ok(value);
                }
                let ch = self.bump().unwrap_or(quote);
                if ch == '\\' {
                    value.push(self.read_escape(start_line, start_col)?);
                } else {
                    value.push(ch);
                }
            }
            return Err(parse_err(
                self.err_path,
                start_line,
                start_col,
                "unclosed triple-quoted string",
            ));
        }
        self.bump(); // opening quote
        let mut value = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                return Ok(value);
            }
            if ch == '\n' || ch == '\r' {
                return Err(parse_err(
                    self.err_path,
                    start_line,
                    start_col,
                    "unclosed string literal",
                ));
            }
            if ch == '\\' {
                value.push(self.read_escape(start_line, start_col)?);
            } else {
                value.push(ch);
            }
        }
        Err(parse_err(
            self.err_path,
            start_line,
            start_col,
            "unclosed string literal",
        ))
    }

    fn read_delimited(&mut self, close: char, triple: bool, what: &str) -> Result<String, Error> {
        let (start_line, start_col) = (self.line, self.col);
        let count = if triple { 3 } else { 1 };
        for _ in 0..count {
            self.bump();
        }
        let delim = if triple { "@@@" } else { "@" };
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if triple && self.starts_with(delim) {
                self.bump();
                self.bump();
                self.bump();
                return Ok(out);
            }
            if !triple && ch == close {
                self.bump();
                return Ok(out);
            }
            if !triple && (ch == '\n' || ch == '\r') {
                return Err(parse_err(
                    self.err_path,
                    start_line,
                    start_col,
                    format!("unclosed {what}"),
                ));
            }
            self.bump();
            out.push(ch);
        }
        Err(parse_err(
            self.err_path,
            start_line,
            start_col,
            format!("unclosed {what}"),
        ))
    }

    fn next_token(&mut self) -> Result<Option<Token>, Error> {
        self.skip_ws_and_comments()?;
        let Some(ch) = self.peek() else {
            return Ok(None);
        };
        let (line, col) = (self.line, self.col);
        let kind = match ch {
            '"' | '\'' => TokKind::Str(self.read_string(ch)?),
            '@' => {
                let triple = self.starts_with("@@@");
                TokKind::Asset(self.read_delimited('@', triple, "asset path")?)
            }
            '<' => TokKind::Path(self.read_delimited('>', false, "prim path")?),
            '(' | ')' | '[' | ']' | '{' | '}' | '=' | ',' | ';' => {
                self.bump();
                TokKind::Punct(ch)
            }
            c if is_word_char(c) => {
                let mut word = String::new();
                while let Some(next) = self.peek() {
                    if is_word_char(next) {
                        self.bump();
                        word.push(next);
                    } else {
                        break;
                    }
                }
                TokKind::Word(word)
            }
            other => {
                return Err(parse_err(
                    self.err_path,
                    line,
                    col,
                    format!("unexpected character {other:?}"),
                ));
            }
        };
        Ok(Some(Token { kind, line, col }))
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '+' | '-' | '!')
}

fn parse_number_word(word: &str) -> Option<f64> {
    let first = word.as_bytes().first()?;
    if !first.is_ascii_digit() && *first != b'-' && *first != b'+' && *first != b'.' {
        return match word {
            "inf" | "+inf" => Some(f64::INFINITY),
            "-inf" => Some(f64::NEG_INFINITY),
            "nan" | "-nan" | "+nan" => Some(f64::NAN),
            _ => None,
        };
    }
    word.parse::<f64>().ok()
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    peeked: Option<Token>,
    last_line: usize,
    last_col: usize,
    err_path: &'a str,
    total_vertices: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, err_path: &'a str) -> Result<Self, Error> {
        let mut lexer = Lexer::new(src, err_path);
        let peeked = lexer.next_token()?;
        Ok(Self {
            lexer,
            peeked,
            last_line: 1,
            last_col: 1,
            err_path,
            total_vertices: 0,
        })
    }

    fn peek(&self) -> Option<&Token> {
        self.peeked.as_ref()
    }

    fn bump(&mut self) -> Result<Token, Error> {
        let tok = self.peeked.take().ok_or_else(|| {
            parse_err(
                self.err_path,
                self.last_line,
                self.last_col,
                "unexpected end of file",
            )
        })?;
        self.last_line = tok.line;
        self.last_col = tok.col;
        self.peeked = self.lexer.next_token()?;
        Ok(tok)
    }

    fn peek_punct(&self, ch: char) -> bool {
        matches!(self.peek().map(|t| &t.kind), Some(TokKind::Punct(c)) if *c == ch)
    }

    fn take_punct(&mut self, ch: char) -> Result<bool, Error> {
        if self.peek_punct(ch) {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect_punct(&mut self, ch: char) -> Result<Token, Error> {
        let tok = self.bump()?;
        if tok.kind == TokKind::Punct(ch) {
            Ok(tok)
        } else {
            Err(parse_err(
                self.err_path,
                tok.line,
                tok.col,
                format!("expected '{ch}', found {:?}", tok.kind),
            ))
        }
    }

    fn parse_stage(&mut self) -> Result<UsdStage, Error> {
        let mut metadata = BTreeMap::new();
        let mut meters_per_unit = 0.01f64;
        let mut up_axis = String::from("Y");
        let mut default_prim = None;

        if self.peek_punct('(') {
            metadata = self.parse_metadata()?;
            if let Some(val) = metadata.get("metersPerUnit") {
                let m = val.as_f64().ok_or_else(|| {
                    parse_err(
                        self.err_path,
                        self.last_line,
                        self.last_col,
                        "metersPerUnit must be a finite positive number",
                    )
                })?;
                if !m.is_finite() || m <= 0.0 {
                    return Err(parse_err(
                        self.err_path,
                        self.last_line,
                        self.last_col,
                        format!("metersPerUnit must be finite and greater than 0, got {m}"),
                    ));
                }
                meters_per_unit = m;
            }
            if let Some(val) = metadata.get("upAxis") {
                let axis = val.as_str().ok_or_else(|| {
                    parse_err(
                        self.err_path,
                        self.last_line,
                        self.last_col,
                        "upAxis must be \"Y\" or \"Z\"",
                    )
                })?;
                if axis != "Y" && axis != "Z" {
                    return Err(parse_err(
                        self.err_path,
                        self.last_line,
                        self.last_col,
                        format!("unsupported upAxis {axis:?}; expected \"Y\" or \"Z\""),
                    ));
                }
                up_axis = axis.to_owned();
            }
            if let Some(val) = metadata.get("defaultPrim") {
                default_prim = val.as_str().map(str::to_owned);
            }
        }

        let mut prims = Vec::new();
        while let Some(tok) = self.peek() {
            match &tok.kind {
                TokKind::Word(w) if matches!(w.as_str(), "def" | "over" | "class") => {
                    prims.push(self.parse_prim("", 1)?);
                }
                other => {
                    return Err(parse_err(
                        self.err_path,
                        tok.line,
                        tok.col,
                        format!("expected prim specifier (def/over/class), found {other:?}"),
                    ));
                }
            }
        }

        Ok(UsdStage {
            default_prim,
            meters_per_unit,
            up_axis,
            metadata,
            prims,
        })
    }

    fn parse_metadata(&mut self) -> Result<BTreeMap<String, UsdValue>, Error> {
        self.expect_punct('(')?;
        let mut map = BTreeMap::new();
        while !self.peek_punct(')') {
            let tok = self.bump()?;
            let key = match tok.kind {
                TokKind::Word(w) => {
                    // Optional list-op qualifier such as `prepend apiSchemas = [...]`.
                    if matches!(w.as_str(), "prepend" | "append" | "add" | "delete") {
                        let next = self.bump()?;
                        match next.kind {
                            TokKind::Word(k) => k,
                            other => {
                                return Err(parse_err(
                                    self.err_path,
                                    next.line,
                                    next.col,
                                    format!("expected metadata key, found {other:?}"),
                                ));
                            }
                        }
                    } else if w == "dictionary" {
                        let next = self.bump()?;
                        match next.kind {
                            TokKind::Word(k) => k,
                            other => {
                                return Err(parse_err(
                                    self.err_path,
                                    next.line,
                                    next.col,
                                    format!("expected dictionary name, found {other:?}"),
                                ));
                            }
                        }
                    } else {
                        w
                    }
                }
                TokKind::Str(s) => {
                    // Docstring in stage or prim metadata.
                    map.insert("doc".to_owned(), UsdValue::String(s));
                    let _ = self.take_punct(',')?;
                    let _ = self.take_punct(';')?;
                    continue;
                }
                other => {
                    return Err(parse_err(
                        self.err_path,
                        tok.line,
                        tok.col,
                        format!("expected metadata key or ')', found {other:?}"),
                    ));
                }
            };
            self.expect_punct('=')?;
            let val = self.parse_value(1, false)?;
            map.insert(key, val);
            let _ = self.take_punct(',')?;
            let _ = self.take_punct(';')?;
        }
        self.expect_punct(')')?;
        Ok(map)
    }

    fn parse_dict(&mut self, depth: usize) -> Result<UsdValue, Error> {
        if depth > MAX_VALUE_DEPTH {
            return Err(Error::new(
                Code::LimitExceeded,
                self.err_path,
                format!("dictionary nesting exceeds limit of {MAX_VALUE_DEPTH}"),
            ));
        }
        self.expect_punct('{')?;
        let mut map = BTreeMap::new();
        while !self.peek_punct('}') {
            // Optional type prefix before key (e.g. `string foo = "bar"` or `dictionary sub = { ... }`).
            let first = self.bump()?;
            let key = match first.kind {
                TokKind::Word(w) => {
                    if self.peek_punct('=') {
                        w
                    } else {
                        let next = self.bump()?;
                        match next.kind {
                            TokKind::Word(k) | TokKind::Str(k) => k,
                            other => {
                                return Err(parse_err(
                                    self.err_path,
                                    next.line,
                                    next.col,
                                    format!("expected dictionary key, found {other:?}"),
                                ));
                            }
                        }
                    }
                }
                TokKind::Str(s) => s,
                other => {
                    return Err(parse_err(
                        self.err_path,
                        first.line,
                        first.col,
                        format!("expected dictionary entry or '}}', found {other:?}"),
                    ));
                }
            };
            self.expect_punct('=')?;
            let val = self.parse_value(depth + 1, false)?;
            map.insert(key, val);
            let _ = self.take_punct(',')?;
            let _ = self.take_punct(';')?;
        }
        self.expect_punct('}')?;
        Ok(UsdValue::Dict(map))
    }

    fn parse_value(&mut self, depth: usize, count_points: bool) -> Result<UsdValue, Error> {
        if depth > MAX_VALUE_DEPTH {
            return Err(Error::new(
                Code::LimitExceeded,
                self.err_path,
                format!("value nesting exceeds limit of {MAX_VALUE_DEPTH}"),
            ));
        }
        let tok = self.bump()?;
        match tok.kind {
            TokKind::Str(s) => Ok(UsdValue::String(s)),
            TokKind::Asset(a) => Ok(UsdValue::Asset(a)),
            TokKind::Path(p) => Ok(UsdValue::Path(p)),
            TokKind::Word(w) => {
                if let Some(n) = parse_number_word(&w) {
                    Ok(UsdValue::Number(n))
                } else {
                    Ok(UsdValue::Ident(w))
                }
            }
            TokKind::Punct('(') => {
                let mut items = Vec::new();
                while !self.peek_punct(')') {
                    items.push(self.parse_value(depth + 1, false)?);
                    if !self.take_punct(',')? && !self.peek_punct(')') {
                        let bad = self.bump()?;
                        return Err(parse_err(
                            self.err_path,
                            bad.line,
                            bad.col,
                            format!("expected ',' or ')' in tuple, found {:?}", bad.kind),
                        ));
                    }
                }
                self.expect_punct(')')?;
                Ok(UsdValue::Tuple(items))
            }
            TokKind::Punct('[') => {
                let mut items = Vec::new();
                while !self.peek_punct(']') {
                    if count_points {
                        self.total_vertices = self.total_vertices.saturating_add(1);
                        if self.total_vertices > MAX_VERTICES {
                            return Err(Error::new(
                                Code::LimitExceeded,
                                self.err_path,
                                format!("total vertex count exceeds limit of {MAX_VERTICES}"),
                            ));
                        }
                    }
                    items.push(self.parse_value(depth + 1, false)?);
                    if !self.take_punct(',')? && !self.peek_punct(']') {
                        let bad = self.bump()?;
                        return Err(parse_err(
                            self.err_path,
                            bad.line,
                            bad.col,
                            format!("expected ',' or ']' in array, found {:?}", bad.kind),
                        ));
                    }
                }
                self.expect_punct(']')?;
                Ok(UsdValue::Array(items))
            }
            TokKind::Punct('{') => {
                // Re-insert '{' via direct dict parsing without consuming twice.
                let mut map = BTreeMap::new();
                while !self.peek_punct('}') {
                    let first = self.bump()?;
                    let key = match first.kind {
                        TokKind::Word(w) => {
                            if self.peek_punct('=') {
                                w
                            } else {
                                let next = self.bump()?;
                                match next.kind {
                                    TokKind::Word(k) | TokKind::Str(k) => k,
                                    other => {
                                        return Err(parse_err(
                                            self.err_path,
                                            next.line,
                                            next.col,
                                            format!("expected dictionary key, found {other:?}"),
                                        ));
                                    }
                                }
                            }
                        }
                        TokKind::Str(s) => s,
                        other => {
                            return Err(parse_err(
                                self.err_path,
                                first.line,
                                first.col,
                                format!("expected dictionary entry or '}}', found {other:?}"),
                            ));
                        }
                    };
                    self.expect_punct('=')?;
                    let val = self.parse_value(depth + 1, false)?;
                    map.insert(key, val);
                    let _ = self.take_punct(',')?;
                    let _ = self.take_punct(';')?;
                }
                self.expect_punct('}')?;
                Ok(UsdValue::Dict(map))
            }
            other => Err(parse_err(
                self.err_path,
                tok.line,
                tok.col,
                format!("expected value, found {other:?}"),
            )),
        }
    }

    fn parse_prim(&mut self, parent_path: &str, depth: usize) -> Result<UsdPrim, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::new(
                Code::LimitExceeded,
                self.err_path,
                format!("prim hierarchy depth exceeds limit of {MAX_DEPTH}"),
            ));
        }
        let spec_tok = self.bump()?;
        let specifier = match spec_tok.kind {
            TokKind::Word(w) => w,
            other => {
                return Err(parse_err(
                    self.err_path,
                    spec_tok.line,
                    spec_tok.col,
                    format!("expected prim specifier, found {other:?}"),
                ));
            }
        };

        // Optional prim type name before quoted prim name.
        let next = self.bump()?;
        let (kind, name) = match next.kind {
            TokKind::Str(name) => (String::new(), name),
            TokKind::Word(kind) => {
                let name_tok = self.bump()?;
                match name_tok.kind {
                    TokKind::Str(name) => (kind, name),
                    other => {
                        return Err(parse_err(
                            self.err_path,
                            name_tok.line,
                            name_tok.col,
                            format!("expected quoted prim name, found {other:?}"),
                        ));
                    }
                }
            }
            other => {
                return Err(parse_err(
                    self.err_path,
                    next.line,
                    next.col,
                    format!("expected prim type or name, found {other:?}"),
                ));
            }
        };

        let path = if parent_path.is_empty() {
            format!("/{name}")
        } else {
            format!("{parent_path}/{name}")
        };

        let metadata = if self.peek_punct('(') {
            self.parse_metadata()?
        } else {
            BTreeMap::new()
        };

        self.expect_punct('{')?;
        let mut attributes = Vec::new();
        let mut relationships = Vec::new();
        let mut children = Vec::new();

        while !self.peek_punct('}') {
            let tok = match self.peek() {
                Some(t) => t.clone(),
                None => {
                    return Err(parse_err(
                        self.err_path,
                        self.last_line,
                        self.last_col,
                        format!("unclosed prim block for {path}"),
                    ));
                }
            };
            match &tok.kind {
                TokKind::Word(w) if matches!(w.as_str(), "def" | "over" | "class") => {
                    children.push(self.parse_prim(&path, depth + 1)?);
                }
                TokKind::Word(w) if w == "rel" => {
                    relationships.push(self.parse_relationship()?);
                }
                TokKind::Word(w) if matches!(w.as_str(), "prepend" | "append" | "delete") => {
                    // e.g. `prepend rel material:binding = <...>`
                    let _ = self.bump()?;
                    if matches!(self.peek().map(|t| &t.kind), Some(TokKind::Word(k)) if k == "rel")
                    {
                        relationships.push(self.parse_relationship()?);
                    } else {
                        attributes.push(self.parse_attribute()?);
                    }
                }
                TokKind::Word(_) => {
                    attributes.push(self.parse_attribute()?);
                }
                TokKind::Punct(';') => {
                    self.bump()?;
                }
                other => {
                    return Err(parse_err(
                        self.err_path,
                        tok.line,
                        tok.col,
                        format!("unexpected token {other:?} inside prim {path}"),
                    ));
                }
            }
        }
        self.expect_punct('}')?;

        Ok(UsdPrim {
            specifier,
            kind,
            name,
            path,
            metadata,
            attributes,
            relationships,
            children,
            line: spec_tok.line,
            column: spec_tok.col,
        })
    }

    fn parse_relationship(&mut self) -> Result<UsdRelationship, Error> {
        let rel_tok = self.bump()?; // "rel"
        let name_tok = self.bump()?;
        let name = match name_tok.kind {
            TokKind::Word(w) => w,
            other => {
                return Err(parse_err(
                    self.err_path,
                    name_tok.line,
                    name_tok.col,
                    format!("expected relationship name, found {other:?}"),
                ));
            }
        };
        let mut targets = Vec::new();
        if self.take_punct('=')? {
            let val = self.parse_value(1, false)?;
            match val {
                UsdValue::Path(p) => targets.push(p),
                UsdValue::Array(items) => {
                    for item in items {
                        if let UsdValue::Path(p) = item {
                            targets.push(p);
                        }
                    }
                }
                _ => {}
            }
        }
        if self.peek_punct('(') {
            let _ = self.parse_metadata()?;
        }
        let _ = self.take_punct(';')?;
        Ok(UsdRelationship {
            name,
            targets,
            line: rel_tok.line,
            column: rel_tok.col,
        })
    }

    fn parse_attribute(&mut self) -> Result<UsdAttribute, Error> {
        let first = self.bump()?;
        let (line, col) = (first.line, first.col);
        let mut is_custom = false;
        let mut is_uniform = false;

        let mut words = Vec::with_capacity(3);
        let first_word = match first.kind {
            TokKind::Word(w) => w,
            other => {
                return Err(parse_err(
                    self.err_path,
                    line,
                    col,
                    format!("expected attribute declaration, found {other:?}"),
                ));
            }
        };
        match first_word.as_str() {
            "custom" => is_custom = true,
            "uniform" => is_uniform = true,
            _ => {
                let mut ty = first_word;
                if self.peek_punct('[') {
                    self.bump()?;
                    self.expect_punct(']')?;
                    ty.push_str("[]");
                }
                words.push(ty);
            }
        }

        // Read modifiers and type+name until '=', '(', or another attribute boundary.
        while words.len() < 2 {
            let Some(next) = self.peek() else {
                break;
            };
            match &next.kind {
                TokKind::Word(w) if w == "uniform" => {
                    is_uniform = true;
                    self.bump()?;
                }
                TokKind::Word(w) if w == "custom" => {
                    is_custom = true;
                    self.bump()?;
                }
                TokKind::Word(w) if w == "varying" => {
                    self.bump()?;
                }
                TokKind::Word(_) => {
                    let tok = self.bump()?;
                    if let TokKind::Word(mut w) = tok.kind {
                        if words.is_empty() && self.peek_punct('[') {
                            self.bump()?;
                            self.expect_punct(']')?;
                            w.push_str("[]");
                        }
                        words.push(w);
                    }
                }
                _ => break,
            }
        }

        let (type_name, name) = match words.len() {
            2 => (words[0].clone(), words[1].clone()),
            1 => (String::new(), words[0].clone()),
            _ => {
                return Err(parse_err(
                    self.err_path,
                    line,
                    col,
                    "invalid attribute declaration",
                ));
            }
        };

        let is_connection = name.ends_with(".connect");
        let count_points = name == "points" && !is_connection;
        let value = if self.take_punct('=')? {
            if self.peek_punct('{') {
                Some(self.parse_dict(1)?)
            } else {
                Some(self.parse_value(1, count_points)?)
            }
        } else {
            None
        };
        let metadata = if self.peek_punct('(') {
            self.parse_metadata()?
        } else {
            BTreeMap::new()
        };
        let _ = self.take_punct(';')?;
        Ok(UsdAttribute {
            is_custom,
            is_uniform,
            type_name,
            name,
            value,
            metadata,
            is_connection,
            line,
            column: col,
        })
    }
}

/// Parse an ASCII `.usda` document from bytes (validating `PXR-USDC` magic and UTF-8 first).
pub fn parse_usda_bytes(bytes: &[u8], err_path: &str) -> Result<UsdStage, Error> {
    if bytes.starts_with(super::usdz::USDC_MAGIC) {
        return Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            "binary USD crate format (PXR-USDC) is not supported",
        )
        .hint("convert the file to ASCII .usda or uncompressed .usdz"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| parse_err(err_path, 1, 1, "file is not valid UTF-8"))?;
    parse_usda(text, err_path)
}

/// Parse an ASCII `.usda` string into a [`UsdStage`].
pub fn parse_usda(text: &str, err_path: &str) -> Result<UsdStage, Error> {
    if text.as_bytes().starts_with(super::usdz::USDC_MAGIC) {
        return Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            "binary USD crate format (PXR-USDC) is not supported",
        )
        .hint("convert the file to ASCII .usda or uncompressed .usdz"));
    }
    // Strip optional UTF-8 BOM.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Validate required `#usda <version>` header line.
    let first_line = text.lines().next().unwrap_or("");
    let trimmed = first_line.trim();
    if let Some(rest) = trimmed.strip_prefix("#usda") {
        let ver = rest.trim();
        if ver.is_empty() || !ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Err(parse_err(
                err_path,
                1,
                1,
                "invalid #usda header; expected version such as '#usda 1.0'",
            ));
        }
    } else {
        return Err(parse_err(
            err_path,
            1,
            1,
            "missing '#usda 1.0' header on line 1",
        ));
    }

    let mut parser = Parser::new(text, err_path)?;
    parser.parse_stage()
}
