/// Specification of a beacon module, describing its identity, available actions,
/// and configuration.
///
/// A `ModuleSpec` is a static description of a module that the CLI and daemon
/// can use for introspection (`beca mod list`, `beca mod <module>:info`) without
/// needing to inspect the module's runtime implementation.
#[derive(Clone, Debug)]
pub struct ModuleSpec {
    /// Canonical module identifier (used in `beca mod <module>:<action>`).
    pub id: &'static str,
    /// Human-readable description shown by `beca mod list`.
    pub description: &'static str,
    /// Available actions for this module.
    pub actions: &'static [ActionSpec],
}

/// Specification of a single action within a module.
#[derive(Clone, Debug)]
pub struct ActionSpec {
    /// Action name used in `beca mod <module>:<action>`.
    pub name: &'static str,
    /// Human-readable description of the action.
    pub description: &'static str,
}

/// Module kind, grouping modules by functionality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleKind {
    /// AI prompt and conversation sidebar.
    Ai,
    /// One-shot layer-shell alert overlay.
    Alert,
    /// Status bar with widgets and layout.
    Bar,
    /// Application launcher overlay.
    Launcher,
    /// Voice capture, STT/LLM/TTS assistant.
    Voice,
}

impl ModuleKind {
    /// Return the canonical five module IDs in display order.
    pub fn all() -> &'static [&'static str] {
        &["ai", "alert", "bar", "launcher", "voice"]
    }
}

/// Module command that can be executed locally or routed through the daemon.
///
/// This enum captures the logical command space that `beca mod <module>:<action>`
/// exposes, abstracting away whether the command is handled locally or forwarded
/// to the running daemon.
#[derive(Clone, Debug)]
pub enum ModuleCommand {
    /// Show the module's UI.
    Show,
    /// Hide the module's UI.
    Hide,
    /// Toggle the module's UI visibility.
    Toggle,
    /// Request module status/info.
    Info,
    /// Reload the module's configuration.
    Reload,
    /// Module-specific custom command (string payload).
    Custom(String),
}

/// Pre-registered module specifications for the five core modules.
///
/// This `MODULES` static is the single source of truth for module introspection.
/// Both `beca-cli` (`beca mod list`/`info`) and `beca-daemon` consume it so
/// that the module list is consistent across the entire workspace.
pub static MODULES: &[ModuleSpec] = &[
    ModuleSpec {
        id: "ai",
        description: "AI prompt with persistent conversation sidebar",
        actions: &[
            ActionSpec {
                name: "show",
                description: "Show prompt and history",
            },
            ActionSpec {
                name: "toggle",
                description: "Show/hide prompt and history",
            },
            ActionSpec {
                name: "hide",
                description: "Hide prompt and history",
            },
            ActionSpec {
                name: "new-session",
                description: "Archive current session and start a new one",
            },
            ActionSpec {
                name: "cancel",
                description: "Cancel streaming response",
            },
            ActionSpec {
                name: "status",
                description: "Resident status",
            },
            ActionSpec {
                name: "serve",
                description: "Run AI resident server",
            },
            ActionSpec {
                name: "stop|quit",
                description: "Stop AI resident",
            },
        ],
    },
    ModuleSpec {
        id: "alert",
        description: "One-shot informational overlay (AlertWindow on a layer shell)",
        actions: &[
            ActionSpec {
                name: "show",
                description: "[message] Show alert (default: 5000 ms)",
            },
            ActionSpec {
                name: "show --title T --message M --timeout-ms N",
                description: "Show alert with custom title and message",
            },
        ],
    },
    ModuleSpec {
        id: "bar",
        description: "Status bar (top/bottom) with configurable sections and widgets",
        actions: &[
            ActionSpec {
                name: "show",
                description: "[top|bottom] Show bar (default: top)",
            },
            ActionSpec {
                name: "show-top",
                description: "Show top bar",
            },
            ActionSpec {
                name: "show-bottom",
                description: "Show bottom bar",
            },
            ActionSpec {
                name: "hide",
                description: "[top|bottom] Hide bar (default: top)",
            },
            ActionSpec {
                name: "hide-top",
                description: "Hide top bar",
            },
            ActionSpec {
                name: "hide-bottom",
                description: "Hide bottom bar",
            },
            ActionSpec {
                name: "status",
                description: "Show bar status",
            },
            ActionSpec {
                name: "info",
                description: "Show this info",
            },
        ],
    },
    ModuleSpec {
        id: "launcher",
        description: "Application launcher overlay",
        actions: &[
            ActionSpec {
                name: "show",
                description: "Show launcher",
            },
            ActionSpec {
                name: "serve",
                description: "Run launcher resident server",
            },
            ActionSpec {
                name: "hide",
                description: "Hide launcher",
            },
            ActionSpec {
                name: "stop|quit",
                description: "Stop launcher",
            },
            ActionSpec {
                name: "info",
                description: "Show this info",
            },
        ],
    },
    // `apps` is an alias for `launcher`; the CLI normalizes it before lookup.
    ModuleSpec {
        id: "voice",
        description: "Voice capture, quick prompt, conversation and assistant",
        actions: &[
            ActionSpec {
                name: "show",
                description: "Open voice capture UI",
            },
            ActionSpec {
                name: "assistant|show-assistant",
                description: "Open voice assistant UI",
            },
            ActionSpec {
                name: "quick",
                description: "Quick voice prompt (orb)",
            },
            ActionSpec {
                name: "converse",
                description: "Live conversation (VAD/STT/LLM/TTS)",
            },
            ActionSpec {
                name: "serve",
                description: "Run voice resident server",
            },
            ActionSpec {
                name: "transcribe -i <wav>",
                description: "Transcribe audio file",
            },
            ActionSpec {
                name: "info",
                description: "Show this info",
            },
        ],
    },
];

