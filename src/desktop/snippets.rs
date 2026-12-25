use crate::config::{Client, Wire};

pub(super) fn client_name(client: Client) -> &'static str {
    match client {
        Client::Vscode => "VS Code / Copilot Chat",
        Client::ClaudeCode => "Claude Code / VS Code 扩展",
        Client::Codex => "Codex / VS Code 扩展",
        Client::Openclaw => "OpenClaw",
        Client::DeepseekHarness => "DeepSeek Harness",
        Client::Generic => "其他客户端",
    }
}
pub(super) const WIRES: [Wire; 3] = [Wire::Chat, Wire::Responses, Wire::Messages];
pub(super) fn wire_name(wire: Wire) -> &'static str {
    match wire {
        Wire::Chat => "Chat Completions",
        Wire::Responses => "Responses",
        Wire::Messages => "Anthropic Messages",
    }
}
pub(super) fn wire_slug(wire: Wire) -> &'static str {
    match wire {
        Wire::Chat => "chat",
        Wire::Responses => "responses",
        Wire::Messages => "messages",
    }
}
pub(super) fn adapter(wire: Wire) -> &'static str {
    match wire {
        Wire::Chat => "openai-completions",
        Wire::Responses => "openai-responses",
        Wire::Messages => "anthropic-messages",
    }
}
pub(super) fn api_type(wire: Wire) -> &'static str {
    match wire {
        Wire::Chat => "chat-completions",
        Wire::Responses => "responses",
        Wire::Messages => "messages",
    }
}
pub(super) fn endpoint(base: &str, wire: Wire) -> String {
    let path = match wire {
        Wire::Chat => "chat/completions",
        Wire::Responses => "responses",
        Wire::Messages => "messages",
    };
    format!("{base}/{path}")
}
