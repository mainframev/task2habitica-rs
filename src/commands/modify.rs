use std::io::{self, BufRead};

use crate::{
    config::Config,
    error::Result,
    habitica::{HabiticaClient, HabiticaTask, StatsCache},
    sync::{converter, ConflictResolver},
    taskwarrior::{NotesManager, Task, TaskwarriorClient},
};

/// Whether `old` and `new` differ in any way Habitica cares about.
/// `modified` is ignored: Taskwarrior bumps it on every change.
fn habitica_view_changed(old: &Task, new: &Task, note: Option<&str>) -> Result<bool> {
    let strip = |t: Option<HabiticaTask>| {
        t.map(|h| HabiticaTask {
            updated_at: None,
            ..h
        })
    };
    let old_h = strip(converter::taskwarrior_to_habitica(old, note)?);
    let new_h = strip(converter::taskwarrior_to_habitica(new, note)?);
    Ok(old_h != new_h)
}

/// Handle the 'modify' hook command
pub fn handle_modify(config: &Config) -> Result<()> {
    // Read old and new task JSON from stdin
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();

    let old_task_json = lines
        .next()
        .ok_or_else(|| crate::error::Error::custom("No old task provided"))??;
    let new_task_json = lines
        .next()
        .ok_or_else(|| crate::error::Error::custom("No new task provided"))??;

    let old_task: Task = serde_json::from_str(&old_task_json)?;
    let new_task: Task = serde_json::from_str(&new_task_json)?;

    // Check if note was recently modified
    let notes_manager = NotesManager::new(config);
    let note_recently_changed = notes_manager.note_recently_modified(&new_task)?;

    // Check if note annotations changed
    let old_note_annos = old_task.filter_note_annotations(&config.task_note_prefix);
    let new_note_annos = new_task.filter_note_annotations(&config.task_note_prefix);

    // Read note content
    let note_content = notes_manager.read_note(&new_task)?;

    // If tasks are equivalent and note hasn't changed, just output the new task
    if !habitica_view_changed(&old_task, &new_task, note_content.as_deref())?
        && !note_recently_changed
        && old_note_annos == new_note_annos
    {
        let output_json = serde_json::to_string(&new_task)?;
        println!("{}", output_json);
        return Ok(());
    }

    // Tasks have changed, so we need to sync
    let tw_client = TaskwarriorClient::new();
    let h_client = HabiticaClient::new(config)?;
    let resolver = ConflictResolver::new(config, &tw_client, &h_client);

    // Load or create stats cache
    let mut stats_cache = StatsCache::load(&config.stats_cache_path())?
        .or_else(|| h_client.get_user_stats().ok().map(StatsCache::new));

    // Modify task on Habitica
    let updated_task = resolver.modify_on_habitica(&old_task, &new_task, &mut stats_cache)?;

    // Save stats cache
    if let Some(cache) = &stats_cache {
        cache.save(&config.stats_cache_path())?;
    }

    // Output the updated task JSON to stdout
    let output_json = serde_json::to_string(&updated_task)?;
    println!("{}", output_json);

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::taskwarrior::{TaskDifficulty, TaskStatus, TaskType};

    fn test_tw_task() -> Task {
        Task {
            uuid: uuid::Uuid::new_v4(),
            description: "Test task".to_string(),
            status: TaskStatus::Pending,
            modified: Some(Utc::now()),
            due: None,
            annotations: None,
            habitica_uuid: Some(uuid::Uuid::new_v4()),
            habitica_difficulty: Some(TaskDifficulty::Easy),
            habitica_task_type: Some(TaskType::Todo),
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn test_modified_only_does_not_change_habitica_view() {
        let mut old = test_tw_task();
        let mut new = old.clone();
        let now = Utc::now();
        old.modified = Some(now - chrono::Duration::seconds(1));
        new.modified = Some(now);

        assert!(!habitica_view_changed(&old, &new, None).unwrap());
    }

    #[test]
    fn test_description_changes_habitica_view() {
        let old = test_tw_task();
        let mut new = old.clone();
        new.description = "Updated task".to_string();

        assert!(habitica_view_changed(&old, &new, None).unwrap());
    }

    #[test]
    fn test_completion_changes_habitica_view() {
        let old = test_tw_task();
        let mut new = old.clone();
        new.status = TaskStatus::Completed;

        assert!(habitica_view_changed(&old, &new, None).unwrap());
    }

    #[test]
    fn test_deletion_changes_habitica_view() {
        let old = test_tw_task();
        let mut new = old.clone();
        new.status = TaskStatus::Deleted;

        assert!(habitica_view_changed(&old, &new, None).unwrap());
    }

    #[test]
    fn test_extra_only_does_not_change_habitica_view() {
        let old = test_tw_task();
        let mut new = old.clone();
        new.extra
            .insert("tags".to_string(), serde_json::json!(["x"]));

        assert!(!habitica_view_changed(&old, &new, None).unwrap());
    }
}
