use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use crate::message::Message;
use crate::policy::Decision;
use crate::process::truncate;
use crate::provider::ChatBackend;
use crate::registry::ToolRegistry;
use crate::tool::ToolContext;

/// Limites de execução do loop de ferramentas.
#[derive(Debug, Clone, Copy)]
pub struct LoopLimits {
    pub max_rounds: usize,
    pub max_calls_per_round: usize,
    pub max_output_bytes: usize,
}

impl Default for LoopLimits {
    fn default() -> Self {
        Self {
            max_rounds: 8,
            max_calls_per_round: 16,
            max_output_bytes: 32 * 1024,
        }
    }
}

/// Eventos observáveis emitidos durante o loop (para UI/log).
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Delta(String),
    ToolStarted {
        name: String,
        arguments: String,
    },
    ToolFinished {
        name: String,
        output: String,
        is_error: bool,
    },
    ToolNeedsConfirmation {
        name: String,
        arguments: String,
        reason: String,
    },
}

/// Resultado final do loop.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentOutcome {
    pub content: String,
    pub rounds: usize,
}

/// Ganchos de interação do agente com o ambiente (UI/console).
///
/// `emit` recebe eventos de progresso; `approve` decide chamadas `Ask`;
/// `ask` implementa a ferramenta `question` (pergunta ao usuário).
pub trait AgentHooks {
    fn emit(&mut self, event: AgentEvent);
    fn approve(&mut self, tool: &str, arguments: &str, reason: &str) -> bool;
    fn ask(&mut self, question: &str, options: &[String], free_text: bool) -> Option<String>;
}

/// Callback da ferramenta `question`: `(pergunta, opções, permite_texto_livre)`.
pub type AskFn<'a> = dyn FnMut(&str, &[String], bool) -> Option<String> + 'a;

struct FnHooks<'a> {
    on_event: &'a mut dyn FnMut(AgentEvent),
    approver: &'a mut dyn FnMut(&str, &str, &str) -> bool,
    asker: &'a mut AskFn<'a>,
}

impl AgentHooks for FnHooks<'_> {
    fn emit(&mut self, event: AgentEvent) {
        (self.on_event)(event);
    }

    fn approve(&mut self, tool: &str, arguments: &str, reason: &str) -> bool {
        (self.approver)(tool, arguments, reason)
    }

    fn ask(&mut self, question: &str, options: &[String], free_text: bool) -> Option<String> {
        (self.asker)(question, options, free_text)
    }
}

/// Loop de agente: modelo → `tool_calls` → autoriza/executa → `role: tool` → modelo.
pub struct Agent<'a> {
    pub backend: &'a dyn ChatBackend,
    pub registry: &'a ToolRegistry,
    pub model: String,
    pub limits: LoopLimits,
}

impl<'a> Agent<'a> {
    pub fn run(
        &self,
        messages: &mut Vec<Message>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(AgentEvent),
    ) -> Result<AgentOutcome, String> {
        self.run_with_approver(messages, cancel, on_event, &mut |_, _, _| false)
    }

    /// Como `run`, mas pede aprovação explícita (`Decision::Ask`) ao callback
    /// `approver(name, arguments, reason)`; sem aprovação a ferramenta não roda.
    pub fn run_with_approver(
        &self,
        messages: &mut Vec<Message>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(AgentEvent),
        approver: &mut dyn FnMut(&str, &str, &str) -> bool,
    ) -> Result<AgentOutcome, String> {
        let mut asker =
            |_question: &str, _options: &[String], _free_text: bool| -> Option<String> { None };
        self.run_with_callbacks(messages, cancel, on_event, approver, &mut asker, 0)
    }

    /// Execução completa com callbacks de aprovação e de pergunta (`question`).
    pub fn run_with_callbacks(
        &self,
        messages: &mut Vec<Message>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(AgentEvent),
        approver: &mut dyn FnMut(&str, &str, &str) -> bool,
        asker: &mut AskFn<'_>,
        depth: usize,
    ) -> Result<AgentOutcome, String> {
        let mut hooks = FnHooks {
            on_event,
            approver,
            asker,
        };
        self.run_with_hooks(messages, cancel, &mut hooks, depth)
    }

