//! Measure ambiguous boundary cases using the same compact Facet JSON
//! encoder as the wire format. Allocate no serialized copy of the result.
use facet::Facet;
use std::io;
use std::io::Write;

struct Counter {
    left: usize,
    exceeded: bool,
}

impl Write for Counter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.left.checked_sub(buf.len()) {
            self.left = left;
            Ok(buf.len())
        } else {
            self.exceeded = true;
            Err(io::Error::other("live result exceeds the JSON byte budget"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn fits<'facet, T: Facet<'facet> + ?Sized>(value: &T, limit: usize) -> io::Result<bool> {
    let mut count = Counter {
        left: limit,
        exceeded: false,
    };
    let result = facet_json::to_writer_std(&mut count, value);
    if count.exceeded {
        Ok(false)
    } else {
        result.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_escaped_compact_json_in_bytes() -> eyre::Result<()> {
        let data = vec!["line\nquote\"slash\\", "ɪ", "\0", "🧪"];
        let exact = facet_json::to_string(&data)?.len();
        assert!(fits(&data, exact)?);
        assert!(!fits(&data, exact - 1)?);
        Ok(())
    }
}
