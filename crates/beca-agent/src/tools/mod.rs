pub mod audio;
pub mod beca;
pub mod beca_mod;
pub mod clipboard;
pub mod fs;
pub mod media;
pub mod memory;
pub mod notify;
pub mod patch;
pub mod question;
pub mod shell;
pub mod shell_session;
pub mod skills;
pub mod subagent;
pub mod web;

use crate::tool::Tool;

/// Ferramentas de filesystem (read-only e escrita), na ordem exposta ao modelo.
pub fn fs_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(fs::ReadTool),
        Box::new(fs::ListTool),
        Box::new(fs::GlobTool),
        Box::new(fs::GrepTool),
        Box::new(fs::WriteTool),
        Box::new(fs::EditTool),
    ]
}
