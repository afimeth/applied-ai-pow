use std::process::ExitCode;

use n4_mcp_core::server::{parse_cli, protocol_notes, run_server, CliAction};
use n4_mcp_core::{selftest, VERSION};

const USAGE: &str = "n4-mcp-core [--config router.json] [--catalog compact|full] [--warm a,b] [--router-js path]\n\
            [--state-dir dir] [--health-cache path | --no-health-cache] [--inference-config path]\n\
            [--services-config path]\n\
n4-mcp-core selftest\n\
n4-mcp-core --protocol   (protocol notes; server/discover answers -32601)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_cli(&args) {
        Ok(CliAction::Help) => {
            println!("n4-mcp-core {}", VERSION);
            println!("{}", USAGE);
            ExitCode::SUCCESS
        }
        Ok(CliAction::Protocol) => {
            println!("{}", protocol_notes());
            ExitCode::SUCCESS
        }
        Ok(CliAction::Selftest) => match selftest::run() {
            Ok(msg) => {
                println!("{}", msg);
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{}", err);
                ExitCode::FAILURE
            }
        },
        Ok(CliAction::Run(opts)) => match run_server(opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("n4-mcp-core: {}", err);
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("n4-mcp-core: {}", err);
            eprintln!("{}", USAGE);
            ExitCode::from(2)
        }
    }
}
