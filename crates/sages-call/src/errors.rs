//! What can go wrong, in terms a Sages UI can act on.

use crate::state::{ConnectionState, Diagnostic, DiagnosticKind, Severity};

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("call is not joined")]
    NotJoined,

    #[error("call is already joined")]
    AlreadyJoined,

    #[error("caller does not have permission to open a call slot in this room")]
    CannotOpenSlot,

    #[error("permission denied: {0}")]
    Permission(String),

    #[error(
        "no MatrixRTC transport is advertised by the homeserver, and no fallback URL is configured"
    )]
    TransportUnavailable,

    #[error("the authorisation service could not be reached: {0}")]
    AuthService(String),

    #[error("the SFU connection failed: {0}")]
    Transport(String),

    #[error("signalling failed: {0}")]
    Signalling(String),

    #[error("capture failed: {0}")]
    Capture(#[from] crate::capture::CaptureError),

    #[error("media engine error: {0}")]
    Engine(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl CallError {
    /// The engine hands back an opaque error string. Classifying it here is
    /// what lets the diagnostics panel say "your homeserver has no MatrixRTC
    /// transport" instead of "error: 400".
    pub fn classify_engine_error(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("rtc/transports") || lower.contains("no transport") {
            return Self::TransportUnavailable;
        }
        if lower.contains("authorisation")
            || lower.contains("authorization")
            || lower.contains("openid")
        {
            return Self::AuthService(message.to_owned());
        }
        if lower.contains("power level") || lower.contains("forbidden") || lower.contains("403") {
            return Self::CannotOpenSlot;
        }
        if lower.contains("connect") || lower.contains("websocket") || lower.contains("sfu") {
            return Self::Transport(message.to_owned());
        }
        if lower.contains("slot") || lower.contains("membership") || lower.contains("sticky") {
            return Self::Signalling(message.to_owned());
        }
        Self::Engine(message.to_owned())
    }

    pub fn diagnostic(&self) -> Diagnostic {
        let (kind, severity) = match self {
            Self::TransportUnavailable => (DiagnosticKind::TransportUnavailable, Severity::Fatal),
            Self::AuthService(_) => (DiagnosticKind::AuthServiceUnreachable, Severity::Error),
            Self::Transport(_) => (DiagnosticKind::SfuUnreachable, Severity::Error),
            Self::Signalling(_) => (DiagnosticKind::Signalling, Severity::Error),
            Self::Permission(_) => (DiagnosticKind::PermissionDenied, Severity::Error),
            Self::CannotOpenSlot => (DiagnosticKind::PermissionDenied, Severity::Error),
            Self::Capture(_) => (DiagnosticKind::MediaDevice, Severity::Warning),
            Self::NotJoined | Self::AlreadyJoined => (DiagnosticKind::Internal, Severity::Warning),
            Self::Engine(_) | Self::Internal(_) => (DiagnosticKind::Internal, Severity::Error),
        };
        Diagnostic::new(severity, kind, self.to_string())
    }
}

impl From<CallError> for Diagnostic {
    fn from(error: CallError) -> Self {
        error.diagnostic()
    }
}

impl CallError {
    /// The connection state a failed operation leaves behind.
    pub fn terminal_state(&self) -> ConnectionState {
        match self {
            Self::TransportUnavailable | Self::CannotOpenSlot => ConnectionState::Failed,
            _ => ConnectionState::Idle,
        }
    }
}
