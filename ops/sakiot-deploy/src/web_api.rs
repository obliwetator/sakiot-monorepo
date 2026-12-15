//! Web server HTTP client: /healthz readiness checks and the FBI Agent gRPC
//! endpoint registry, with a 2 s connect timeout and a 5 s request timeout.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use sakiot_proto::INTERNAL_SECRET_HEADER;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct RegistryBody<'a> {
    active: &'a str,
    draining: &'a [String],
}

pub trait WebApi {
    /// Require this release and functioning dependencies, even with a shared backlog.
    fn health_ready(&self, url: &str, release_id: &str) -> bool;

    fn publish_registry(
        &self,
        url: &str,
        secret: &str,
        active: &str,
        draining: &[String],
    ) -> Result<()>;
}

pub struct ReqwestWebApi {
    runtime: tokio::runtime::Runtime,
    client: reqwest::Client,
}

impl ReqwestWebApi {
    pub fn new() -> Result<ReqwestWebApi> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to build tokio runtime")?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .context("failed to build HTTP client")?;
        Ok(ReqwestWebApi { runtime, client })
    }
}

impl WebApi for ReqwestWebApi {
    fn health_ready(&self, url: &str, release_id: &str) -> bool {
        self.runtime.block_on(async {
            let Ok(response) = self.client.get(url).send().await else {
                return false;
            };
            let status = response.status().as_u16();
            let Ok(body) = response.json::<serde_json::Value>().await else {
                return false;
            };
            deployment_ready(status, &body, release_id)
        })
    }

    fn publish_registry(
        &self,
        url: &str,
        secret: &str,
        active: &str,
        draining: &[String],
    ) -> Result<()> {
        let body = RegistryBody { active, draining };
        let result = self.runtime.block_on(async {
            let mut request = self
                .client
                .post(url)
                .header("Content-Type", "application/json")
                .json(&body);
            if !secret.is_empty() {
                request = request.header(INTERNAL_SECRET_HEADER, secret);
            }
            request.send().await?.error_for_status()?;
            Ok::<(), reqwest::Error>(())
        });
        if let Err(error) = result {
            bail!("registry publish to {url} failed: {error}");
        }
        Ok(())
    }
}

/// Both the previous and current binaries return the queue snapshot on a
/// queue-only 503. A proxy error, a missing field or a dead worker fails closed.
fn deployment_ready(status: u16, body: &serde_json::Value, release: &str) -> bool {
    !release.is_empty()
        && body["release_id"] == release
        && body["database"] == "ready"
        && body["failed_workers"].as_array().is_some_and(Vec::is_empty)
        && match status {
            200 => body["status"] == "ok",
            503 => body["status"] == "unavailable" && body["queues"].is_object(),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_queue_problem_can_pass_on_503() {
        let mut value = json!({"status":"unavailable","release_id":"r","database":"ready","failed_workers":[],"queues":{"oldest_media_queued_seconds":4000}});
        assert!(deployment_ready(503, &value, "r"));
        assert!(!deployment_ready(503, &value, "old"));
        assert!(!deployment_ready(500, &value, "r"));
        for (field, invalid) in [
            ("database", json!("unavailable")),
            ("failed_workers", json!(["media"])),
            ("failed_workers", json!(null)),
            ("queues", json!(null)),
        ] {
            let mut broken = value.clone();
            broken[field] = invalid;
            assert!(!deployment_ready(503, &broken, "r"));
        }
        value["status"] = json!("ok");
        assert!(deployment_ready(200, &value, "r"));
        assert!(!deployment_ready(503, &value, "r"));
    }
}
