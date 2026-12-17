#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result: Result<(), Box<dyn std::error::Error>> = match args.as_slice() {
        [] => musia::app::run().map_err(Into::into),
        [mode, file] if mode == "mcp" => {
            musia::bridge::run_mcp(Path::new(file)).map_err(Into::into)
        }
        _ => {
            eprintln!("Usage: musia [mcp CONNECTION_FILE]");
            return ExitCode::from(2);
        }
    };
    if let Err(error) = result {
        eprintln!("Musia error: {error}");
        if args.is_empty() {
            // Sem console, esta é a única forma de a pessoa saber por que nada abriu.
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Musia")
                .set_description(format!("O Musia não conseguiu abrir.\n\n{error}"))
                .show();
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
