//! 内核可执行入口。

use clap::Parser;
use costreview_core::cli::{run, Cli};

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误：{err}");
            std::process::ExitCode::FAILURE
        }
    }
}
