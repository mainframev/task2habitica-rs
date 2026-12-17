use std::collections::HashMap;

use uuid::Uuid;

use crate::{
    config::Config,
    error::{Error, Result},
    habitica::{HabiticaClient, StatsCache},
    sync::{converter, ConflictResolver, ResolutionAction},
    taskwarrior::{TaskStatus, TaskStore, TaskwarriorClient},
};

pub fn handle_sync(config: &Config, force: bool) -> Result<()> {
    let tw_client = TaskwarriorClient::new();
    let h_client = HabiticaClient::new(config)?;
    run_sync(config, &tw_client, &h_client, force)
}

/// Sync tasks using the supplied task store and Habitica client
pub fn run_sync(
    config: &Config,
    tw_client: &impl TaskStore,
    h_client: &HabiticaClient,
    force: bool,
) -> Result<()> {
    let resolver = ConflictResolver::new(config, h_client);

    println!("Syncing tasks between Taskwarrior and Habitica...\n");

    // Get tasks from both sides
    let tw_only = tw_client.get_pending_without_habitica()?;
    let tw_synced = tw_client.get_tasks_with_habitica()?;
    let h_tasks = h_client.get_all_tasks()?;

    // Get current user stats
    let mut current_stats = h_client.get_user_stats()?;

    // Check linked tasks before either sync phase can make changes.
    let h_tasks_map: HashMap<Uuid, _> = h_tasks
        .iter()
        .filter_map(|t| t.id.map(|id| (id, t)))
        .collect();

    let tw_synced_map: HashMap<Uuid, _> = tw_synced
        .iter()
        .filter_map(|t| t.habitica_uuid.map(|id| (id, t)))
        .collect();

    let linked_open = tw_synced
        .iter()
        .filter(|t| !matches!(t.status, TaskStatus::Completed | TaskStatus::Deleted))
        .count();
    let would_remove = tw_synced
        .iter()
        .filter(|t| !matches!(t.status, TaskStatus::Completed | TaskStatus::Deleted))
        .filter(|t| {
            t.habitica_uuid
                .is_some_and(|id| !h_tasks_map.contains_key(&id))
        })
        .count();

    if !force
        && ((h_tasks_map.is_empty() && would_remove > 0)
            || (would_remove >= 5 && would_remove * 2 > linked_open))
    {
        return Err(Error::SyncConflict(format!(
            "Refusing to remove {would_remove} of {linked_open} open linked tasks. \
             Nothing was changed, including in the removal phase. \
             Check HABITICA_USER_ID and your Habitica task list, then use --force \
             to allow these removals."
        )));
    }

    let mut failures = Vec::new();

    // Handle tasks that only exist in Taskwarrior
    for tw_task in tw_only {
        println!("Task: {}", tw_task.description);
        println!("    Status: Created in Taskwarrior.");
        println!("    Action: Pushing to Habitica and updating Habitica ID in Taskwarrior.");
        println!();

        let mut stats_cache = Some(StatsCache::new(current_stats.clone()));
        let result = (|| -> Result<()> {
            let updated_task = resolver.push_to_habitica(&tw_task, &mut stats_cache)?;
            tw_client.import(&updated_task).map_err(|error| {
                if tw_task.habitica_uuid.is_none() {
                    if let Some(id) = updated_task.habitica_uuid {
                        return resolver.rollback_created_task(id, &error);
                    }
                }
                error
            })?;
            Ok(())
        })();

        if let Some(cache) = stats_cache {
            if let Some(new_stats) = cache.current.clone() {
                current_stats = new_stats;
            }
            for msg in cache.get_diff_messages() {
                println!("    {}", msg);
            }
        }
        if let Err(error) = result {
            println!("    Error: {error}");
            failures.push(format!("{}: {error}", tw_task.description));
        }
    }

    // Get all unique Habitica UUIDs
    let mut all_h_uuids: Vec<Uuid> = h_tasks_map.keys().copied().collect();
    all_h_uuids.extend(tw_synced_map.keys().copied());
    all_h_uuids.sort();
    all_h_uuids.dedup();

    // Process each task
    for h_uuid in all_h_uuids {
        let h_task_opt = h_tasks_map.get(&h_uuid);
        let tw_task_opt = tw_synced_map.get(&h_uuid);
        let mut stats_cache = None;

        let result = (|| -> Result<()> {
            match (h_task_opt, tw_task_opt) {
                (Some(h_task), None) => {
                    // Task only exists on Habitica
                    println!("Task: {}", h_task.text);
                    println!("    Status: Created on Habitica.");
                    println!("    Action: Importing into Taskwarrior.");
                    println!();

                    let tw_task = resolver.pull_from_habitica(h_task, None)?;
                    tw_client.import(&tw_task)?;
                }

                (None, Some(tw_task)) => {
                    // Task was deleted on Habitica
                    println!("Task: {}", tw_task.description);
                    println!("    Status: Deleted on Habitica.");

                    if tw_task.status == TaskStatus::Completed {
                        println!("    Action: Already completed in Taskwarrior. Leaving status as Completed. Unsetting Habitica ID.");
                        let mut updated = (*tw_task).clone();
                        updated.habitica_uuid = None;
                        tw_client.import(&updated)?;
                    } else {
                        println!("    Action: Setting status to Deleted in Taskwarrior. Unsetting Habitica ID.");
                        let mut updated = (*tw_task).clone();
                        updated.status = TaskStatus::Deleted;
                        updated.habitica_uuid = None;
                        tw_client.import(&updated)?;
                    }
                    println!();
                }

                (Some(h_task), Some(tw_task)) => {
                    // Task exists on both sides
                    match resolver.resolve(tw_task, h_task) {
                        ResolutionAction::NoChange => {
                            if config.verbose {
                                println!("Habitica Task:    {}", h_task.text);
                                println!("Taskwarrior Task: {}", tw_task.description);
                                println!("    Status: Exists on both Habitica and Taskwarrior.");
                                println!("    Action: Tasks are equal. Doing nothing.");
                                println!();
                            }
                        }

                        ResolutionAction::UseHabitica => {
                            println!("Habitica Task:    {}", h_task.text);
                            println!("Taskwarrior Task: {}", tw_task.description);
                            println!("    Status: Exists on both Habitica and Taskwarrior.");
                            println!("    Action: Habitica task is most recently modified. Updating in Taskwarrior.");
                            println!();

                            let updated_tw = resolver.pull_from_habitica(h_task, Some(tw_task))?;
                            tw_client.import(&updated_tw)?;
                        }

                        ResolutionAction::UseTaskwarrior => {
                            println!("Habitica Task:    {}", h_task.text);
                            println!("Taskwarrior Task: {}", tw_task.description);
                            println!("    Status: Exists on both Habitica and Taskwarrior.");
                            println!("    Action: Taskwarrior task is most recently modified. Updating on Habitica.");

                            stats_cache = Some(StatsCache::new(current_stats.clone()));
                            // The old view must not touch the local note file.
                            let old_tw = converter::habitica_to_taskwarrior(h_task, Some(tw_task))?;
                            let updated_tw =
                                resolver.modify_on_habitica(&old_tw, tw_task, &mut stats_cache)?;
                            tw_client.import(&updated_tw)?;
                        }
                    }
                }

                (None, None) => {
                    // This shouldn't happen since we only iterate over keys that
                    // exist in at least one map, but we need to
                    // handle it for completeness
                }
            }
            Ok(())
        })();

        if let Some(cache) = stats_cache {
            if let Some(new_stats) = cache.current.clone() {
                current_stats = new_stats;
            }
            for msg in cache.get_diff_messages() {
                println!("    {}", msg);
            }
            println!();
        }
        if let Err(error) = result {
            println!("    Error: {error}");
            let description = tw_task_opt.map_or_else(
                || h_task_opt.map_or("", |task| task.text.as_str()),
                |task| task.description.as_str(),
            );
            failures.push(format!("{description}: {error}"));
        }
    }

    if !failures.is_empty() {
        println!("\nFailed to sync:");
        for failure in &failures {
            println!("    {failure}");
        }
        return Err(Error::custom(format!(
            "{} task(s) failed to sync",
            failures.len()
        )));
    }

    println!("Sync complete!");
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{cell::RefCell, time::Duration};

    use crate::taskwarrior::Task;

    use super::*;

    struct FakeStore {
        tasks: Vec<Task>,
        imported: RefCell<Vec<Task>>,
        fail_import: Option<Uuid>,
    }

    impl TaskStore for FakeStore {
        fn get_pending_without_habitica(&self) -> Result<Vec<Task>> {
            Ok(self
                .tasks
                .iter()
                .filter(|t| t.habitica_uuid.is_none() && t.status == TaskStatus::Pending)
                .cloned()
                .collect())
        }

        fn get_tasks_with_habitica(&self) -> Result<Vec<Task>> {
            Ok(self
                .tasks
                .iter()
                .filter(|t| t.habitica_uuid.is_some())
                .cloned()
                .collect())
        }

        fn import(&self, task: &Task) -> Result<String> {
            if self
                .fail_import
                .is_some_and(|id| id == task.uuid || Some(id) == task.habitica_uuid)
            {
                return Err(Error::custom("test import failure"));
            }
            self.imported.borrow_mut().push(task.clone());
            Ok(String::new())
        }
    }

    fn test_config(directory: &tempfile::TempDir) -> Config {
        Config {
            habitica_user_id: "test-user".to_string(),
            habitica_api_key: "test-key".to_string(),
            task_note_dir: directory.path().join("notes"),
            task_note_prefix: "[tasknote]".to_string(),
            task_note_extension: ".txt".to_string(),
            data_location: directory.path().to_path_buf(),
            verbose: false,
        }
    }

    fn test_store(tasks: Vec<Task>) -> FakeStore {
        FakeStore {
            tasks,
            imported: RefCell::new(Vec::new()),
            fail_import: None,
        }
    }

    fn linked_task(id: Uuid, status: TaskStatus) -> Task {
        Task {
            uuid: Uuid::new_v4(),
            description: "Test task".to_string(),
            status,
            modified: None,
            due: None,
            annotations: None,
            habitica_uuid: Some(id),
            habitica_difficulty: None,
            habitica_task_type: None,
            extra: serde_json::Map::new(),
        }
    }

    fn mock_sync_reads(
        server: &mut mockito::Server,
        todos: serde_json::Value,
    ) -> Vec<mockito::Mock> {
        let mut mocks = Vec::new();
        for (task_type, data) in [
            ("todos", todos),
            ("dailys", serde_json::json!([])),
            ("_allCompletedTodos", serde_json::json!([])),
        ] {
            mocks.push(
                server
                    .mock("GET", "/v3/tasks/user")
                    .match_query(mockito::Matcher::UrlEncoded(
                        "type".into(),
                        task_type.into(),
                    ))
                    .with_status(200)
                    .with_header("content-type", "application/json")
                    .with_body(serde_json::json!({"success": true, "data": data}).to_string())
                    .expect(1)
                    .create(),
            );
        }
        mocks.push(
            server
                .mock("GET", "/v4/user")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    r#"{"success":true,"data":{"stats":{"hp":50,"mp":10,"exp":0,"gp":0,"lvl":1}}}"#,
                )
                .expect(1)
                .create(),
        );
        mocks
    }

    fn todo(id: Uuid) -> serde_json::Value {
        serde_json::json!([{
            "id": id, "text": "Test task", "notes": "", "type": "todo",
            "priority": 1, "completed": false, "updatedAt": "2026-01-01T00:00:00Z"
        }])
    }

    fn assert_taskwarrior_winner_preserves_local_note(remote_note: &str) {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let id = Uuid::new_v4();
        let now = chrono::Utc::now();
        let mut task = linked_task(id, TaskStatus::Pending);
        task.description = "new text".to_string();
        task.modified = Some(now);
        let notes_manager = crate::taskwarrior::NotesManager::new(&config);
        notes_manager.write_note(&task, "local note").unwrap();
        let note_path = notes_manager.note_path(&task);
        let store = test_store(vec![task.clone()]);
        let mocks = mock_sync_reads(
            &mut server,
            serde_json::json!([{
                "id": id, "text": "old text", "notes": remote_note, "type": "todo",
                "priority": 1, "completed": false,
                "updatedAt": now - chrono::Duration::days(1)
            }]),
        );
        let update = server
            .mock("PUT", format!("/v3/tasks/{id}").as_str())
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "text": "new text", "notes": "local note"
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                serde_json::json!({
                    "success": true,
                    "data": {
                        "id": id, "text": "new text", "notes": "local note", "type": "todo",
                        "priority": 1, "completed": false, "updatedAt": now
                    }
                })
                .to_string(),
            )
            .expect(1)
            .create();

        run_sync(&config, &store, &client, false).unwrap();

        assert_eq!(std::fs::read_to_string(note_path).unwrap(), "local note");
        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0], task);
        update.assert();
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn taskwarrior_winner_does_not_overwrite_local_note() {
        assert_taskwarrior_winner_preserves_local_note("remote note");
    }

    #[test]
    fn taskwarrior_winner_does_not_delete_local_note_when_remote_note_is_empty() {
        assert_taskwarrior_winner_preserves_local_note("");
    }

    fn todos(tasks: &[Task]) -> serde_json::Value {
        serde_json::Value::Array(
            tasks
                .iter()
                .map(|task| todo(task.habitica_uuid.unwrap())[0].clone())
                .collect(),
        )
    }

    #[test]
    fn empty_habitica_list_refuses_sync_before_any_writes() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let mocks = mock_sync_reads(&mut server, serde_json::json!([]));
        let create = server.mock("POST", "/v3/tasks/user").expect(0).create();
        let linked = linked_task(Uuid::new_v4(), TaskStatus::Pending);
        let mut unlinked = linked.clone();
        unlinked.uuid = Uuid::new_v4();
        unlinked.habitica_uuid = None;
        let store = test_store(vec![linked, unlinked]);

        let result = run_sync(&config, &store, &client, false);

        assert!(matches!(result, Err(Error::SyncConflict(message))
            if message.contains("1 of 1")
                && message.contains("Nothing was changed")
                && message.contains("removal phase")
                && message.contains("HABITICA_USER_ID")
                && message.contains("--force")));
        assert!(store.imported.borrow().is_empty());
        assert!(!config.task_note_dir.exists());
        create.assert();
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn five_of_six_missing_linked_tasks_refuse_sync() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let mut tasks: Vec<_> = (0..6)
            .map(|_| linked_task(Uuid::new_v4(), TaskStatus::Pending))
            .collect();
        let mocks = mock_sync_reads(&mut server, todos(&tasks[..1]));
        // Closed linked tasks must not dilute the fraction of open tasks being removed.
        for status in [TaskStatus::Completed, TaskStatus::Deleted] {
            tasks.extend((0..6).map(|_| linked_task(Uuid::new_v4(), status)));
        }
        let store = test_store(tasks);

        let result = run_sync(&config, &store, &client, false);

        assert!(matches!(result, Err(Error::SyncConflict(message))
            if message.contains("5 of 6")));
        assert!(store.imported.borrow().is_empty());
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn one_of_six_missing_linked_tasks_is_deleted_and_unlinked() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let tasks: Vec<_> = (0..6)
            .map(|_| linked_task(Uuid::new_v4(), TaskStatus::Pending))
            .collect();
        let mocks = mock_sync_reads(&mut server, todos(&tasks[..5]));
        let missing_uuid = tasks[5].uuid;
        let store = test_store(tasks);

        run_sync(&config, &store, &client, false).unwrap();

        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].uuid, missing_uuid);
        assert_eq!(imported[0].status, TaskStatus::Deleted);
        assert_eq!(imported[0].habitica_uuid, None);
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn bulk_removal_respects_count_percentage_and_force_boundaries() {
        for (total, missing, force, refused) in [
            (6, 4, false, false),
            (10, 5, false, false),
            (9, 5, false, true),
            (6, 5, true, false),
        ] {
            let mut server = mockito::Server::new();
            let directory = tempfile::tempdir().unwrap();
            let config = test_config(&directory);
            let client =
                HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
            let tasks: Vec<_> = (0..total)
                .map(|_| linked_task(Uuid::new_v4(), TaskStatus::Waiting))
                .collect();
            let mocks = mock_sync_reads(&mut server, todos(&tasks[..total - missing]));
            let store = test_store(tasks);

            let result = run_sync(&config, &store, &client, force);

            if refused {
                assert!(matches!(result, Err(Error::SyncConflict(_))));
                assert!(store.imported.borrow().is_empty());
            } else {
                result.unwrap();
                let imported = store.imported.borrow();
                assert_eq!(imported.len(), missing);
                assert!(
                    imported
                        .iter()
                        .all(|task| task.status == TaskStatus::Deleted
                            && task.habitica_uuid.is_none())
                );
            }
            for mock in mocks {
                mock.assert();
            }
        }
    }

    #[test]
    fn imports_habitica_only_todo() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let id = Uuid::new_v4();
        let mocks = mock_sync_reads(&mut server, todo(id));
        let store = test_store(Vec::new());

        run_sync(&config, &store, &client, false).unwrap();

        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].habitica_uuid, Some(id));
        assert_eq!(imported[0].status, TaskStatus::Pending);
        assert_eq!(imported[0].description, "Test task");
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn failed_push_import_rolls_back_and_continues_both_phases() {
        for delete_status in [200, 500] {
            let mut server = mockito::Server::new();
            let directory = tempfile::tempdir().unwrap();
            let config = test_config(&directory);
            let client =
                HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
            let remote_id = Uuid::new_v4();
            let mocks = mock_sync_reads(&mut server, todo(remote_id));
            let tasks: Vec<_> = (0..2)
                .map(|_| {
                    let mut task = linked_task(Uuid::new_v4(), TaskStatus::Pending);
                    task.habitica_uuid = None;
                    task.description = task.uuid.to_string();
                    task
                })
                .collect();
            let failed_uuid = tasks[0].uuid;
            let successful_uuid = tasks[1].uuid;
            let created_ids = [Uuid::new_v4(), Uuid::new_v4()];
            let creates: Vec<_> = tasks
                .iter()
                .zip(created_ids)
                .map(|(task, id)| {
                    server
                        .mock("POST", "/v3/tasks/user")
                        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                            "text": task.description
                        })))
                        .with_status(200)
                        .with_header("content-type", "application/json")
                        .with_body(
                            serde_json::json!({"success": true, "data": todo(id)[0]}).to_string(),
                        )
                        .expect(1)
                        .create()
                })
                .collect();
            let delete = server
                .mock("DELETE", format!("/v3/tasks/{}", created_ids[0]).as_str())
                .with_status(delete_status)
                .with_header("content-type", "application/json")
                .with_body(r#"{"success":true}"#)
                .expect(1)
                .create();
            let keep = server
                .mock("DELETE", format!("/v3/tasks/{}", created_ids[1]).as_str())
                .expect(0)
                .create();
            let mut store = test_store(tasks);
            store.fail_import = Some(failed_uuid);

            let error = run_sync(&config, &store, &client, false).unwrap_err();

            assert_eq!(error.to_string(), "1 task(s) failed to sync");
            let imported = store.imported.borrow();
            assert_eq!(imported.len(), 2);
            assert_eq!(imported[0].uuid, successful_uuid);
            assert_eq!(imported[0].habitica_uuid, Some(created_ids[1]));
            assert_eq!(imported[1].habitica_uuid, Some(remote_id));
            delete.assert();
            keep.assert();
            for mock in mocks.into_iter().chain(creates) {
                mock.assert();
            }
        }
    }

    #[test]
    fn failed_habitica_only_import_does_not_stop_later_imports() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let failed_id = Uuid::from_u128(1);
        let successful_id = Uuid::from_u128(2);
        let mocks = mock_sync_reads(
            &mut server,
            serde_json::json!([todo(failed_id)[0], todo(successful_id)[0]]),
        );
        let delete = server
            .mock("DELETE", mockito::Matcher::Any)
            .expect(0)
            .create();
        let mut store = test_store(Vec::new());
        store.fail_import = Some(failed_id);

        let error = run_sync(&config, &store, &client, false).unwrap_err();

        assert_eq!(error.to_string(), "1 task(s) failed to sync");
        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].habitica_uuid, Some(successful_id));
        delete.assert();
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn failed_creates_are_counted_and_do_not_stop_the_pull_phase() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let remote_id = Uuid::new_v4();
        let mocks = mock_sync_reads(&mut server, todo(remote_id));
        let tasks = (0..2)
            .map(|_| {
                let mut task = linked_task(Uuid::new_v4(), TaskStatus::Pending);
                task.habitica_uuid = None;
                task
            })
            .collect();
        let store = test_store(tasks);
        let create = server
            .mock("POST", "/v3/tasks/user")
            .with_status(500)
            .expect(2)
            .create();
        let delete = server
            .mock("DELETE", mockito::Matcher::Any)
            .expect(0)
            .create();

        let error = run_sync(&config, &store, &client, false).unwrap_err();

        assert_eq!(error.to_string(), "2 task(s) failed to sync");
        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].habitica_uuid, Some(remote_id));
        create.assert();
        delete.assert();
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn linked_task_failures_do_not_stop_later_imports() {
        for action in ["remove", "pull", "update", "import_after_update"] {
            let mut server = mockito::Server::new();
            let directory = tempfile::tempdir().unwrap();
            let config = test_config(&directory);
            let client =
                HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
            let failed_id = Uuid::from_u128(1);
            let successful_id = Uuid::from_u128(2);
            let mut failed_task = linked_task(failed_id, TaskStatus::Pending);
            failed_task.description = "Local task".to_string();
            failed_task.modified = Some(if action == "pull" {
                chrono::DateTime::from_timestamp(0, 0).unwrap()
            } else {
                chrono::Utc::now()
            });
            let remote_tasks = if action == "remove" {
                todo(successful_id)
            } else {
                serde_json::json!([todo(failed_id)[0], todo(successful_id)[0]])
            };
            let mocks = mock_sync_reads(&mut server, remote_tasks);
            let should_update = matches!(action, "update" | "import_after_update");
            let update = server
                .mock("PUT", format!("/v3/tasks/{failed_id}").as_str())
                .with_status(if action == "update" { 500 } else { 200 })
                .with_header("content-type", "application/json")
                .with_body(
                    serde_json::json!({"success": true, "data": todo(failed_id)[0]}).to_string(),
                )
                .expect(usize::from(should_update))
                .create();
            let delete = server
                .mock("DELETE", mockito::Matcher::Any)
                .expect(0)
                .create();
            let mut store = test_store(vec![failed_task.clone()]);
            if action != "update" {
                store.fail_import = Some(failed_task.uuid);
            }

            let error = run_sync(&config, &store, &client, false).unwrap_err();

            assert_eq!(error.to_string(), "1 task(s) failed to sync");
            let imported = store.imported.borrow();
            assert_eq!(imported.len(), 1);
            assert_eq!(imported[0].habitica_uuid, Some(successful_id));
            update.assert();
            delete.assert();
            for mock in mocks {
                mock.assert();
            }
        }
    }

    #[test]
    fn force_allows_missing_linked_pending_task_to_be_deleted_and_unlinked() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let mocks = mock_sync_reads(&mut server, serde_json::json!([]));
        let task = linked_task(Uuid::new_v4(), TaskStatus::Pending);
        let store = test_store(vec![task.clone()]);

        run_sync(&config, &store, &client, true).unwrap();

        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].status, TaskStatus::Deleted);
        assert_eq!(imported[0].habitica_uuid, None);
        assert_eq!(imported[0].uuid, task.uuid);
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn missing_linked_completed_task_stays_completed_and_is_unlinked() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let mocks = mock_sync_reads(&mut server, serde_json::json!([]));
        let task = linked_task(Uuid::new_v4(), TaskStatus::Completed);
        let store = test_store(vec![task.clone()]);

        run_sync(&config, &store, &client, false).unwrap();

        let imported = store.imported.borrow();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].status, TaskStatus::Completed);
        assert_eq!(imported[0].habitica_uuid, None);
        assert_eq!(imported[0].uuid, task.uuid);
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn equivalent_tasks_are_not_imported_or_updated() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let id = Uuid::new_v4();
        let mocks = mock_sync_reads(&mut server, todo(id));
        let update = server
            .mock("PUT", format!("/v3/tasks/{id}").as_str())
            .expect(0)
            .create();
        let store = test_store(vec![linked_task(id, TaskStatus::Pending)]);

        run_sync(&config, &store, &client, false).unwrap();

        assert!(store.imported.borrow().is_empty());
        update.assert();
        for mock in mocks {
            mock.assert();
        }
    }

    #[test]
    fn api_failure_returns_error_without_importing_tasks() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let failed_read = server
            .mock("GET", "/v3/tasks/user")
            .match_query(mockito::Matcher::UrlEncoded("type".into(), "todos".into()))
            .with_status(500)
            .expect(1)
            .create();
        let store = test_store(vec![linked_task(Uuid::new_v4(), TaskStatus::Pending)]);

        let result = run_sync(&config, &store, &client, false);

        assert!(matches!(result, Err(Error::HabiticaApiError(_))));
        assert!(store.imported.borrow().is_empty());
        failed_read.assert();
    }
}
