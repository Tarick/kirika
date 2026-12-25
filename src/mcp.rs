//! A stdio client of the resident service. Discovery works before setup.
use crate::{
    client::{Client, RequestKind},
    protocol::{valid_event_id, valid_job_id},
    speech::{Speech, VoiceSelection},
};
use anyhow::Result;
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
    transport::stdio_pipes,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Speak {
    #[serde(flatten)]
    speech: Speech,
    /// Stable unique ID for this event. Reuse only with identical text and settings.
    #[schemars(length(min = 1, max = 128), regex(pattern = r"^[!-~]+$"))]
    event_id: Option<String>,
    /// Wait for a terminal state, including server playback. Defaults to false.
    wait: Option<bool>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Status {
    /// Job ID returned by speak, distinct from the optional event_id.
    #[schemars(regex(pattern = r"^[A-Za-z0-9-]+$"))]
    id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("properties" = {}))]
struct ListVoices {}

#[derive(clap::Args)]
pub struct Options {
    /// Only connect to an already running HTTP service.
    #[cfg(feature = "server")]
    #[arg(long)]
    no_start: bool,
}

struct Adapter {
    client: Client,
    #[cfg(feature = "server")]
    auto_start: bool,
}

fn failure(code: &str, message: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({"error":code, "message":message}))
}

#[tool_router]
impl Adapter {
    /// Speak only when the user explicitly requests a voice notification. Check voice_capabilities
    /// before using expressive controls or profiles. Use speech_status with the returned id
    /// to check playback. Use a fresh event_id for each new event.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = false,
        open_world_hint = false
    ))]
    async fn speak(&self, Parameters(args): Parameters<Speak>) -> CallToolResult {
        if let Some(key) = &args.event_id
            && !valid_event_id(key)
        {
            return failure(
                "invalid_idempotency_key",
                "Use 1–128 visible ASCII characters without spaces for event_id.",
            );
        }
        self.forward(RequestKind::Notify {
            speech: args.speech,
            event_id: args.event_id,
            wait: args.wait.unwrap_or(false),
            output: None,
        })
        .await
    }

    /// List selectable voices, default_voice and available model and control details without playing audio.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_voices(&self, Parameters(_): Parameters<ListVoices>) -> CallToolResult {
        self.forward(RequestKind::Voices).await
    }

    /// Get exact speak values for one voice, including emotion.supported, sfx, style, pitch
    /// and speed. Check profile.compatible when using a profile. No speech is queued.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn voice_capabilities(
        &self,
        Parameters(selection): Parameters<VoiceSelection>,
    ) -> CallToolResult {
        self.forward(RequestKind::VoiceCapabilities(selection))
            .await
    }

    /// Inspect pending and active notifications, mute status, profiles and estimated wait without message text.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn speech_queue(&self, Parameters(_): Parameters<ListVoices>) -> CallToolResult {
        self.forward(RequestKind::Queue).await
    }

    /// Cancel one queued or playing notification by its job ID.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        open_world_hint = false
    ))]
    async fn cancel_speech(&self, Parameters(Status { id }): Parameters<Status>) -> CallToolResult {
        if !valid_job_id(&id) {
            return failure("invalid_job_id", "Use the id returned by speak.");
        }
        self.forward(RequestKind::Cancel(id)).await
    }

    /// Stop active playback and cancel every pending notification on this server.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        open_world_hint = false
    ))]
    async fn stop_speech(&self, Parameters(_): Parameters<ListVoices>) -> CallToolResult {
        self.forward(RequestKind::Stop).await
    }

    /// Look up a job. Terminal states include played, streamed, failed, cancelled and expired.
    /// This never queues or repeats a notification.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn speech_status(&self, Parameters(Status { id }): Parameters<Status>) -> CallToolResult {
        if !valid_job_id(&id) {
            return failure("invalid_job_id", "Use the id returned by speak.");
        }
        self.forward(RequestKind::Status(Some(id))).await
    }

    async fn forward(&self, request: RequestKind) -> CallToolResult {
        #[cfg(feature = "server")]
        if self.auto_start
            && let Err(err) = crate::demand::ensure_running(&self.client, &request).await
        {
            return failure("service_start_failed", &format!("{err:#}"));
        }
        // Re-read the credential on each call so a running adapter can outlive a server restart.
        let notify = matches!(request, RequestKind::Notify { .. });
        match self.client.request(request).await {
            Ok((_, ref body)) if !body.is_object() => failure(
                "service_error",
                "Unexpected reply. Check the Kirika server address.",
            ),
            Ok((status, body)) if status.is_success() && notify && !body["error"].is_null() => {
                CallToolResult::structured_error(body)
            }
            Ok((status, body)) if status.is_success() => CallToolResult::structured(body),
            Ok((status, mut body)) => {
                // A 422 can still carry a queued fallback job. Preserve its ID.
                body["http_status"] = json!(status.as_u16());
                CallToolResult::structured_error(body)
            }
            Err(err) => match err.downcast_ref::<reqwest::Error>() {
                Some(e) if e.is_connect() => failure(
                    "service_unreachable",
                    "Cannot reach Kirika. Check the server address, port and whether kirika serve is running.",
                ),
                Some(_) => failure(
                    "service_error",
                    "Kirika did not return a valid response. Delivery is uncertain. Retry only with the original event_id.",
                ),
                None => failure(
                    "credential_unavailable",
                    "Cannot read the Kirika server's private token. Check --token-file and its permissions.",
                ),
            },
        }
    }
}

#[tool_handler]
impl ServerHandler for Adapter {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kirika", env!("CARGO_PKG_VERSION")))
    }
}

pub async fn run(client: Client, options: Options) -> Result<()> {
    let Options {
        #[cfg(feature = "server")]
        no_start,
    } = options;
    let adapter = Adapter {
        #[cfg(feature = "server")]
        auto_start: client.local_profile && !no_start,
        client,
    };
    let service = adapter.serve(stdio_pipes()).await?;
    service.waiting().await?;
    Ok(())
}
