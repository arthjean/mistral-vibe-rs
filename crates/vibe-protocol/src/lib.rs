#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod envelope;
pub mod error;
pub mod handshake;
pub mod methods;

pub use envelope::{
    Envelope, ErrorResponse, JsonRpcVersion, Notification, ProtocolValidationError, RequestId,
    ServerRequest, SuccessResponse, decode_frame, encode_frame,
};
pub use error::{
    InvalidParamsData, InvalidParamsIssue, PathSegment, ProtocolError, ProtocolErrorCode,
};
pub use handshake::{
    CallbackKind, ClientCapabilities, ClientEntrypoint, ClientInfo, ClientToolCapability,
    InitializeParams, InitializeResponse, ServerInfo, TerminalEmulator, TransportKind,
};
pub use methods::{SERVER_METHODS, is_server_method};
