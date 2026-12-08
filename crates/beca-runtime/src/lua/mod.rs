//! Lua 5.4 runtime bridge for Beca.
//! 
//! Provides the `beca.*` namespace (`system`, `voice`, `events`, `runtime`, `ui`, `hyprland`)
//! and handles script loading, hooks, and theming without recompilation.

use mlua::{Lua, Table, Value};
use std::path::Path;

/// Load an embedded Lua script from a static string, used for `on_load`/`on_unload` hooks.
pub fn load_embedded_script(name: &str, embedded: &str) -> Result<String, String> {
    // In a real implementation, this would load the embedded fallback script
    // For now, return the name as the script path
    Ok(embedded.to_string())
}

/// Reload the runtime module for a given module name.
/// This re-executes the script with `on_load` hook execution.
pub fn reload_module(lua: &Lua, module_name: &str, embedded: &str) -> Result<(), String> {
    let code = load_embedded_script(module_name, embedded)?;
    lua.load(&code)
        .set_name(module_name)
        .map_err(|e| format!("script load failed: {e}"))?
        .exec()
        .map_err(|e| format!("script execution failed: {e}"))?;
    Ok(())
}
