//! The signed control routes of the command-line program: each one's method, path and limits,
//! declared once. The service mounts and signs each route from its declaration, and the
//! program reads the same limits.

/// Which service answers and whether it is ready, read from memory.
pub const STATUS: ControlRoute = ControlRoute {
    method: "GET",
    path: "/status",
    body_limit: 0,
    reply_limit: 8 * 1024,
};

/// The queue's part of the status: the settings revision, the counts and the sync state.
pub const STATUS_QUEUE: ControlRoute = ControlRoute {
    method: "GET",
    path: "/status/queue",
    body_limit: 0,
    reply_limit: 8 * 1024,
};

/// A terminal review decision.
pub const REVIEW: ControlRoute = ControlRoute {
    method: "POST",
    path: "/control/review",
    body_limit: 64 * 1024,
    reply_limit: 8 * 1024,
};

/// Marking notifications read: at most `MAX_INBOX_SELECTION` ids a request.
pub const ACK: ControlRoute = ControlRoute {
    method: "POST",
    path: "/control/ack",
    body_limit: 160 * 1024,
    reply_limit: 160 * 1024,
};

/// Starting a queue refresh.
pub const REFRESH: ControlRoute = ControlRoute {
    method: "POST",
    path: "/queue/refresh",
    body_limit: 0,
    reply_limit: 8 * 1024,
};

/// One refresh's receipt.
pub const REFRESH_STATUS: ControlRoute = ControlRoute {
    method: "GET",
    path: "/queue/refresh/{refresh_id}",
    body_limit: 0,
    reply_limit: 8 * 1024,
};

/// Every control route of the service's own, in the order the service mounts them.
pub const ROUTES: [ControlRoute; 6] = [STATUS, STATUS_QUEUE, REVIEW, ACK, REFRESH, REFRESH_STATUS];

/// One signed control route.
#[derive(Clone, Copy, Debug)]
pub struct ControlRoute {
    /// The method as HTTP writes it, which a signed request also signs.
    pub method: &'static str,
    /// The path under `/api/v1`. A `{name}` segment matches any one segment.
    pub path: &'static str,
    /// The longest request body the service reads.
    pub body_limit: usize,
    /// The longest reply the service signs and the program reads.
    pub reply_limit: usize,
}
