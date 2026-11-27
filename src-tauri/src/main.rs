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
    }

    kivio::run();
    ExitCode::SUCCESS
}
