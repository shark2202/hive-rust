//! Lexer for the sandboxed expression language.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py` parses with
//! Python's `ast`; this lexer accepts the same literal/operator surface the
//! allow-list visitor can evaluate. It works on Unicode scalar values so string
//! indexing and length match Python (R-013).

use super::error::EvalError;

/// Maximum expression length in Unicode scalar values.
///
/// `Parity-exempt`: upstream has no explicit bound (it relies on the execution
/// timeout); rejecting oversized input up front keeps an untrusted edge
/// condition from consuming memory/time before the first timeout check.
pub(crate) const MAX_EXPRESSION_CHARS: usize = 65_536;

/// Maximum number of tokens produced for one expression.
pub(crate) const MAX_TOKENS: usize = 100_000;

/// A lexical token.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Token {
    /// Integer literal (decimal, hex, octal or binary).
    Int(i64),
    /// Float literal.
    Float(f64),
    /// String literal with escapes already decoded.
    Str(String),
    /// Identifier or keyword.
    Name(String),
    /// Operator/punctuation (interned spelling).
    Op(&'static str),
    /// End of input.
    Eof,
}

impl Token {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Eof => "end of expression".to_owned(),
            Self::Name(name) => format!("'{name}'"),
            Self::Op(op) => format!("'{op}'"),
            Self::Str(_) => "string literal".to_owned(),
            Self::Int(_) | Self::Float(_) => "number".to_owned(),
        }
    }
}

