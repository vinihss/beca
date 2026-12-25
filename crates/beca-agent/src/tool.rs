use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{AgentEvent, AgentHooks};

/// Contrato de uma ferramenta exposta ao modelo (formato OpenAI function tool).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Chamada de ferramenta pedida pelo modelo. `arguments` é o JSON cru
/// acumulado do stream (pode vir fragmentado em vários deltas).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

/// Resultado da execução de uma ferramenta.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }
}

/// Contexto disponível durante a execução de uma ferramenta: cancelamento,
/// profundidade (subagentes) e ganchos de interação com a UI.
pub struct ToolContext<'a> {
    pub cancel: &'a AtomicBool,
    pub depth: usize,
    hooks: Option<&'a mut dyn AgentHooks>,
}

static DETACHED_CANCEL: AtomicBool = AtomicBool::new(false);

impl<'a> ToolContext<'a> {
    pub fn new(cancel: &'a AtomicBool, depth: usize, hooks: &'a mut dyn AgentHooks) -> Self {
        Self {
            cancel,
            depth,
            hooks: Some(hooks),
        }
    }

    /// Contexto sem UI/ganchos (usado em testes e execuções diretas).
    pub fn detached() -> ToolContext<'static> {
        ToolContext {
            cancel: &DETACHED_CANCEL,
            depth: 0,
            hooks: None,
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn emit(&mut self, event: AgentEvent) {
        if let Some(hooks) = self.hooks.as_deref_mut() {
            hooks.emit(event);
        }
    }

    pub fn approve(&mut self, tool: &str, arguments: &str, reason: &str) -> bool {
        self.hooks
            .as_deref_mut()
            .is_some_and(|hooks| hooks.approve(tool, arguments, reason))
    }

    pub fn ask(&mut self, question: &str, options: &[String], free_text: bool) -> Option<String> {
        self.hooks
            .as_deref_mut()
            .and_then(|hooks| hooks.ask(question, options, free_text))
    }
}

/// Ferramenta executada de forma síncrona pelo loop do agente.
///
/// `decision` classifica os argumentos contra a política (escopo/allow/ask/deny);
/// a execução só acontece quando a decisão é `Allow`.
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    fn decision(
        &self,
        arguments: &Value,
        policy: &crate::policy::ToolPolicy,
    ) -> crate::policy::Decision {
        let _ = (arguments, policy);
        crate::policy::Decision::Allow
    }
    fn execute(&self, arguments: &Value) -> ToolOutput;
    /// Execução com contexto (interação com UI, cancelamento, subagentes).
    /// Ferramentas simples continuam implementando só `execute`.
    fn execute_with_ctx(&self, arguments: &Value, ctx: &mut ToolContext<'_>) -> ToolOutput {
        let _ = ctx;
        self.execute(arguments)
    }
}
