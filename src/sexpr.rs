//! A small parser for KiCad's s-expression file format.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Atom(String),
    List(Vec<Node>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "s-expression error at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// Parses one top-level expression, such as a whole `.kicad_sch` file.
pub fn parse(text: &str) -> Result<Node, ParseError> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    p.skip_ws();
    let node = p.node()?;
    p.skip_ws();
    if p.i != p.s.len() {
        return Err(p.err("trailing text after the top-level expression"));
    }
    Ok(node)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err(&self, message: &str) -> ParseError {
        ParseError {
            offset: self.i,
            message: message.to_string(),
        }
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn node(&mut self) -> Result<Node, ParseError> {
        // Iterative to survive deeply nested files without blowing the stack.
        let mut stack: Vec<Vec<Node>> = Vec::new();
        loop {
            self.skip_ws();
            let Some(&c) = self.s.get(self.i) else {
                return Err(self.err("unexpected end of input"));
            };
            let finished = match c {
                b'(' => {
                    self.i += 1;
                    stack.push(Vec::new());
                    None
                }
                b')' => {
                    self.i += 1;
                    let Some(items) = stack.pop() else {
                        return Err(self.err("unbalanced ')'"));
                    };
                    Some(Node::List(items))
                }
                b'"' => Some(Node::Atom(self.quoted()?)),
                _ => Some(Node::Atom(self.bare())),
            };
            if let Some(node) = finished {
                match stack.last_mut() {
                    Some(parent) => parent.push(node),
                    None => return Ok(node),
                }
            }
        }
    }

    fn quoted(&mut self) -> Result<String, ParseError> {
        self.i += 1; // opening quote
        let mut out = Vec::new();
        while let Some(&c) = self.s.get(self.i) {
            self.i += 1;
            match c {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| self.err("invalid UTF-8 in string"))
                }
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else { break };
                    self.i += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        other => other,
                    });
                }
                _ => out.push(c),
            }
        }
        Err(self.err("unterminated string"))
    }

    fn bare(&mut self) -> String {
        let start = self.i;
        while let Some(&c) = self.s.get(self.i) {
            if c.is_ascii_whitespace() || c == b'(' || c == b')' || c == b'"' {
                break;
            }
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.i]).into_owned()
    }
}

impl Node {
    pub fn as_list(&self) -> &[Node] {
        match self {
            Node::List(items) => items,
            Node::Atom(_) => &[],
        }
    }

    pub fn as_atom(&self) -> Option<&str> {
        match self {
            Node::Atom(s) => Some(s),
            Node::List(_) => None,
        }
    }

    /// The first atom of a list, such as `symbol` in `(symbol ...)`.
    pub fn head(&self) -> Option<&str> {
        self.as_list().first().and_then(Node::as_atom)
    }

    pub fn is(&self, name: &str) -> bool {
        self.head() == Some(name)
    }

    /// The `i`th item after the head, as text.
    pub fn arg(&self, i: usize) -> Option<&str> {
        self.as_list().get(i + 1).and_then(Node::as_atom)
    }

    pub fn arg_f64(&self, i: usize) -> Option<f64> {
        self.arg(i).and_then(|s| s.parse().ok())
    }

    /// Child lists named `name`.
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.as_list().iter().filter(move |n| n.is(name))
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.as_list().iter().find(|n| n.is(name))
    }

    /// `(name value)` as text.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.child(name).and_then(|c| c.arg(0))
    }

    /// True for `(name yes)`, or for a bare `name` flag atom in the list.
    pub fn flag(&self, name: &str) -> bool {
        if let Some(c) = self.child(name) {
            return c.arg(0).is_none_or(|v| v == "yes");
        }
        self.as_list()
            .iter()
            .skip(1)
            .any(|n| n.as_atom() == Some(name))
    }

    /// `(property "Key" "Value" ...)` lookup.
    pub fn property(&self, key: &str) -> Option<&str> {
        self.as_list()
            .iter()
            .find(|p| p.is("property") && p.arg(0) == Some(key))
            .and_then(|p| p.arg(1))
    }

    /// `(at x y [angle])`.
    pub fn at(&self) -> Option<(f64, f64, f64)> {
        let at = self.child("at")?;
        Some((at.arg_f64(0)?, at.arg_f64(1)?, at.arg_f64(2).unwrap_or(0.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_lists_and_strings() {
        let n = parse(r#"(kicad_sch (version 2026) (property "Reference" "R\"1") (at 1.5 -2 90) (hide yes) bare)"#)
            .unwrap();
        assert!(n.is("kicad_sch"));
        assert_eq!(n.value("version"), Some("2026"));
        assert_eq!(n.property("Reference"), Some("R\"1"));
        assert_eq!(n.at(), Some((1.5, -2.0, 90.0)));
        assert!(n.flag("hide"));
        assert!(n.flag("bare"));
        assert!(!n.flag("missing"));
    }

    #[test]
    fn rejects_unbalanced_input() {
        assert!(parse("(a (b)").is_err());
        assert!(parse("(a))").is_err());
        assert!(parse("(a \"open)").is_err());
    }

    #[test]
    fn handles_deep_nesting() {
        let depth = 5_000;
        let text = "(".repeat(depth) + &")".repeat(depth);
        assert!(parse(&text).is_ok());
    }
}
