use crate::{
    config::Config,
    error::{Error, Result},
    habitica::{HabiticaClient, HabiticaTask, ScoreDirection, StatsCache},
    sync::converter,
    taskwarrior::{NotesManager, Task},
};

/// Result of resolving a conflict between Taskwarrior and Habitica
pub enum ResolutionAction {
    /// Keep Taskwarrior version and push to Habitica
    UseTaskwarrior,
    /// Keep Habitica version and update Taskwarrior
    UseHabitica,
    /// Tasks are equivalent, no action needed
    NoChange,
}

/// Resolve conflicts between Taskwarrior and Habitica tasks
pub struct ConflictResolver<'a> {
    h_client: &'a HabiticaClient,
    notes_manager: NotesManager<'a>,
}

impl<'a> ConflictResolver<'a> {
    pub const fn new(config: &'a Config, h_client: &'a HabiticaClient) -> Self {
        ConflictResolver {
            h_client,
            notes_manager: NotesManager::new(config),
        }
    }

    /// Determine which version of a task should win based on modification time
    pub fn resolve(&self, tw_task: &Task, h_task: &HabiticaTask) -> ResolutionAction {
        // First check if tasks are equivalent
        if converter::tasks_are_equivalent(tw_task, h_task) {
            return ResolutionAction::NoChange;
        }

        // Compare modification times
        let tw_modified = tw_task.modified_or_now();
        let h_modified = h_task.modified_or_now();

        if h_modified > tw_modified {
            ResolutionAction::UseHabitica
        } else {
            ResolutionAction::UseTaskwarrior
        }
    }

    /// Push a Taskwarrior task to Habitica and handle scoring if needed
    pub fn push_to_habitica(
        &self,
        tw_task: &Task,
        stats_cache: &mut Option<StatsCache>,
    ) -> Result<Task> {
        // Read note content
        let note_content = self.notes_manager.read_note(tw_task)?;

        // Convert to Habitica task
        let h_task_opt = converter::taskwarrior_to_habitica(tw_task, note_content.as_deref())?;

        let Some(h_task) = h_task_opt else {
            // Task should not be synced to Habitica
            return Ok(tw_task.clone());
        };

        let mut updated_tw_task = tw_task.clone();
        let created = h_task.id.is_none();

        // Create or update on Habitica
        let (returned_h_task, new_stats, drop_msg) = if let Some(h_id) = h_task.id {
            self.h_client.update_task(h_id, &h_task)?
        } else {
            self.h_client.create_task(&h_task)?
        };

        // Update the Habitica UUID in Taskwarrior task
        updated_tw_task.habitica_uuid = returned_h_task.id;

        // Update stats cache
        if let Some(cache) = stats_cache {
            cache.update(new_stats, drop_msg.clone());
        }

        // If task is already completed, score it
        if tw_task.status.is_completed() && returned_h_task.id.is_some() {
            if let Some(h_id) = returned_h_task.id {
                let (score_stats, score_drop) = self
                    .h_client
                    .score_task(h_id, ScoreDirection::Up)
                    .map_err(|error| {
                        if created {
                            self.rollback_created_task(h_id, &error)
                        } else {
                            error
                        }
                    })?;
                if let Some(cache) = stats_cache {
                    cache.update(score_stats, score_drop);
                }
            }
        }

        Ok(updated_tw_task)
    }

    pub(crate) fn rollback_created_task(&self, id: uuid::Uuid, error: &Error) -> Error {
        match self.h_client.delete_task(id) {
            Ok(()) => Error::custom(format!("{error} (rolled back newly created Habitica task)")),
            Err(cleanup_error) => Error::custom(format!(
                "{error} (failed to roll back newly created Habitica task {id}: \
                 {cleanup_error}; remove it manually on Habitica)"
            )),
        }
    }

    /// Update Taskwarrior from Habitica task
    pub fn pull_from_habitica(
        &self,
        h_task: &HabiticaTask,
        existing_tw: Option<&Task>,
    ) -> Result<Task> {
        // Convert to Taskwarrior task
        let mut tw_task = converter::habitica_to_taskwarrior(h_task, existing_tw)?;

        // Import note from Habitica
        self.notes_manager
            .import_note_from_habitica(&mut tw_task, &h_task.notes)?;

        Ok(tw_task)
    }

    /// Handle status transitions that require scoring
    pub fn handle_status_change(
        &self,
        old_tw: &Task,
        new_tw: &Task,
        stats_cache: &mut Option<StatsCache>,
    ) -> Result<Task> {
        let old_status = old_tw.status;
        let new_status = new_tw.status;

        // Check if we need to score on Habitica
        let score_direction = match (old_status.is_completed(), new_status.is_completed()) {
            (false, true) => Some(ScoreDirection::Up), // Pending -> Completed
            (true, false) => Some(ScoreDirection::Down), // Completed -> Pending
            _ => None,
        };

        if let (Some(direction), Some(h_id)) = (score_direction, new_tw.habitica_uuid) {
            let (new_stats, drop_msg) = self.h_client.score_task(h_id, direction)?;
            if let Some(cache) = stats_cache {
                cache.update(new_stats, drop_msg);
            }
        }

        Ok(new_tw.clone())
    }

