use clap::Parser;
use colored::Colorize;
use log::error;
use std::{io::Write, process::ExitCode};

fn main() -> ExitCode {
    let args = stor::cli::Args::parse();
    let log_level = match (args.quiet, args.verbose) {
        (true, false) => log::LevelFilter::Off,
        (false, true) => log::LevelFilter::Debug,
        _ => log::LevelFilter::Info,
    };
    let _ = env_logger::builder()
        .filter_level(log_level)
        .format(|buf, record| {
            writeln!(
                buf,
                "[{}] {}",
                record.level().to_string().magenta(),
                record.args()
            )
        })
        .try_init();
    match stor::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!("{}", err);
            ExitCode::FAILURE
        }
    }
}
