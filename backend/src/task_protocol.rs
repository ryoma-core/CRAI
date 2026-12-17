//! Versioned task contract shared by CRAI Agents, LLM dispatchers, and persistence workers.
//!
//! The envelope carries routing and lifecycle metadata. Large task inputs and outputs
//! should live in Elasticsearch Task Workspace and be referenced by `payload_ref`;
//! inline payloads are reserved for small control messages.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TASK_PROTOCOL_VERSION: &str = "crai-task/1.0.0";
pub const MAX_TASK_ID_BYTES: usize = 128;
pub const MAX_ACTOR_ID_BYTES: usize = 256;
pub const MAX_OPERATION_BYTES: usize = 128;
pub const MAX_INLINE_PAYLOAD_BYTES: usize = 64 * 1024;
pub const MAX_ERROR_MESSAGE_BYTES: usize = 2 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Claimed,
    Processing,
    Succeeded,
    Failed,
    Cancelled,
    Acknowledged,
}

impl TaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Acknowledged
        )
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        use TaskStatus::*;
        matches!(
            (self, next),
            (Pending, Claimed | Cancelled | Failed)
                | (Claimed, Processing | Pending | Cancelled | Failed)
                | (Processing, Succeeded | Failed | Cancelled | Pending)
                | (Succeeded, Acknowledged)
                | (Failed, Acknowledged)
                | (Cancelled, Acknowledged)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskErrorCode {
    InvalidEnvelope,
    UnsupportedProtocol,
    NotFound,
    AlreadyClaimed,
    LeaseExpired,
    DeadlineExceeded,
    Cancelled,
    QueueFull,
    WorkerUnavailable,
    DependencyUnavailable,
    Timeout,
    Conflict,
    PersistenceFailure,
    ExecutionFailure,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskError {
    pub code: TaskErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
}

impl TaskError {
    pub fn new(code: TaskErrorCode, message: impl Into<String>, retryable: bool) -> Self {
        let message: String = message.into();
        let message = if message.len() > MAX_ERROR_MESSAGE_BYTES {
            let mut end = MAX_ERROR_MESSAGE_BYTES;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message[..end].to_owned()
        } else {
            message
        };
        Self {
            code,
            message,
            retryable: Some(retryable),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskEnvelope {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: String,
    pub task_id: String,
    pub correlation_id: String,
    pub requester_id: String,
    pub target_id: String,
    pub task_type: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_ref: Option<String>,
    pub status: TaskStatus,
    pub created_at_unix_ms: i64,
    pub deadline_at_unix_ms: i64,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_unix_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TaskError>,
    /// Set by a requester without racing the worker that currently owns the lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_requested_at_unix_ms: Option<i64>,
    /// Set only after the requester has consumed a terminal result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at_unix_ms: Option<i64>,
}

fn default_protocol_version() -> String {
    TASK_PROTOCOL_VERSION.to_owned()
}
fn default_max_attempts() -> u32 {
    3
}

impl TaskEnvelope {
    pub fn validate(&self) -> Result<(), String> {
        if self.protocol_version != TASK_PROTOCOL_VERSION {
            return Err(format!(
                "unsupported task protocol version: {}",
                self.protocol_version
            ));
        }
        for (field, value, max) in [
            ("task_id", self.task_id.as_str(), MAX_TASK_ID_BYTES),
            (
                "correlation_id",
                self.correlation_id.as_str(),
                MAX_TASK_ID_BYTES,
            ),
            (
                "requester_id",
                self.requester_id.as_str(),
                MAX_ACTOR_ID_BYTES,
            ),
            ("target_id", self.target_id.as_str(), MAX_ACTOR_ID_BYTES),
            ("task_type", self.task_type.as_str(), MAX_OPERATION_BYTES),
            ("operation", self.operation.as_str(), MAX_OPERATION_BYTES),
        ] {
            if value.trim().is_empty() || value.len() > max {
                return Err(format!("{field} must be non-empty and at most {max} bytes"));
            }
        }
        if self.created_at_unix_ms <= 0 || self.deadline_at_unix_ms <= self.created_at_unix_ms {
            return Err("task deadline must be later than a valid creation timestamp".into());
        }
        if self.max_attempts == 0 || self.attempt == 0 || self.attempt > self.max_attempts {
            return Err("task attempt must be within 1..=max_attempts".into());
        }
        // Inline payload and Workspace reference are mutually exclusive. Accepting
        // both creates ambiguous authority: peers could execute different inputs
        // depending on which field their implementation prefers.
        if self.payload.is_some() && self.payload_ref.is_some() {
            return Err("task must use either payload or payload_ref, not both".into());
        }
        if let Some(payload) = self.payload.as_ref() {
            if serde_json::to_vec(payload)
                .map_err(|error| error.to_string())?
                .len()
                > MAX_INLINE_PAYLOAD_BYTES
            {
                return Err("inline task payload exceeds 64 KiB; store it in Task Workspace and pass payload_ref".into());
            }
        }
        if self
            .payload_ref
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 2048)
        {
            return Err("payload_ref must be non-empty and at most 2048 bytes".into());
        }
        if self.status == TaskStatus::Claimed || self.status == TaskStatus::Processing {
            if self.lease_owner.as_deref().is_none_or(str::is_empty)
                || self
                    .lease_expires_at_unix_ms
                    .is_none_or(|expiry| expiry <= self.created_at_unix_ms)
            {
                return Err("claimed or processing tasks require a lease owner and expiry".into());
            }
        }
        if self
            .cancel_requested_at_unix_ms
            .is_some_and(|value| value < self.created_at_unix_ms)
        {
            return Err("cancellation timestamp cannot precede task creation".into());
        }
        if self
            .acknowledged_at_unix_ms
            .is_some_and(|value| value < self.created_at_unix_ms)
        {
            return Err("acknowledgement timestamp cannot precede task creation".into());
        }
        if self.status == TaskStatus::Acknowledged && self.acknowledged_at_unix_ms.is_none() {
            return Err("acknowledged tasks require an acknowledgement timestamp".into());
        }
        if self.status != TaskStatus::Acknowledged && self.acknowledged_at_unix_ms.is_some() {
            return Err("only acknowledged tasks may carry an acknowledgement timestamp".into());
        }
        if let Some(error) = &self.error {
            if error.message.len() > MAX_ERROR_MESSAGE_BYTES {
                return Err("task error message exceeds 2048 bytes".into());
            }
        }
        Ok(())
    }

    pub fn transition(&mut self, next: TaskStatus) -> Result<(), String> {
        if !self.status.can_transition_to(next) {
            return Err(format!(
                "invalid task status transition: {:?} -> {:?}",
                self.status, next
            ));
        }
        self.status = next;
        if !matches!(next, TaskStatus::Claimed | TaskStatus::Processing) {
            self.lease_owner = None;
            self.lease_expires_at_unix_ms = None;
        }
        Ok(())
    }

    pub fn request_cancellation(&mut self, now_unix_ms: i64) -> Result<(), String> {
        if now_unix_ms < self.created_at_unix_ms {
            return Err("cancellation timestamp cannot precede task creation".into());
        }
        if self.status.is_terminal() {
            return Err("terminal tasks cannot be cancelled".into());
        }
        self.cancel_requested_at_unix_ms.get_or_insert(now_unix_ms);
        Ok(())
    }

    pub fn is_cancellation_requested(&self) -> bool {
        self.cancel_requested_at_unix_ms.is_some()
    }

    pub fn acknowledge(&mut self, now_unix_ms: i64) -> Result<(), String> {
        if now_unix_ms < self.created_at_unix_ms {
            return Err("acknowledgement timestamp cannot precede task creation".into());
        }
        if !matches!(
            self.status,
            TaskStatus::Succeeded
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Acknowledged
        ) {
            return Err("only terminal tasks can be acknowledged".into());
        }
        if self.status != TaskStatus::Acknowledged {
            self.transition(TaskStatus::Acknowledged)?;
        }
        self.acknowledged_at_unix_ms.get_or_insert(now_unix_ms);
        Ok(())
    }

    pub fn reclaim_expired_lease(&mut self, now_unix_ms: i64) -> Result<bool, String> {
        if !matches!(self.status, TaskStatus::Claimed | TaskStatus::Processing)
            || !self.is_lease_expired(now_unix_ms)
        {
            return Ok(false);
        }
        self.lease_owner = None;
        self.lease_expires_at_unix_ms = None;
        let deadline_expired = self.is_deadline_expired(now_unix_ms);
        if deadline_expired || self.attempt >= self.max_attempts {
            self.status = TaskStatus::Failed;
            self.error = Some(TaskError::new(
                if deadline_expired {
                    TaskErrorCode::DeadlineExceeded
                } else {
                    TaskErrorCode::LeaseExpired
                },
                if deadline_expired {
                    "task deadline expired while leased"
                } else {
                    "task lease expired and retry budget is exhausted"
                },
                false,
            ));
        } else {
            self.status = TaskStatus::Pending;
            self.attempt += 1;
        }
        Ok(true)
    }

    pub fn is_deadline_expired(&self, now_unix_ms: i64) -> bool {
        now_unix_ms >= self.deadline_at_unix_ms
    }

    pub fn is_lease_expired(&self, now_unix_ms: i64) -> bool {
        self.lease_expires_at_unix_ms
            .is_some_and(|expiry| now_unix_ms >= expiry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope() -> TaskEnvelope {
        TaskEnvelope {
            protocol_version: TASK_PROTOCOL_VERSION.into(),
            task_id: "task-1".into(),
            correlation_id: "corr-1".into(),
            requester_id: "agent-architect".into(),
            target_id: "agent-developer".into(),
            task_type: "code_change".into(),
            operation: "implement".into(),
            payload: Some(serde_json::json!({"summary":"small control payload"})),
            payload_ref: None,
            status: TaskStatus::Pending,
            created_at_unix_ms: 1_000,
            deadline_at_unix_ms: 10_000,
            attempt: 1,
            max_attempts: 3,
            lease_owner: None,
            lease_expires_at_unix_ms: None,
            error: None,
            cancel_requested_at_unix_ms: None,
            acknowledged_at_unix_ms: None,
        }
    }

    #[test]
    fn truncates_error_messages_by_utf8_byte_limit_without_splitting_codepoints() {
        let error = TaskError::new(TaskErrorCode::Internal, "한".repeat(2_000), false);
        assert!(error.message.len() <= MAX_ERROR_MESSAGE_BYTES);
        assert!(error.message.is_char_boundary(error.message.len()));
        assert_eq!(
            error.message,
            "한".repeat(MAX_ERROR_MESSAGE_BYTES / "한".len())
        );
    }

    #[test]
    fn validates_versioned_task_envelope() {
        assert!(envelope().validate().is_ok());
        let mut invalid = envelope();
        invalid.protocol_version = "crai-task/2.0.0".into();
        assert!(invalid.validate().unwrap_err().contains("unsupported"));
    }

    #[test]
    fn enforces_lease_fields_for_claimed_tasks() {
        let mut task = envelope();
        task.status = TaskStatus::Claimed;
        assert!(task.validate().unwrap_err().contains("lease owner"));
        task.lease_owner = Some("worker-1".into());
        task.lease_expires_at_unix_ms = Some(5_000);
        assert!(task.validate().is_ok());
    }

    #[test]
    fn enforces_small_inline_payloads() {
        let mut task = envelope();
        task.payload = Some(Value::String("x".repeat(MAX_INLINE_PAYLOAD_BYTES + 1)));
        assert!(task.validate().unwrap_err().contains("Task Workspace"));
    }

    #[test]
    fn rejects_ambiguous_inline_and_workspace_payloads() {
        let mut task = envelope();
        task.payload_ref = Some("workspace://tasks/input-1".into());
        assert!(task
            .validate()
            .unwrap_err()
            .contains("either payload or payload_ref"));

        task.payload = None;
        assert!(task.validate().is_ok());
    }

    #[test]
    fn rejects_zero_or_excessive_attempt_numbers() {
        let mut task = envelope();
        task.attempt = 0;
        assert!(task.validate().unwrap_err().contains("attempt"));
        task.attempt = task.max_attempts + 1;
        assert!(task.validate().unwrap_err().contains("attempt"));
    }

    #[test]
    fn validates_lifecycle_and_clears_lease_on_terminal_transition() {
        let mut task = envelope();
        // Pending may be claimed, but it cannot skip directly to processing.
        task.transition(TaskStatus::Processing).unwrap_err();
        task.transition(TaskStatus::Claimed).unwrap();
        task.lease_owner = Some("worker-1".into());
        task.lease_expires_at_unix_ms = Some(5_000);
        task.transition(TaskStatus::Processing).unwrap();
        task.transition(TaskStatus::Succeeded).unwrap();
        assert!(task.status.is_terminal());
        assert!(task.lease_owner.is_none());
        assert!(task.transition(TaskStatus::Processing).is_err());
        task.acknowledge(6_000).unwrap();
        assert_eq!(task.acknowledged_at_unix_ms, Some(6_000));
        task.acknowledge(7_000).unwrap();
        assert_eq!(task.acknowledged_at_unix_ms, Some(6_000));
    }

    #[test]
    fn cancellation_is_cooperative_and_terminal_ack_is_idempotent() {
        let mut task = envelope();
        task.request_cancellation(2_000).unwrap();
        assert!(task.is_cancellation_requested());
        assert_eq!(task.cancel_requested_at_unix_ms, Some(2_000));
        task.transition(TaskStatus::Cancelled).unwrap();
        task.acknowledge(3_000).unwrap();
        assert_eq!(task.status, TaskStatus::Acknowledged);
        assert_eq!(task.acknowledged_at_unix_ms, Some(3_000));
        assert!(task.validate().is_ok());
    }

    #[test]
    fn expired_lease_requeues_or_fails_at_retry_and_deadline_bounds() {
        let mut retry = envelope();
        retry.status = TaskStatus::Processing;
        retry.lease_owner = Some("worker-1".into());
        retry.lease_expires_at_unix_ms = Some(2_000);
        assert!(retry.reclaim_expired_lease(2_000).unwrap());
        assert_eq!(retry.status, TaskStatus::Pending);
        assert_eq!(retry.attempt, 2);
        assert!(retry.lease_owner.is_none());

        let mut exhausted = envelope();
        exhausted.attempt = exhausted.max_attempts;
        exhausted.status = TaskStatus::Claimed;
        exhausted.lease_owner = Some("worker-1".into());
        exhausted.lease_expires_at_unix_ms = Some(2_000);
        assert!(exhausted.reclaim_expired_lease(2_000).unwrap());
        assert_eq!(exhausted.status, TaskStatus::Failed);
        assert_eq!(
            exhausted.error.as_ref().unwrap().code,
            TaskErrorCode::LeaseExpired
        );
    }

    #[test]
    fn rejects_acknowledged_envelopes_without_ack_timestamp() {
        let mut task = envelope();
        task.status = TaskStatus::Acknowledged;
        assert!(task
            .validate()
            .unwrap_err()
            .contains("acknowledgement timestamp"));
    }

    #[test]
    fn distinguishes_deadline_and_lease_expiry() {
        let mut task = envelope();
        task.lease_expires_at_unix_ms = Some(2_000);
        assert!(!task.is_deadline_expired(2_000));
        assert!(task.is_lease_expired(2_000));
        assert!(task.is_deadline_expired(10_000));
    }
}
