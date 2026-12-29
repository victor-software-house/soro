//! Target filter rules (`&&`, `||`, `!`, and parentheses).

use globset::{GlobBuilder, GlobMatcher};

use crate::error::CoreError;

/// Maximum nesting depth allowed for `!` and `(...)` in [`TargetExpr`].
const MAX_EXPR_DEPTH: usize = 64;

/// Maximum token count allowed in one [`TargetExpr`] to bound AST height.
const MAX_EXPR_TOKENS: usize = 512;

/// Repo data tested against a [`TargetExpr`].
#[derive(Debug, Clone, Copy)]
pub struct TargetSubject<'a> {
    /// Repo key in the catalog.
    pub name: &'a str,
    /// Relative checkout path for the repo.
    pub path: &'a str,
    /// Optional group name.
    pub group: Option<&'a str>,
    /// Tags set on the repo.
    pub tags: &'a [String],
}

/// Leaf predicate inside a [`TargetExpr`].
#[derive(Debug, Clone)]
enum Predicate {
    Tag(String),
    Group(String),
    Path(GlobMatcher),
    Name(GlobMatcher),
}

impl Predicate {
    fn matches(&self, subject: &TargetSubject<'_>) -> bool {
        match self {
            Self::Tag(tag) => subject.tags.iter().any(|entry| entry == tag),
            Self::Group(group) => subject.group == Some(group.as_str()),
            Self::Path(glob) => glob.is_match(subject.path),
            Self::Name(glob) => glob.is_match(subject.name),
        }
    }
}

/// Parsed filter rule over tags, groups, paths, and names.
#[derive(Debug, Clone)]
pub enum TargetExpr {
    /// Single leaf matcher.
    Atom(TargetTerm),
    /// Negation (`!expr`).
    Not(Box<Self>),
    /// And rule (`left && right`).
    And(Box<Self>, Box<Self>),
    /// Or rule (`left || right`).
    Or(Box<Self>, Box<Self>),
}

/// Opaque leaf term inside [`TargetExpr::Atom`].
#[derive(Debug, Clone)]
pub struct TargetTerm(Predicate);

impl TargetExpr {
    /// Parses a rule supporting `&&`, `||`, `!`, and `(...)`.
    ///
    /// Bare words match tags (`kernel`). Prefixed terms match `tag:<name>`,
    /// `group:<name>`, `path:<glob>`, and `name:<glob>`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidExpression`] on bad syntax or
    /// [`CoreError::InvalidGlob`] on a bad glob.
    pub fn parse(input: &str) -> Result<Self, CoreError> {
        let tokens = tokenize(input)?;
        if tokens.is_empty() {
            return Err(CoreError::InvalidExpression {
                expr: input.to_owned(),
                offset: 0,
                reason: "expression must not be empty".to_owned(),
            });
        }
        let mut parser = Parser {
            raw: input,
            tokens,
            pos: 0,
        };
        let expr = parser.parse_or(0)?;
        parser.peek().map_or_else(
            || Ok(expr),
            |extra| {
                Err(CoreError::InvalidExpression {
                    expr: input.to_owned(),
                    offset: extra.offset,
                    reason: format!("unexpected token `{}`", extra.lexeme.label()),
                })
            },
        )
    }

    /// Returns `true` when `subject` matches this rule.
    #[must_use]
    pub fn matches(&self, subject: &TargetSubject<'_>) -> bool {
        match self {
            Self::Atom(TargetTerm(pred)) => pred.matches(subject),
            Self::Not(inner) => !inner.matches(subject),
            Self::And(left, right) => left.matches(subject) && right.matches(subject),
            Self::Or(left, right) => left.matches(subject) || right.matches(subject),
        }
    }
}

#[derive(Debug, Clone)]
struct Token {
    offset: usize,
    lexeme: Lexeme,
}

#[derive(Debug, Clone)]
enum Lexeme {
    And,
    Or,
    Not,
    LParen,
    RParen,
    Word(String),
}

