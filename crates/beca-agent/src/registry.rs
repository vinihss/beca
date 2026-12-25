use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock, Weak};

use serde_json::Value;

use crate::policy::{Decision, ToolPolicy};
use crate::tool::{Tool, ToolContext, ToolDefinition, ToolOutput};

type ToolMap = BTreeMap<String, Arc<dyn Tool>>;

/// Registro confiável de ferramentas: as definições expostas ao modelo e a
/// execução passam sempre por aqui. Ferramentas não registradas não executam.
///
/// O mapa interno é compartilhado (`Arc<RwLock<..>>`) para permitir que
/// ferramentas registradas em background (servidores MCP) apareçam no mesmo
/// registro já em uso pelo runner.
#[derive(Clone)]
pub struct ToolRegistry {
    tools: Arc<RwLock<ToolMap>>,
    disabled: Arc<RwLock<BTreeSet<String>>>,
    policy: ToolPolicy,
}

/// Referência fraca ao registro, usada pela ferramenta `subagent` para obter
/// um snapshot sem criar ciclo de referência.
#[derive(Clone)]
pub struct WeakToolRegistry {
    tools: Weak<RwLock<ToolMap>>,
    disabled: Arc<RwLock<BTreeSet<String>>>,
    policy: ToolPolicy,
}

impl ToolRegistry {
    pub fn new(policy: ToolPolicy) -> Self {
        Self {
            tools: Arc::new(RwLock::new(BTreeMap::new())),
            disabled: Arc::new(RwLock::new(BTreeSet::new())),
            policy,
        }
    }

    pub fn policy(&self) -> &ToolPolicy {
        &self.policy
    }

    pub fn register(&mut self, tool: impl Tool + 'static) -> Result<(), String> {
        self.register_boxed(Box::new(tool))
    }

    pub fn register_boxed(&mut self, tool: Box<dyn Tool>) -> Result<(), String> {
        self.insert_boxed(tool)
    }

    /// Registra uma ferramenta através de `&self`; clones do registro
    /// compartilham o mesmo mapa (usado pelo cliente MCP em background).
    pub fn register_shared(&self, tool: Box<dyn Tool>) -> Result<(), String> {
        self.insert_boxed(tool)
    }

    fn insert_boxed(&self, tool: Box<dyn Tool>) -> Result<(), String> {
        let definition = tool.definition();
        let name = definition.name;
        if name.trim().is_empty() {
            return Err("tool name must not be empty".into());
        }
        let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
        if tools.contains_key(&name) {
            return Err(format!("duplicate tool: {name}"));
        }
        tools.insert(name, Arc::from(tool));
        Ok(())
    }

    /// Cópia do registro sem uma ferramenta específica (usado por subagentes
    /// para impedir recursão). As ferramentas compartilham o mesmo estado
    /// interno via `Arc`.
    pub fn without(&self, name: &str) -> ToolRegistry {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        let filtered = tools
            .iter()
            .filter(|(key, _)| key.as_str() != name)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        drop(tools);
        ToolRegistry {
            tools: Arc::new(RwLock::new(filtered)),
            disabled: self.disabled.clone(),
            policy: self.policy.clone(),
        }
    }

    pub fn downgrade(&self) -> WeakToolRegistry {
        WeakToolRegistry {
            tools: Arc::downgrade(&self.tools),
            disabled: self.disabled.clone(),
            policy: self.policy.clone(),
        }
    }

    /// Definições oferecidas ao modelo (exclui ferramentas desativadas).
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        let disabled = self.disabled.read().unwrap_or_else(|e| e.into_inner());
        tools
            .iter()
            .filter(|(name, _)| !disabled.contains(name.as_str()))
            .map(|(_, tool)| tool.definition())
            .collect()
    }

    /// Todas as ferramentas registradas, inclusive as desativadas (para a UI
    /// de gerenciamento de ferramentas).
    pub fn all_definitions(&self) -> Vec<ToolDefinition> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        tools.values().map(|tool| tool.definition()).collect()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        let disabled = self.disabled.read().unwrap_or_else(|e| e.into_inner());
        if disabled.contains(name) {
            return None;
        }
        tools.get(name).cloned()
    }

    /// Substitui o conjunto de ferramentas desativadas. Nomes desconhecidos
    /// são mantidos para que tools registradas depois (ex.: MCP) já nasçam
    /// desativadas.
    pub fn set_disabled_tools(&self, names: impl IntoIterator<Item = String>) {
        let mut disabled = self.disabled.write().unwrap_or_else(|e| e.into_inner());
        *disabled = names.into_iter().collect();
    }

    pub fn tool_enabled(&self, name: &str) -> bool {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        if !tools.contains_key(name) {
            return false;
        }
        let disabled = self.disabled.read().unwrap_or_else(|e| e.into_inner());
        !disabled.contains(name)
    }

    /// Ativa/desativa uma ferramenta registrada em runtime (usado pela UI).
    pub fn set_tool_enabled(&self, name: &str, enabled: bool) -> Result<(), String> {
        {
            let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
            if !tools.contains_key(name) {
                return Err(format!("unknown tool: {name}"));
            }
        }
        let mut disabled = self.disabled.write().unwrap_or_else(|e| e.into_inner());
        if enabled {
            disabled.remove(name);
        } else {
            disabled.insert(name.to_string());
        }
        Ok(())
    }

    pub fn disabled_tools(&self) -> Vec<String> {
        let disabled = self.disabled.read().unwrap_or_else(|e| e.into_inner());
        disabled.iter().cloned().collect()
    }

    /// Política aplicável a uma chamada: ferramenta desconhecida nega.
    pub fn authorize(&self, name: &str, arguments: &Value) -> Decision {
        let Some(tool) = self.get(name) else {
            return Decision::Deny;
        };
        tool.decision(arguments, &self.policy)
    }

    /// Executa uma ferramenta registrada; nunca propaga pânico/erro como crash.
    pub fn execute(&self, name: &str, arguments: &Value) -> ToolOutput {
        let Some(tool) = self.get(name) else {
            return ToolOutput::error(format!("unknown tool: {name}"));
        };
        let mut ctx = ToolContext::detached();
        tool.execute_with_ctx(arguments, &mut ctx)
    }

    pub fn execute_with_ctx(
        &self,
        name: &str,
        arguments: &Value,
        ctx: &mut ToolContext<'_>,
    ) -> ToolOutput {
        let Some(tool) = self.get(name) else {
            return ToolOutput::error(format!("unknown tool: {name}"));
        };
        tool.execute_with_ctx(arguments, ctx)
    }
}

