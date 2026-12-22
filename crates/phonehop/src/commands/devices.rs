use phonehop_core::Result;

use crate::cli::Cli;
use crate::output::{Text, print_json};
use crate::phones::{SETUP_HELP, list_phones};

pub fn run(cli: &Cli) -> Result<i32> {
    let list = list_phones(cli)?;
    if cli.json {
        let v: Vec<_> = list
            .iter()
            .map(|d| serde_json::json!({ "serial": d.serial, "state": d.state, "model": d.model }))
            .collect();
        print_json(&serde_json::Value::Array(v).to_string())?;
        return Ok(0);
    }
    let mut out = Text::default();
    if list.is_empty() {
        out.lines(SETUP_HELP);
    }
    for d in &list {
        out.line(format!(
            "{:<24} {:<14} {}",
            d.serial,
            d.state,
            d.model.as_deref().unwrap_or_default()
        ));
    }
    out.print()?;
    Ok(0)
}
