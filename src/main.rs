mod bencode;
mod cast;
mod cli;
mod commands;
mod create;
mod player;
mod server;
mod session;
mod torrent;
mod ui;
mod util;

use cli::CommandKind;

async fn dispatch(cli: cli::Cli) -> anyhow::Result<()> {
    match cli.command {
        CommandKind::Download => commands::run_download(cli).await,
        CommandKind::DownloadMeta => commands::run_download_meta(cli).await,
        CommandKind::Seed => commands::run_seed(cli).await,
        CommandKind::Create => commands::run_create(&cli),
        CommandKind::Info => commands::run_info(&cli),
        CommandKind::Version => {
            commands::run_version();
            Ok(())
        }
        CommandKind::Help => {
            commands::run_help();
            Ok(())
        }
    }
}

fn run_async(cli: cli::Cli) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(dispatch(cli))
}

fn main() {
    let cli = match cli::parse_from(std::env::args_os()) {
        Ok(cli) => cli,
        Err(error) => {
            use clap::error::ErrorKind;
            match error.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    print!("{error}");
                    return;
                }
                _ => {
                    let mut rendered = error.to_string();
                    if let Some(rest) = rendered.strip_prefix("error:") {
                        rendered = format!("Error:{rest}");
                    }
                    print!("{rendered}");
                    std::process::exit(1);
                }
            }
        }
    };

    let result = match cli.command {
        CommandKind::Download | CommandKind::DownloadMeta | CommandKind::Seed => run_async(cli),
        CommandKind::Create => commands::run_create(&cli),
        CommandKind::Info => commands::run_info(&cli),
        CommandKind::Version => {
            commands::run_version();
            Ok(())
        }
        CommandKind::Help => {
            commands::run_help();
            Ok(())
        }
    };

    if let Err(error) = result {
        println!("Error: {error:#}");
        std::process::exit(1);
    }
}
