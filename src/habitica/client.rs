use std::{thread, time::Duration};

use reqwest::{
    blocking::Client,
    header::{HeaderMap, HeaderValue},
};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    config::Config,
    error::{Error, Result},
    habitica::task::{HabiticaResponse, HabiticaTask, ResponseWithStats, UserStats},
};

/// Direction for scoring a task
#[derive(Debug, Clone, Copy)]
pub enum ScoreDirection {
    Up,
    Down,
}

impl ScoreDirection {
    const fn as_str(&self) -> &str {
        match self {
            ScoreDirection::Up => "up",
            ScoreDirection::Down => "down",
        }
    }
}

/// Client for interacting with the Habitica API
pub struct HabiticaClient {
    client: Client,
    base_url: String,
    min_interval: Duration,
}

impl HabiticaClient {
    /// Create a new Habitica client with credentials from config
    pub fn new(config: &Config) -> Result<Self> {
        Self::with_base_url(config, "https://habitica.com/api", Duration::from_secs(1))
    }

    /// Create a Habitica client with a custom API base URL and request interval
    pub fn with_base_url(
        config: &Config,
        base_url: impl Into<String>,
        min_interval: Duration,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();

        headers.insert(
            "x-api-user",
            HeaderValue::from_str(&config.habitica_user_id)
                .map_err(|_| Error::InvalidHabiticaCredentials)?,
        );

        headers.insert(
            "x-api-key",
            HeaderValue::from_str(&config.habitica_api_key)
                .map_err(|_| Error::InvalidHabiticaCredentials)?,
        );

        headers.insert(
            "x-client",
            HeaderValue::from_static("cab16cfa-e951-4dc3-a468-1abadc1dd109-Task2HabiticaRust"),
        );

        headers.insert("Content-Type", HeaderValue::from_static("application/json"));

        let client = Client::builder().default_headers(headers).build()?;

        Ok(HabiticaClient {
            client,
            base_url: base_url.into(),
            min_interval,
        })
    }

    /// Rate limiting: wait the configured interval before each request
    fn rate_limit(&self) {
        if !self.min_interval.is_zero() {
            thread::sleep(self.min_interval);
        }
    }

    /// Get all tasks of a specific type
    pub fn get_tasks(&self, task_type: Option<&str>) -> Result<Vec<HabiticaTask>> {
        self.rate_limit();

        let url = format!("{}/v3/tasks/user", self.base_url);
        let mut request = self.client.get(&url);

        if let Some(type_param) = task_type {
            request = request.query(&[("type", type_param)]);
        }

        let response = request.send()?;

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        let api_response: HabiticaResponse<Vec<HabiticaTask>> = response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        api_response
            .data
            .ok_or_else(|| Error::HabiticaApiError("No data in response".to_string()))
    }

    /// Get all relevant tasks (todos, dailies, and completed todos)
    pub fn get_all_tasks(&self) -> Result<Vec<HabiticaTask>> {
        let mut tasks = Vec::new();

        // Get todos
        tasks.extend(self.get_tasks(Some("todos"))?);

        // Get dailies
        tasks.extend(self.get_tasks(Some("dailys"))?);

        // Get completed todos
        tasks.extend(self.get_tasks(Some("_allCompletedTodos"))?);

        Ok(tasks)
    }

    /// Create a new task on Habitica
    pub fn create_task(
        &self,
        task: &HabiticaTask,
    ) -> Result<(HabiticaTask, Option<UserStats>, Option<String>)> {
        self.rate_limit();

        let url = format!("{}/v3/tasks/user", self.base_url);
        let response = self.client.post(&url).json(task).send()?;

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        let api_response: HabiticaResponse<ResponseWithStats<HabiticaTask>> = response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        let response_data = api_response
            .data
            .ok_or_else(|| Error::HabiticaApiError("No data in response".to_string()))?;

        let item_drop = response_data.item_drop_message();
        Ok((response_data.data, response_data.stats, item_drop))
    }

    /// Update an existing task on Habitica
    pub fn update_task(
        &self,
        task_id: Uuid,
        task: &HabiticaTask,
    ) -> Result<(HabiticaTask, Option<UserStats>, Option<String>)> {
        self.rate_limit();

        let url = format!("{}/v3/tasks/{}", self.base_url, task_id);
        let response = self.client.put(&url).json(task).send()?;

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        let api_response: HabiticaResponse<ResponseWithStats<HabiticaTask>> = response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        let response_data = api_response
            .data
            .ok_or_else(|| Error::HabiticaApiError("No data in response".to_string()))?;

        let item_drop = response_data.item_drop_message();
        Ok((response_data.data, response_data.stats, item_drop))
    }

    /// Delete a task from Habitica
    pub fn delete_task(&self, task_id: Uuid) -> Result<()> {
        self.rate_limit();

        let url = format!("{}/v3/tasks/{}", self.base_url, task_id);
        let response = self.client.delete(&url).send()?;

        // Treat 404 as success - task already doesn't exist
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        let api_response: HabiticaResponse<serde_json::Value> = response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        Ok(())
    }

