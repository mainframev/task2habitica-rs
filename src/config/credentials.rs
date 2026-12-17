use std::{
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use crate::error::{Error, Result};

#[derive(Default)]
pub struct Credentials {
    pub user_id: Option<String>,
    pub api_key: Option<String>,
}

pub fn credentials_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("TASK2HABITICA_CREDENTIALS") {
        return Ok(PathBuf::from(path));
    }

    dirs::config_dir()
        .map(|dir| dir.join("task2habitica").join("credentials"))
        .ok_or_else(|| Error::config("Could not determine configuration directory"))
}

pub fn read_credentials_file(path: &Path) -> Result<Option<Credentials>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::config(format!(
                "Failed to read credentials file {}: {}",
                path.display(),
                error
            )));
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            eprintln!(
                "Warning: credentials file {} allows group or other access; use chmod 600 on this file.",
                path.display()
            );
        }
    }

    let content = std::io::read_to_string(file).map_err(|error| {
        Error::config(format!(
            "Failed to read credentials file {}: {}",
            path.display(),
            error
        ))
    })?;
    let mut credentials = Credentials::default();
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value)
            .trim();
        let value = (!value.is_empty()).then(|| value.to_string());
        match key.trim() {
            "HABITICA_USER_ID" => credentials.user_id = value,
            "HABITICA_API_KEY" => credentials.api_key = value,
            _ => {}
        }
    }
    Ok(Some(credentials))
}

pub fn write_credentials_file(path: &Path, user_id: &str, api_key: &str) -> Result<()> {
    if [user_id, api_key]
        .iter()
        .any(|value| value.contains(['\n', '\r']))
    {
        return Err(Error::config(
            "Habitica credentials must not contain newlines",
        ));
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    let mut temporary_path = path.as_os_str().to_os_string();
    temporary_path.push(".tmp");
    let temporary_path = PathBuf::from(temporary_path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Exclusive creation refuses stale files and symlinks before writing secrets.
    let mut file = options.open(&temporary_path).map_err(|error| {
        Error::config(format!(
            "Failed to create private credentials file {}: {}",
            temporary_path.display(),
            error
        ))
    })?;
    let result = (|| {
        writeln!(
            file,
            "HABITICA_USER_ID={user_id}\nHABITICA_API_KEY={api_key}"
        )?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary_path, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary_path);
        return Err(Error::config(format!(
            "Failed to write credentials file {}: {}",
            path.display(),
            error
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        fs::write(
            &path,
            "\n # comment\nUNKNOWN=ignored\ninvalid\n HABITICA_USER_ID = \" test-user \" \n\
             HABITICA_API_KEY='test-key=with-equals'\n",
        )
        .unwrap();
        let credentials = read_credentials_file(&path).unwrap().unwrap();
        assert_eq!(credentials.user_id.as_deref(), Some("test-user"));
        assert_eq!(credentials.api_key.as_deref(), Some("test-key=with-equals"));
    }

    #[test]
    fn missing_and_partial_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        assert!(read_credentials_file(&path).unwrap().is_none());
        fs::write(&path, "HABITICA_USER_ID=test-user\nHABITICA_API_KEY=\"\"\n").unwrap();
        let credentials = read_credentials_file(&path).unwrap().unwrap();
        assert_eq!(credentials.user_id.as_deref(), Some("test-user"));
        assert!(credentials.api_key.is_none());
        assert!(read_credentials_file(dir.path()).is_err());
    }

    #[test]
    fn private_round_trip_and_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/credentials");
        write_credentials_file(&path, "old-user", "old-test-key").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_credentials_file(&path, "test-user", "test-key").unwrap();
        let credentials = read_credentials_file(&path).unwrap().unwrap();
        assert_eq!(credentials.user_id.as_deref(), Some("test-user"));
        assert_eq!(credentials.api_key.as_deref(), Some("test-key"));
        assert!(!path.with_extension("tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn refuses_newlines_without_changing_existing_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        write_credentials_file(&path, "test-user", "test-key").unwrap();
        let original = fs::read(&path).unwrap();
        for (user, key) in [
            ("test-user\ninjected", "test-key"),
            ("test-user", "test-key\ninjected"),
            ("test-user", "test-key\rinjected"),
        ] {
            assert!(matches!(
                write_credentials_file(&path, user, key),
                Err(Error::ConfigError(_))
            ));
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn refuses_existing_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        let temporary_path = dir.path().join("credentials.tmp");
        fs::write(&temporary_path, "do not overwrite").unwrap();
        assert!(write_credentials_file(&path, "test-user", "test-key").is_err());
        assert_eq!(
            fs::read_to_string(&temporary_path).unwrap(),
            "do not overwrite"
        );
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_temporary_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        let victim = dir.path().join("unrelated");
        fs::write(&victim, "do not overwrite").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join("credentials.tmp")).unwrap();
        assert!(write_credentials_file(&path, "test-user", "test-key").is_err());
        assert_eq!(fs::read_to_string(victim).unwrap(), "do not overwrite");
    }
}
