#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let _program = args.next();
    if let Some(first) = args.next() {
        if first == "--print-app-identifier" {
            println!("{}", env!("KIVIO_APP_IDENTIFIER"));
            return ExitCode::SUCCESS;
        }
        if first == kivio::rapidocr::RAPIDOCR_WORKER_ARG {
            return kivio::rapidocr::run_worker_entry(args);
        }
        if first == kivio::STDIO_MCP_BRIDGE_ARG {
            return kivio::run_stdio_mcp_bridge();
        }
        if let Some(first_str) = first.to_str() {
            let rest: Vec<String> = args
                .map(|os| os.to_string_lossy().into_owned())
                .collect();
            match kivio::kivio_link::cli::parse_headless_cli(first_str, rest) {
                Ok(Some(cmd)) => return kivio::kivio_link::cli::run_headless_command(cmd),
                Ok(None) => {}
                Err(err) => {
                    eprintln!("Error: {err}");
                    return ExitCode::from(2);
                }
            }
        }
    }

    kivio::run();
    ExitCode::SUCCESS
}
