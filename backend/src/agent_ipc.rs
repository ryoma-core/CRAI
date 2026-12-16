//! Windows Named Pipe transport for versioned CRAI task envelopes.
//!
//! The pipe carries bounded control messages only. Large inputs/results belong in
//! the Elasticsearch Task Workspace and are referenced by payload_ref.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\crai-agent-ipc";
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const MAX_INLINE_RESPONSE_BYTES: usize = 64 * 1024;

/// Derive a stable, collision-resistant local pipe address for a logical Agent.
/// Actor IDs are hashed rather than copied into the OS pipe namespace.
pub fn pipe_name_for_actor(actor_id: &str) -> Result<String, String> {
    if actor_id.trim().is_empty() || actor_id.len() > 256 {
        return Err("Agent actor_id must be non-empty and at most 256 bytes".into());
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in actor_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    Ok(format!(r"\\.\pipe\crai-agent-{hash:016x}"))
}
const FRAME_HEADER_BYTES: usize = 4;

fn task_deadline_remaining(deadline_at_unix_ms: i64, now_unix_ms: i64) -> Result<Duration, String> {
    let remaining = deadline_at_unix_ms.saturating_sub(now_unix_ms);
    if remaining <= 0 {
        return Err("Task deadline has expired".into());
    }
    Ok(Duration::from_millis(remaining as u64))
}

fn unix_now_ms() -> Result<i64, String> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_millis();
    Ok(millis.min(i64::MAX as u128) as i64)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IpcRequest {
    pub correlation_id: String,
    pub task: crate::task_protocol::TaskEnvelope,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IpcResponse {
    pub correlation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_id: Option<String>,
    /// Compact transport status: 0x01 = success, 0x00 = failure.
    /// The structured fields below remain authoritative for diagnostics/results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_byte: Option<u8>,
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<String>,
    pub error: Option<crate::task_protocol::TaskError>,
}

impl IpcResponse {
    pub fn success(correlation_id: impl Into<String>, result: Value) -> Self {
        Self {
            correlation_id: correlation_id.into(),
            task_id: None,
            responder_id: None,
            status_byte: Some(0x01),
            result: Some(result),
            result_ref: None,
            error: None,
        }
    }

    pub fn failure(
        correlation_id: impl Into<String>,
        error: crate::task_protocol::TaskError,
    ) -> Self {
        Self {
            correlation_id: correlation_id.into(),
            task_id: None,
            responder_id: None,
            status_byte: Some(0x00),
            result: None,
            result_ref: None,
            error: Some(error),
        }
    }

    pub fn with_task_metadata(
        mut self,
        task_id: impl Into<String>,
        responder_id: impl Into<String>,
    ) -> Self {
        self.task_id = Some(task_id.into());
        self.responder_id = Some(responder_id.into());
        self
    }

    pub fn with_result_reference(mut self, reference: impl Into<String>) -> Self {
        self.result = None;
        self.result_ref = Some(reference.into());
        self.status_byte = Some(0x01);
        self.error = None;
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.correlation_id.trim().is_empty() || self.correlation_id.len() > 128 {
            return Err("IPC response correlation_id is invalid".into());
        }
        if self
            .task_id
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 128)
        {
            return Err("IPC response task_id is invalid".into());
        }
        if self
            .responder_id
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 256)
        {
            return Err("IPC response responder_id is invalid".into());
        }
        if self.result.is_some() as u8
            + self.result_ref.is_some() as u8
            + self.error.is_some() as u8
            != 1
        {
            return Err(
                "IPC response must contain exactly one of result, result_ref or error".into(),
            );
        }
        if self
            .result_ref
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 2048)
        {
            return Err("IPC response result_ref is invalid".into());
        }
        if let Some(result) = self.result.as_ref() {
            let encoded = serde_json::to_vec(result).map_err(|error| error.to_string())?;
            if encoded.len() > MAX_INLINE_RESPONSE_BYTES {
                return Err(format!(
                    "IPC inline result exceeds {MAX_INLINE_RESPONSE_BYTES} bytes; store it in Task Workspace and return result_ref"
                ));
            }
        }
        if let Some(status) = self.status_byte {
            if status > 0x01 {
                return Err("IPC response status_byte must be 0x00 or 0x01".into());
            }
            if (status == 0x01) != (self.error.is_none()) {
                return Err(
                    "IPC response status_byte does not match its result/error state".into(),
                );
            }
        }
        Ok(())
    }
}

