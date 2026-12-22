use std::collections::BTreeMap;
use std::fmt;

/// A bencoded value. Dictionary keys are raw bytes kept in a `BTreeMap`, so
/// re-encoding always sorts keys the way the JS `bencode` package does
/// (lexicographic byte order for the ASCII keys torrent metainfo uses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    Integer(i64),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Dict(BTreeMap<Vec<u8>, Value>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BencodeError {
    offset: usize,
    kind: BencodeErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BencodeErrorKind {
    UnexpectedEnd,
    InvalidSyntax(&'static str),
    DepthExceeded,
    TrailingData,
}

impl fmt::Display for BencodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            BencodeErrorKind::UnexpectedEnd => {
                write!(f, "unexpected end of bencoded data at byte {}", self.offset)
            }
            BencodeErrorKind::InvalidSyntax(reason) => {
                write!(f, "invalid bencode at byte {}: {reason}", self.offset)
            }
            BencodeErrorKind::DepthExceeded => write!(f, "bencode nesting limit exceeded"),
            BencodeErrorKind::TrailingData => {
                write!(
                    f,
                    "trailing bytes after bencoded value at byte {}",
                    self.offset
                )
            }
        }
    }
}

impl std::error::Error for BencodeError {}

impl Value {
    pub(crate) fn dict(entries: impl IntoIterator<Item = (impl Into<Vec<u8>>, Value)>) -> Value {
        let mut map = BTreeMap::new();
        for (key, value) in entries {
            map.insert(key.into(), value);
        }
        Value::Dict(map)
    }

    pub(crate) fn string(text: impl Into<Vec<u8>>) -> Value {
        Value::Bytes(text.into())
    }

    pub(crate) fn as_dict(&self) -> Option<&BTreeMap<Vec<u8>, Value>> {
        match self {
            Value::Dict(map) => Some(map),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub(crate) fn as_integer(&self) -> Option<i64> {
        match self {
            Value::Integer(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    /// JS `Buffer.toString()` replacement semantics.
    pub(crate) fn as_lossy_string(&self) -> Option<String> {
        self.as_bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }
}

const MAX_DEPTH: usize = 128;

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn error(&self, kind: BencodeErrorKind) -> BencodeError {
        BencodeError {
            offset: self.pos,
            kind,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, BencodeError> {
        if depth > MAX_DEPTH {
            return Err(self.error(BencodeErrorKind::DepthExceeded));
        }
        match self
            .peek()
            .ok_or_else(|| self.error(BencodeErrorKind::UnexpectedEnd))?
        {
            b'd' => self.parse_dict(depth),
            b'l' => self.parse_list(depth),
            b'i' => self.parse_integer(),
            b'0'..=b'9' => self.parse_bytes(),
            _ => Err(self.error(BencodeErrorKind::InvalidSyntax("unexpected token"))),
        }
    }

    fn parse_integer(&mut self) -> Result<Value, BencodeError> {
        self.pos += 1;
        let start = self.pos;
        let end = match self.input[start..].iter().position(|&b| b == b'e') {
            Some(rel) => start + rel,
            None => return Err(self.error(BencodeErrorKind::UnexpectedEnd)),
        };
        let text = match std::str::from_utf8(&self.input[start..end]) {
            Ok(text) => text,
            Err(error) => {
                let _ = error;
                return Err(self.error(BencodeErrorKind::InvalidSyntax("non-utf8 integer")));
            }
        };
        if text.is_empty() {
            return Err(self.error(BencodeErrorKind::InvalidSyntax("empty integer")));
        }
        let parsed = match text.parse::<i64>() {
            Ok(parsed) => parsed,
            Err(error) => {
                let _ = error;
                return Err(self.error(BencodeErrorKind::InvalidSyntax("bad integer")));
            }
        };
        self.pos = end + 1;
        Ok(Value::Integer(parsed))
    }

    fn parse_bytes(&mut self) -> Result<Value, BencodeError> {
        let start = self.pos;
        let colon = match self.input[start..].iter().position(|&b| b == b':') {
            Some(rel) => start + rel,
            None => return Err(self.error(BencodeErrorKind::UnexpectedEnd)),
        };
        let len_text = match std::str::from_utf8(&self.input[start..colon]) {
            Ok(text) => text,
            Err(error) => {
                let _ = error;
                return Err(self.error(BencodeErrorKind::InvalidSyntax("bad length")));
            }
        };
        let len = match len_text.parse::<usize>() {
            Ok(len) => len,
            Err(error) => {
                let _ = error;
                return Err(self.error(BencodeErrorKind::InvalidSyntax("bad string length")));
            }
        };
        let data_start = colon + 1;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| self.error(BencodeErrorKind::InvalidSyntax("length overflow")))?;
        if data_end > self.input.len() {
            return Err(self.error(BencodeErrorKind::UnexpectedEnd));
        }
        self.pos = data_end;
        Ok(Value::Bytes(self.input[data_start..data_end].to_vec()))
    }

    fn parse_list(&mut self, depth: usize) -> Result<Value, BencodeError> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            match self.peek() {
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(Value::List(items));
                }
                Some(_) => items.push(self.parse_value(depth + 1)?),
                None => return Err(self.error(BencodeErrorKind::UnexpectedEnd)),
            }
        }
    }

    fn parse_dict(&mut self, depth: usize) -> Result<Value, BencodeError> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        loop {
            match self.peek() {
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(Value::Dict(map));
                }
                Some(b'0'..=b'9') => {
                    let key = match self.parse_bytes()? {
                        Value::Bytes(bytes) => bytes,
                        _ => return Err(self.error(BencodeErrorKind::InvalidSyntax("dict key"))),
                    };
                    let value = self.parse_value(depth + 1)?;
                    map.insert(key, value);
                }
                Some(_) => {
                    return Err(self.error(BencodeErrorKind::InvalidSyntax(
                        "dictionary key must be a string",
                    )));
                }
                None => return Err(self.error(BencodeErrorKind::UnexpectedEnd)),
            }
        }
    }
}

