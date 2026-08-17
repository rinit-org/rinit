mod command;
mod util;

use clap::Parser;
#[derive(Parser)]
enum Command {
    /// Enable one or more services, adding them (and their dependencies) to the dependency graph
    Enable(EnableCommand),
    /// Disable one or more previously enabled services
    Disable(DisableCommand),
    /// Show the current state of services
    Status(StatusCommand),
    /// Print the log lines of a service
    Log(LogCommand),
    /// Start one or more enabled services
    Start(StartCommand),
    /// Stop one or more running services
    Stop(StopCommand),
    /// Restart one or more services
    Restart(RestartCommand),
    /// Ask rinit to reload the dependency graph from disk
    Reload(ReloadCommand),
    /// Stop all services and reboot the system
    Reboot(RebootCommand),
    /// Stop all services and power off the system
    Poweroff(PoweroffCommand),
    /// Stop all services and re-execute rinit without rebooting the system
    SoftReboot(SoftRebootCommand),
}

/// Control and inspect services managed by rinit
#[derive(Parser)]
#[clap(version)]
struct Opts {
    #[clap(subcommand)]
    subcmd: Command,
}
use command::{
    DisableCommand,
    EnableCommand,
    LogCommand,
    PoweroffCommand,
    RebootCommand,
    ReloadCommand,
    RestartCommand,
    SoftRebootCommand,
    StartCommand,
    StatusCommand,
    StopCommand,
};
use rinit_service::dirs::Dirs;

// This has to be async just for AsyncConnection
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let opts = Opts::parse();
    let config = match Dirs::new(None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e:?}");
            std::process::exit(1);
        }
    };

    let result = match opts.subcmd {
        Command::Enable(cmd) => cmd.run(config).await,
        Command::Disable(cmd) => cmd.run(config).await,
        Command::Status(cmd) => cmd.run(config).await,
        Command::Log(cmd) => cmd.run(config).await,
        Command::Start(cmd) => cmd.run(config).await,
        Command::Stop(cmd) => cmd.run(config).await,
        Command::Restart(cmd) => cmd.run(config).await,
        Command::Reload(cmd) => cmd.run(config).await,
        Command::Reboot(cmd) => cmd.run(config).await,
        Command::Poweroff(cmd) => cmd.run(config).await,
        Command::SoftReboot(cmd) => cmd.run(config).await,
    };

    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
