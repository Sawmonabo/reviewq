//! HTTP and MCP protocol adapters.

mod entry;
mod start_door;

pub use entry::{
    BridgeDescriptor, BrowserDesktop, BrowserOffer, ControlRequest, DrawingRenderer,
    ServiceEndpoint, ServiceIdentity, ServiceRuntime, StartupState, Store, WorkflowIntegration,
    router,
};
pub use start_door::start_door;
