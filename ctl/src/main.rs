mod command;
mod util;

use clap::Parser;
#[derive(Parser)]
enum Command {
    Enable(EnableCommand),
    Disable(DisableCommand),
    Status(StatusCommand),
    Log(LogCommand),
    Start(StartCommand),
    Stop(StopCommand),
    Restart(RestartCommand),
    Reload(ReloadCommand),
    Reboot(RebootCommand),
    Poweroff(PoweroffCommand),
    SoftReboot(SoftRebootCommand),
}

#[derive(Parser)]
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
