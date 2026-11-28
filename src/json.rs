//! Tiny JSON writer (no serde, in keeping with the zero-dependency original).

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn obj() -> Self {
        J::Obj(Vec::new())
    }

    /// Builder-style field insertion for objects.
    pub fn set(mut self, k: &str, v: impl Into<J>) -> Self {
        if let J::Obj(ref mut fields) = self {
            fields.push((k.to_string(), v.into()));
        }
        self
    }

    pub fn pretty(&self) -> String {
        let mut s = String::new();
        self.write(&mut s, 0);
        s
    }

    fn write(&self, o: &mut String, ind: usize) {
        match self {
            J::Null => o.push_str("null"),
            J::Bool(b) => o.push_str(if *b { "true" } else { "false" }),
            J::Num(n) => o.push_str(&n.to_string()),
            J::Str(s) => quote(s, o),
            J::Arr(v) if v.is_empty() => o.push_str("[]"),
            J::Obj(v) if v.is_empty() => o.push_str("{}"),
            J::Arr(v) => {
                o.push_str("[\n");
                for (i, x) in v.iter().enumerate() {
                    o.push_str(&"  ".repeat(ind + 1));
                    x.write(o, ind + 1);
                    o.push_str(if i + 1 < v.len() { ",\n" } else { "\n" });
                }
                o.push_str(&"  ".repeat(ind));
                o.push(']');
            }
            J::Obj(v) => {
                o.push_str("{\n");
                for (i, (k, x)) in v.iter().enumerate() {
                    o.push_str(&"  ".repeat(ind + 1));
                    quote(k, o);
                    o.push_str(": ");
                    x.write(o, ind + 1);
                    o.push_str(if i + 1 < v.len() { ",\n" } else { "\n" });
                }
                o.push_str(&"  ".repeat(ind));
                o.push('}');
            }
        }
    }
}

fn quote(s: &str, o: &mut String) {
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
}

impl From<bool> for J {
    fn from(v: bool) -> Self {
        J::Bool(v)
    }
}
impl From<i32> for J {
    fn from(v: i32) -> Self {
        J::Num(v as i64)
    }
}
impl From<i64> for J {
    fn from(v: i64) -> Self {
        J::Num(v)
    }
}
impl From<u64> for J {
    fn from(v: u64) -> Self {
        J::Num(v as i64)
    }
}
impl From<usize> for J {
    fn from(v: usize) -> Self {
        J::Num(v as i64)
    }
}
impl From<&str> for J {
    fn from(v: &str) -> Self {
        J::Str(v.to_string())
    }
}
impl From<String> for J {
    fn from(v: String) -> Self {
        J::Str(v)
    }
}
impl<T: Into<J>> From<Option<T>> for J {
    fn from(v: Option<T>) -> Self {
        v.map_or(J::Null, Into::into)
    }
}
impl<T: Into<J>> From<Vec<T>> for J {
    fn from(v: Vec<T>) -> Self {
        J::Arr(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_json() {
        let j = J::obj().set("a", 1i32).set("s", "q\"\n\u{1}").set("n", None::<String>).set("v", vec!["x", "y"]).set("e", Vec::<String>::new());
        assert_eq!(j.pretty(), "{\n  \"a\": 1,\n  \"s\": \"q\\\"\\n\\u0001\",\n  \"n\": null,\n  \"v\": [\n    \"x\",\n    \"y\"\n  ],\n  \"e\": []\n}");
    }
}
