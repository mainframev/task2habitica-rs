use std::{env, path::PathBuf, process::Command};

use crate::error::{Error, Result};

pub const STATS_CACHE_FILENAME: &str = "cached_habitica_stats.json";

/// Taskwarrior metadata forwarded by hook scripts.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HookArgs {
    pub data: Option<PathBuf>,
    pub version: Option<String>,
}

impl HookArgs {
    /// Read known metadata tokens, ignoring other hook arguments.
    pub fn parse(args: &[String]) -> Self {
        let mut hook_args = Self::default();
        for arg in args {
            if let Some(data) = arg.strip_prefix("data:") {
                hook_args.data = Some(PathBuf::from(data));
            } else if let Some(version) = arg.strip_prefix("version:") {
                hook_args.version = Some(version.to_string());
            }
        }
        hook_args
    }
}

/// Configuration loaded from .taskrc and environment
#[derive(Debug, Clone)]
pub struct Config {
    pub habitica_user_id: String,
    pub habitica_api_key: String,
    pub task_note_dir: PathBuf,
    pub task_note_prefix: String,
    pub task_note_extension: String,
    pub data_location: PathBuf,
    pub verbose: bool,
}

impl Config {
    /// Load configuration from Taskwarrior's config
    pub fn load(verbose: bool) -> Result<Self> {
        Self::load_with(verbose, &HookArgs::default())
    }

    /// Load configuration, reusing metadata supplied by Taskwarrior hooks.
    pub fn load_with(verbose: bool, hook_args: &HookArgs) -> Result<Self> {
        if let Some(version) = &hook_args.version {
            Self::check_version(version)?;
        } else {
            let version_output = Command::new("task")
                .arg("--version")
                .output()
                .map_err(|_| Error::TaskwarriorNotFound)?;

            let version_str = String::from_utf8_lossy(&version_output.stdout);
            Self::check_version(&version_str)?;
        }

        // Read Habitica credentials (env vars take precedence over .taskrc)
        let habitica_user_id =
            Self::get_habitica_credential("HABITICA_USER_ID", "rc.habitica.user_id")?;
        let habitica_api_key =
            Self::get_habitica_credential("HABITICA_API_KEY", "rc.habitica.api_key")?;

        // Validate credentials are present
        if habitica_user_id.is_empty() || habitica_api_key.is_empty() {
            return Err(Error::InvalidHabiticaCredentials);
        }

        // Read task note configuration
        let task_note_location =
            Self::get_taskrc_value_or_default("rc.tasknote.location", "~/.task/notes/")?;
        let task_note_dir = Self::expand_path(&task_note_location)?;

        let task_note_prefix =
            Self::get_taskrc_value_or_default("rc.tasknote.prefix", "[tasknote]")?;

        let task_note_extension =
            Self::get_taskrc_value_or_default("rc.tasknote.extension", ".txt")?;

        // Get data directory
        let data_location = match &hook_args.data {
            Some(data) => data.clone(),
            None => Self::data_location()?,
        };

        Ok(Config {
            habitica_user_id,
            habitica_api_key,
            task_note_dir,
            task_note_prefix,
            task_note_extension,
            data_location,
            verbose,
        })
    }

    /// Get the path to the stats cache file
    pub fn stats_cache_path(&self) -> PathBuf {
        self.data_location.join(STATS_CACHE_FILENAME)
    }

    /// Resolve the Taskwarrior data directory without loading credentials.
    pub fn data_location() -> Result<PathBuf> {
        let data_location = Self::get_taskrc_value("rc.data.location")?;
        Self::expand_path(&data_location)
    }

    /// Check if Taskwarrior version is compatible
    fn check_version(version_str: &str) -> Result<()> {
        // Extract version number from output like "3.4.2" or "2.6.2"
        let version = version_str
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().last())
            .ok_or_else(|| Error::TaskwarriorVersionTooOld("unknown".to_string()))?;

