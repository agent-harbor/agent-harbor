// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tiny `only_if` DSL for per-stage gating.
//!
//! Grammar (per `specs/Public/Project-VM-Recipes.md §"[[stage]]"`):
//!
//! ```text
//! expr       := or
//! or         := and ( '||' and )*
//! and        := unary ( '&&' unary )*
//! unary      := '!' unary | atom
//! atom       := '(' expr ')' | comparison
//! comparison := identifier '==' string-literal
//! identifier := 'platform' | 'family' | 'arch' | 'backend'
//! ```
//!
//! Identifiers resolve from a [`Context`] that the driver supplies
//! based on the resolved base family + host arch + selected backend.

use std::fmt;

/// The evaluation context for an `only_if` expression.
///
/// Identifier values come from the spec:
/// - `platform`: `"macos" | "linux" | "windows"`
/// - `family`: the active `base.family` (e.g. `"macos-tahoe"`)
/// - `arch`: `"aarch64" | "x86_64"`
/// - `backend`: `"tart" | "lima" | "qemu" | "kubevirt"`
#[derive(Clone, Debug)]
pub struct Context {
    /// `"macos" | "linux" | "windows"`.
    pub platform: String,
    /// The active `base.family`.
    pub family: String,
    /// `"aarch64" | "x86_64"`.
    pub arch: String,
    /// Backend identifier (`"tart"`, `"lima"`, ...).
    pub backend: String,
}

impl Context {
    /// Look up an identifier's value as a string.
    pub fn lookup(&self, name: &str) -> Option<&str> {
        match name {
            "platform" => Some(&self.platform),
            "family" => Some(&self.family),
            "arch" => Some(&self.arch),
            "backend" => Some(&self.backend),
            _ => None,
        }
    }
}

/// A parsed `only_if` expression.
#[derive(Clone, Debug)]
pub enum Expr {
    /// `<ident> == "string"`
    Eq(String, String),
    /// `lhs && rhs`
    And(Box<Expr>, Box<Expr>),
    /// `lhs || rhs`
    Or(Box<Expr>, Box<Expr>),
    /// `!inner`
    Not(Box<Expr>),
    /// Literal `true` (used as the parsed form of `omitted only_if`).
    True,
}

/// Errors returned by the DSL parser / evaluator.
#[derive(thiserror::Error, Debug)]
pub enum ExprError {
    /// Generic parse error with a position hint.
    #[error("parse error at position {pos}: {msg}")]
    Parse {
        /// Byte offset into the source string.
        pos: usize,
        /// Human-readable message.
        msg: String,
    },

    /// Unknown identifier (not in the spec's allowed set).
    #[error("unknown identifier '{0}'; valid: platform, family, arch, backend")]
    UnknownIdentifier(String),
}

impl Expr {
    /// Parse an `only_if` source string into an [`Expr`].
    pub fn parse(src: &str) -> Result<Expr, ExprError> {
        let mut parser = Parser::new(src);
        let expr = parser.parse_or()?;
        parser.skip_ws();
        if parser.pos < parser.src.len() {
            return Err(ExprError::Parse {
                pos: parser.pos,
                msg: format!("unexpected trailing input: {:?}", &parser.src[parser.pos..]),
            });
        }
        Ok(expr)
    }

    /// Evaluate the expression against a [`Context`].
    pub fn evaluate(&self, ctx: &Context) -> Result<bool, ExprError> {
        match self {
            Expr::True => Ok(true),
            Expr::Eq(ident, lit) => {
                let val =
                    ctx.lookup(ident).ok_or_else(|| ExprError::UnknownIdentifier(ident.clone()))?;
                Ok(val == lit.as_str())
            }
            Expr::And(a, b) => Ok(a.evaluate(ctx)? && b.evaluate(ctx)?),
            Expr::Or(a, b) => Ok(a.evaluate(ctx)? || b.evaluate(ctx)?),
            Expr::Not(inner) => Ok(!inner.evaluate(ctx)?),
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::True => write!(f, "true"),
            Expr::Eq(id, lit) => write!(f, "{id} == {lit:?}"),
            Expr::And(a, b) => write!(f, "({a} && {b})"),
            Expr::Or(a, b) => write!(f, "({a} || {b})"),
            Expr::Not(inner) => write!(f, "!({inner})"),
        }
    }
}

