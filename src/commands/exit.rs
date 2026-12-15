use std::path::Path;

use crate::{error::Result, habitica::StatsCache};

/// Handle the 'exit' hook command
pub fn handle_exit(stats_path: &Path) -> Result<()> {
    // Load stats cache
    if let Some(cache) = StatsCache::load(stats_path)? {
        // Get and display stat diffs
        let messages = cache.get_diff_messages();
        for message in messages {
            println!("{}", message);
        }

        // Delete the cache file
        StatsCache::delete(stats_path)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_cache_is_ok() {
        let directory = tempfile::tempdir().expect("temporary directory");
        handle_exit(&directory.path().join("missing.json")).expect("no cache is not an error");
    }

    #[test]
    fn malformed_cache_is_preserved() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("stats.json");
        std::fs::write(&path, "invalid json").expect("write cache");
        assert!(handle_exit(&path).is_err());
        assert!(path.exists());
    }
}