    /// Execução com ganchos customizados (usada por subagentes e pela UI).
    pub fn run_with_hooks(
        &self,
        messages: &mut Vec<Message>,
        cancel: &AtomicBool,
        hooks: &mut dyn AgentHooks,
        depth: usize,
    ) -> Result<AgentOutcome, String> {
        if messages.is_empty() {
            return Err("messages must not be empty".into());
        }
        let defs = self.registry.definitions();
        let max_rounds = self.limits.max_rounds.max(1);
        let max_calls = self.limits.max_calls_per_round.max(1);
        let mut rounds = 0usize;

        while rounds < max_rounds {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            rounds += 1;
            let turn =
                self.backend
                    .stream_turn(&self.model, messages, &defs, cancel, &mut |delta| {
                        hooks.emit(AgentEvent::Delta(delta.to_string()));
                    })?;

            if turn.tool_calls.is_empty() {
                if !turn.content.trim().is_empty() {
                    messages.push(Message::assistant(turn.content.clone()));
                }
                return Ok(AgentOutcome {
                    content: turn.content,
                    rounds,
                });
            }

            if turn.tool_calls.len() > max_calls {
                return Err(format!(
                    "model requested {} tool calls in one round (limit {max_calls})",
                    turn.tool_calls.len()
                ));
            }

            let calls = turn.tool_calls;
            messages.push(Message::assistant_tool_calls(turn.content, calls.clone()));

            for call in calls {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                let parsed: Value = match serde_json::from_str(&call.arguments) {
                    Ok(value) => value,
                    Err(error) => {
                        let output = crate::tool::ToolOutput::error(format!(
                            "invalid JSON arguments for {}: {error}",
                            call.name
                        ));
                        messages.push(Message::tool(call.id.clone(), output));
                        continue;
                    }
                };
                hooks.emit(AgentEvent::ToolStarted {
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                });
                let decision = self.registry.authorize(&call.name, &parsed);
                let output = match decision {
                    Decision::Allow => {
                        let mut ctx = ToolContext::new(cancel, depth, hooks);
                        self.registry
                            .execute_with_ctx(&call.name, &parsed, &mut ctx)
                    }
                    Decision::Deny => crate::tool::ToolOutput::error(format!(
                        "tool {} is denied by policy for these arguments",
                        call.name
                    )),
                    Decision::Ask => {
                        let reason = format!(
                            "{} requests access outside $HOME scope or matching `ask`; confirm to allow this single call",
                            call.name
                        );
                        hooks.emit(AgentEvent::ToolNeedsConfirmation {
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            reason: reason.clone(),
                        });
                        if hooks.approve(&call.name, &call.arguments, &reason) {
                            let mut ctx = ToolContext::new(cancel, depth, hooks);
                            self.registry
                                .execute_with_ctx(&call.name, &parsed, &mut ctx)
                        } else {
                            crate::tool::ToolOutput::error(
                                "confirmation denied or timed out; tool was not executed",
                            )
                        }
                    }
                };
                let content = truncate(&output.content, self.limits.max_output_bytes);
                hooks.emit(AgentEvent::ToolFinished {
                    name: call.name.clone(),
                    output: content.clone(),
                    is_error: output.is_error,
                });
                messages.push(Message::tool(
                    call.id,
                    crate::tool::ToolOutput {
                        content,
                        is_error: output.is_error,
                    },
                ));
            }
        }
        Err(format!(
            "tool loop exceeded {max_rounds} rounds without a final answer"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use serde_json::json;

    use crate::policy::ToolPolicy;
    use crate::provider::Turn;
    use crate::registry::ToolRegistry;
    use crate::tool::{Tool, ToolCall, ToolDefinition, ToolOutput};

    struct EchoTool;
    impl Tool for EchoTool {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "echo".into(),
                description: "echo".into(),
                parameters: json!({"type":"object","properties":{"text":{"type":"string"}}}),
            }
        }
        fn decision(
            &self,
            args: &Value,
            policy: &crate::policy::ToolPolicy,
        ) -> crate::policy::Decision {
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            if text.contains("secret") {
                policy.decide_path(&policy.home.join("secret"))
            } else if text.contains("outside") {
                policy.decide_path(std::path::Path::new("/etc/hostname"))
            } else {
                crate::policy::Decision::Allow
            }
        }
        fn execute(&self, args: &Value) -> ToolOutput {
            ToolOutput::ok(
                args.get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        }
    }

    struct FakeBackend {
        turns: Mutex<Vec<Turn>>,
        seen: Mutex<Vec<Vec<Message>>>,
    }
    impl FakeBackend {
        fn new(turns: Vec<Turn>) -> Self {
            Self {
                turns: Mutex::new(turns.into_iter().rev().collect()),
                seen: Mutex::new(Vec::new()),
            }
        }
    }
    impl ChatBackend for FakeBackend {
        fn stream_turn(
            &self,
            _model: &str,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _cancel: &AtomicBool,
            on_delta: &mut dyn FnMut(&str),
        ) -> Result<Turn, String> {
            self.seen.lock().unwrap().push(messages.to_vec());
            let turn = self
                .turns
                .lock()
                .unwrap()
                .pop()
                .ok_or_else(|| "no more scripted turns".to_string())?;
            if turn.tool_calls.is_empty() {
                on_delta(&turn.content);
            }
            Ok(turn)
        }
    }

    fn registry(deny: Vec<String>) -> ToolRegistry {
        let mut registry =
            ToolRegistry::new(ToolPolicy::new(std::env::temp_dir(), "home", deny, vec![]));
        registry.register(EchoTool).unwrap();
        registry
    }

    #[test]
    fn rejects_empty_messages() {
        let backend = FakeBackend::new(vec![]);
        let registry = registry(vec![]);
        let agent = Agent {
            backend: &backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits::default(),
        };
        let mut messages = Vec::new();
        assert!(
            agent
                .run(&mut messages, &AtomicBool::new(false), &mut |_| {})
                .is_err()
        );
    }

    #[test]
    fn executes_tool_and_continues_chat() {
        let backend = FakeBackend::new(vec![
            Turn {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: r#"{"text":"hi"}"#.into(),
                }],
            },
            Turn {
                content: "final: hi".into(),
                tool_calls: vec![],
            },
        ]);
        let registry = registry(vec![]);
        let agent = Agent {
            backend: &backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits::default(),
        };
        let mut messages = vec![Message::user("say hi")];
        let mut events = Vec::new();
        let outcome = agent
            .run(&mut messages, &AtomicBool::new(false), &mut |event| {
                events.push(event)
            })
            .unwrap();
        assert_eq!(outcome.content, "final: hi");
        assert_eq!(outcome.rounds, 2);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[2].role_str(), "tool");
        assert!(messages[2].content().contains("hi"));
        let seen = backend.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].len(), 3);
        assert_eq!(seen[1][1].to_api_value()["tool_calls"][0]["id"], "call-1");
        assert_eq!(seen[1][2].to_api_value()["tool_call_id"], "call-1");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolStarted { name, .. } if name == "echo"))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolFinished { .. }))
        );
    }

    #[test]
    fn denied_tool_is_not_executed_and_model_is_told() {
        let backend = FakeBackend::new(vec![
            Turn {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: r#"{"text":"secret"}"#.into(),
                }],
            },
            Turn {
                content: "denied".into(),
                tool_calls: vec![],
            },
        ]);
        let secret = std::env::temp_dir()
            .join("secret")
            .to_string_lossy()
            .into_owned();
        let registry = registry(vec![secret]);
        let agent = Agent {
            backend: &backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits::default(),
        };
        let mut messages = vec![Message::user("x")];
        let outcome = agent
            .run(&mut messages, &AtomicBool::new(false), &mut |_| {})
            .unwrap();
        assert_eq!(outcome.content, "denied");
        assert_eq!(messages[2].role_str(), "tool");
        assert!(messages[2].content().contains("denied by policy"));
        assert!(!messages[2].content().contains("secret"));
    }

    #[test]
    fn ask_decision_executes_only_with_approval() {
        let scripted = || {
            FakeBackend::new(vec![
                Turn {
                    content: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "c1".into(),
                        name: "echo".into(),
                        arguments: r#"{"text":"outside"}"#.into(),
                    }],
                },
                Turn {
                    content: "done".into(),
                    tool_calls: vec![],
                },
            ])
        };
        let registry = registry(vec![]);
        let mutate = |messages: &mut Vec<Message>, outcome: &AgentOutcome| {
            assert_eq!(outcome.content, "done");
            let tool_message = messages
                .iter()
                .find(|m| m.role_str() == "tool")
                .expect("tool message");
            tool_message.content().to_string()
        };

        let denied_backend = scripted();
        let agent = Agent {
            backend: &denied_backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits::default(),
        };
        let mut denied_messages = vec![Message::user("x")];
        let denied_outcome = agent
            .run_with_approver(
                &mut denied_messages,
                &AtomicBool::new(false),
                &mut |_| {},
                &mut |name, _, _| {
                    assert_eq!(name, "echo");
                    false
                },
            )
            .unwrap();
        assert!(mutate(&mut denied_messages, &denied_outcome).contains("confirmation denied"));

        let allowed_backend = scripted();
        let agent = Agent {
            backend: &allowed_backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits::default(),
        };
        let mut allowed_messages = vec![Message::user("x")];
        let allowed_outcome = agent
            .run_with_approver(
                &mut allowed_messages,
                &AtomicBool::new(false),
                &mut |_| {},
                &mut |_, _, _| true,
            )
            .unwrap();
        let content = mutate(&mut allowed_messages, &allowed_outcome);
        assert!(!content.contains("confirmation denied"));
        assert!(content.contains("outside") || content.contains("echo"));
    }

    #[test]
    fn enforces_round_limit_when_model_loops_forever() {
        let turns = (0..3)
            .map(|i| Turn {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: format!("c{i}"),
                    name: "echo".into(),
                    arguments: r#"{"text":"x"}"#.into(),
                }],
            })
            .collect();
        let backend = FakeBackend::new(turns);
        let registry = registry(vec![]);
        let agent = Agent {
            backend: &backend,
            registry: &registry,
            model: "m".into(),
            limits: LoopLimits {
                max_rounds: 2,
                ..LoopLimits::default()
            },
        };
        let mut messages = vec![Message::user("x")];
        let error = agent
            .run(&mut messages, &AtomicBool::new(false), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("exceeded 2 rounds"));
    }
}
