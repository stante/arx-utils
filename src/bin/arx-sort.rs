use std::env;
use arx_utils::{cmd_sort, parse_sort_args};

fn main() {
    let args: Vec<String> = env::args().collect();
    let Some((input, output)) = parse_sort_args(&args[1..]) else {
        eprintln!("Usage: arx-sort <file.arxml> [-o <out.arxml>]");
        std::process::exit(1);
    };
    cmd_sort(&input, output.as_deref());
}
