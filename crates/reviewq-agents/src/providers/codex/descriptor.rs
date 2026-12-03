//! What Codex declares about itself.

use reviewq_core::providers::agents::capabilities::{
    AgentCapabilities, LaunchConfirmation, Metadata, QuestionAnswers, ToolTransport,
};
use reviewq_core::providers::agents::descriptor::{
    AgentDescriptor, AgentHome, AgentMark, AgentTexts,
};
use reviewq_protocol::providers::{DeliveredMessages, Preselect};

pub(crate) const DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "codex",
    name: "Codex",
    short_name: "Codex",
    // The browser's `terminal` icon.
    mark: AgentMark {
        path: "M4 5h16v14H4z m3 4 3 3-3 3m5 0h4",
        stroke_width: 1.65,
        round_caps: true,
    },
    command_prefix: "$reviewq",
    preselected_for: &[Preselect::Launch],
    sentence_order: 1,
    add_on: "hooks",
    session_key_prefix: None,
    command_config_key: "codexCommand",
    home: AgentHome {
        variable: "CODEX_HOME",
        folder: ".codex",
        relative_falls_back: true,
    },
    texts: AgentTexts {
        unusable: "Codex answered with an error or a reply ReviewQ cannot read. Check that Codex and ReviewQ are up to date.",
        install_unavailable: "Codex unavailable. Set codexCommand in runtime.json and retry install to enable its skill.",
        outdated_tool_reply: "This ReviewQ tool is not available; ask the user to restart this Codex session to load the current ReviewQ tools.",
        not_linked: "ReviewQ cannot tie this conversation to a review: it is not linked to one, and it is not a subagent of a linked lead that ReviewQ knows, so ReviewQ did nothing with this call. If this is the lead's conversation, ask the user to link it by running $reviewq <merge request or ticket> in it, then call {tool} again. If you are a subagent, report what you found to the lead agent instead.",
    },
    capabilities: AgentCapabilities {
        delivered_messages: DeliveredMessages::ReceiptFirst,
        reports_presence: false,
        run_activity_holds_messages: true,
        question_answers: QuestionAnswers::Pending,
        followups: true,
        metadata: Metadata::Full,
        launch_confirmation: LaunchConfirmation::Turn,
        tools_reached_by: ToolTransport::Mcp,
    },
};
