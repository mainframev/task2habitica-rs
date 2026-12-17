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

fn render_hook_output(input: &str, outcome: Result<String, Error>) -> Vec<String> {
    match outcome {
        Ok(output) => vec![output],
        Err(error) => vec![
            input.to_string(),
            format!(
                "task2habitica: not synced to Habitica ({error}). Run `task2habitica sync` later."
            ),
        ],
    }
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

    match cli.command {
        Commands::Add { hook_args } => {
            let mut lines = io::stdin().lock().lines();
            let task_json = read_hook_line(&mut lines, "No input provided")?;
            let outcome = Config::load_with(cli.verbose, &HookArgs::parse(&hook_args))
                .and_then(|config| commands::handle_add(&config, &task_json));
            for line in render_hook_output(&task_json, outcome) {
                println!("{line}");
            }
        }

        Commands::Modify { hook_args } => {
            let mut lines = io::stdin().lock().lines();
            let old_json = read_hook_line(&mut lines, "No old task provided")?;
            let new_json = read_hook_line(&mut lines, "No new task provided")?;
            let outcome = Config::load_with(cli.verbose, &HookArgs::parse(&hook_args))
                .and_then(|config| commands::handle_modify(&config, &old_json, &new_json));
            for line in render_hook_output(&new_json, outcome) {
                println!("{line}");
            }
        }

        Commands::Sync { force } => {
            let config = Config::load(cli.verbose)?;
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
    fn successful_hook_outputs_only_updated_json() {
        let output = r#"{"habitica_uuid":"new-link"}"#;
        assert_eq!(
            render_hook_output(r#"{"description":"original"}"#, Ok(output.to_string())),
            [output]
        );
    }

    #[test]
    fn failed_hook_preserves_input_and_reports_error() {
        let input = r#"{ "description": "completed", "habitica_uuid": "existing-link" }"#;
        let output = render_hook_output(input, Err(Error::custom("network unavailable")));
        assert_eq!(output.len(), 2);
        assert_eq!(output[0], input);
        assert!(output[1].starts_with("task2habitica: not synced"));
        assert!(output[1].contains("network unavailable"));
        assert!(output[1].contains("task2habitica sync"));
    }

    #[test]
    fn hook_input_preserves_json_and_selects_new_task() {
        let old_json = r#"{"description":"old"}"#;
        let new_json = r#"{ "description": "new", "custom": 42 }"#;
        let input = format!("{old_json}\r\n{new_json}\r\n");
        let mut lines = io::Cursor::new(input).lines();
        assert_eq!(
            read_hook_line(&mut lines, "No old task provided").expect("old task"),
            old_json
        );
        assert_eq!(
            read_hook_line(&mut lines, "No new task provided").expect("new task"),
            new_json
        );
    }

    #[test]
    fn hook_input_rejects_missing_or_empty_lines() {
        for input in ["", "\n", " \t\r\n"] {
            let mut lines = io::Cursor::new(input).lines();
            let error = read_hook_line(&mut lines, "No input provided").expect_err("invalid input");
            assert_eq!(error.to_string(), "No input provided");
        }

        let mut lines = io::Cursor::new("{}\n").lines();
        read_hook_line(&mut lines, "No old task provided").expect("old task");
        let error =
            read_hook_line(&mut lines, "No new task provided").expect_err("missing new task");
        assert_eq!(error.to_string(), "No new task provided");
    }

    #[test]
    fn hook_input_propagates_read_errors() {
        let mut lines = std::iter::once(Err(io::Error::other("stdin failed")));
        let error = read_hook_line(&mut lines, "No input provided").expect_err("read failure");
        assert!(error.to_string().contains("stdin failed"));
    }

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
