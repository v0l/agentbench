#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn main() -> std::process::ExitCode {
    use agentbench_server::cli::{Cli, exit, logging, run};
    use clap::Parser;
    let cli = Cli::parse();
    if cli.command.is_none() {
        let _logging = agentbench::begin_window(&agentbench::applog::log_dir());
        return match agentbench::run_native(cli.home) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("agentbench: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if let Some(agentbench_server::cli::Command::PlayCheck { file, seconds, width, height, still, json }) = &cli.command {
        let _logging = agentbench::applog::init();
        let options = agentbench::play_check::Options {
            file: file.clone(),
            seconds: *seconds,
            size: [*width as f32, *height as f32],
            still: still.clone(),
            json: *json,
        };
        return match agentbench::play_check::run(options) {
            Ok(code) => std::process::ExitCode::from(code),
            Err(e) => {
                eprintln!("agentbench play-check: {e}");
                std::process::ExitCode::from(2)
            }
        };
    }
    if let Some(agentbench_server::cli::Command::StallCheck { seconds, delay_ms, rows, json }) = &cli.command {
        let _logging = agentbench::applog::init();
        let options = agentbench::stall_check::Options { seconds: *seconds, delay_ms: *delay_ms, transcript_rows: *rows, json: *json };
        return match agentbench::stall_check::run(options) {
            Ok(code) => std::process::ExitCode::from(code as u8),
            Err(e) => {
                eprintln!("agentbench stall-check: {e}");
                std::process::ExitCode::from(2)
            }
        };
    }
    if !cli.interactive() {
        logging();
    }
    agentbench_server::fdlimit::raise_and_log();
    exit(agentbench::runtime().block_on(run(cli)))
}

#[cfg(any(target_arch = "wasm32", target_os = "android"))]
fn main() {}
