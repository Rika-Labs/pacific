use super::{CoreClient, CoreError, CoreResult, on_runtime};
use pacific_proto::workspace_services::Service;

fn request(body: &str) -> CoreResult<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .filter(serde_json::Value::is_object)
        .ok_or_else(|| CoreError::InvalidArgument {
            message: "Expected a JSON object for the request.".into(),
        })
}

impl CoreClient {
    async fn workspace_request(
        &self,
        service: Service,
        action: String,
        body: String,
    ) -> CoreResult<String> {
        let client = self.client.clone();
        let data = request(&body)?;
        on_runtime(async move {
            let result = match service {
                Service::Drive => client.drive_call(&action, data).await?,
                Service::Automations => client.automation_call(&action, data).await?,
            };
            Ok(result.to_string())
        })
        .await
    }
}

#[uniffi::export]
impl CoreClient {
    pub async fn drive_call(&self, action: String, body: String) -> CoreResult<String> {
        self.workspace_request(Service::Drive, action, body).await
    }

    pub async fn automation_call(&self, action: String, body: String) -> CoreResult<String> {
        self.workspace_request(Service::Automations, action, body)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_unicode_and_requires_objects() {
        let data = request(r#"{"path":"Projects/海/notes.md","text":"🚀"}"#).unwrap();
        assert_eq!(data["text"], "🚀");
        assert!(request("[]").is_err());
        assert!(request("null").is_err());
        assert!(request("bad").is_err());
    }
}