impl WeakToolRegistry {
    /// Snapshot atual do registro excluindo ferramentas por nome. Retorna
    /// `None` se o registro original já foi destruído.
    pub fn snapshot_without(&self, names: &[&str]) -> Option<ToolRegistry> {
        let tools = self.tools.upgrade()?;
        let tools = tools.read().unwrap_or_else(|e| e.into_inner());
        let filtered = tools
            .iter()
            .filter(|(key, _)| !names.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        drop(tools);
        Some(ToolRegistry {
            tools: Arc::new(RwLock::new(filtered)),
            disabled: self.disabled.clone(),
            policy: self.policy.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Tool, ToolDefinition};
    use std::path::PathBuf;

    struct Echo;
    impl Tool for Echo {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "echo".into(),
                description: "echo".into(),
                parameters: serde_json::json!({"type":"object"}),
            }
        }
        fn execute(&self, arguments: &Value) -> ToolOutput {
            ToolOutput::ok(arguments.to_string())
        }
    }

    struct Late;
    impl Tool for Late {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "late".into(),
                description: "late".into(),
                parameters: serde_json::json!({"type":"object"}),
            }
        }
        fn execute(&self, _arguments: &Value) -> ToolOutput {
            ToolOutput::ok("late")
        }
    }

    fn registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new(ToolPolicy::new(
            PathBuf::from("/home/test"),
            "home",
            vec![],
            vec![],
        ));
        registry.register(Echo).unwrap();
        registry
    }

    #[test]
    fn registers_and_rejects_duplicates() {
        let mut registry = registry();
        assert!(registry.register(Echo).is_err());
        assert_eq!(registry.definitions().len(), 1);
        assert!(registry.contains("echo"));
    }

    #[test]
    fn unknown_tool_is_denied_and_errors() {
        let registry = registry();
        assert_eq!(registry.authorize("nope", &Value::Null), Decision::Deny);
        let output = registry.execute("nope", &Value::Null);
        assert!(output.is_error);
        assert_eq!(
            registry
                .execute("echo", &serde_json::json!({"a":1}))
                .content,
            r#"{"a":1}"#
        );
    }

    #[test]
    fn without_clones_other_tools() {
        let registry = registry();
        let stripped = registry.without("echo");
        assert!(!stripped.contains("echo"));
        assert!(registry.contains("echo"));
    }

    #[test]
    fn clones_share_late_registrations() {
        let registry = registry();
        let mut clone = registry.clone();
        let weak = registry.downgrade();
        clone.register(Late).unwrap();
        assert!(registry.contains("late"));
        let snapshot = weak.snapshot_without(&["late"]).unwrap();
        assert!(!snapshot.contains("late"));
        assert!(snapshot.contains("echo"));
    }

    #[test]
    fn disabled_tools_are_hidden_denied_and_can_be_toggled() {
        let registry = registry();
        assert!(registry.tool_enabled("echo"));
        registry.set_tool_enabled("echo", false).unwrap();
        assert!(!registry.tool_enabled("echo"));
        assert!(!registry.contains("echo"));
        assert!(registry.definitions().is_empty());
        assert_eq!(registry.all_definitions().len(), 1);
        assert_eq!(registry.authorize("echo", &Value::Null), Decision::Deny);
        let output = registry.execute("echo", &Value::Null);
        assert!(output.is_error);

        // Clones e snapshots compartilham o estado desativado.
        let clone = registry.clone();
        let snapshot = registry.without("other");
        assert!(!clone.tool_enabled("echo"));
        assert!(!snapshot.tool_enabled("echo"));

        registry.set_tool_enabled("echo", true).unwrap();
        assert!(registry.contains("echo"));
        assert_eq!(registry.authorize("echo", &Value::Null), Decision::Allow);
        assert_eq!(registry.definitions().len(), 1);
        assert!(registry.set_tool_enabled("missing", false).is_err());
    }

    #[test]
    fn preloaded_disabled_names_apply_to_late_registrations() {
        let mut registry = registry();
        registry.set_disabled_tools(["late".to_string()]);
        assert!(!registry.tool_enabled("late"));
        registry.register(Late).unwrap();
        assert!(!registry.tool_enabled("late"));
        assert!(registry.all_definitions().iter().any(|d| d.name == "late"));
        assert_eq!(registry.disabled_tools(), vec!["late".to_string()]);
    }
}
