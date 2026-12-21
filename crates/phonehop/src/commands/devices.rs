use phonehop_core::Result;

use crate::cli::Cli;
use crate::connect::list_phones;

pub fn run(cli: &Cli) -> Result<i32> {
    let list = list_phones(cli)?;
    if cli.json {
        let v: Vec<_> = list
            .iter()
            .map(|d| serde_json::json!({ "serial": d.serial, "state": d.state, "model": d.model }))
            .collect();
        println!("{}", serde_json::Value::Array(v));
    } else if list.is_empty() {
        println!("{}", crate::connect::SETUP_HELP);
    } else {
        for d in &list {
            println!(
                "{:<24} {:<14} {}",
                d.serial,
                d.state,
                d.model.clone().unwrap_or_default()
            );
        }
    }
    Ok(0)
}
