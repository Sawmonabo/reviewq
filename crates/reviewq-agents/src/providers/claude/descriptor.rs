//! What Claude Code declares about itself.

use reviewq_core::providers::agents::capabilities::{
    AgentCapabilities, LaunchConfirmation, Metadata, QuestionAnswers, ToolTransport,
};
use reviewq_core::providers::agents::descriptor::{
    AgentDescriptor, AgentHome, AgentMark, AgentTexts,
};
use reviewq_protocol::providers::{DeliveredMessages, Preselect};

pub(crate) const DESCRIPTOR: AgentDescriptor = AgentDescriptor {
    id: "claude",
    name: "Claude Code",
    short_name: "Claude",
    mark: AgentMark {
        path: "m12 2 1.5 6.5L19 5l-3.5 5.5L22 12l-6.5 1.5L19 19l-5.5-3.5L12 22l-1.5-6.5L5 19l3.5-5.5L2 12l6.5-1.5L5 5l5.5 3.5Z",
        stroke_width: 1.5,
        round_caps: false,
    },
    command_prefix: "/reviewq",
    preselected_for: &[Preselect::Register],
    sentence_order: 0,
    add_on: "plugin",
    session_key_prefix: Some("claude:"),
    command_config_key: "claudeCommand",
    home: AgentHome {
        variable: "CLAUDE_CONFIG_DIR",
        folder: ".claude",
        relative_falls_back: false,
    },
    texts: AgentTexts {
        unusable: "Claude Code could not start, or answered what ReviewQ cannot read. Check that Claude Code is installed and up to date.",
        install_unavailable: "Claude Code unavailable. Set claudeCommand in runtime.json and retry install.",
        outdated_tool_reply: "This ReviewQ tool is not available; ask the user to run /reload-plugins to load the current ReviewQ tools.",
        not_linked: "This conversation is not linked to a ReviewQ review, so ReviewQ did nothing with this call. Ask the user to link it by running /reviewq <merge request or ticket> in this conversation, then call {tool} again.",
    },
    capabilities: AgentCapabilities {
        delivered_messages: DeliveredMessages::TranscriptFirst,
        reports_presence: true,
        run_activity_holds_messages: false,
        question_answers: QuestionAnswers::Held,
        followups: false,
        metadata: Metadata::Partial,
        launch_confirmation: LaunchConfirmation::Job,
        tools_reached_by: ToolTransport::HiddenCommand,
    },
};
