//! What an agent can do, declared once in its descriptor, so that no reader asks which agent a
//! session belongs to.

/// The abilities that differ between agents. Each field answers one question a reader would
/// otherwise answer by naming the agent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentCapabilities {
    /// Which copy of a delivered message the browser shows first.
    pub delivered_messages: DeliveredMessages,
    /// Whether the agent reports its presence, so that a session counts as active only while
    /// its presence is not gone.
    pub reports_presence: bool,
    /// Whether messages wait while another session of the run is working or holds an open
    /// question.
    pub run_activity_holds_messages: bool,
    /// How the agent's questions are answered.
    pub question_answers: QuestionAnswers,
    /// Whether ReviewQ follows up on posted threads with this agent.
    pub followups: bool,
    /// How much of a session's metadata the agent tells.
    pub metadata: Metadata,
    /// What confirms that a launch started.
    pub launch_confirmation: LaunchConfirmation,
    /// How the agent reaches ReviewQ's tools.
    pub tools_reached_by: ToolTransport,
}

/// How a message reaches an agent's session. The registry sets it from the parts the agent
/// fills; no agent declares it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    /// ReviewQ sends the message itself, through the agent's `direct_send` part.
    Direct,
    /// The agent's plugin asks for the message and ReviewQ leases it.
    Polling,
}

/// Which copy of a delivered message the browser shows first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveredMessages {
    /// The receipt shows over the transcript's copy, and pending rows show in every state.
    ReceiptFirst,
    /// The transcript's copy shows, and pending rows show only when uncertain or rejected.
    TranscriptFirst,
}

/// How an agent's questions are answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionAnswers {
    /// The agent keeps the request, and ReviewQ answers it later, also by a tool call.
    Pending,
    /// The agent's hook holds the request open until it is answered.
    Held,
}

/// How much of a session's metadata the agent tells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Metadata {
    Full,
    Partial,
}

/// What confirms that a launch started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchConfirmation {
    /// A turn of the new session.
    Turn,
    /// The job the agent started.
    Job,
}

/// How an agent reaches ReviewQ's tools.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolTransport {
    /// Through ReviewQ's MCP server.
    Mcp,
    /// Through a hidden command its plugin runs.
    HiddenCommand,
}
