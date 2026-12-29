//! Writes the backup of a made-up iPhone, for the emulator tests:
//! made_up_iphone FOLDER COUNT PICTURES [PASSWORD]

use std::path::Path;

use phonehop_core::iphone::made_up::iphone;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (folder, more) = args.split_first().expect("FOLDER COUNT PICTURES");
    let number = |i: usize| more[i].parse().expect("a number");
    let password = more.get(2).map(String::as_str);
    std::fs::create_dir_all(folder).expect("the folder can be made");
    iphone(number(0), number(1))
        .password(password)
        .write(Path::new(folder));
}
