use serde_json::{Value, json};

use crate::tool::{Tool, ToolContext, ToolDefinition, ToolOutput};

/// Ferramenta `question`: pergunta ao usuário e aguarda a resposta pela UI.
pub struct QuestionTool;

impl Tool for QuestionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "question".into(),
            description: "Asks the user a question and waits for their answer. Use when you need clarification, a decision, or approval. Up to 8 options can be offered; free text is allowed by default."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "Question shown to the user"},
                    "options": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional choices (max 8); user can also type free text"
                    },
                    "free_text": {"type": "boolean", "description": "Allow free-text answer in the prompt (default true)"}
                },
                "required": ["question"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, _arguments: &Value) -> ToolOutput {
        ToolOutput::error("question tool requires an interactive runtime")
    }

    fn execute_with_ctx(&self, arguments: &Value, ctx: &mut ToolContext<'_>) -> ToolOutput {
        let Some(question) = arguments
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|question| !question.is_empty())
        else {
            return ToolOutput::error("missing required argument: question");
        };
        let options: Vec<String> = arguments
            .get("options")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|option| !option.is_empty())
                    .take(8)
                    .map(|option| option.chars().take(120).collect::<String>())
                    .collect()
            })
            .unwrap_or_default();
        let free_text = arguments
            .get("free_text")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        match ctx.ask(question, &options, free_text) {
            Some(answer) if !answer.trim().is_empty() => ToolOutput::ok(answer.trim().to_string()),
            Some(_) => ToolOutput::error("user provided an empty answer"),
            None => ToolOutput::error(
                "question was not answered (cancelled, timed out, or no interactive UI)",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{AgentEvent, AgentHooks};
    use std::sync::atomic::AtomicBool;

    struct AskHooks {
        answer: Option<String>,
        seen: Vec<String>,
    }

    impl AgentHooks for AskHooks {
        fn emit(&mut self, _event: AgentEvent) {}
        fn approve(&mut self, _tool: &str, _arguments: &str, _reason: &str) -> bool {
            false
        }
        fn ask(&mut self, question: &str, options: &[String], free_text: bool) -> Option<String> {
            self.seen
                .push(format!("{question}|{}|{free_text}", options.join(",")));
            self.answer.clone()
        }
    }

    #[test]
    fn asks_through_hooks_and_returns_answer() {
        let cancel = AtomicBool::new(false);
        let mut hooks = AskHooks {
            answer: Some("Azul".into()),
            seen: Vec::new(),
        };
        let mut ctx = ToolContext::new(&cancel, 0, &mut hooks);
        let out = QuestionTool.execute_with_ctx(
            &json!({"question": "Qual cor?", "options": ["Azul", "Verde"], "free_text": false}),
            &mut ctx,
        );
        assert!(!out.is_error);
        assert_eq!(out.content, "Azul");
        assert_eq!(hooks.seen, vec!["Qual cor?|Azul,Verde|false"]);
    }

    #[test]
    fn unanswered_question_is_an_error() {
        let cancel = AtomicBool::new(false);
        let mut hooks = AskHooks {
            answer: None,
            seen: Vec::new(),
        };
        let mut ctx = ToolContext::new(&cancel, 0, &mut hooks);
        let out = QuestionTool.execute_with_ctx(&json!({"question": "?"}), &mut ctx);
        assert!(out.is_error);
        assert!(QuestionTool.execute(&json!({"question": "?"})).is_error);
    }
}