    /// Modify a task on Habitica based on changes from Taskwarrior
    pub fn modify_on_habitica(
        &self,
        old_tw: &Task,
        new_tw: &Task,
        stats_cache: &mut Option<StatsCache>,
    ) -> Result<Task> {
        // Check if task should be deleted from Habitica
        if !new_tw.status.should_sync_to_habitica() && old_tw.habitica_uuid.is_some() {
            if let Some(h_id) = old_tw.habitica_uuid {
                self.h_client.delete_task(h_id)?;
            }
            let mut updated = new_tw.clone();
            updated.habitica_uuid = None;
            return Ok(updated);
        }

        // Check if task should be created on Habitica
        if new_tw.status.should_sync_to_habitica() && !old_tw.status.should_sync_to_habitica() {
            return self.push_to_habitica(new_tw, stats_cache);
        }

        // Check if we need to push changes
        let note_content = self.notes_manager.read_note(new_tw)?;
        let new_h_opt = converter::taskwarrior_to_habitica(new_tw, note_content.as_deref())?;

        if let Some(new_h) = new_h_opt {
            // Update details if changed
            if let Some(h_id) = new_h.id {
                let (_, new_stats, drop_msg) = self.h_client.update_task(h_id, &new_h)?;
                if let Some(cache) = stats_cache {
                    cache.update(new_stats, drop_msg);
                }
            }

            // Handle status changes (scoring)
            return self.handle_status_change(old_tw, new_tw, stats_cache);
        }

        Ok(new_tw.clone())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use uuid::Uuid;

    use crate::taskwarrior::TaskStatus;

    use super::*;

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

    fn test_task(status: TaskStatus) -> Task {
        Task {
            uuid: Uuid::new_v4(),
            description: "Test task".to_string(),
            status,
            modified: None,
            due: None,
            annotations: None,
            habitica_uuid: None,
            habitica_difficulty: None,
            habitica_task_type: None,
            extra: serde_json::Map::new(),
        }
    }

    fn mock_create(server: &mut mockito::Server, id: Uuid) -> mockito::Mock {
        server
            .mock("POST", "/v3/tasks/user")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "text": "Test task", "type": "todo", "priority": 1.0, "notes": ""
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                serde_json::json!({
                    "success": true,
                    "data": {
                        "id": id, "text": "Test task", "notes": "", "type": "todo",
                        "priority": 1, "completed": false, "updatedAt": "2026-01-01T00:00:00Z"
                    }
                })
                .to_string(),
            )
            .expect(1)
            .create()
    }

    #[test]
    fn test_resolution_action() {
        // Just test that the enum exists and can be constructed
        let _action = ResolutionAction::NoChange;
        let _action = ResolutionAction::UseTaskwarrior;
        let _action = ResolutionAction::UseHabitica;
    }

    #[test]
    fn push_pending_task_creates_and_links_task() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let resolver = ConflictResolver::new(&config, &client);
        let id = Uuid::new_v4();
        let create = mock_create(&mut server, id);
        let score = server
            .mock("POST", format!("/v3/tasks/{id}/score/up").as_str())
            .expect(0)
            .create();

        let updated = resolver
            .push_to_habitica(&test_task(TaskStatus::Pending), &mut None)
            .unwrap();

        assert_eq!(updated.habitica_uuid, Some(id));
        assert_eq!(updated.status, TaskStatus::Pending);
        create.assert();
        score.assert();
    }

    #[test]
    fn push_completed_task_creates_and_scores_once() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let config = test_config(&directory);
        let client = HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
        let resolver = ConflictResolver::new(&config, &client);
        let id = Uuid::new_v4();
        let create = mock_create(&mut server, id);
        let score = server
            .mock("POST", format!("/v3/tasks/{id}/score/up").as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"success":true,"data":{}}"#)
            .expect(1)
            .create();

        let updated = resolver
            .push_to_habitica(&test_task(TaskStatus::Completed), &mut None)
            .unwrap();

        assert_eq!(updated.habitica_uuid, Some(id));
        assert_eq!(updated.status, TaskStatus::Completed);
        create.assert();
        score.assert();
    }

    #[test]
    fn failed_score_rolls_back_only_newly_created_tasks() {
        for (created, delete_status) in [(true, 200), (true, 500), (false, 200)] {
            let mut server = mockito::Server::new();
            let directory = tempfile::tempdir().unwrap();
            let config = test_config(&directory);
            let client =
                HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap();
            let resolver = ConflictResolver::new(&config, &client);
            let id = Uuid::new_v4();
            let mut task = test_task(TaskStatus::Completed);
            let write = if created {
                mock_create(&mut server, id)
            } else {
                task.habitica_uuid = Some(id);
                server
                    .mock("PUT", format!("/v3/tasks/{id}").as_str())
                    .with_status(200)
                    .with_header("content-type", "application/json")
                    .with_body(
                        serde_json::json!({"success": true, "data": {
                            "id": id, "text": "Test task", "type": "todo", "priority": 1
                        }})
                        .to_string(),
                    )
                    .expect(1)
                    .create()
            };
            let score = server
                .mock("POST", format!("/v3/tasks/{id}/score/up").as_str())
                .with_status(500)
                .with_body("scoring failed")
                .expect(1)
                .create();
            let delete = server
                .mock("DELETE", format!("/v3/tasks/{id}").as_str())
                .with_status(delete_status)
                .with_header("content-type", "application/json")
                .with_body(r#"{"success":true}"#)
                .expect(usize::from(created))
                .create();

            let error = resolver.push_to_habitica(&task, &mut None).unwrap_err();
            let message = error.to_string();

            assert!(message.contains("scoring failed"), "{message}");
            if created && delete_status == 200 {
                assert!(message.contains("rolled back newly created Habitica task"));
            } else if created {
                assert!(message.contains("failed to roll back"));
                assert!(message.contains(&id.to_string()));
                assert!(message.contains("remove it manually"));
            } else {
                assert!(matches!(error, Error::HabiticaApiError(_)));
            }
            write.assert();
            score.assert();
            delete.assert();
        }
    }
}
