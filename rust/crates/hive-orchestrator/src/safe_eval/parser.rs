//! Recursive-descent parser for the whitelisted expression grammar.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py` (it relies on
//! Python's `ast` and rejects every node without an explicit visitor). This
//! parser builds the same expression subset; unsupported syntax is rejected
//! with the upstream error text (ADR-006, R-019).

use super::error::EvalError;
use super::lexer::{Token, lex};
use super::value::Value;

/// Maximum syntactic nesting depth.
///
/// `Parity-exempt`: Python hits `RecursionError` around 1000 frames; this bound
/// is deliberately lower so an untrusted expression cannot exhaust the native
/// stack. Every parenthesis/collection/call adds one or two depth units.
pub(crate) const MAX_NESTING_DEPTH: usize = 64;

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mult,
    Div,
    FloorDiv,
    Mod,
    Pow,
    LShift,
    RShift,
    BitOr,
    BitXor,
    BitAnd,
}

impl BinOp {
    pub(crate) fn python_name(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Sub => "Sub",
            Self::Mult => "Mult",
            Self::Div => "Div",
            Self::FloorDiv => "FloorDiv",
            Self::Mod => "Mod",
            Self::Pow => "Pow",
            Self::LShift => "LShift",
            Self::RShift => "RShift",
            Self::BitOr => "BitOr",
            Self::BitXor => "BitXor",
            Self::BitAnd => "BitAnd",
        }
    }

    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mult => "*",
            Self::Div => "/",
            Self::FloorDiv => "//",
            Self::Mod => "%",
            Self::Pow => "**",
            Self::LShift => "<<",
            Self::RShift => ">>",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::BitAnd => "&",
        }
    }
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Neg,
    Pos,
    Invert,
    Not,
}

/// Boolean operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoolOp {
    And,
    Or,
}

/// Comparison operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
    Is,
    IsNot,
    In,
    NotIn,
}

impl CmpOp {
    #[allow(dead_code)]
    pub(crate) fn python_name(self) -> &'static str {
        match self {
            Self::Eq => "Eq",
            Self::NotEq => "NotEq",
            Self::Lt => "Lt",
            Self::LtE => "LtE",
            Self::Gt => "Gt",
            Self::GtE => "GtE",
            Self::Is => "Is",
            Self::IsNot => "IsNot",
            Self::In => "In",
            Self::NotIn => "NotIn",
        }
    }
}

/// Expression tree node.
#[derive(Debug, Clone)]
pub(crate) enum Node {
    Constant(Value),
    Name(String),
    List(Vec<Node>),
    Tuple(Vec<Node>),
    Dict(Vec<(Node, Node)>),
    Binary {
        op: BinOp,
        left: Box<Node>,
        right: Box<Node>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Node>,
    },
    Bool {
        op: BoolOp,
        values: Vec<Node>,
    },
    Compare {
        left: Box<Node>,
        ops: Vec<CmpOp>,
        comparators: Vec<Node>,
    },
    Conditional {
        test: Box<Node>,
        body: Box<Node>,
        alternate: Box<Node>,
    },
    Subscript {
        value: Box<Node>,
        index: Box<Node>,
    },
    Attribute {
        value: Box<Node>,
        attr: String,
    },
    Call {
        function: Box<Node>,
        arguments: Vec<Node>,
        keywords: Vec<(String, Node)>,
    },
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    depth: usize,
}

/// Parse `source` into an expression tree.
pub(crate) fn parse(source: &str) -> Result<Node, EvalError> {
    let tokens = lex(source)?;
    let mut parser = Parser {
        tokens,
        position: 0,
        depth: 0,
    };
    let node = parser.parse_conditional()?;
    if !matches!(parser.peek(), Token::Eof) {
        return Err(parser.syntax_error(&format!("unexpected {}", parser.peek().describe())));
    }
    Ok(node)
}

impl Parser {
    fn peek(&self) -> &Token {
        // INFALLIBLE: the lexer always terminates the token stream with `Eof`.
        self.tokens.get(self.position).unwrap_or(&Token::Eof)
    }

    fn peek_at(&self, offset: usize) -> &Token {
        // INFALLIBLE: the lexer always terminates the token stream with `Eof`.
        self.tokens
            .get(self.position + offset)
            .unwrap_or(&Token::Eof)
    }

    fn advance(&mut self) -> Token {
        let token = self.peek().clone();
        if self.position < self.tokens.len().saturating_sub(1) {
            self.position += 1;
        }
        token
    }

    fn is_op(&self, expected: &str) -> bool {
        matches!(self.peek(), Token::Op(op) if *op == expected)
    }