/// Convert a module kind to its corresponding `ModuleSpec` ID.
///
/// Used by the CLI and daemon to map a `ModuleKind` to its static spec.
pub fn module_kind_to_id(kind: ModuleKind) -> &'static str {
    match kind {
        ModuleKind::Ai => "ai",
        ModuleKind::Alert => "alert",
        ModuleKind::Bar => "bar",
        ModuleKind::Launcher => "launcher",
        ModuleKind::Voice => "voice",
    }
}

/// Convert a module kind to its list of available action names.
///
/// Returns a `&'static [&'static str]` by matching on `ModuleKind`. The returned
/// slice references string literals valid for the entire process lifetime.
pub fn module_kind_actions(kind: ModuleKind) -> &'static [&'static str] {
    match kind {
        ModuleKind::Ai => &[
            "show",
            "toggle",
            "hide",
            "new-session",
            "cancel",
            "status",
            "serve",
            "stop|quit",
        ],
        ModuleKind::Alert => &["show", "show --title T --message M --timeout-ms N"],
        ModuleKind::Bar => &[
            "show",
            "show-top",
            "show-bottom",
            "hide",
            "hide-top",
            "hide-bottom",
            "status",
            "info",
        ],
        ModuleKind::Launcher => &["show", "serve", "hide", "stop|quit", "info"],
        ModuleKind::Voice => &[
            "show",
            "assistant|show-assistant",
            "quick",
            "converse",
            "serve",
            "transcribe -i <wav>",
            "info",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_spec_has_all_fields() {
        let spec = &MODULES[0];
        assert_eq!(spec.id, "ai");
        assert!(!spec.description.is_empty());
        assert!(!spec.actions.is_empty());
        assert_eq!(spec.actions[0].name, "show");
        assert!(!spec.actions[0].description.is_empty());
    }

    #[test]
    fn module_kind_to_id() {
        assert_eq!(module_kind_to_id(ModuleKind::Ai), "ai");
        assert_eq!(module_kind_to_id(ModuleKind::Alert), "alert");
        assert_eq!(module_kind_to_id(ModuleKind::Bar), "bar");
        assert_eq!(module_kind_to_id(ModuleKind::Launcher), "launcher");
        assert_eq!(module_kind_to_id(ModuleKind::Voice), "voice");
    }

    #[test]
    fn module_kind_actions() {
        let ai_actions = module_kind_actions(ModuleKind::Ai);
        assert!(!ai_actions.is_empty());
        assert_eq!(ai_actions[0], "show");
        assert_eq!(ai_actions[7], "stop|quit");

        let bar_actions = module_kind_actions(ModuleKind::Bar);
        assert!(!bar_actions.is_empty());
        assert_eq!(bar_actions[0], "show");
        assert_eq!(bar_actions[7], "info");
    }

    #[test]
    fn modules_all_has_five() {
        assert_eq!(ModuleKind::all().len(), 5);
    }
}