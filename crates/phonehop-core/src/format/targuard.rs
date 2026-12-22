//! A guard for tar streams read from a backup (spec §10): extended and sparse headers, which
//! phonehop never writes, and a long-name header that claims more than MAX_META bytes are
//! refused, because the tar crate reads such a
//! header's data into memory whole, and a hand-made backup could claim gigabytes.

use std::io::{self, Read};

pub const MAX_META: u64 = 64 * 1024;
const BLOCK: usize = 512;

pub struct TarGuard<R> {
    inner: R,
    block: [u8; BLOCK],
    pos: usize,
    len: usize,
    /// Bytes of entry data (padded to 512) before the next header.
    data_left: u64,
}

/// A header's size field: octal, or GNU base-256 when the first byte's top bit is set.
fn header_size(field: &[u8]) -> Option<u64> {
    if field[0] & 0x80 != 0 {
        let mut v: u64 = 0;
        for b in &field[1..] {
            v = v.checked_mul(256)?.checked_add(u64::from(*b))?;
        }
        return Some(v);
    }
    let s = std::str::from_utf8(field).ok()?;
    let s = s.trim_matches(|c: char| c == ' ' || c == '\0');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

impl<R: Read> TarGuard<R> {
    pub fn new(inner: R) -> Self {
        TarGuard {
            inner,
            block: [0; BLOCK],
            pos: 0,
            len: 0,
            data_left: 0,
        }
    }

    fn check_header(&mut self) -> io::Result<()> {
        let h = &self.block;
        if h.iter().all(|b| *b == 0) {
            self.data_left = 0;
            return Ok(());
        }
        let size = header_size(&h[124..136])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad tar size field"))?;
        // Extended headers can override the next entry's size, and sparse entries carry more
        // header blocks: the tar crate would then read on at another place than this guard.
        if matches!(h[156], b'x' | b'g' | b'S') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a kind of tar entry phonehop never writes (extended or sparse)",
            ));
        }
        if matches!(h[156], b'L' | b'K') && size > MAX_META {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "a tar header claims {size} bytes of names or attributes (at most {MAX_META})"
                ),
            ));
        }
        self.data_left = size.div_ceil(BLOCK as u64) * BLOCK as u64;
        Ok(())
    }

    /// Reads the next header block; 0 at a clean end of the stream.
    fn next_header(&mut self) -> io::Result<usize> {
        let mut got = 0;
        while got < BLOCK {
            let n = self.inner.read(&mut self.block[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        self.pos = 0;
        self.len = got;
        if got == BLOCK {
            self.check_header()?;
        }
        Ok(got)
    }
}

impl<R: Read> Read for TarGuard<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos < self.len {
            let n = (self.len - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.block[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        if self.data_left > 0 {
            let want = self.data_left.min(out.len() as u64) as usize;
            let n = self.inner.read(&mut out[..want])?;
            self.data_left -= n as u64;
            return Ok(n);
        }
        if self.next_header()? == 0 {
            return Ok(0);
        }
        self.read(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Read;

    fn archive() -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(10_000);
        h.set_mode(0o644);
        b.append_data(
            &mut h,
            format!("DCIM/{}/a.jpg", "d".repeat(300)),
            &[7u8; 10_000][..],
        )
        .unwrap();
        b.into_inner().unwrap()
    }

    /// A GNU long-name header that claims `size` bytes of name.
    pub(crate) fn long_name_header(size: u64) -> Vec<u8> {
        let mut h = tar::Header::new_gnu();
        h.as_mut_bytes()[..13].copy_from_slice(b"././@LongLink");
        h.set_entry_type(tar::EntryType::GNULongName);
        h.set_size(size);
        h.set_cksum();
        h.as_bytes().to_vec()
    }

    #[test]
    fn normal_archives_pass_unchanged() {
        let raw = archive();
        let mut out = Vec::new();
        TarGuard::new(raw.as_slice()).read_to_end(&mut out).unwrap();
        assert_eq!(out, raw);
        let mut ar = tar::Archive::new(TarGuard::new(raw.as_slice()));
        assert_eq!(ar.entries().unwrap().count(), 1);
    }

    #[test]
    fn small_reads_pass_unchanged() {
        let raw = archive();
        let mut g = TarGuard::new(raw.as_slice());
        let (mut out, mut buf) = (Vec::new(), [0u8; 7]);
        loop {
            let n = g.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, raw);
    }

    #[test]
    fn a_huge_long_name_header_is_refused() {
        let raw = long_name_header(10 << 20);
        let err =
            std::io::copy(&mut TarGuard::new(raw.as_slice()), &mut std::io::sink()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("10485760"), "{err}");
    }

    /// An extended header can give the next entry another size than its own header says,
    /// and a sparse one is followed by more header blocks: both would put the guard out of
    /// step with the tar crate. phonehop writes neither.
    #[test]
    fn headers_that_could_mislead_the_guard_are_refused() {
        for kind in [
            tar::EntryType::XHeader,
            tar::EntryType::XGlobalHeader,
            tar::EntryType::GNUSparse,
        ] {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_size(16);
            h.set_cksum();
            let err = std::io::copy(&mut TarGuard::new(&h.as_bytes()[..]), &mut std::io::sink())
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{kind:?}");
        }
    }

    #[test]
    fn size_fields() {
        assert_eq!(header_size(b"00000001000\0"), Some(512));
        assert_eq!(
            header_size(&[0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0]),
            Some(256)
        );
        assert_eq!(header_size(b"           \0"), Some(0));
        assert_eq!(header_size(b"9zz\0\0\0\0\0\0\0\0\0"), None);
    }
}
