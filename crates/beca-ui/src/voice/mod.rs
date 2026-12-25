pub mod ai_client;
pub mod capture;
pub mod conversation;
pub mod mic;
pub mod quick;
pub mod streaming;
pub mod transcribe;
pub mod view;
pub mod wake;

pub use capture::{
    Args, CaptureOutcome, RespondConfig, VoiceTheme, VoiceUiTexts, apply_theme, run,
    run_capture_ui, run_capture_ui_with, run_configured,
};
pub use conversation::{run_conversation, run_wake_reply};
pub use mic::{MicCapture, RecordedAudio};
pub use transcribe::{
    copy_to_clipboard, default_output_path, handle_transcript, notify, play_start_sound,
    play_stop_sound, transcribe,
};
pub use view::VoiceView;
pub use wake::{WakeEvent, WakeOptions, WakeShared, match_wake_phrase, spawn_wake_listener};