    /// Score a task (mark as complete/incomplete)
    pub fn score_task(
        &self,
        task_id: Uuid,
        direction: ScoreDirection,
    ) -> Result<(Option<UserStats>, Option<String>)> {
        self.rate_limit();

        let url = format!(
            "{}/v3/tasks/{}/score/{}",
            self.base_url,
            task_id,
            direction.as_str()
        );
        let response = self.client.post(&url).body("").send()?;

        // Treat 404 as success with no stats update - task already doesn't exist
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok((None, None));
        }

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        let api_response: HabiticaResponse<ResponseWithStats<serde_json::Value>> =
            response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        let response_data = api_response
            .data
            .ok_or_else(|| Error::HabiticaApiError("No data in response".to_string()))?;

        let item_drop = response_data.item_drop_message();
        Ok((response_data.stats, item_drop))
    }

    /// Get user stats
    pub fn get_user_stats(&self) -> Result<UserStats> {
        self.rate_limit();

        let url = format!("{}/v4/user", self.base_url);
        let response = self.client.get(&url).send()?;

        if !response.status().is_success() {
            return Err(Error::HabiticaApiError(format!(
                "HTTP {}: {}",
                response.status(),
                response.text().unwrap_or_default()
            )));
        }

        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct UserResponse {
            stats: UserStats,
        }

        let api_response: HabiticaResponse<UserResponse> = response.json()?;

        if !api_response.success {
            return Err(Error::HabiticaApiError(
                api_response
                    .message
                    .unwrap_or_else(|| "Unknown error".to_string()),
            ));
        }

        Ok(api_response
            .data
            .ok_or_else(|| Error::HabiticaApiError("No data in response".to_string()))?
            .stats)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn test_client(server: &mockito::Server, directory: &tempfile::TempDir) -> HabiticaClient {
        let config = Config {
            habitica_user_id: "test-user".to_string(),
            habitica_api_key: "test-key".to_string(),
            task_note_dir: directory.path().join("notes"),
            task_note_prefix: "[tasknote]".to_string(),
            task_note_extension: ".txt".to_string(),
            data_location: directory.path().to_path_buf(),
            verbose: false,
        };
        HabiticaClient::with_base_url(&config, server.url(), Duration::ZERO).unwrap()
    }

    #[test]
    fn test_score_direction() {
        assert_eq!(ScoreDirection::Up.as_str(), "up");
        assert_eq!(ScoreDirection::Down.as_str(), "down");
    }

    #[test]
    fn get_tasks_parses_todos() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let client = test_client(&server, &directory);
        let id = Uuid::new_v4();
        let mock = server
            .mock("GET", "/v3/tasks/user")
            .match_query(mockito::Matcher::UrlEncoded("type".into(), "todos".into()))
            .match_header("x-api-user", "test-user")
            .match_header("x-api-key", "test-key")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                serde_json::json!({
                    "success": true,
                    "data": [{
                        "id": id, "text": "Test task", "notes": "", "type": "todo",
                        "priority": 1, "completed": false, "updatedAt": "2026-01-01T00:00:00Z"
                    }]
                })
                .to_string(),
            )
            .expect(1)
            .create();

        let tasks = client.get_tasks(Some("todos")).unwrap();

        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, Some(id));
        assert_eq!(tasks[0].text, "Test task");
        mock.assert();
    }

    #[test]
    fn get_tasks_rejects_missing_or_null_data() {
        for body in [r#"{"success":true}"#, r#"{"success":true,"data":null}"#] {
            let mut server = mockito::Server::new();
            let directory = tempfile::tempdir().unwrap();
            let client = test_client(&server, &directory);
            let mock = server
                .mock("GET", "/v3/tasks/user")
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(body)
                .expect(1)
                .create();

            assert!(matches!(
                client.get_tasks(None),
                Err(Error::HabiticaApiError(message)) if message == "No data in response"
            ));
            mock.assert();
        }
    }

    #[test]
    fn get_tasks_accepts_empty_data() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let client = test_client(&server, &directory);
        let mock = server
            .mock("GET", "/v3/tasks/user")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"success":true,"data":[]}"#)
            .expect(1)
            .create();

        assert_eq!(client.get_tasks(None).unwrap(), Vec::new());
        mock.assert();
    }

    #[test]
    fn get_tasks_returns_api_error_on_http_failure() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let client = test_client(&server, &directory);
        let mock = server
            .mock("GET", "/v3/tasks/user")
            .match_query(mockito::Matcher::UrlEncoded("type".into(), "todos".into()))
            .with_status(500)
            .with_body("server failure")
            .expect(1)
            .create();

        let error = client.get_tasks(Some("todos")).unwrap_err();

        assert!(matches!(error, Error::HabiticaApiError(message)
            if message.contains("500") && message.contains("server failure")));
        mock.assert();
    }

    #[test]
    fn delete_task_accepts_not_found() {
        let mut server = mockito::Server::new();
        let directory = tempfile::tempdir().unwrap();
        let client = test_client(&server, &directory);
        let id = Uuid::new_v4();
        let mock = server
            .mock("DELETE", format!("/v3/tasks/{id}").as_str())
            .with_status(404)
            .expect(1)
            .create();

        client.delete_task(id).unwrap();

        mock.assert();
    }
}
