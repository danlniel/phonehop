//! Commands and files that need root.

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

pub fn root_cmd(program: &str, args: &[&str]) -> Cmd {
    Cmd::new(program).args(args.iter().copied()).root()
}

pub fn run_ok(dev: &dyn Device, cmd: &Cmd) -> Result<String> {
    Ok(dev.run(cmd)?.check(cmd)?.text())
}

pub fn run_root(dev: &dyn Device, args: &[&str]) -> Result<()> {
    let cmd = Cmd::new(args[0]).args(args[1..].iter().copied()).root();
    dev.run(&cmd)?.check(&cmd)?;
    Ok(())
}

/// Writes stdin to the file named by its argument (as root).
pub const WRITE_FILE_SCRIPT: &str = "cat > \"$1\"";

pub fn write_file(dev: &dyn Device, path: &str, data: &[u8]) -> Result<()> {
    let cmd = Cmd::new("sh")
        .args(["-c", WRITE_FILE_SCRIPT, "sh", path])
        .root();
    let mut sink = dev.write_stream(&cmd)?;
    let wrote = sink.write_all(data);
    let out = sink.finish()?;
    wrote?;
    out.check(&cmd).map(|_| ())
}

/// The first bytes of Android's binary XML (ABX, Android 12+).
pub const ABX_MAGIC: &[u8; 4] = b"ABX\0";

/// Reads a system XML file as root. Binary XML is turned into text by the phone's own
/// `abx2xml`. Returns the text and whether the file was binary.
pub fn read_phone_xml(dev: &dyn Device, path: &str) -> Result<(String, bool)> {
    let cat = Cmd::new("cat").arg(path).root();
    let raw = dev.run(&cat)?.check(&cat)?.stdout;
    if raw.starts_with(ABX_MAGIC) {
        let conv = Cmd::new("abx2xml").args([path, "-"]).root();
        let text = dev.run(&conv)?.check(&conv)?.text();
        return Ok((text, true));
    }
    String::from_utf8(raw)
        .map(|t| (t, false))
        .map_err(|_| Error::Parse(format!("{path} is neither text nor Android binary XML")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::model::phone::RootMode;

    #[test]
    fn reads_plain_and_binary_files_from_the_phone() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file("/data/x/plain.xml", b"<a/>", 1);
        let mut abx = b"ABX\0".to_vec();
        abx.extend_from_slice(b"<b/>");
        dev.put_file("/data/x/bin.xml", &abx, 1);
        assert_eq!(
            read_phone_xml(&dev, "/data/x/plain.xml").unwrap(),
            ("<a/>".to_string(), false)
        );
        assert_eq!(
            read_phone_xml(&dev, "/data/x/bin.xml").unwrap(),
            ("<b/>".to_string(), true)
        );
        assert!(read_phone_xml(&dev, "/data/x/none.xml").is_err());
        let unrooted = FakeDevice::android(34);
        unrooted.put_file("/data/x/plain.xml", b"<a/>", 1);
        assert!(read_phone_xml(&unrooted, "/data/x/plain.xml").is_err());
    }
}