// ---------------------------------------------------------------------------
// Recursive-descent parser
// ---------------------------------------------------------------------------

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() {
            let ch = self.src.as_bytes()[self.pos];
            if ch == b' ' || ch == b'\t' || ch == b'\n' || ch == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn try_consume(&mut self, lit: &str) -> bool {
        self.skip_ws();
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn err(&self, msg: impl Into<String>) -> ExprError {
        ExprError::Parse {
            pos: self.pos,
            msg: msg.into(),
        }
    }

    fn parse_or(&mut self) -> Result<Expr, ExprError> {
        let mut left = self.parse_and()?;
        loop {
            self.skip_ws();
            if self.try_consume("||") {
                let right = self.parse_and()?;
                left = Expr::Or(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, ExprError> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_ws();
            if self.try_consume("&&") {
                let right = self.parse_unary()?;
                left = Expr::And(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, ExprError> {
        self.skip_ws();
        if self.try_consume("!") {
            let inner = self.parse_unary()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<Expr, ExprError> {
        self.skip_ws();
        if self.try_consume("(") {
            let inner = self.parse_or()?;
            self.skip_ws();
            if !self.try_consume(")") {
                return Err(self.err("expected ')'"));
            }
            return Ok(inner);
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Expr, ExprError> {
        self.skip_ws();
        let ident_start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_lowercase() || ch.is_ascii_uppercase() || ch == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == ident_start {
            return Err(self.err("expected identifier"));
        }
        let ident = self.src[ident_start..self.pos].to_string();
        if !matches!(ident.as_str(), "platform" | "family" | "arch" | "backend") {
            return Err(ExprError::UnknownIdentifier(ident));
        }

        self.skip_ws();
        if !self.try_consume("==") {
            return Err(self.err("expected '==' after identifier"));
        }
        self.skip_ws();
        if !self.try_consume("\"") {
            return Err(self.err("expected '\"'-quoted string literal"));
        }
        // Read until next unescaped quote. The DSL is intentionally simple
        // — only `\\` and `\"` escapes are recognised.
        let mut lit = String::new();
        loop {
            let Some(ch) = self.peek() else {
                return Err(self.err("unterminated string literal"));
            };
            if ch == b'"' {
                self.pos += 1;
                break;
            }
            if ch == b'\\' {
                self.pos += 1;
                match self.peek() {
                    Some(b'"') => {
                        lit.push('"');
                        self.pos += 1;
                    }
                    Some(b'\\') => {
                        lit.push('\\');
                        self.pos += 1;
                    }
                    Some(other) => {
                        return Err(self.err(format!("invalid escape '\\{}'", char::from(other))));
                    }
                    None => return Err(self.err("unterminated escape in string literal")),
                }
                continue;
            }
            lit.push(char::from(ch));
            self.pos += 1;
        }

        Ok(Expr::Eq(ident, lit))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_macos() -> Context {
        Context {
            platform: "macos".into(),
            family: "macos-tahoe".into(),
            arch: "aarch64".into(),
            backend: "tart".into(),
        }
    }

    fn ctx_linux() -> Context {
        Context {
            platform: "linux".into(),
            family: "linux-ubuntu-24.04".into(),
            arch: "x86_64".into(),
            backend: "qemu".into(),
        }
    }

    #[test]
    fn parses_simple_equality() {
        let e = Expr::parse(r#"platform == "macos""#).unwrap();
        assert!(e.evaluate(&ctx_macos()).unwrap());
        assert!(!e.evaluate(&ctx_linux()).unwrap());
    }

    #[test]
    fn parses_and_or_with_precedence() {
        let e = Expr::parse(r#"platform == "macos" && arch == "aarch64" && backend == "tart""#)
            .unwrap();
        assert!(e.evaluate(&ctx_macos()).unwrap());
        assert!(!e.evaluate(&ctx_linux()).unwrap());

        let e2 = Expr::parse(r#"platform == "macos" || platform == "linux""#).unwrap();
        assert!(e2.evaluate(&ctx_macos()).unwrap());
        assert!(e2.evaluate(&ctx_linux()).unwrap());
    }

    #[test]
    fn parses_parens_and_not() {
        let e = Expr::parse(r#"!(platform == "macos")"#).unwrap();
        assert!(!e.evaluate(&ctx_macos()).unwrap());
        assert!(e.evaluate(&ctx_linux()).unwrap());

        // and binds tighter than or
        let e2 = Expr::parse(r#"platform == "linux" || (arch == "aarch64" && backend == "tart")"#)
            .unwrap();
        assert!(e2.evaluate(&ctx_macos()).unwrap());
        assert!(e2.evaluate(&ctx_linux()).unwrap());
    }

    #[test]
    fn rejects_unknown_identifier() {
        let err = Expr::parse(r#"os == "macos""#).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("os"), "got: {msg}");
    }

    #[test]
    fn rejects_trailing_garbage() {
        let err = Expr::parse(r#"platform == "macos" extra"#).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("trailing"), "got: {msg}");
    }
}