pub async fn read_frame<R, T>(reader: &mut R) -> Result<T, String>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut header = [0u8; FRAME_HEADER_BYTES];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|e| format!("IPC frame header read failed: {e}"))?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(format!(
            "IPC frame length {length} is outside 1..={MAX_FRAME_BYTES}"
        ));
    }
    let mut payload = vec![0u8; length];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|e| format!("IPC frame payload read failed: {e}"))?;
    serde_json::from_slice(&payload).map_err(|e| format!("IPC frame JSON is invalid: {e}"))
}

pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload =
        serde_json::to_vec(value).map_err(|e| format!("IPC frame serialization failed: {e}"))?;
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES || payload.len() > u32::MAX as usize {
        return Err(format!(
            "IPC frame payload exceeds the {} byte limit",
            MAX_FRAME_BYTES
        ));
    }
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .map_err(|e| format!("IPC frame header write failed: {e}"))?;
    writer
        .write_all(&payload)
        .await
        .map_err(|e| format!("IPC frame payload write failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("IPC frame flush failed: {e}"))
}

#[cfg(windows)]
pub mod windows {
    use super::*;
    use std::io;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use tokio::sync::watch;

    pub type HandlerFuture = Pin<Box<dyn Future<Output = IpcResponse> + Send + 'static>>;
    pub type TaskHandler = Arc<dyn Fn(IpcRequest) -> HandlerFuture + Send + Sync + 'static>;

    /// Accepts one request per pipe instance and creates the next instance before
    /// handling the current request, allowing multiple clients to queue concurrently.
    pub async fn serve(pipe_name: &str, handler: TaskHandler) -> Result<(), String> {
        let (_shutdown_sender, shutdown) = watch::channel(false);
        serve_with_shutdown(pipe_name, handler, shutdown).await
    }

    /// Start an independently addressable listener for one logical Agent.
    /// Other Agents can connect with request_to_actor(actor_id, ...).
    pub async fn serve_for_actor(
        actor_id: &str,
        handler: TaskHandler,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let pipe_name = super::pipe_name_for_actor(actor_id)?;
        serve_with_shutdown(&pipe_name, handler, shutdown).await
    }

    /// Run the listener until its owner signals shutdown. A connected client
    /// cannot pin shutdown indefinitely: each request has a bounded lifetime.
    pub async fn serve_with_shutdown(
        pipe_name: &str,
        handler: TaskHandler,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), String> {
        let mut first_instance = true;
        let mut connections = tokio::task::JoinSet::new();
        'listener: loop {
            if *shutdown.borrow() {
                break;
            }
            while let Some(result) = connections.try_join_next() {
                if let Err(error) = result {
                    eprintln!("CRAI Named Pipe connection task failed: {error}");
                }
            }
            if connections.len() >= 64 {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() { break 'listener; }
                    }
                    result = connections.join_next() => {
                        if let Some(Err(error)) = result {
                            eprintln!("CRAI Named Pipe connection task failed: {error}");
                        }
                    }
                }
                continue;
            }
            let mut server = match ServerOptions::new()
                .first_pipe_instance(first_instance)
                .create(pipe_name)
            {
                Ok(server) => server,
                Err(error) => {
                    eprintln!("Named Pipe server creation failed; retrying: {error}");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {},
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() { break 'listener; }
                        }
                    }
                    continue;
                }
            };
            first_instance = false;
            let connected = tokio::select! {
                result = server.connect() => result,
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break 'listener; }
                    continue;
                }
            };
            if let Err(error) = connected {
                eprintln!("Named Pipe client connection failed; recreating server: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            let handler = handler.clone();
            connections.spawn(async move {
                let result = tokio::time::timeout(
                    Duration::from_secs(30),
                    serve_connection(&mut server, handler),
                )
                .await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("CRAI Named Pipe request failed: {error}"),
                    Err(_) => eprintln!("CRAI Named Pipe request timed out; connection closed"),
                }
            });
        }
        while let Some(result) = connections.join_next().await {
            if let Err(error) = result {
                eprintln!("CRAI Named Pipe connection shutdown failed: {error}");
            }
        }
        Ok(())
    }

    async fn serve_connection(
        pipe: &mut NamedPipeServer,
        handler: TaskHandler,
    ) -> Result<(), String> {
        let request: IpcRequest = read_frame(pipe).await?;
        if request.correlation_id != request.task.correlation_id {
            return Err("IPC correlation_id does not match Task Envelope".into());
        }
        request.task.validate()?;
        let expected = request.correlation_id.clone();
        let task_id = request.task.task_id.clone();
        let responder_id = request.task.target_id.clone();
        let remaining = task_deadline_remaining(request.task.deadline_at_unix_ms, unix_now_ms()?);
        let response = match remaining {
            Ok(remaining) => match tokio::time::timeout(remaining, handler(request)).await {
                Ok(response) => response,
                Err(_) => IpcResponse::failure(
                    expected.clone(),
                    crate::task_protocol::TaskError::new(
                        crate::task_protocol::TaskErrorCode::DeadlineExceeded,
                        "Task deadline expired while executing the peer request",
                        false,
                    ),
                )
                .with_task_metadata(&task_id, &responder_id),
            },
            Err(error) => IpcResponse::failure(
                expected.clone(),
                crate::task_protocol::TaskError::new(
                    crate::task_protocol::TaskErrorCode::DeadlineExceeded,
                    error,
                    false,
                ),
            )
            .with_task_metadata(&task_id, &responder_id),
        };
        response.validate()?;
        if response.correlation_id != expected {
            return Err("IPC handler returned a mismatched correlation_id".into());
        }
        if response.task_id.as_deref() != Some(task_id.as_str()) {
            return Err("IPC handler returned a missing or mismatched task_id".into());
        }
        if response.responder_id.as_deref() != Some(responder_id.as_str()) {
            return Err("IPC handler returned a missing or mismatched responder_id".into());
        }
        write_frame(pipe, &response).await
    }

    /// Address a peer directly by its stable logical Agent ID.
    pub async fn request_to_actor(
        actor_id: &str,
        ipc_request: &IpcRequest,
        timeout: Duration,
        max_connect_attempts: usize,
    ) -> Result<IpcResponse, String> {
        let pipe_name = super::pipe_name_for_actor(actor_id)?;
        request(&pipe_name, ipc_request, timeout, max_connect_attempts).await
    }

    /// Opens a fresh pipe for each request. Transient connection failures are
    /// retried with bounded exponential backoff; correlation is checked before
    /// returning so a stale response can never satisfy another request.
    pub async fn request(
        pipe_name: &str,
        request: &IpcRequest,
        timeout: Duration,
        max_connect_attempts: usize,
    ) -> Result<IpcResponse, String> {
        if request.correlation_id != request.task.correlation_id {
            return Err("IPC correlation_id does not match Task Envelope".into());
        }
        request.task.validate()?;
        let deadline_remaining =
            task_deadline_remaining(request.task.deadline_at_unix_ms, unix_now_ms()?)?;
        let effective_timeout = timeout.min(deadline_remaining);
        let attempts = max_connect_attempts.clamp(1, 5);
        let operation = async {
            let mut last_error = None;
            let mut client = None;
            for attempt in 0..attempts {
                match ClientOptions::new().open(pipe_name) {
                    Ok(pipe) => {
                        client = Some(pipe);
                        break;
                    }
                    Err(error) => {
                        last_error = Some(error);
                        if attempt + 1 < attempts {
                            tokio::time::sleep(Duration::from_millis(25u64 << attempt)).await;
                        }
                    }
                }
            }
            let mut client = client.ok_or_else(|| {
                let error: io::Error = last_error
                    .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "pipe unavailable"));
                format!("Named Pipe connection failed after {attempts} attempts: {error}")
            })?;
            write_frame(&mut client, request).await?;
            let response: IpcResponse = read_frame(&mut client).await?;
            response.validate()?;
            if response.correlation_id != request.correlation_id {
                return Err("Named Pipe response correlation_id mismatch".into());
            }
            if response.task_id.as_deref() != Some(request.task.task_id.as_str()) {
                return Err("Named Pipe response task_id mismatch".into());
            }
            if response.responder_id.as_deref() != Some(request.task.target_id.as_str()) {
                return Err("Named Pipe response responder_id mismatch".into());
            }
            Ok(response)
        };
        tokio::time::timeout(effective_timeout, operation)
            .await
            .map_err(|_| "Named Pipe request timed out or task deadline expired".to_string())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_deadline_bounds_ipc_wait_and_rejects_expired_tasks() {
        assert_eq!(
            task_deadline_remaining(5_000, 2_000).unwrap(),
            Duration::from_millis(3_000)
        );
        assert!(task_deadline_remaining(2_000, 2_000).is_err());
        assert!(task_deadline_remaining(1_000, 2_000).is_err());
    }

    #[test]
    fn actor_pipe_names_are_stable_and_do_not_expose_actor_ids() {
        let first = pipe_name_for_actor("agent-search").unwrap();
        let second = pipe_name_for_actor("agent-search").unwrap();
        assert_eq!(first, second);
        assert!(first.starts_with(r"\\.\pipe\crai-agent-"));
        assert!(!first.contains("agent-search"));
        assert!(pipe_name_for_actor("").is_err());
    }

    #[tokio::test]
    async fn framed_json_round_trips_and_preserves_correlation() {
        let (mut tx, mut rx) = tokio::io::duplex(4096);
        let response = IpcResponse::success("corr-1", serde_json::json!({"accepted":true}));
        let expected = response.clone();
        let writer = tokio::spawn(async move {
            write_frame(&mut tx, &response).await.unwrap();
        });
        let actual: IpcResponse = read_frame(&mut rx).await.unwrap();
        writer.await.unwrap();
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn rejects_oversized_frame_before_allocating_payload() {
        let (mut tx, mut rx) = tokio::io::duplex(16);
        tx.write_all(&((MAX_FRAME_BYTES as u32) + 1).to_be_bytes())
            .await
            .unwrap();
        let result: Result<serde_json::Value, _> = read_frame(&mut rx).await;
        assert!(result.unwrap_err().contains("outside"));
    }

    #[test]
    fn rejects_oversized_inline_response_and_requires_workspace_reference() {
        let oversized = IpcResponse::success(
            "corr-large",
            serde_json::json!({"payload":"x".repeat(MAX_INLINE_RESPONSE_BYTES)}),
        );
        assert!(oversized.validate().unwrap_err().contains("Task Workspace"));

        let referenced = IpcResponse::success("corr-large", Value::Null)
            .with_result_reference("workspace://results/large-1");
        assert!(referenced.validate().is_ok());
    }

    #[test]
    fn response_requires_exactly_one_terminal_value() {
        let invalid = IpcResponse {
            correlation_id: "corr".into(),
            task_id: None,
            responder_id: None,
            status_byte: None,
            result: None,
            result_ref: None,
            error: None,
        };
        assert!(invalid.validate().is_err());

        let success = IpcResponse::success("corr", serde_json::json!({"ok": true}))
            .with_task_metadata("task-1", "agent-search");
        assert_eq!(success.status_byte, Some(0x01));
        assert_eq!(success.task_id.as_deref(), Some("task-1"));
        assert_eq!(success.responder_id.as_deref(), Some("agent-search"));
        assert!(success.validate().is_ok());

        let failure = IpcResponse::failure(
            "corr",
            crate::task_protocol::TaskError::new(
                crate::task_protocol::TaskErrorCode::ExecutionFailure,
                "failed",
                false,
            ),
        );
        assert_eq!(failure.status_byte, Some(0x00));
        assert!(failure.validate().is_ok());

        let referenced = IpcResponse::success("corr", serde_json::Value::Null)
            .with_result_reference("workspace/results/task-1");
        assert_eq!(referenced.status_byte, Some(0x01));
        assert!(referenced.result.is_none());
        assert!(referenced.validate().is_ok());
    }
}

