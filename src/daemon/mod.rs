//! Local session contracts. The daemon owns grants and physical review stays in control.

pub mod acp;
pub mod ipc;
pub mod lifecycle;
pub mod local_stream;
#[cfg(target_os = "macos")]
pub mod login;
pub mod server;
pub mod shared;
pub mod uplink;
pub mod watch;

pub use crate::control::GrantOwner;
pub use crate::host::IPC_PROTOCOL_VERSION;
pub use ipc::{
    DaemonIpc, IpcRequest, IpcResponse, LocalIpcClient, default_ipc_endpoint, spawn_ipc_server,
};
pub use lifecycle::{
    DaemonStatus, InstanceMetadata, ProcessInfo, RuntimeSettings, RuntimeSettingsPatch,
    SteerDelivery, SteerReceipt, SystemAccess, UplinkInfo, UplinkProgressEntry, UplinkProgressPage,
    executable_build,
};
pub use server::DaemonServer;
pub use shared::SharedDaemon;
pub use uplink::{
    AgentPermissionDecision, AgentPermissionRequest, JobRef, PromptReceipt, UplinkAdaptor,
    UplinkCapabilities, UplinkEvent,
};
pub use watch::{WatchState, WatchStatus};
