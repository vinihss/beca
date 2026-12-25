use beca_core::config::AiModuleConfig;
use serde_json::{Value, json};

use crate::agent::{Agent, AgentEvent, AgentHooks, LoopLimits};
use crate::context::system_prompt_with_context;
use crate::message::Message;
use crate::process::truncate;
use crate::provider::{HttpBackend, ProviderConfig};
use crate::registry::WeakToolRegistry;
use crate::tool::{Tool, ToolContext, ToolDefinition, ToolOutput};

const MAX_TASK_CHARS: usize = 8000;
const MAX_SUBAGENT_OUTPUT: usize = 32 * 1024;

pub struct SubagentTool {
    config: AiModuleConfig,
    registry: WeakToolRegistry,
}

impl SubagentTool {
    pub fn new(config: AiModuleConfig, registry: WeakToolRegistry) -> Self {
        Self { config, registry }
    }
}

struct ForwardHooks<'a, 'b> {
    ctx: &'a mut ToolContext<'b>,
}

impl AgentHooks for ForwardHooks<'_, '_> {
    fn emit(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::ToolStarted { name, arguments } => {
                self.ctx.emit(AgentEvent::ToolStarted {
                    name: format!("subagent:{name}"),
                    arguments,
                });
            }
            AgentEvent::ToolFinished {
                name,
                output,
                is_error,
            } => {
                self.ctx.emit(AgentEvent::ToolFinished {
                    name: format!("subagent:{name}"),
                    output,
                    is_error,
                });
            }
            AgentEvent::Delta(_) | AgentEvent::ToolNeedsConfirmation { .. } => {}
        }
    }

    fn approve(&mut self, tool: &str, arguments: &str, reason: &str) -> bool {
        self.ctx
            .approve(&format!("subagent:{tool}"), arguments, reason)
    }

    fn ask(&mut self, question: &str, options: &[String], free_text: bool) -> Option<String> {
        self.ctx.ask(question, options, free_text)
    }
}

impl Tool for SubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "subagent".into(),
            description: "Delegates a focused subtask to a subagent with its own isolated context (no recursion; shares tools, approvals and cancellation). Returns the subagent's final answer. Use for parallelizable/independent research or multi-step subtasks."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Clear, self-contained task for the subagent"}
                },
                "required": ["task"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _arguments: &Value) -> ToolOutput {
        ToolOutput::error("subagent requires an agent tool context")
    }

    fn execute_with_ctx(&self, arguments: &Value, ctx: &mut ToolContext<'_>) -> ToolOutput {
        if ctx.depth >= 1 {
            return ToolOutput::error("subagent nesting limit reached (max depth 1)");
        }
        let Some(task) = arguments
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|task| !task.is_empty())
        else {
            return ToolOutput::error("missing required argument: task");
        };
        let task: String = task.chars().take(MAX_TASK_CHARS).collect();
        let Some(child_registry) = self.registry.snapshot_without(&["subagent"]) else {
            return ToolOutput::error("subagent registry is unavailable");
        };
        let backend = HttpBackend::new(ProviderConfig {
            url: self.config.url.clone(),
            api_key: self.config.resolved_api_key(),
            model: self.config.model.clone(),
            fallback_models: self.config.fallback_models.clone(),
        });
        let mut system = system_prompt_with_context(&self.config);
        system.push_str(
            "\n\n## Subagente\nVocê é um subagente focado em uma subtarefa isolada. Use as ferramentas disponíveis se necessário e devolva apenas uma resposta final concisa e completa. Não tente delegar para outro subagente.",
        );
        let mut messages = vec![Message::system(system), Message::user(task)];
        let limits = LoopLimits {
            max_rounds: self.config.tools.subagent_max_rounds.clamp(1, 32),
            max_calls_per_round: self.config.tools.max_calls_per_round,
            max_output_bytes: self.config.tools.max_output_bytes,
        };
        let agent = Agent {
            backend: &backend,
            registry: &child_registry,
            model: self.config.model.clone(),
            limits,
        };
        let cancel = ctx.cancel;
        let depth = ctx.depth;
        let mut hooks = ForwardHooks { ctx };
        match agent.run_with_hooks(&mut messages, cancel, &mut hooks, depth + 1) {
            Ok(outcome) => {
                let content = outcome.content.trim();
                if content.is_empty() {
                    ToolOutput::ok("(subagent returned no output)")
                } else {
                    ToolOutput::ok(truncate(content, MAX_SUBAGENT_OUTPUT))
                }
            }
            Err(error) if error == "cancelled" => ToolOutput::error("subagent cancelled"),
            Err(error) => ToolOutput::error(format!("subagent failed: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::ToolPolicy;
    use crate::registry::ToolRegistry;
    use crate::tool::ToolContext;
    use std::path::PathBuf;

    #[test]
    fn rejects_nested_depth() {
        let config = AiModuleConfig::default();
        let registry = ToolRegistry::new(ToolPolicy::new(
            PathBuf::from("/tmp"),
            "home",
            vec![],
            vec![],
        ));
        let tool = SubagentTool::new(config, registry.downgrade());
        let cancel = std::sync::atomic::AtomicBool::new(false);
        struct NoHooks;
        impl AgentHooks for NoHooks {
            fn emit(&mut self, _event: AgentEvent) {}
            fn approve(&mut self, _tool: &str, _arguments: &str, _reason: &str) -> bool {
                false
            }
            fn ask(
                &mut self,
                _question: &str,
                _options: &[String],
                _free_text: bool,
            ) -> Option<String> {
                None
            }
        }
        let mut hooks = NoHooks;
        let mut ctx = ToolContext::new(&cancel, 1, &mut hooks);
        let output = tool.execute_with_ctx(&json!({"task": "x"}), &mut ctx);
        assert!(output.is_error);
        assert!(output.content.contains("nesting limit"));
    }
}