#[cfg(all(test, windows))]
mod peer_tests {
    use super::*;
    use crate::task_protocol::{TaskEnvelope, TaskStatus, TASK_PROTOCOL_VERSION};
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::watch;

    #[tokio::test]
    async fn independently_addressed_agent_peer_returns_correlated_response() {
        let actor_id = format!("agent-test-{}", uuid::Uuid::new_v4());
        let responder_id = actor_id.clone();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handler: windows::TaskHandler = Arc::new(move |request| {
            let responder_id = responder_id.clone();
            Box::pin(async move {
                IpcResponse::success(
                    request.correlation_id,
                    json!({"accepted": true, "operation": request.task.operation}),
                )
                .with_task_metadata(request.task.task_id, responder_id)
            })
        });
        let server_actor_id = actor_id.clone();
        let server = tokio::spawn(async move {
            windows::serve_for_actor(&server_actor_id, handler, shutdown_rx)
                .await
                .unwrap();
        });

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let task = TaskEnvelope {
            protocol_version: TASK_PROTOCOL_VERSION.into(),
            task_id: uuid::Uuid::new_v4().to_string(),
            correlation_id: uuid::Uuid::new_v4().to_string(),
            requester_id: "agent-caller".into(),
            target_id: actor_id.clone(),
            task_type: "agent".into(),
            operation: "ping".into(),
            payload: Some(json!({"small_control": true})),
            payload_ref: None,
            status: TaskStatus::Pending,
            created_at_unix_ms: now,
            deadline_at_unix_ms: now + 5_000,
            attempt: 1,
            max_attempts: 1,
            lease_owner: None,
            lease_expires_at_unix_ms: None,
            error: None,
            cancel_requested_at_unix_ms: None,
            acknowledged_at_unix_ms: None,
        };
        let request = IpcRequest {
            correlation_id: task.correlation_id.clone(),
            task,
        };
        let response = windows::request_to_actor(&actor_id, &request, Duration::from_secs(3), 5)
            .await
            .unwrap();

        assert_eq!(response.correlation_id, request.correlation_id);
        assert_eq!(
            response.task_id.as_deref(),
            Some(request.task.task_id.as_str())
        );
        assert_eq!(response.responder_id.as_deref(), Some(actor_id.as_str()));
        assert_eq!(response.status_byte, Some(0x01));
        assert_eq!(
            response
                .result
                .as_ref()
                .and_then(|value| value["accepted"].as_bool()),
            Some(true)
        );

        let _ = shutdown_tx.send(true);
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    fn task_for_peer(
        requester_id: &str,
        target_id: &str,
        operation: &str,
        payload: serde_json::Value,
    ) -> TaskEnvelope {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        TaskEnvelope {
            protocol_version: TASK_PROTOCOL_VERSION.into(),
            task_id: uuid::Uuid::new_v4().to_string(),
            correlation_id: uuid::Uuid::new_v4().to_string(),
            requester_id: requester_id.into(),
            target_id: target_id.into(),
            task_type: "agent".into(),
            operation: operation.into(),
            payload: Some(payload),
            payload_ref: None,
            status: TaskStatus::Pending,
            created_at_unix_ms: now,
            deadline_at_unix_ms: now + 10_000,
            attempt: 1,
            max_attempts: 2,
            lease_owner: None,
            lease_expires_at_unix_ms: None,
            error: None,
            cancel_requested_at_unix_ms: None,
            acknowledged_at_unix_ms: None,
        }
    }

    #[tokio::test]
    async fn agent_a_delegates_to_b_then_c_without_central_relay() {
        let actor_a = format!("agent-a-{}", uuid::Uuid::new_v4());
        let actor_b = format!("agent-b-{}", uuid::Uuid::new_v4());
        let actor_c = format!("agent-c-{}", uuid::Uuid::new_v4());

        let (shutdown_a_tx, shutdown_a_rx) = watch::channel(false);
        let (shutdown_b_tx, shutdown_b_rx) = watch::channel(false);
        let (shutdown_c_tx, shutdown_c_rx) = watch::channel(false);

        let handler_c: windows::TaskHandler = Arc::new({
            let actor_c = actor_c.clone();
            move |request| {
                let responder = actor_c.clone();
                Box::pin(async move {
                    IpcResponse::success(
                        request.correlation_id,
                        json!({"agent":"C","received":request.task.payload}),
                    )
                    .with_task_metadata(request.task.task_id, responder)
                })
            }
        });

        let handler_b: windows::TaskHandler = Arc::new({
            let actor_b = actor_b.clone();
            move |request| {
                let responder = actor_b.clone();
                Box::pin(async move {
                    IpcResponse::success(
                        request.correlation_id,
                        json!({"agent":"B","received":request.task.payload}),
                    )
                    .with_task_metadata(request.task.task_id, responder)
                })
            }
        });

        let handler_a: windows::TaskHandler = Arc::new({
            let actor_a = actor_a.clone();
            let actor_b = actor_b.clone();
            let actor_c = actor_c.clone();
            move |request| {
                let responder = actor_a.clone();
                let actor_b = actor_b.clone();
                let actor_c = actor_c.clone();
                Box::pin(async move {
                    let first_task = task_for_peer(
                        &responder,
                        &actor_b,
                        "process_stage_b",
                        request.task.payload.unwrap_or(json!({})),
                    );
                    let first_request = IpcRequest {
                        correlation_id: first_task.correlation_id.clone(),
                        task: first_task,
                    };
                    let first_response = match windows::request_to_actor(
                        &actor_b,
                        &first_request,
                        Duration::from_secs(4),
                        3,
                    )
                    .await
                    {
                        Ok(response) => response,
                        Err(error) => {
                            return IpcResponse::failure(
                                request.correlation_id,
                                crate::task_protocol::TaskError::new(
                                    crate::task_protocol::TaskErrorCode::WorkerUnavailable,
                                    format!("Agent A could not delegate to B: {error}"),
                                    true,
                                ),
                            )
                            .with_task_metadata(request.task.task_id, responder)
                        }
                    };
                    let b_result = match first_response.result {
                        Some(value) => value,
                        None => {
                            return IpcResponse::failure(
                                request.correlation_id,
                                crate::task_protocol::TaskError::new(
                                    crate::task_protocol::TaskErrorCode::ExecutionFailure,
                                    "Agent B returned no inline result",
                                    false,
                                ),
                            )
                            .with_task_metadata(request.task.task_id, responder)
                        }
                    };

                    let second_task = task_for_peer(
                        &responder,
                        &actor_c,
                        "process_stage_c",
                        json!({"stage_b_result":b_result}),
                    );
                    let second_request = IpcRequest {
                        correlation_id: second_task.correlation_id.clone(),
                        task: second_task,
                    };
                    let second_response = match windows::request_to_actor(
                        &actor_c,
                        &second_request,
                        Duration::from_secs(4),
                        3,
                    )
                    .await
                    {
                        Ok(response) => response,
                        Err(error) => {
                            return IpcResponse::failure(
                                request.correlation_id,
                                crate::task_protocol::TaskError::new(
                                    crate::task_protocol::TaskErrorCode::WorkerUnavailable,
                                    format!("Agent A could not delegate to C: {error}"),
                                    true,
                                ),
                            )
                            .with_task_metadata(request.task.task_id, responder)
                        }
                    };
                    let c_result = second_response.result.unwrap_or(json!({
                        "result_ref":second_response.result_ref,
                        "error":second_response.error
                    }));
                    IpcResponse::success(
                        request.correlation_id,
                        json!({
                            "delegation":["A","B","C"],
                            "agent_b":b_result,
                            "final_result":c_result
                        }),
                    )
                    .with_task_metadata(request.task.task_id, responder)
                })
            }
        });

        let server_c = tokio::spawn(async move {
            windows::serve_for_actor(&actor_c, handler_c, shutdown_c_rx)
                .await
                .unwrap();
        });
        let server_b = tokio::spawn(async move {
            windows::serve_for_actor(&actor_b, handler_b, shutdown_b_rx)
                .await
                .unwrap();
        });
        let server_a_actor_id = actor_a.clone();
        let server_a = tokio::spawn(async move {
            windows::serve_for_actor(&server_a_actor_id, handler_a, shutdown_a_rx)
                .await
                .unwrap();
        });

        let root_task = task_for_peer(
            "agent-caller",
            &actor_a,
            "delegate_chain",
            json!({"input":"initial evidence"}),
        );
        let root_request = IpcRequest {
            correlation_id: root_task.correlation_id.clone(),
            task: root_task,
        };
        let response =
            windows::request_to_actor(&actor_a, &root_request, Duration::from_secs(8), 5)
                .await
                .unwrap();

        assert_eq!(response.status_byte, Some(0x01));
        assert_eq!(
            response
                .result
                .as_ref()
                .and_then(|value| value["delegation"][2].as_str()),
            Some("C")
        );
        assert_eq!(
            response
                .result
                .as_ref()
                .and_then(|value| value["final_result"]["agent"].as_str()),
            Some("C")
        );

        let _ = shutdown_a_tx.send(true);
        let _ = shutdown_b_tx.send(true);
        let _ = shutdown_c_tx.send(true);
        for server in [server_a, server_b, server_c] {
            tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
