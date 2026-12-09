//! Thin binary entrypoint for `zzzzops`.

use clap::Parser;
use std::process::ExitCode;
use zzzzops::cli::{dispatch, Cli, CliOutput};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(CliOutput::Json(val)) => {
            println!("{val}");
            ExitCode::SUCCESS
        }
        Ok(CliOutput::JsonExit(val, code)) => {
            println!("{val}");
            ExitCode::from(code)
        }
        Ok(CliOutput::Text(txt)) => {
            println!("{txt}");
            ExitCode::SUCCESS
        }
        Ok(CliOutput::Silent) => ExitCode::SUCCESS,
        Err(err) => {
            let code = err.exit_code() as u8;
            println!("{}", err.envelope(None));
            ExitCode::from(code)
        }
    }
}