impl Lexeme {
    fn label(&self) -> &str {
        match self {
            Self::And => "&&",
            Self::Or => "||",
            Self::Not => "!",
            Self::LParen => "(",
            Self::RParen => ")",
            Self::Word(word) => word,
        }
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, CoreError> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0_usize;
    while let Some(&byte) = bytes.get(index) {
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        match byte {
            b'(' => {
                tokens.push(Token {
                    offset: index,
                    lexeme: Lexeme::LParen,
                });
                index += 1;
            }
            b')' => {
                tokens.push(Token {
                    offset: index,
                    lexeme: Lexeme::RParen,
                });
                index += 1;
            }
            b'!' => {
                tokens.push(Token {
                    offset: index,
                    lexeme: Lexeme::Not,
                });
                index += 1;
            }
            b'&' if bytes.get(index + 1) == Some(&b'&') => {
                tokens.push(Token {
                    offset: index,
                    lexeme: Lexeme::And,
                });
                index += 2;
            }
            b'|' if bytes.get(index + 1) == Some(&b'|') => {
                tokens.push(Token {
                    offset: index,
                    lexeme: Lexeme::Or,
                });
                index += 2;
            }
            b'&' | b'|' => {
                return Err(CoreError::InvalidExpression {
                    expr: input.to_owned(),
                    offset: index,
                    reason: "use `&&` or `||` for boolean operators".to_owned(),
                });
            }
            _ => {
                let start = index;
                let mut class_start: Option<usize> = None;
                while let Some(&ch) = bytes.get(index) {
                    let in_class = class_start.is_some();
                    if ch.is_ascii_whitespace()
                        || matches!(ch, b'(' | b')' | b'&' | b'|')
                        || (ch == b'!' && !in_class)
                    {
                        break;
                    }
                    match (ch, class_start) {
                        (b'[', None) => class_start = Some(index),
                        (b']', Some(open)) => {
                            let negated = matches!(bytes.get(open + 1), Some(b'!' | b'^'));
                            let first = open + 1 + usize::from(negated);
                            if index > first {
                                class_start = None;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                let word = input
                    .get(start..index)
                    .ok_or_else(|| CoreError::InvalidExpression {
                        expr: input.to_owned(),
                        offset: start,
                        reason: "invalid utf-8 word boundary".to_owned(),
                    })?;
                tokens.push(Token {
                    offset: start,
                    lexeme: Lexeme::Word(word.to_owned()),
                });
            }
        }
        if tokens.len() > MAX_EXPR_TOKENS {
            return Err(CoreError::InvalidExpression {
                expr: input.to_owned(),
                offset: index,
                reason: format!("expression exceeds maximum of {MAX_EXPR_TOKENS} tokens"),
            });
        }
    }
    Ok(tokens)
}

struct Parser<'a> {
    raw: &'a str,
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned()?;
        self.pos += 1;
        Some(token)
    }

    fn check_depth(&self, depth: usize, offset: usize) -> Result<usize, CoreError> {
        let next = depth + 1;
        if next > MAX_EXPR_DEPTH {
            return Err(CoreError::InvalidExpression {
                expr: self.raw.to_owned(),
                offset,
                reason: format!("expression nesting exceeds maximum depth of {MAX_EXPR_DEPTH}"),
            });
        }
        Ok(next)
    }

    fn parse_or(&mut self, depth: usize) -> Result<TargetExpr, CoreError> {
        let mut left = self.parse_and(depth)?;
        while matches!(self.peek().map(|tok| &tok.lexeme), Some(Lexeme::Or)) {
            let _ = self.next();
            let right = self.parse_and(depth)?;
            left = TargetExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self, depth: usize) -> Result<TargetExpr, CoreError> {
        let mut left = self.parse_unary(depth)?;
        while matches!(self.peek().map(|tok| &tok.lexeme), Some(Lexeme::And)) {
            let _ = self.next();
            let right = self.parse_unary(depth)?;
            left = TargetExpr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<TargetExpr, CoreError> {
        if let Some(tok) = self.peek()
            && matches!(tok.lexeme, Lexeme::Not)
        {
            let offset = tok.offset;
            let next_depth = self.check_depth(depth, offset)?;
            let _ = self.next();
            let inner = self.parse_unary(next_depth)?;
            return Ok(TargetExpr::Not(Box::new(inner)));
        }
        self.parse_primary(depth)
    }

    fn parse_primary(&mut self, depth: usize) -> Result<TargetExpr, CoreError> {
        let Some(token) = self.next() else {
            return Err(CoreError::InvalidExpression {
                expr: self.raw.to_owned(),
                offset: self.raw.len(),
                reason: "unexpected end of expression".to_owned(),
            });
        };
        match token.lexeme {
            Lexeme::LParen => {
                let next_depth = self.check_depth(depth, token.offset)?;
                let inner = self.parse_or(next_depth)?;
                match self.next() {
                    Some(Token {
                        offset: _,
                        lexeme: Lexeme::RParen,
                    }) => Ok(inner),
                    other => Err(CoreError::InvalidExpression {
                        expr: self.raw.to_owned(),
                        offset: other.map_or(self.raw.len(), |tok| tok.offset),
                        reason: "expected closing `)`".to_owned(),
                    }),
                }
            }
            Lexeme::Word(word) => parse_predicate(self.raw, token.offset, &word)
                .map(|pred| TargetExpr::Atom(TargetTerm(pred))),
            other @ (Lexeme::And | Lexeme::Or | Lexeme::Not | Lexeme::RParen) => {
                Err(CoreError::InvalidExpression {
                    expr: self.raw.to_owned(),
                    offset: token.offset,
                    reason: format!("expected term, found `{}`", other.label()),
                })
            }
        }
    }
}

fn parse_predicate(raw: &str, offset: usize, word: &str) -> Result<Predicate, CoreError> {
    match word.split_once(':') {
        None => Ok(Predicate::Tag(word.to_owned())),
        Some((prefix, "")) => Err(CoreError::InvalidExpression {
            expr: raw.to_owned(),
            offset,
            reason: format!("empty value after `{prefix}:`"),
        }),
        Some(("tag", value)) => Ok(Predicate::Tag(value.to_owned())),
        Some(("group", value)) => Ok(Predicate::Group(value.to_owned())),
        Some(("path", value)) => compile_glob(value).map(Predicate::Path),
        Some(("name", value)) => compile_glob(value).map(Predicate::Name),
        Some((prefix, _)) => Err(CoreError::InvalidExpression {
            expr: raw.to_owned(),
            offset,
            reason: format!("unknown selector `{prefix}:`"),
        }),
    }
}

fn compile_glob(pattern: &str) -> Result<GlobMatcher, CoreError> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|glob| glob.compile_matcher())
        .map_err(|err| CoreError::InvalidGlob {
            pattern: pattern.to_owned(),
            reason: err.to_string(),
        })
}
