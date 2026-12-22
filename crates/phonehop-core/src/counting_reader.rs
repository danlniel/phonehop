//! A reader that reports how much was read.

use std::io::Read;

pub(crate) struct CountingReader<'a, R: Read> {
    pub(crate) inner: R,
    pub(crate) progress: &'a mut dyn FnMut(u64),
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            (self.progress)(n as u64);
        }
        Ok(n)
    }
}