    fn match_op(&mut self, expected: &str) -> bool {
        if self.is_op(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_op(&mut self, expected: &str) -> Result<(), EvalError> {
        if self.match_op(expected) {
            Ok(())
        } else {
            Err(self.syntax_error(&format!("expected '{expected}'")))
        }
    }

    fn is_name(&self, expected: &str) -> bool {
        matches!(self.peek(), Token::Name(name) if name == expected)
    }

    fn syntax_error(&self, detail: &str) -> EvalError {
        EvalError::SyntaxError(format!("Invalid syntax in expression: {detail}"))
    }

    fn with_depth<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, EvalError>,
    ) -> Result<T, EvalError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(EvalError::ValueError(format!(
                "safe_eval expression nesting exceeds {MAX_NESTING_DEPTH}"
            )));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    // --- Precedence ladder -------------------------------------------------

    fn parse_conditional(&mut self) -> Result<Node, EvalError> {
        self.with_depth(|parser| {
            let body = parser.parse_or()?;
            if !parser.is_name("if") {
                return Ok(body);
            }
            parser.advance();
            let test = parser.parse_or()?;
            if !parser.is_name("else") {
                return Err(parser.syntax_error("expected 'else'"));
            }
            parser.advance();
            let alternate = parser.parse_conditional()?;
            Ok(Node::Conditional {
                test: Box::new(test),
                body: Box::new(body),
                alternate: Box::new(alternate),
            })
        })
    }

    fn parse_or(&mut self) -> Result<Node, EvalError> {
        let first = self.parse_and()?;
        let mut values = vec![first];
        while self.is_name("or") {
            self.advance();
            values.push(self.parse_and()?);
        }
        if values.len() == 1 {
            // INFALLIBLE: guarded by the length check above.
            Ok(values.pop().unwrap_or(Node::Constant(Value::None)))
        } else {
            Ok(Node::Bool {
                op: BoolOp::Or,
                values,
            })
        }
    }

    fn parse_and(&mut self) -> Result<Node, EvalError> {
        let first = self.parse_not()?;
        let mut values = vec![first];
        while self.is_name("and") {
            self.advance();
            values.push(self.parse_not()?);
        }
        if values.len() == 1 {
            Ok(values.pop().unwrap_or(Node::Constant(Value::None)))
        } else {
            Ok(Node::Bool {
                op: BoolOp::And,
                values,
            })
        }
    }

    fn parse_not(&mut self) -> Result<Node, EvalError> {
        if self.is_name("not") {
            self.advance();
            let operand = self.with_depth(Self::parse_not)?;
            return Ok(Node::Unary {
                op: UnaryOp::Not,
                operand: Box::new(operand),
            });
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Node, EvalError> {
        let left = self.parse_bit_or()?;
        let mut ops = Vec::new();
        let mut comparators = Vec::new();
        while let Some(op) = self.comparison_operator() {
            comparators.push(self.parse_bit_or()?);
            ops.push(op);
        }
        if ops.is_empty() {
            Ok(left)
        } else {
            Ok(Node::Compare {
                left: Box::new(left),
                ops,
                comparators,
            })
        }
    }

    fn comparison_operator(&mut self) -> Option<CmpOp> {
        if let Token::Op(op) = self.peek() {
            let mapped = match *op {
                "<" => Some(CmpOp::Lt),
                ">" => Some(CmpOp::Gt),
                "<=" => Some(CmpOp::LtE),
                ">=" => Some(CmpOp::GtE),
                "==" => Some(CmpOp::Eq),
                "!=" => Some(CmpOp::NotEq),
                _ => None,
            };
            if let Some(mapped) = mapped {
                self.advance();
                return Some(mapped);
            }
            return None;
        }
        if !matches!(self.peek(), Token::Name(_)) {
            return None;
        }
        if self.is_name("in") {
            self.advance();
            return Some(CmpOp::In);
        }
        if self.is_name("is") {
            self.advance();
            if self.is_name("not") {
                self.advance();
                return Some(CmpOp::IsNot);
            }
            return Some(CmpOp::Is);
        }
        if self.is_name("not") && matches!(self.peek_at(1), Token::Name(name) if name == "in") {
            self.advance();
            self.advance();
            return Some(CmpOp::NotIn);
        }
        None
    }

    fn parse_bit_or(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(Self::parse_bit_xor, &[("|", BinOp::BitOr)])
    }

    fn parse_bit_xor(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(Self::parse_bit_and, &[("^", BinOp::BitXor)])
    }

    fn parse_bit_and(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(Self::parse_shift, &[("&", BinOp::BitAnd)])
    }

    fn parse_shift(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(
            Self::parse_additive,
            &[("<<", BinOp::LShift), (">>", BinOp::RShift)],
        )
    }

    fn parse_additive(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(
            Self::parse_multiplicative,
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
        )
    }

    fn parse_multiplicative(&mut self) -> Result<Node, EvalError> {
        self.parse_binary_level(
            Self::parse_factor,
            &[
                ("*", BinOp::Mult),
                ("/", BinOp::Div),
                ("//", BinOp::FloorDiv),
                ("%", BinOp::Mod),
            ],
        )
    }

    fn parse_binary_level(
        &mut self,
        next: fn(&mut Self) -> Result<Node, EvalError>,
        operators: &[(&str, BinOp)],
    ) -> Result<Node, EvalError> {
        let mut left = next(self)?;
        while let Token::Op(token) = self.peek() {
            let Some((_, op)) = operators.iter().find(|(symbol, _)| symbol == token) else {
                break;
            };
            let op = *op;
            self.advance();
            let right = next(self)?;
            left = Node::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<Node, EvalError> {
        if let Token::Op(op) = self.peek() {
            let unary = match *op {
                "-" => Some(UnaryOp::Neg),
                "+" => Some(UnaryOp::Pos),
                "~" => Some(UnaryOp::Invert),
                _ => None,
            };
            if let Some(unary) = unary {
                self.advance();
                let operand = self.with_depth(Self::parse_factor)?;
                return Ok(Node::Unary {
                    op: unary,
                    operand: Box::new(operand),
                });
            }
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<Node, EvalError> {
        let base = self.parse_atom_expression()?;
        if !self.match_op("**") {
            return Ok(base);
        }
        let exponent = self.parse_factor()?;
        Ok(Node::Binary {
            op: BinOp::Pow,
            left: Box::new(base),
            right: Box::new(exponent),
        })
    }

    // --- Atoms and trailers -------------------------------------------------

    fn parse_atom_expression(&mut self) -> Result<Node, EvalError> {
        let mut node = self.parse_atom()?;
        loop {
            if self.is_op("(") {
                node = self.with_depth(|parser| parser.parse_call(node))?;
            } else if self.is_op("[") {
                node = self.with_depth(|parser| parser.parse_subscript(node))?;
            } else if self.is_op(".") {
                self.advance();
                let Token::Name(attr) = self.peek().clone() else {
                    return Err(self.syntax_error("expected attribute name"));
                };
                self.advance();
                node = Node::Attribute {
                    value: Box::new(node),
                    attr,
                };
            } else {
                return Ok(node);
            }
        }
    }

    fn parse_call(&mut self, function: Node) -> Result<Node, EvalError> {
        self.expect_op("(")?;
        let mut call = Node::Call {
            function: Box::new(function),
            arguments: Vec::new(),
            keywords: Vec::new(),
        };
        let Node::Call {
            arguments,
            keywords,
            ..
        } = &mut call
        else {
            // INFALLIBLE: `call` is constructed just above.
            return Err(self.syntax_error("internal call construction failure"));
        };
        if self.match_op(")") {
            return Ok(call);
        }
        loop {
            if self.is_op("*") || self.is_op("**") {
                return Err(EvalError::ValueError(
                    "Use of Starred is not allowed".to_owned(),
                ));
            }
            let keyword = match (self.peek().clone(), self.peek_at(1).clone()) {
                (Token::Name(name), Token::Op("=")) => Some(name),
                _ => None,
            };
            if let Some(name) = keyword {
                if keywords.iter().any(|(existing, _)| existing == &name) {
                    return Err(self.syntax_error(&format!("keyword argument repeated: {name}")));
                }
                self.advance();
                self.advance();
                let value = self.parse_conditional()?;
                keywords.push((name, value));
            } else {
                if !keywords.is_empty() {
                    return Err(self.syntax_error("positional argument follows keyword argument"));
                }
                let argument = self.parse_conditional()?;
                if self.is_name("for") {
                    return Err(EvalError::ValueError(
                        "Use of GeneratorExp is not allowed".to_owned(),
                    ));
                }
                arguments.push(argument);
            }
            if self.match_op(",") {
                if self.match_op(")") {
                    return Ok(call);
                }
                continue;
            }
            if self.match_op(")") {
                return Ok(call);
            }
            return Err(self.syntax_error("expected ',' or ')' in call"));
        }
    }

    fn parse_subscript(&mut self, value: Node) -> Result<Node, EvalError> {
        self.expect_op("[")?;
        let index = self.parse_conditional()?;
        if self.is_op(":") {
            return Err(EvalError::ValueError(
                "Use of Slice is not allowed".to_owned(),
            ));
        }
        self.expect_op("]")?;
        Ok(Node::Subscript {
            value: Box::new(value),
            index: Box::new(index),
        })
    }

    fn parse_atom(&mut self) -> Result<Node, EvalError> {
        match self.peek().clone() {
            Token::Int(value) => {
                self.advance();
                Ok(Node::Constant(Value::Int(value)))
            }
            Token::Float(value) => {
                self.advance();
                Ok(Node::Constant(Value::Float(value)))
            }
            Token::Str(mut value) => {
                self.advance();
                // Adjacent string literals concatenate, as in Python.
                while let Token::Str(next) = self.peek() {
                    value.push_str(next);
                    self.advance();
                }
                Ok(Node::Constant(Value::Str(value)))
            }
            Token::Name(name) => match name.as_str() {
                "True" => {
                    self.advance();
                    Ok(Node::Constant(Value::Bool(true)))
                }
                "False" => {
                    self.advance();
                    Ok(Node::Constant(Value::Bool(false)))
                }
                "None" => {
                    self.advance();
                    Ok(Node::Constant(Value::None))
                }
                "lambda" => Err(EvalError::ValueError(
                    "Use of Lambda is not allowed".to_owned(),
                )),
                "and" | "or" | "not" | "if" | "else" | "in" | "is" | "for" => {
                    Err(self.syntax_error(&format!("unexpected keyword '{name}'")))
                }
                _ => {
                    self.advance();
                    Ok(Node::Name(name))
                }
            },
            Token::Op("(") => self.with_depth(Self::parse_parenthesized),
            Token::Op("[") => self.with_depth(Self::parse_list_literal),
            Token::Op("{") => self.with_depth(Self::parse_dict_or_set_literal),
            other => Err(self.syntax_error(&format!("unexpected {}", other.describe()))),
        }
    }

    fn parse_parenthesized(&mut self) -> Result<Node, EvalError> {
        self.expect_op("(")?;
        if self.match_op(")") {
            return Ok(Node::Tuple(Vec::new()));
        }
        let first = self.parse_conditional()?;
        if self.is_name("for") {
            return Err(EvalError::ValueError(
                "Use of GeneratorExp is not allowed".to_owned(),
            ));
        }
        if self.match_op(")") {
            return Ok(first);
        }
        if !self.match_op(",") {
            return Err(self.syntax_error("expected ')'"));
        }
        let mut elements = vec![first];
        loop {
            if self.match_op(")") {
                return Ok(Node::Tuple(elements));
            }
            elements.push(self.parse_conditional()?);
            if self.is_name("for") {
                return Err(EvalError::ValueError(
                    "Use of GeneratorExp is not allowed".to_owned(),
                ));
            }
            if self.match_op(",") {
                continue;
            }
            if self.match_op(")") {
                return Ok(Node::Tuple(elements));
            }
            return Err(self.syntax_error("expected ',' or ')'"));
        }
    }

    fn parse_list_literal(&mut self) -> Result<Node, EvalError> {
        self.expect_op("[")?;
        if self.match_op("]") {
            return Ok(Node::List(Vec::new()));
        }
        let first = self.parse_conditional()?;
        if self.is_name("for") {
            return Err(EvalError::ValueError(
                "Use of ListComp is not allowed".to_owned(),
            ));
        }
        let mut elements = vec![first];
        loop {
            if !self.match_op(",") {
                break;
            }
            if self.match_op("]") {
                return Ok(Node::List(elements));
            }
            elements.push(self.parse_conditional()?);
            if self.is_name("for") {
                return Err(EvalError::ValueError(
                    "Use of ListComp is not allowed".to_owned(),
                ));
            }
        }
        self.expect_op("]")?;
        Ok(Node::List(elements))
    }

    fn parse_dict_or_set_literal(&mut self) -> Result<Node, EvalError> {
        self.expect_op("{")?;
        if self.match_op("}") {
            return Ok(Node::Dict(Vec::new()));
        }
        let first = self.parse_conditional()?;
        if self.match_op(":") {
            let value = self.parse_conditional()?;
            if self.is_name("for") {
                return Err(EvalError::ValueError(
                    "Use of DictComp is not allowed".to_owned(),
                ));
            }
            let mut entries = vec![(first, value)];
            while self.match_op(",") {
                if self.match_op("}") {
                    return Ok(Node::Dict(entries));
                }
                let key = self.parse_conditional()?;
                self.expect_op(":")?;
                let value = self.parse_conditional()?;
                if self.is_name("for") {
                    return Err(EvalError::ValueError(
                        "Use of DictComp is not allowed".to_owned(),
                    ));
                }
                entries.push((key, value));
            }
            self.expect_op("}")?;
            return Ok(Node::Dict(entries));
        }
        if self.is_name("for") {
            return Err(EvalError::ValueError(
                "Use of SetComp is not allowed".to_owned(),
            ));
        }
        // Upstream has no `visit_Set`, so a set literal is rejected by
        // `generic_visit` with exactly this message.
        Err(EvalError::ValueError(
            "Use of Set is not allowed".to_owned(),
        ))
    }
}
