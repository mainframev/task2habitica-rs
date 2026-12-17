use std::{
    env,
    io::{self, BufRead},
    process,
};

use clap::{Parser, Subcommand};
use task2habitica::{
    commands,
    config::{HookArgs, STATS_CACHE_FILENAME},
    Config, Error,
};

#[derive(Parser)]
#[command(name = "task2habitica")]
#[command(about = "Sync Taskwarrior tasks with Habitica", long_about = None)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Reads new task JSON from stdin, creates it on Habitica, and outputs
    /// updated JSON with Habitica UUID
    Add {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        hook_args: Vec<String>,
    },
    /// Reads old/new task JSON from stdin, syncs changes to Habitica, and
    /// outputs updated JSON
    Modify {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        hook_args: Vec<String>,
    },
    /// Displays accumulated Habitica stat changes (XP, gold, level) and clears
    /// the stats cache
    Exit {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        hook_args: Vec<String>,
    },
    /// Performs bidirectional sync: pushes unlinked tasks to Habitica, pulls
    /// new Habitica tasks, and resolves conflicts by modification time
    Sync {
        /// Allow removing many linked tasks at once (see README)
        #[arg(long)]
        force: bool,
    },
    /// Interactive wizard that installs Taskwarrior hooks, configures UDAs, and
    /// prompts for Habitica API credentials
    Setup,
}

fn is_sync_running() -> bool {
    env::var("TASK2HABITICA_RUNNING").is_ok()
}

fn set_sync_env() {
    env::set_var("TASK2HABITICA_RUNNING", "1");
}

fn passthrough(skip_first: bool) {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    if skip_first {
        let _ = lines.next();
    }
    if let Some(Ok(line)) = lines.next() {
        println!("{}", line);
    }
}

fn read_hook_line(
    lines: &mut impl Iterator<Item = io::Result<String>>,
    missing: &str,
) -> Result<String, Error> {
    let line = lines.next().ok_or_else(|| Error::custom(missing))??;
    if line.trim().is_empty() {
        return Err(Error::custom(missing));
    }
    Ok(line)
}

fn run() -> Result<(), Error> {
    let cli = Cli::parse();

    if matches!(cli.command, Commands::Setup) {
        return commands::handle_setup();
    }

    if is_sync_running() {
        match &cli.command {
            Commands::Add { .. } => {
                passthrough(false);
                return Ok(());
            }
            Commands::Modify { .. } => {
                passthrough(true);
                return Ok(());
            }
            _ => {}
        }
    }

    if let Commands::Exit { hook_args } = &cli.command {
        let data_location = match HookArgs::parse(hook_args).data {
            Some(data) => data,
            None => Config::data_location()?,
        };
        return commands::handle_exit(&data_location.join(STATS_CACHE_FILENAME));
    }

    let config = match &cli.command {
        Commands::Add { hook_args } | Commands::Modify { hook_args } => {
            Config::load_with(cli.verbose, &HookArgs::parse(hook_args))?
        }
        _ => Config::load(cli.verbose)?,
    };

    match cli.command {
        Commands::Add { .. } => {
            let mut lines = io::stdin().lock().lines();
            let task_json = read_hook_line(&mut lines, "No input provided")?;
            println!("{}", commands::handle_add(&config, &task_json)?);
        }

        Commands::Modify { .. } => {
            let mut lines = io::stdin().lock().lines();
            let old_json = read_hook_line(&mut lines, "No old task provided")?;
            let new_json = read_hook_line(&mut lines, "No new task provided")?;
            println!("{}", commands::handle_modify(&config, &old_json, &new_json)?);
        }

        Commands::Sync { force } => {
            set_sync_env();
            commands::handle_sync(&config, force)?;
        }

        Commands::Setup | Commands::Exit { .. } => {
            unreachable!()
        }
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {}", err);
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_force_remains_opt_in() {
        let cli = Cli::try_parse_from(["task2habitica", "sync"]).expect("sync command");
        assert!(matches!(cli.command, Commands::Sync { force: false }));

        let cli =
            Cli::try_parse_from(["task2habitica", "sync", "--force"]).expect("forced sync command");
        assert!(matches!(cli.command, Commands::Sync { force: true }));

        assert!(Cli::try_parse_from(["task2habitica", "sync", "--unknown"]).is_err());
    }

    #[test]
    fn hook_commands_accept_metadata_and_old_scripts() {
        for command in ["add", "modify", "exit"] {
            assert!(Cli::try_parse_from(["task2habitica", command]).is_ok());
            let cli = Cli::try_parse_from([
                "task2habitica",
                command,
                "api:2",
                "args:task 1 annotate hello",
                "command:annotate",
                "rc:/path/taskrc",
                "data:/path with spaces/data",
                "version:3.4.2",
                "--unknown",
            ])
            .expect("hook arguments should be accepted");
            let (Commands::Add { hook_args }
            | Commands::Modify { hook_args }
            | Commands::Exit { hook_args }) = cli.command
            else {
                panic!("expected hook command");
            };
            assert_eq!(hook_args.len(), 7);
            assert_eq!(hook_args[4], "data:/path with spaces/data");
            assert_eq!(hook_args[6], "--unknown");
        }
    }
}
