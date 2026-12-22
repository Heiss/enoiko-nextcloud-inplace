//! Reader for Nextcloud's `config/config.php`.
//!
//! Nextcloud writes that file itself with PHP's `var_export`, so it is
//! literals only: strings, numbers, booleans, `NULL` and nested
//! `array (...)`. This reads exactly that (plus `[...]`, `//`, `#` and
//! `/* */`, which people add by hand) and refuses anything else — a value
//! computed by PHP code cannot be known without running PHP.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// Keys as PHP prints them; list indexes become `"0"`, `"1"`, …
    Array(BTreeMap<String, Value>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Array(m) => m.get(key),
            _ => None,
        }
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Value::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// Parse the whole file and return the `$CONFIG` array.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut p = Parser { s: text, at: 0 };
    p.skip();
    if !p.eat("<?php") {
        return Err("does not start with <?php".into());
    }
    p.skip();
    if !p.eat("$CONFIG") {
        return Err(p.error("expected $CONFIG"));
    }
    p.skip();
    if !p.eat("=") {
        return Err(p.error("expected ="));
    }
    let v = p.value(0)?;
    p.skip();
    if !p.eat(";") {
        return Err(p.error("expected ; after $CONFIG"));
    }
    p.skip();
    p.eat("?>");
    p.skip();
    if p.at < p.s.len() {
        return Err(p.error("PHP code after $CONFIG is not supported"));
    }
    match v {
        Value::Array(_) => Ok(v),
        _ => Err("$CONFIG is not an array".into()),
    }
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn rest(&self) -> &str {
        &self.s[self.at..]
    }

    fn error(&self, what: &str) -> String {
        let line = self.s[..self.at].matches('\n').count() + 1;
        // No excerpt: the file holds passwords and this text reaches logs.
        format!("line {line}: {what}")
    }

    fn eat(&mut self, token: &str) -> bool {
        let hit = self
            .rest()
            .get(..token.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(token));
        if hit {
            self.at += token.len();
        }
        hit
    }

    fn skip(&mut self) {
        loop {
            let r = self.rest();
            let trimmed = r.trim_start();
            self.at += r.len() - trimmed.len();
            let r = self.rest();
            if r.starts_with("//") || r.starts_with('#') {
                self.at += r.find('\n').unwrap_or(r.len());
            } else if r.starts_with("/*") {
                self.at += r.find("*/").map_or(r.len(), |i| i + 2);
            } else {
                return;
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > 32 {
            return Err(self.error("arrays nested too deeply"));
        }
        self.skip();
        match self.rest().chars().next() {
            Some('\'') => self.single_quoted().map(Value::Str),
            Some('"') => self.double_quoted().map(Value::Str),
            Some('[') => {
                self.at += 1;
                self.array("]", depth)
            }
            Some(c) if c.is_ascii_digit() || c == '-' || c == '.' => self.number(),
            _ if self.eat("true") => Ok(Value::Bool(true)),
            _ if self.eat("false") => Ok(Value::Bool(false)),
            _ if self.eat("null") => Ok(Value::Null),
            _ if self.eat("array") => {
                self.skip();
                if !self.eat("(") {
                    return Err(self.error("expected ( after array"));
                }
                self.array(")", depth)
            }
            _ => Err(self.error("only literal values are supported here")),
        }
    }

    fn array(&mut self, close: &str, depth: usize) -> Result<Value, String> {
        let mut out = BTreeMap::new();
        let mut next = 0i64;
        loop {
            self.skip();
            if self.eat(close) {
                return Ok(Value::Array(out));
            }
            let first = self.value(depth + 1)?;
            self.skip();
            if self.eat("=>") {
                let key = match first {
                    Value::Str(s) => s,
                    Value::Int(i) => {
                        next = next.max(i.saturating_add(1));
                        i.to_string()
                    }
                    _ => return Err(self.error("unsupported array key")),
                };
                let v = self.value(depth + 1)?;
                out.insert(key, v);
            } else {
                out.insert(next.to_string(), first);
                next += 1;
            }
            self.skip();
            if !self.eat(",") {
                self.skip();
                if self.eat(close) {
                    return Ok(Value::Array(out));
                }
                return Err(self.error("expected , or the end of the array"));
            }
        }
    }

    fn number(&mut self) -> Result<Value, String> {
        let r = self.rest();
        let len = r
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.')))
            .unwrap_or(r.len());
        let text = &r[..len];
        let v = if let Ok(i) = text.parse::<i64>() {
            Value::Int(i)
        } else if let Ok(f) = text.parse::<f64>() {
            Value::Float(f)
        } else {
            return Err(self.error("not a number"));
        };
        self.at += len;
        Ok(v)
    }

    fn single_quoted(&mut self) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = self.rest().char_indices().skip(1);
        while let Some((i, c)) = chars.next() {
            match c {
                '\'' => {
                    self.at += i + 1;
                    return Ok(out);
                }
                '\\' => match chars.next() {
                    Some((_, e @ ('\'' | '\\'))) => out.push(e),
                    Some((_, e)) => {
                        out.push('\\');
                        out.push(e);
                    }
                    None => break,
                },
                _ => out.push(c),
            }
        }
        Err(self.error("unterminated string"))
    }

    fn double_quoted(&mut self) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = self.rest().char_indices().skip(1);
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.at += i + 1;
                    return Ok(out);
                }
                '$' => return Err(self.error("variables in strings are not supported")),
                '\\' => match chars.next() {
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, e @ ('"' | '\\' | '$'))) => out.push(e),
                    _ => return Err(self.error("unsupported escape in a string")),
                },
                _ => out.push(c),
            }
        }
        Err(self.error("unterminated string"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_nextcloud_writes() {
        let v = parse(
            "<?php\n/*\n * WARNING $CONFIG = [];\n */\n$CONFIG = array (\n  'secret' => 'a\\'b\\\\c',\n  \
             'memcache.local' => '\\\\OC\\\\Memcache\\\\APCu',\n  'apps_paths' => \n  array (\n    0 => \n    \
             array (\n      'path' => '/x', 'writable' => false,\n    ),\n  ),\n  'port' => 3306,\n  \
             'none' => NULL,\n  'loglevel' => -1,\n);\n",
        )
        .unwrap();
        assert_eq!(v.str("secret"), Some("a'b\\c"));
        assert_eq!(v.str("memcache.local"), Some("\\OC\\Memcache\\APCu"));
        let path = v.get("apps_paths").and_then(|a| a.get("0")).unwrap();
        assert_eq!(path.str("path"), Some("/x"));
        assert_eq!(path.get("writable"), Some(&Value::Bool(false)));
        assert_eq!(v.get("port"), Some(&Value::Int(3306)));
        assert_eq!(v.get("none"), Some(&Value::Null));
        assert_eq!(v.get("loglevel"), Some(&Value::Int(-1)));
    }

    #[test]
    fn reads_short_arrays_and_hand_written_comments() {
        let v = parse("<?php\n$CONFIG = [ // mine\n 'a' => [1, 2], # x\n \"b\" => \"q\\\"\" ];")
            .unwrap();
        assert_eq!(v.get("a").and_then(|a| a.get("1")), Some(&Value::Int(2)));
        assert_eq!(v.str("b"), Some("q\""));
    }

    #[test]
    fn refuses_php_code_and_never_quotes_the_file() {
        // A computed value silently read as something else would point the
        // importer at the wrong database; and the error text is logged.
        for text in [
            "<?php\n$CONFIG = array('dbpassword' => getenv('hunter2'));",
            "<?php\n$CONFIG = array('dbpassword' => 'hunter2' . 'x');",
            "<?php\n$CONFIG = array('dbpassword' => 'hunter2'",
            "<?php\n$CONFIG = array('dbpassword' => 'hunter2'); $CONFIG['x'] = 1;",
        ] {
            let e = parse(text).unwrap_err();
            assert!(!e.contains("hunter2"), "{e}");
        }
    }
}
