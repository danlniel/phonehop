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

/// Writes stdin to the file named by its argument.
pub const WRITE_FILE_SCRIPT: &str = "cat > \"$1\"";

/// Writes `data` into the file `path` as root.
pub fn write_file(dev: &dyn Device, path: &str, data: &[u8]) -> Result<()> {
    write(dev, write_cmd(path).root(), data)
}

/// The same as adb's shell, for its own folder.
pub fn write_shell_file(dev: &dyn Device, path: &str, data: &[u8]) -> Result<()> {
    write(dev, write_cmd(path), data)
}

fn write_cmd(path: &str) -> Cmd {
    Cmd::new("sh").args(["-c", WRITE_FILE_SCRIPT, "sh", path])
}

/// The phone confirms that it has all of it: adb before 35.0.1 ends with 0 when it loses the
/// phone.
fn write(dev: &dyn Device, cmd: Cmd, data: &[u8]) -> Result<()> {
    let cmd = cmd.confirmed();
    let mut sink = dev.write_stream(&cmd)?;
    let wrote = sink.write_all(data);
    let out = sink.finish()?;
    wrote?;
    let out = out.check(&cmd)?;
    if !out.is_confirmed() {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    Ok(())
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

    /// adb before 35.0.1 ends with 0 when it loses the phone, also while a file is written:
    /// the device ID file must not be taken for whole (review R9).
    #[test]
    fn a_file_write_that_old_adb_cut_short_is_a_lost_phone() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let data = b"<settings version=\"-1\">\n</settings>\n";
        dev.lose_next_file_write_after(5);
        let cut = write_file(&dev, "/data/x/new.xml", data);
        assert!(matches!(cut, Err(Error::DeviceGone(_))), "{cut:?}");
        write_file(&dev, "/data/x/new.xml", data).unwrap();
        assert_eq!(dev.file("/data/x/new.xml").unwrap().0, data);
    }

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
