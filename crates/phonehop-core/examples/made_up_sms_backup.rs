//! Writes files as SMS Backup & Restore does, for the emulator tests:
//! made_up_sms_backup FOLDER COUNT PICTURES

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, count, pictures] = &args[..] else {
        panic!("FOLDER COUNT PICTURES");
    };
    let number = |text: &String| text.parse().expect("a number");
    std::fs::create_dir_all(folder).expect("the folder can be made");
    phonehop_core::sms_backup::made_up::write(Path::new(folder), number(count), number(pictures))
        .expect("the files can be written");
}
