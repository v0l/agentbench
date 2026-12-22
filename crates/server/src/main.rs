use agentbench_server::cli::{Cli, exit, logging, run};
use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    agentbench_server::heap::limit_arenas();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("the async runtime");
    runtime.block_on(async {
        let cli = Cli::parse();
        if !cli.interactive() {
            logging();
        }
        if cli.long_running() {
            agentbench_server::fdlimit::raise_and_log();
        } else {
            agentbench_server::fdlimit::raise_quietly();
        }
        exit(run(cli).await)
    })
}
