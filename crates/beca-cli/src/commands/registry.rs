/// Descriptions used by `beca mod list`.
pub fn list_modules() -> Vec<(&'static str, &'static str)> {
    vec![
        ("ai", "AI prompt with persistent conversation sidebar"),
        ("alert", "One-shot layer-shell alert overlay"),
        ("bar", "Status bar (top/bottom) with widgets and layout"),
        ("launcher", "Application launcher overlay"),
        (
            "notify",
            "Desktop notifications (D-Bus) and history/DND controls",
        ),
        (
            "osd",
            "On-screen display overlays (volume/brightness/mic/custom)",
        ),
        (
            "voice",
            "Voice capture, quick prompt, conversation and assistant",
        ),
        (
            "shortcuts",
            "Floating window showing configured shortcuts (external plugin)",
        ),
    ]
}

/// Help text used by `beca mod <module>:info`.
pub fn module_info(name: &str) -> Option<String> {
    match name {
        "ai" => Some(
            "module: ai\n\
             description: AI prompt (bottom, centered) with persistent conversation sidebar (left)\n\
             config: [modules.ai] url/model/system_prompt/max_messages/prompt_width/prompt_height/sidebar_width/sidebar_height/margin\n\
             actions:\n\
               show                Show prompt and history\n\
               toggle              Show/hide prompt and history\n\
               hide                Hide prompt and history\n\
               new-session         Archive current session and start a new one\n\
               cancel              Cancel streaming response\n\
               status              Resident status\n\
               serve               Run AI resident server\n\
               stop|quit           Stop AI resident\n\
             shortcut: SUPER+A (Hyprland bind -> `beca mod ai:toggle`)\n\
              state: $XDG_STATE_HOME/beca/ai/gateway_session.json (gateway session_id)\n\
              note: conversation history is an ephemeral gateway mirror; prompt/chat can be moved and resized at runtime (geometry not persisted yet)"
                .to_string(),
        ),
        "alert" => Some(
            "module: alert\n\
             description: One-shot informational overlay (AlertWindow on a layer shell)\n\
             actions:\n\
               show [message]             Show alert (default: 5000 ms)\n\
               show --title T --message M --timeout-ms N\n\
             note: always local; no daemon routing\n\
             env: BECA_ALERT_TOP_MARGIN   Top margin in pixels (default: 64)\n\
             info                        Show this info"
                .to_string(),
        ),
        "bar" => Some(
            "module: bar\n\
             description: Status bar (top/bottom) with configurable sections and widgets\n\
             config: [bar.top]/[bar.bottom] with begin/center/end sessions; widget settings in [widget.*]\n\
             actions:\n\
               show [top|bottom]   Show bar (default: top)\n\
               show-top            Show top bar\n\
               show-bottom         Show bottom bar\n\
               hide [top|bottom]   Hide bar (default: top)\n\
               hide-top            Hide top bar\n\
               hide-bottom         Hide bottom bar\n\
               status              Show bar status\n\
               info                Show this info"
                .to_string(),
        ),
        "launcher" | "apps" => Some(
            "module: launcher (alias: apps)\n\
             description: Application launcher overlay\n\
             actions:\n\
               show                Show launcher\n\
               serve               Run launcher resident server\n\
               hide                Hide launcher\n\
               stop|quit           Stop launcher\n\
               info                Show this info"
                .to_string(),
        ),
        "notify" => Some(
            "module: notify\n\
             description: Freedesktop notifications (resident overlay) + DND/history\n\
             actions:\n\
               serve               Run resident notification/OSD overlay server\n\
               dnd [on|off|toggle] Toggle Do Not Disturb\n\
               clear               Clear visible notifications\n\
               history             Print notification history (JSON)\n\
               status              Resident status\n\
               stop|quit           Stop resident server\n\
             info                Show this info"
                .to_string(),
        ),
        "osd" => Some(
            "module: osd\n\
             description: On-screen display (volume/brightness/mic/custom)\n\
             actions:\n\
               show --kind <volume|brightness|mic|custom> [--value N] [--muted] [--label TEXT] [--icon TEXT] [--duration-ms N]\n\
             note: routed via daemon to resident overlay (low-latency IPC)\n\
             info                Show this info"
                .to_string(),
        ),
        "voice" => Some(
            "module: voice\n\
             description: Voice capture, quick prompt, conversation and assistant\n\
             actions:\n\
               show                Open voice capture UI\n\
               assistant|show-assistant  Open voice assistant UI\n\
               quick               Quick voice prompt (orb)\n\
               converse            Live conversation (VAD/STT/LLM/TTS)\n\
               serve               Run voice resident server\n\
               transcribe -i <wav> Transcribe audio file\n\
               wake on|off|toggle|status  Control always-on wake word (resident)\n\
               info                Show this info\n\
             config: [modules.voice.wake] enabled/phrase/aliases/followup_timeout_ms\n\
             note: with wake enabled, say the phrase + question in one utterance\n\
                   (e.g. \"olá mefisto, que horas são?\") to open the orb and get an answer\n\
             flags: --hold, --respond/--assist/--tts, --no-respond, -i/--input, -o/--output, --run"
                .to_string(),
        ),
        "shortcuts" => Some(
            "module: shortcuts (external plugin)\n\
             description: Floating window showing configured Hyprland shortcuts\n\
             actions:\n\
               show            Open the shortcuts window\n\
               info            Show this info\n\
             source: $HOME/beca-plugins/shortcuts/main.lua\n\
             note: reads ~/Documentos/Obsidian Vault/OS/hyprland-keybinds.md\n\
             features: live search, resizable window"
                .to_string(),
        ),
        _ => None,
    }
}
