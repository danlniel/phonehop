mod adb_setup;
mod cli;
mod commands;
mod fake_setup;
mod password;
mod phones;
mod prompt;
mod render;

use clap::Parser;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let cli = match cli::Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { 64 } else { 0 };
            let _ = e.print();
            return code;
        }
    };
    match commands::dispatch(&cli) {
        Ok(code) => code,
        Err(e) => {
            render::print_error(cli.json, &e);
            if matches!(e, phonehop_core::Error::Usage(_)) {
                64
            } else {
                1
            }
        }
    }
}
