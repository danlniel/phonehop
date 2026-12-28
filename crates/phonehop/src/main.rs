//! The command line of phonehop.

// `output` writes, and nothing else does.
#![warn(clippy::print_stdout, clippy::print_stderr)]

mod adb_setup;
mod awake;
mod cli;
mod commands;
mod fake_setup;
mod flow;
mod output;
mod password;
mod phones;
mod prompt;
mod render;
mod tui;
// Nothing starts it yet.
#[allow(dead_code)]
mod web;

use std::ffi::OsString;

use clap::Parser;

fn main() {
    std::process::exit(run());
}

/// `--json` on a command line that could not be parsed.
fn wants_json(args: impl Iterator<Item = OsString>) -> bool {
    args.take_while(|a| a != "--").any(|a| a == "--json")
}

fn run() -> i32 {
    let cli = match cli::Cli::try_parse() {
        Ok(c) => c,
        Err(e) if e.use_stderr() => {
            if wants_json(std::env::args_os()) {
                let message = e.to_string();
                let message = message.strip_prefix("error: ").unwrap_or(&message);
                render::print_error_event(message.trim_end());
            } else {
                let _ = e.print();
            }
            return 64;
        }
        Err(help_or_version) => {
            let _ = help_or_version.print();
            return 0;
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