fn syntax(detail: &str) -> EvalError {
    EvalError::SyntaxError(format!("Invalid syntax in expression: {detail}"))
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

fn is_identifier_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_identifier_part(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn is_space(c: char) -> bool {
    c.is_whitespace()
}

/// Tokenize `source`.
pub(crate) fn lex(source: &str) -> Result<Vec<Token>, EvalError> {
    let chars: Vec<char> = source.chars().collect();
    if chars.len() > MAX_EXPRESSION_CHARS {
        return Err(EvalError::ValueError(format!(
            "safe_eval expression exceeds {MAX_EXPRESSION_CHARS} characters"
        )));
    }

    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if is_space(c) {
            index += 1;
            continue;
        }
        if c == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if is_digit(c) || (c == '.' && index + 1 < chars.len() && is_digit(chars[index + 1])) {
            let (token, next) = lex_number(&chars, index)?;
            tokens.push(token);
            index = next;
            continue;
        }
        if c == '\'' || c == '"' {
            let (token, next) = lex_string(&chars, index)?;
            tokens.push(token);
            index = next;
            continue;
        }
        if is_identifier_start(c) {
            let start = index;
            index += 1;
            while index < chars.len() && is_identifier_part(chars[index]) {
                index += 1;
            }
            tokens.push(Token::Name(chars[start..index].iter().collect()));
            if tokens.len() > MAX_TOKENS {
                return Err(EvalError::ValueError(format!(
                    "safe_eval expression exceeds {MAX_TOKENS} tokens"
                )));
            }
            continue;
        }
        if index + 1 < chars.len() {
            let two: String = chars[index..index + 2].iter().collect();
            let interned = match two.as_str() {
                "**" => Some("**"),
                "//" => Some("//"),
                "<<" => Some("<<"),
                ">>" => Some(">>"),
                "<=" => Some("<="),
                ">=" => Some(">="),
                "==" => Some("=="),
                "!=" => Some("!="),
                _ => None,
            };
            if let Some(op) = interned {
                tokens.push(Token::Op(op));
                index += 2;
                continue;
            }
        }
        let single = match c {
            '+' => Some("+"),
            '-' => Some("-"),
            '*' => Some("*"),
            '/' => Some("/"),
            '%' => Some("%"),
            '<' => Some("<"),
            '>' => Some(">"),
            '&' => Some("&"),
            '|' => Some("|"),
            '^' => Some("^"),
            '~' => Some("~"),
            '(' => Some("("),
            ')' => Some(")"),
            '[' => Some("["),
            ']' => Some("]"),
            '{' => Some("{"),
            '}' => Some("}"),
            ',' => Some(","),
            ':' => Some(":"),
            '.' => Some("."),
            '=' => Some("="),
            _ => None,
        };
        if let Some(op) = single {
            tokens.push(Token::Op(op));
            index += 1;
            continue;
        }
        return Err(syntax(&format!("invalid character {c:?}")));
    }
    tokens.push(Token::Eof);
    Ok(tokens)
}

fn lex_number(chars: &[char], start: usize) -> Result<(Token, usize), EvalError> {
    if chars[start] == '0' && start + 1 < chars.len() {
        let radix = match chars[start + 1] {
            'x' | 'X' => Some(16),
            'o' | 'O' => Some(8),
            'b' | 'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            let mut index = start + 2;
            let mut digits = String::new();
            while index < chars.len() && (chars[index].is_ascii_hexdigit() || chars[index] == '_') {
                if chars[index] != '_' {
                    digits.push(chars[index]);
                }
                index += 1;
            }
            if digits.is_empty() {
                return Err(syntax("invalid integer literal"));
            }
            let value = i64::from_str_radix(&digits, radix)
                .map_err(|_| syntax("integer literal is too large"))?;
            return Ok((Token::Int(value), index));
        }
    }

    let mut index = start;
    let mut is_float = false;
    while index < chars.len() && (is_digit(chars[index]) || chars[index] == '_') {
        index += 1;
    }
    if index < chars.len() && chars[index] == '.' {
        is_float = true;
        index += 1;
        while index < chars.len() && (is_digit(chars[index]) || chars[index] == '_') {
            index += 1;
        }
    }
    if index < chars.len() && (chars[index] == 'e' || chars[index] == 'E') {
        let mut exponent = index + 1;
        if exponent < chars.len() && (chars[exponent] == '+' || chars[exponent] == '-') {
            exponent += 1;
        }
        if exponent < chars.len() && is_digit(chars[exponent]) {
            is_float = true;
            index = exponent;
            while index < chars.len() && (is_digit(chars[index]) || chars[index] == '_') {
                index += 1;
            }
        }
    }

    let text: String = chars[start..index].iter().filter(|c| **c != '_').collect();
    if is_float {
        let value = text
            .parse::<f64>()
            .map_err(|_| syntax("invalid float literal"))?;
        Ok((Token::Float(value), index))
    } else {
        let value = text
            .parse::<i64>()
            .map_err(|_| syntax("integer literal is too large"))?;
        Ok((Token::Int(value), index))
    }
}

fn lex_string(chars: &[char], start: usize) -> Result<(Token, usize), EvalError> {
    let quote = chars[start];
    let mut value = String::new();
    let mut index = start + 1;
    while index < chars.len() {
        let c = chars[index];
        if c == quote {
            return Ok((Token::Str(value), index + 1));
        }
        if c == '\n' {
            return Err(syntax("unterminated string literal"));
        }
        if c != '\\' {
            value.push(c);
            index += 1;
            continue;
        }
        index += 1;
        let Some(escape) = chars.get(index).copied() else {
            return Err(syntax("unterminated string literal"));
        };
        match escape {
            'n' => value.push('\n'),
            't' => value.push('\t'),
            'r' => value.push('\r'),
            '0' => value.push('\0'),
            'a' => value.push('\u{0007}'),
            'b' => value.push('\u{0008}'),
            'f' => value.push('\u{000c}'),
            'v' => value.push('\u{000b}'),
            '\\' => value.push('\\'),
            '\'' => value.push('\''),
            '"' => value.push('"'),
            'x' => {
                let decoded = decode_hex(chars, index + 1, 2)?;
                // INFALLIBLE: two hex digits are at most 0xFF.
                value.push(char::from_u32(decoded).unwrap_or('\u{fffd}'));
                index += 2;
            }
            'u' => {
                let decoded = decode_hex(chars, index + 1, 4)?;
                value.push(char::from_u32(decoded).ok_or_else(|| syntax("invalid \\u escape"))?);
                index += 4;
            }
            'U' => {
                let decoded = decode_hex(chars, index + 1, 8)?;
                value.push(char::from_u32(decoded).ok_or_else(|| syntax("invalid \\U escape"))?);
                index += 8;
            }
            other => {
                // Python preserves unknown escapes (with a deprecation warning).
                value.push('\\');
                value.push(other);
            }
        }
        index += 1;
    }
    Err(syntax("unterminated string literal"))
}

fn decode_hex(chars: &[char], start: usize, len: usize) -> Result<u32, EvalError> {
    if start + len > chars.len() {
        return Err(syntax("truncated escape sequence"));
    }
    let text: String = chars[start..start + len].iter().collect();
    u32::from_str_radix(&text, 16).map_err(|_| syntax("invalid escape sequence"))
}
