use std::{env, path::PathBuf, process::Command};

use crate::error::{Error, Result};

pub(crate) mod credentials;

use credentials::{credentials_path, read_credentials_file};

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

/// Configuration loaded from the environment, credentials file and .taskrc.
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

        let (habitica_user_id, habitica_api_key) = Self::habitica_credentials()?;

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

    /// Resolve both credentials once, sharing the same lookup order with setup.
    pub(crate) fn habitica_credentials() -> Result<(String, String)> {
        let mut user_id = Self::environment_credential("HABITICA_USER_ID");
        let mut api_key = Self::environment_credential("HABITICA_API_KEY");
        if user_id.is_none() || api_key.is_none() {
            let file = read_credentials_file(&credentials_path()?)?.unwrap_or_default();
            user_id = user_id.or(file.user_id);
            api_key = api_key.or(file.api_key);
        }

        Ok((
            user_id.map_or_else(|| Self::get_taskrc_value("rc.habitica.user_id"), Ok)?,
            api_key.map_or_else(|| Self::get_taskrc_value("rc.habitica.api_key"), Ok)?,
        ))
    }

    fn environment_credential(name: &str) -> Option<String> {
        env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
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

    // Child processes isolate environment changes from parallel tests.
    #[cfg(unix)]
    #[test]
    fn test_credential_lookup_order() {
        use std::{fs, os::unix::fs::PermissionsExt};

        const CHILD: &str = "TASK2HABITICA_TEST_CREDENTIAL_CHILD";
        if env::var_os(CHILD).is_some() {
            let result = Config::load_with(
                false,
                &HookArgs {
                    version: Some("3.4.2".to_string()),
                    data: Some(PathBuf::from("/test/data")),
                },
            );
            if env::var("EXPECTED_USER").unwrap() == "error" {
                assert!(matches!(result, Err(Error::ConfigError(_))));
            } else {
                let config = result.unwrap();
                assert_eq!(config.habitica_user_id, env::var("EXPECTED_USER").unwrap());
                assert_eq!(config.habitica_api_key, env::var("EXPECTED_KEY").unwrap());
                assert_eq!(config.data_location, PathBuf::from("/test/data"));
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let task = dir.path().join("task");
        let log = dir.path().join("calls");
        fs::write(
            &task,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CALL_LOG\"\n\
             case \"$*\" in\n\
             'rc.hooks=off _get rc.habitica.user_id') echo taskrc-user;;\n\
             'rc.hooks=off _get rc.habitica.api_key') echo taskrc-test-key;;\n\
             'rc.hooks=off _get rc.tasknote.'*) :;;\n\
             *) exit 1;;\nesac\n",
        )
        .unwrap();
        fs::set_permissions(&task, fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("credentials");
        let missing = dir.path().join("missing");
        for (contents, env_user, env_key, expected_user, expected_key, use_missing) in [
            (
                "HABITICA_USER_ID=file-user\nHABITICA_API_KEY=file-test-key\n",
                " env-user ",
                "env-test-key",
                "env-user",
                "env-test-key",
                false,
            ),
            (
                "HABITICA_USER_ID=file-user\nHABITICA_API_KEY=file-test-key\n",
                "",
                "",
                "file-user",
                "file-test-key",
                false,
            ),
            (
                "HABITICA_USER_ID=file-user\nHABITICA_API_KEY=file-test-key\n",
                "env-user",
                " ",
                "env-user",
                "file-test-key",
                false,
            ),
            (
                "HABITICA_USER_ID=file-user\n",
                "",
                "",
                "file-user",
                "taskrc-test-key",
                false,
            ),
            (
                "HABITICA_USER_ID=''\nHABITICA_API_KEY= \n",
                "",
                "",
                "taskrc-user",
                "taskrc-test-key",
                false,
            ),
            ("", "", "", "taskrc-user", "taskrc-test-key", true),
        ] {
            fs::write(&path, contents).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::write(&log, "").unwrap();
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "config::tests::test_credential_lookup_order",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("PATH", dir.path())
                .env("CALL_LOG", &log)
                .env(
                    "TASK2HABITICA_CREDENTIALS",
                    if use_missing { &missing } else { &path },
                )
                .env("HABITICA_USER_ID", env_user)
                .env("HABITICA_API_KEY", env_key)
                .env("EXPECTED_USER", expected_user)
                .env("EXPECTED_KEY", expected_key)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            let calls = fs::read_to_string(&log).unwrap();
            assert_eq!(
                calls.matches("rc.habitica.user_id").count(),
                usize::from(expected_user == "taskrc-user")
            );
            assert_eq!(
                calls.matches("rc.habitica.api_key").count(),
                usize::from(expected_key == "taskrc-test-key")
            );
            assert!(!calls.contains("rc.data.location"));
            let warnings = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                warnings.matches("chmod 600").count(),
                usize::from(!use_missing && env_key.trim().is_empty())
            );
        }

        // An unreadable source must not override complete environment credentials.
        for (user, key, expected) in [("env-user", "env-test-key", "env-user"), ("", "", "error")] {
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", "config::tests::test_credential_lookup_order"])
                .env(CHILD, "1")
                .env("TASK2HABITICA_CREDENTIALS", dir.path())
                .env("PATH", dir.path())
                .env("CALL_LOG", &log)
                .env("HABITICA_USER_ID", user)
                .env("HABITICA_API_KEY", key)
                .env("EXPECTED_USER", expected)
                .env("EXPECTED_KEY", key)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
}
