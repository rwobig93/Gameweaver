//! A bounded little-endian reader over untrusted bytes.

/// A read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// The buffer ended before the value did.
    #[error("packet truncated")]
    Truncated,
    /// A string is longer than the allowed maximum.
    #[error("string longer than {0} bytes")]
    StringTooLong(usize),
    /// A string has no terminator.
    #[error("string not terminated")]
    Unterminated,
}

/// Reads values from a byte slice, returning errors instead of panicking.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Wraps `buf`.
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    /// Bytes not yet read.
    pub const fn remaining(&self) -> usize {
        self.buf.len()
    }

    /// Whether everything was read.
    pub const fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The unread bytes.
    pub const fn rest(&self) -> &'a [u8] {
        self.buf
    }

    /// Reads `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], ReadError> {
        if self.buf.len() < n {
            return Err(ReadError::Truncated);
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ReadError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    /// Reads one byte.
    pub fn u8(&mut self) -> Result<u8, ReadError> {
        Ok(self.array::<1>()?[0])
    }

    /// Reads a little-endian `u16`.
    pub fn u16(&mut self) -> Result<u16, ReadError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `u32`.
    pub fn u32(&mut self) -> Result<u32, ReadError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `i32`.
    pub fn i32(&mut self) -> Result<i32, ReadError> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `u64`.
    pub fn u64(&mut self) -> Result<u64, ReadError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `f32`.
    pub fn f32(&mut self) -> Result<f32, ReadError> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    /// Reads a NUL-terminated string of at most `max` bytes (terminator excluded); invalid
    /// UTF-8 is replaced.
    pub fn cstring(&mut self, max: usize) -> Result<String, ReadError> {
        let window = self.buf.len().min(max.saturating_add(1));
        match self.buf[..window].iter().position(|&b| b == 0) {
            Some(end) => {
                let text = String::from_utf8_lossy(&self.buf[..end]).into_owned();
                self.buf = &self.buf[end + 1..];
                Ok(text)
            }
            None if self.buf.len() > max => Err(ReadError::StringTooLong(max)),
            None => Err(ReadError::Unterminated),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values_and_rejects_truncation() {
        let mut r = Reader::new(&[1, 2, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 2);
        assert_eq!(r.u64().unwrap_err(), ReadError::Truncated);
        assert_eq!(r.remaining(), 4);
    }

    #[test]
    fn cstring_bounds() {
        let mut r = Reader::new(b"abc\0def");
        assert_eq!(r.cstring(8).unwrap(), "abc");
        assert_eq!(r.cstring(8).unwrap_err(), ReadError::Unterminated);
        let mut r = Reader::new(b"abcdef\0");
        assert_eq!(r.cstring(3).unwrap_err(), ReadError::StringTooLong(3));
        let mut r = Reader::new(b"abc\0");
        assert_eq!(r.cstring(3).unwrap(), "abc");
    }
}
