//! Files as the app writes them, with made-up people. For tests.

use std::io::Write;
use std::path::Path;

/// 1 January 2026, 1:00 UTC.
const FIRST: u64 = 1_767_229_200_000;

/// The picture of message `n`: no two are the same.
pub fn picture(n: usize) -> Vec<u8> {
    format!("made-up picture {n}").into_bytes()
}

fn file(root: &str, count: usize, entries: &str) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>\n<!--File Created By SMS Backup & Restore v11.00.002 on 01/01/2026 02:00:00-->\n<?xml-stylesheet type=\"text/xsl\" href=\"{root}.xsl\"?>\n<{root} count=\"{count}\" backup_set=\"11111111-2222-4333-8444-555555555555\" backup_date=\"1767232800000\" type=\"full\">\n{entries}</{root}>"
    )
}

/// `count` texts, every second one sent, and `pictures` messages with a picture, the last one of
/// a group.
pub fn messages(count: usize, pictures: usize) -> String {
    let mut all = String::new();
    for n in 1..=count {
        let (at, kind) = (FIRST + n as u64 * 60_000, 1 + n % 2);
        all += &format!(
            "  <sms protocol=\"0\" address=\"+1555{n:07}\" date=\"{at}\" type=\"{kind}\" subject=\"null\" body=\"Text {n} &#55357;&#56832;&#10;&amp; more\" toa=\"null\" sc_toa=\"null\" service_center=\"null\" read=\"1\" status=\"-1\" locked=\"0\" date_sent=\"0\" sub_id=\"1\" readable_date=\"Jan 1, 2026\" contact_name=\"Person {n:04} Example\" />\n"
        );
    }
    for n in 1..=pictures {
        let at = FIRST + n as u64 * 3_600_000;
        let group = if n == pictures { "~+15559999999" } else { "" };
        let data = crate::base64::encode(&picture(n));
        all += &format!(
            "  <mms date=\"{at}\" ct_t=\"application/vnd.wap.multipart.related\" msg_box=\"1\" address=\"+1555{n:07}{group}\" m_id=\"made-up-{n}\" date_sent=\"{}\" read=\"1\" sub_id=\"1\" m_type=\"132\" sub=\"null\" text_only=\"0\" tr_id=\"T{n}\" readable_date=\"Jan 1, 2026\" contact_name=\"Person {n:04} Example\">\n    <parts>\n      <part seq=\"-1\" ct=\"application/smil\" name=\"null\" chset=\"null\" cd=\"null\" fn=\"null\" cid=\"&lt;smil&gt;\" cl=\"smil.xml\" ctt_s=\"null\" ctt_t=\"null\" text=\"&lt;smil&gt;&lt;/smil&gt;\" />\n      <part seq=\"0\" ct=\"image/png\" name=\"p{n}.png\" chset=\"null\" cd=\"null\" fn=\"null\" cid=\"&lt;p{n}&gt;\" cl=\"p{n}.png\" ctt_s=\"null\" ctt_t=\"null\" text=\"null\" data=\"{data}\" />\n      <part seq=\"0\" ct=\"text/plain\" name=\"null\" chset=\"106\" cd=\"null\" fn=\"null\" cid=\"&lt;t{n}&gt;\" cl=\"t{n}.txt\" ctt_s=\"null\" ctt_t=\"null\" text=\"Look {n}\" />\n    </parts>\n    <addrs>\n      <addr address=\"+1555{n:07}\" type=\"137\" charset=\"106\" />\n      <addr address=\"insert-address-token\" type=\"151\" charset=\"106\" />\n    </addrs>\n  </mms>\n",
            at / 1000 - 2
        );
    }
    file("smses", count + pictures, &all)
}

pub fn calls(count: usize) -> String {
    let mut all = String::new();
    for n in 1..=count {
        let (at, kind) = (FIRST + n as u64 * 90_000, 1 + n % 3);
        let seconds = if kind == 3 { 0 } else { n };
        all += &format!(
            "  <call number=\"+1555{n:07}\" duration=\"{seconds}\" date=\"{at}\" type=\"{kind}\" presentation=\"1\" subscription_id=\"1\" post_dial_digits=\"\" subscription_component_name=\"com.android.phone/com.android.services.telephony.TelephonyConnectionService\" readable_date=\"Jan 1, 2026\" contact_name=\"Person {n:04} Example\" />\n"
        );
    }
    file("calls", count, &all)
}

/// As the paid version writes a file: the XML in a ZIP file.
pub fn zipped(name: &str, xml: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file(name, options).expect("a name for a file");
    zip.write_all(xml.as_bytes()).expect("memory takes it");
    zip.finish().expect("memory takes it").into_inner()
}

/// Both files of one backup, as the app names them.
pub fn write(folder: &Path, count: usize, pictures: usize) -> std::io::Result<()> {
    std::fs::write(
        folder.join("sms-20260101020000.xml"),
        messages(count, pictures),
    )?;
    std::fs::write(folder.join("calls-20260101020000.xml"), calls(count))
}