        // Parse version components
        let parts: Vec<&str> = version.split('.').collect();
        if parts.len() < 2 {
            return Err(Error::TaskwarriorVersionTooOld(version.to_string()));
        }

        let major: u32 = parts[0].parse().unwrap_or(0);
        let minor: u32 = parts[1].parse().unwrap_or(0);

        // We need at least version 2.5.0 for import functionality
        // But we're targeting 3.4.2+
        if major < 2 || (major == 2 && minor < 5) {
            return Err(Error::TaskwarriorVersionTooOld(version.to_string()));
        }

        Ok(())
    }

    /// Get a value from Taskwarrior config using `task _get`
    fn get_taskrc_value(key: &str) -> Result<String> {
        let output = Command::new("task")
            .arg("rc.hooks=off")
            .arg("_get")
            .arg(key)
            .output()
            .map_err(|e| Error::config(format!("Failed to run task command: {}", e)))?;

        if !output.status.success() {
            return Err(Error::config(format!(
                "Failed to get config value for {}",
                key
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Get a value from Taskwarrior config with a default fallback
    fn get_taskrc_value_or_default(key: &str, default: &str) -> Result<String> {
        let value = Self::get_taskrc_value(key)?;
        if value.is_empty() {
            Ok(default.to_string())
        } else {
            Ok(value)
        }
    }

    /// Get Habitica credential from environment variable or .taskrc
    /// Environment variables take precedence over .taskrc values
    fn get_habitica_credential(env_var: &str, taskrc_key: &str) -> Result<String> {
        // Check environment variable first
        if let Ok(value) = env::var(env_var) {
            let value = value.trim().to_string();
            if !value.is_empty() {
                return Ok(value);
            }
        }

        Self::get_taskrc_value(taskrc_key)
    }

    /// Expand ~ in paths to home directory
    fn expand_path(path: &str) -> Result<PathBuf> {
        if let Some(stripped) = path.strip_prefix('~') {
            let home = dirs::home_dir()
                .ok_or_else(|| Error::config("Could not determine home directory"))?;
            let rest = stripped.strip_prefix('/').unwrap_or(stripped);
            Ok(home.join(rest))
        } else {
            Ok(PathBuf::from(path))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_check_version() {
        assert!(Config::check_version("3.4.2").is_ok());
        assert!(Config::check_version("2.4.0").is_err());
    }

    #[test]
    fn test_hook_args() {
        let args = [
            "api:2",
            "args:task 1 annotate hello",
            "command:annotate",
            "rc:/path/taskrc",
            "data:/path/data",
            "version:3.4.2",
        ]
        .map(str::to_string);
        assert_eq!(
            HookArgs::parse(&args),
            HookArgs {
                data: Some(PathBuf::from("/path/data")),
                version: Some("3.4.2".to_string()),
            }
        );
    }

    #[test]
    fn test_hook_args_empty() {
        assert_eq!(HookArgs::parse(&[]), HookArgs::default());
    }

    #[test]
    fn test_hook_args_path_with_spaces() {
        let args = ["data:/path with spaces/task".to_string()];
        assert_eq!(
            HookArgs::parse(&args).data,
            Some(PathBuf::from("/path with spaces/task"))
        );
    }

    #[test]
    fn test_hook_args_unknown_tokens() {
        let args = ["unknown:value".to_string(), "--unknown".to_string()];
        assert_eq!(HookArgs::parse(&args), HookArgs::default());
    }

    #[test]
    fn test_expand_path() {
        // This will only work if HOME is set
        if std::env::var("HOME").is_ok() {
            let expanded =
                Config::expand_path("~/.task/notes").expect("Failed to expand path in test");
            assert!(expanded.to_string_lossy().contains(".task/notes"));
            assert!(!expanded.to_string_lossy().starts_with('~'));
        }
    }

    #[test]
    fn test_expand_path_no_tilde() {
        let path = "/tmp/test";
        let expanded = Config::expand_path(path).expect("Failed to expand path in test");
        assert_eq!(expanded.to_string_lossy(), path);
    }
}