/// Parse a bencoded document, rejecting trailing bytes.
pub(crate) fn decode(input: &[u8]) -> Result<Value, BencodeError> {
    let mut parser = Parser { input, pos: 0 };
    let value = parser.parse_value(0)?;
    if parser.pos != input.len() {
        return Err(parser.error(BencodeErrorKind::TrailingData));
    }
    Ok(value)
}

pub(crate) fn encode_into(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Integer(n) => {
            out.push(b'i');
            out.extend_from_slice(n.to_string().as_bytes());
            out.push(b'e');
        }
        Value::Bytes(bytes) => {
            out.extend_from_slice(bytes.len().to_string().as_bytes());
            out.push(b':');
            out.extend_from_slice(bytes);
        }
        Value::List(items) => {
            out.push(b'l');
            for item in items {
                encode_into(item, out);
            }
            out.push(b'e');
        }
        Value::Dict(map) => {
            out.push(b'd');
            for (key, value) in map {
                out.extend_from_slice(key.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(key);
                encode_into(value, out);
            }
            out.push(b'e');
        }
    }
}

pub(crate) fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(value, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_nested_values() {
        let source = Value::dict([
            ("announce", Value::string("http://tracker.example/announce")),
            (
                "info",
                Value::dict([
                    ("length", Value::Integer(42)),
                    ("name", Value::string("a.txt")),
                ]),
            ),
            (
                "list",
                Value::List(vec![Value::Integer(1), Value::string("x")]),
            ),
        ]);
        let bytes = encode(&source);
        assert!(
            bytes.starts_with(b"d8:announce31:"),
            "dictionary keys must encode in sorted order, got {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert_eq!(decode(&bytes).unwrap(), source);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode(b"").is_err());
        assert!(decode(b"i12").is_err());
        assert!(decode(b"i12e").is_ok());
        assert!(decode(b"3:ab").is_err());
        assert!(decode(b"i12ei34e").is_err());
        assert!(decode(b"d1:ae").is_err());
        assert!(decode(b"l").is_err());
        assert!(decode(b"x").is_err());
        assert!(decode(b"l".repeat(500).as_slice()).is_err());
    }

    #[test]
    fn dict_keys_are_sorted() {
        let value = Value::dict([("b", Value::Integer(2)), ("a", Value::Integer(1))]);
        assert_eq!(encode(&value), b"d1:ai1e1:bi2ee");
    }
}
