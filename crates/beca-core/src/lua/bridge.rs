use crate::lua::runtime::{call_hook, load_module_script};
use mlua::{Function, Lua, Table, Value};
use std::path::Path;
use std::process::Command;

fn json_to_lua(lua: &Lua, v: &serde_json::Value) -> mlua::Result<Value> {
    Ok(match v {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(b) => Value::Boolean(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Integer(i)
            } else if let Some(f) = n.as_f64() {
                Value::Number(f)
            } else {
                Value::Nil
            }
        }
        serde_json::Value::String(s) => Value::String(lua.create_string(s)?),
        serde_json::Value::Array(arr) => {
            let t = lua.create_table()?;
            for (i, item) in arr.iter().enumerate() {
                t.set(i + 1, json_to_lua(lua, item)?)?;
            }
            Value::Table(t)
        }
        serde_json::Value::Object(map) => {
            let t = lua.create_table()?;
            for (k, val) in map {
                t.set(k.as_str(), json_to_lua(lua, val)?)?;
            }
            Value::Table(t)
        }
    })
}

fn daemon_socket_path() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        std::path::PathBuf::from(dir).join("beca").join("beca.sock")
    } else {
        crate::config::BecaPaths::resolve()
            .config_dir
            .join("beca.sock")
    }
}

fn daemon_request(value: &serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let path = daemon_socket_path();
    let mut stream = std::os::unix::net::UnixStream::connect(&path).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut stream, value).map_err(|e| e.to_string())?;
    stream.write_all(b"\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(line.trim()).map_err(|e| e.to_string())
}

fn install_system(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let system: Table = beca.get("system")?;

    system.set(
        "notify",
        lua.create_function(|_, (title, body): (Option<String>, Option<String>)| {
            let title = title.unwrap_or_else(|| "beca".to_string());
            let body = body.unwrap_or_default();
            let item = crate::notify::NotificationItem {
                id: 0,
                app_name: "beca".into(),
                app_icon: String::new(),
                summary: title,
                body,
                actions: vec![],
                urgency: crate::notify::NotificationUrgency::Normal,
                timestamp: 0,
                expire_timeout_ms: 0,
            };
            let summary = item.summary.clone();
            let body2 = item.body.clone();
            let req = serde_json::json!({"type":"notify.push", "item": item});
            if daemon_request(&req).is_err() {
                let _ = Command::new("notify-send")
                    .args([&summary, &body2])
                    .status();
            }
            Ok(())
        })?,
    )?;

    system.set(
        "clipboard_copy",
        lua.create_function(|_, text: String| {
            for (cmd, args) in [
                ("wl-copy", vec![]),
                ("xclip", vec!["-selection", "clipboard"]),
                ("xsel", vec!["--clipboard", "--input"]),
            ] {
                if let Ok(mut child) = Command::new(cmd)
                    .args(&args)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        use std::io::Write;
                        let _ = stdin.write_all(text.as_bytes());
                    }
                    if child.wait().is_ok_and(|s| s.success()) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })?,
    )?;

    system.set(
        "exec",
        lua.create_function(|lua, (cmd, args): (String, Option<Table>)| {
            let mut command = Command::new(&cmd);
            if let Some(args) = args {
                for s in args.sequence_values::<String>().flatten() {
                    command.arg(s);
                }
            }
            match command.output() {
                Ok(out) => {
                    let t = lua.create_table()?;
                    t.set("ok", out.status.success())?;
                    t.set("code", out.status.code().unwrap_or(-1))?;
                    t.set("stdout", String::from_utf8_lossy(&out.stdout).to_string())?;
                    t.set("stderr", String::from_utf8_lossy(&out.stderr).to_string())?;
                    Ok(Value::Table(t))
                }
                Err(e) => {
                    let t = lua.create_table()?;
                    t.set("ok", false)?;
                    t.set("code", -1)?;
                    t.set("stdout", "")?;
                    t.set("stderr", e.to_string())?;
                    Ok(Value::Table(t))
                }
            }
        })?,
    )?;

    system.set(
        "env",
        lua.create_function(|_, key: String| Ok(std::env::var(&key).ok()))?,
    )?;

    system.set(
        "paths",
        lua.create_function(|lua, ()| {
            let p = crate::config::BecaPaths::resolve();
            let t = lua.create_table()?;
            t.set("config_dir", p.config_dir.to_string_lossy().to_string())?;
            t.set("config_file", p.config_file.to_string_lossy().to_string())?;
            t.set("themes_dir", p.themes_dir.to_string_lossy().to_string())?;
            t.set("scripts_dir", p.scripts_dir.to_string_lossy().to_string())?;
            Ok(t)
        })?,
    )?;

    system.set(
        "log",
        lua.create_function(|_, (level, msg): (String, String)| {
            eprintln!("[beca:{}] {}", level, msg);
            Ok(())
        })?,
    )?;

    system.set(
        "json_decode",
        lua.create_function(|lua, s: String| {
            let v: serde_json::Value = serde_json::from_str(&s)
                .map_err(|e| mlua::Error::RuntimeError(format!("json_decode: {e}")))?;
            json_to_lua(lua, &v)
        })?,
    )?;

    Ok(())
}

fn install_voice(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let voice: Table = beca.get("voice")?;

    voice.set(
        "transcribe",
        lua.create_function(|lua, (path, url): (String, Option<String>)| {
            let base = url.unwrap_or_else(|| {
                let resolved = crate::config::load();
                resolved.config.modules.voice.daemon_url
            });
            match beca_ui::voice::transcribe(&base, Path::new(&path)) {
                Ok(text) => Ok(Value::String(lua.create_string(&text)?)),
                Err(e) => Err(mlua::Error::RuntimeError(e)),
            }
        })?,
    )?;

    voice.set(
        "config",
        lua.create_function(|lua, ()| {
            let resolved = crate::config::load();
            let v = &resolved.config.modules.voice;
            let t = lua.create_table()?;
            t.set("enabled", v.enabled)?;
            t.set("daemon_url", v.daemon_url.clone())?;
            t.set(
                "mode",
                match v.mode {
                    crate::config::VoiceMode::Pipe => "pipe",
                    crate::config::VoiceMode::Hold => "hold",
                },
            )?;
            t.set("prefer_sample_rate", v.prefer_sample_rate)?;
            t.set("channels", v.channels)?;
            let ui = lua.create_table()?;
            ui.set("title", v.ui.title.clone())?;
            ui.set("status_recording", v.ui.status_recording.clone())?;
            ui.set("status_transcribing", v.ui.status_transcribing.clone())?;
            t.set("ui", ui)?;
            Ok(t)
        })?,
    )?;

    Ok(())
}

fn install_events(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let events: Table = beca.get("events")?;
    let handlers = lua.create_table()?;
    let next_id = lua.create_table()?;
    next_id.set("v", 1i64)?;
    events.set("_handlers", handlers)?;
    events.set("_next_id", next_id)?;

    events.set(
        "on",
        lua.create_function(|lua, (name, func): (String, Function)| {
            let events: Table = lua.globals().get::<Table>("beca")?.get("events")?;
            let handlers: Table = events.get("_handlers")?;
            let next_id: Table = events.get("_next_id")?;
            let id: i64 = next_id.get("v")?;
            next_id.set("v", id + 1)?;
            let list: Table = match handlers.get::<Table>(name.as_str()) {
                Ok(t) => t,
                Err(_) => {
                    let t = lua.create_table()?;
                    handlers.set(name.as_str(), t.clone())?;
                    t
                }
            };
            let entry = lua.create_table()?;
            entry.set("id", id)?;
            entry.set("fn", func)?;
            let n = list.len()? + 1;
            list.set(n, entry)?;
            Ok(id)
        })?,
    )?;

    events.set(
        "off",
        lua.create_function(|lua, (name, id): (String, i64)| {
            let events: Table = lua.globals().get::<Table>("beca")?.get("events")?;
            let handlers: Table = events.get("_handlers")?;
            if let Ok(list) = handlers.get::<Table>(name.as_str()) {
                let mut kept = Vec::new();
                for entry in list.sequence_values::<Table>().flatten() {
                    let eid: i64 = entry.get("id").unwrap_or(-1);
                    if eid != id {
                        kept.push(entry);
                    }
                }
                let new_list = lua.create_table()?;
                for (i, e) in kept.into_iter().enumerate() {
                    new_list.set(i + 1, e)?;
                }
                handlers.set(name.as_str(), new_list)?;
            }
            Ok(())
        })?,
    )?;

    events.set(
        "emit",
        lua.create_function(|lua, (name, payload): (String, Option<Value>)| {
            let events: Table = lua.globals().get::<Table>("beca")?.get("events")?;
            let handlers: Table = events.get("_handlers")?;
            if let Ok(list) = handlers.get::<Table>(name.as_str()) {
                for pair in list.sequence_values::<Table>() {
                    if let Ok(entry) = pair
                        && let Ok(func) = entry.get::<Function>("fn")
                    {
                        let p = payload.clone().unwrap_or(Value::Nil);
                        let _ = func.call::<()>(p);
                    }
                }
            }
            Ok(())
        })?,
    )?;

    Ok(())
}

use mlua::UserData;
use mlua::UserDataMethods;
use slint::ComponentHandle as SlintComponentHandle;
use slint_interpreter::{ComponentHandle, ComponentInstance, Value as SlintValue};

fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    for (cmd, args) in [
        ("wl-copy", vec![] as Vec<&str>),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
    ] {
        if let Ok(mut child) = std::process::Command::new(cmd)
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
        }
    }
    false
}

fn notify_msg(msg: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["beca", msg])
        .status();
}

fn apply_theme_voice(app: &ComponentInstance) {
    let resolved = crate::config::load();
    beca_ui::ui_loader::apply_theme_global(app, &resolved.theme.voice_theme());
}

enum AppHandle {
    VoiceCapture(ComponentInstance),
}

impl AppHandle {
    fn set_prop(&self, key: &str, value: &str) {
        let AppHandle::VoiceCapture(app) = self;
        let _ = app.set_property(key, SlintValue::String(value.into()));
    }
    fn get_prop(&self, key: &str) -> String {
        let AppHandle::VoiceCapture(app) = self;
        match app.get_property(key) {
            Ok(SlintValue::String(s)) => s.to_string(),
            _ => String::new(),
        }
    }
    fn set_bool(&self, key: &str, val: bool) {
        let AppHandle::VoiceCapture(app) = self;
        let _ = app.set_property(key, SlintValue::Bool(val));
    }
}

struct AppUserData(AppHandle);

impl UserData for AppUserData {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("set", |_, this, (key, value): (String, String)| {
            this.0.set_prop(&key, &value);
            Ok(())
        });
        methods.add_method("set_bool", |_, this, (key, value): (String, bool)| {
            this.0.set_bool(&key, value);
            Ok(())
        });
        methods.add_method("get", |_, this, key: String| -> mlua::Result<String> {
            Ok(this.0.get_prop(&key))
        });
        methods.add_method("on", |_, this, (event, func): (String, Function)| {
            let AppHandle::VoiceCapture(app) = &this.0;
            match event.as_str() {
                "send" | "cancel" | "copy-text" | "close-app" => {
                    let f = func;
                    let _ = app.set_callback(&event, move |_args| {
                        let _ = f.call::<()>(());
                        SlintValue::Void
                    });
                }
                _ => {}
            }
            Ok(())
        });
        methods.add_method(
            "call",
            |lua,
             this,
             (action, arg1, arg2): (String, Option<String>, Option<String>)|
             -> mlua::Result<Value> {
                match action.as_str() {
                    "app.close" => {
                        let _ = slint_interpreter::quit_event_loop();
                        Ok(Value::Nil)
                    }
                    "clipboard.copy" => {
                        let text = arg1.unwrap_or_else(|| this.0.get_prop("transcript-text"));
                        Ok(Value::Boolean(copy_to_clipboard(&text)))
                    }
                    "transcribe.send" => {
                        let path = arg1.unwrap_or_default();
                        let url = arg2.unwrap_or_else(|| {
                            crate::config::load().config.modules.voice.daemon_url
                        });
                        match beca_ui::voice::transcribe(&url, std::path::Path::new(&path)) {
                            Ok(t) => Ok(Value::String(lua.create_string(&t)?)),
                            Err(e) => Err(mlua::Error::RuntimeError(e)),
                        }
                    }
                    "ui.notify" => {
                        notify_msg(&arg1.unwrap_or_default());
                        Ok(Value::Nil)
                    }
                    "ui.set" => {
                        let key = arg1.unwrap_or_default();
                        let val = arg2.unwrap_or_default();
                        if key == "busy" || key == "show-result" {
                            this.0.set_bool(&key, val == "true" || val == "1");
                        } else {
                            this.0.set_prop(&key, &val);
                        }
                        Ok(Value::Nil)
                    }
                    _ => Err(mlua::Error::RuntimeError(format!(
                        "unknown action: {action}"
                    ))),
                }
            },
        );
        methods.add_method("run", |_, this, ()| {
            let AppHandle::VoiceCapture(app) = &this.0;
            let _ = app.show();
            let _ = slint_interpreter::run_event_loop();
            Ok(())
        });
        methods.add_method("show", |_, this, ()| {
            let AppHandle::VoiceCapture(app) = &this.0;
            let _ = app.show();
            Ok(())
        });
        methods.add_method("hide", |_, this, ()| {
            let AppHandle::VoiceCapture(app) = &this.0;
            let _ = app.hide();
            Ok(())
        });
    }
}

fn hyprland_dirs() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    let base = runtime.join("hypr").join(sig);
    Some((base.join(".socket.sock"), base.join(".socket2.sock")))
}

fn install_hyprland(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let hypr: Table = beca.get("hyprland")?;

    hypr.set(
        "available",
        lua.create_function(|_, ()| Ok(hyprland_dirs().is_some()))?,
    )?;

    hypr.set(
        "socket_paths",
        lua.create_function(|lua, ()| {
            if let Some((cmd, ev)) = hyprland_dirs() {
                let t = lua.create_table()?;
                t.set("socket", cmd.to_string_lossy().to_string())?;
                t.set("socket2", ev.to_string_lossy().to_string())?;
                Ok(Value::Table(t))
            } else {
                Ok(Value::Nil)
            }
        })?,
    )?;

    hypr.set(
        "dispatch",
        lua.create_function(|lua, command: String| {
            let (sock, _) = hyprland_dirs()
                .ok_or_else(|| mlua::Error::RuntimeError("hyprland not available".into()))?;
            use std::io::{Read, Write};
            use std::os::unix::net::UnixStream;
            let mut stream = UnixStream::connect(&sock).map_err(|e| {
                mlua::Error::RuntimeError(format!("connect {}: {e}", sock.display()))
            })?;
            stream
                .write_all(command.as_bytes())
                .map_err(|e| mlua::Error::RuntimeError(format!("write: {e}")))?;
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
            let mut buf = String::new();
            let _ = stream.read_to_string(&mut buf);
            let resp = buf.trim_end().to_string();
            let lower = resp.to_lowercase();
            let ok = resp.is_empty()
                || resp.eq_ignore_ascii_case("ok")
                || lower.starts_with("ok")
                || resp.starts_with('{')
                || resp.starts_with('[');
            let t = lua.create_table()?;
            t.set("ok", ok)?;
            t.set("response", resp)?;
            Ok(t)
        })?,
    )?;

    hypr.set(
        "exec",
        lua.create_function(|lua, command: String| {
            let f: mlua::Function = lua
                .globals()
                .get::<Table>("beca")?
                .get::<Table>("hyprland")?
                .get("dispatch")?;
            f.call::<Table>(command)
        })?,
    )?;

    hypr.set(
        "read_events",
        lua.create_function(|lua, timeout_ms: Option<u64>| {
            let (_, sock2) = hyprland_dirs()
                .ok_or_else(|| mlua::Error::RuntimeError("hyprland not available".into()))?;
            use std::io::{BufRead, BufReader};
            use std::os::unix::net::UnixStream;
            let stream = UnixStream::connect(&sock2).map_err(|e| {
                mlua::Error::RuntimeError(format!("connect {}: {e}", sock2.display()))
            })?;
            let timeout = std::time::Duration::from_millis(timeout_ms.unwrap_or(200));
            stream
                .set_read_timeout(Some(timeout))
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
            let mut reader = BufReader::new(stream);
            let out = lua.create_table()?;
            let mut i = 1usize;
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = line.trim_end_matches(['\n', '\r']).to_string();
                        if line.is_empty() {
                            continue;
                        }
                        let (event, data) = if let Some((a, b)) = line.split_once(">>") {
                            (a.to_string(), b.to_string())
                        } else {
                            (line.clone(), String::new())
                        };
                        let t = lua.create_table()?;
                        t.set("event", event)?;
                        t.set("data", data)?;
                        t.set("raw", line)?;
                        out.set(i, t)?;
                        i += 1;
                    }
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        break;
                    }
                    Err(_) => break,
                }
            }
            Ok(out)
        })?,
    )?;

    Ok(())
}

enum WindowInstance {
    /// Janela compilada pelo interpretador Slint em runtime.
    Interpreter(ComponentInstance),
    /// Janela com binding Rust pré-compilado (sem compilação em runtime).
    List(beca_ui::ListWindow),
}

struct GenericAppHandle(WindowInstance);

impl GenericAppHandle {
    fn set_prop(&self, key: &str, value: SlintValue) -> Result<(), String> {
        match &self.0 {
            WindowInstance::Interpreter(app) => app
                .set_property(key, value)
                .map_err(|e| format!("set {key}: {e}")),
            WindowInstance::List(app) => match (key, value) {
                ("window-title", SlintValue::String(s)) => {
                    app.set_window_title(s);
                    Ok(())
                }
                ("items-text", SlintValue::String(s)) => {
                    app.set_items_text(s);
                    Ok(())
                }
                ("close_on_esc", SlintValue::Bool(b)) => {
                    app.set_close_on_esc(b);
                    Ok(())
                }
                (k, _) => Err(format!("set {k}: unsupported property on ListWindow")),
            },
        }
    }
    fn get_prop(&self, key: &str) -> Result<SlintValue, String> {
        match &self.0 {
            WindowInstance::Interpreter(app) => app
                .get_property(key)
                .map_err(|e| format!("get {key}: {e}")),
            WindowInstance::List(app) => match key {
                "window-title" => Ok(SlintValue::String(app.get_window_title().into())),
                "items-text" => Ok(SlintValue::String(app.get_items_text().into())),
                "close_on_esc" => Ok(SlintValue::Bool(app.get_close_on_esc())),
                k => Err(format!("get {k}: unsupported property on ListWindow")),
            },
        }
    }
    fn set_callback(
        &self,
        name: &str,
        f: Box<dyn Fn(&[SlintValue]) -> SlintValue>,
    ) -> Result<(), String> {
        match &self.0 {
            WindowInstance::Interpreter(app) => app
                .set_callback(name, f)
                .map_err(|e| format!("set_callback {name}: {e}")),
            WindowInstance::List(_) => Ok(()),
        }
    }
    fn show(&self) -> Result<(), String> {
        match &self.0 {
            WindowInstance::Interpreter(app) => app.show().map_err(|e| format!("show: {e}")),
            WindowInstance::List(app) => {
                SlintComponentHandle::show(app).map_err(|e| format!("show: {e}"))
            }
        }
    }
    fn hide(&self) -> Result<(), String> {
        match &self.0 {
            WindowInstance::Interpreter(app) => app.hide().map_err(|e| format!("hide: {e}")),
            WindowInstance::List(app) => {
                SlintComponentHandle::hide(app).map_err(|e| format!("hide: {e}"))
            }
        }
    }
}

struct GenericAppUserData(GenericAppHandle);

impl UserData for GenericAppUserData {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("set", |_, this, (key, value): (String, String)| {
            this.0
                .set_prop(&key, SlintValue::String(value.into()))
                .map_err(|e| mlua::Error::RuntimeError(e))?;
            Ok(())
        });
        methods.add_method("set_bool", |_, this, (key, value): (String, bool)| {
            this.0
                .set_prop(&key, SlintValue::Bool(value))
                .map_err(|e| mlua::Error::RuntimeError(e))?;
            Ok(())
        });
        methods.add_method("set_items", |_lua, this, items: Table| {
            let mut lines: Vec<String> = Vec::new();
            for item in items.sequence_values::<String>().flatten() {
                lines.push(item);
            }
            this
                .0
                .set_prop("items-text", SlintValue::String(lines.join("\n").into()))
                .map_err(|e| mlua::Error::RuntimeError(e))?;
            Ok(())
        });
        methods.add_method("get", |_, this, key: String| -> mlua::Result<String> {
            match this.0.get_prop(&key).map_err(|e| mlua::Error::RuntimeError(e))? {
                SlintValue::String(s) => Ok(s.to_string()),
                _ => Ok(String::new()),
            }
        });
        methods.add_method("on", |_lua, this, (event, func): (String, Function)| {
            let f = func;
            let _ = this.0.set_callback(&event, Box::new(move |_args: &[SlintValue]| {
                let _ = f.call::<()>(());
                SlintValue::Void
            }));
            Ok(())
        });
        methods.add_method("call", |_, _, _: (String, Option<String>, Option<String>)| {
            Ok(Value::Nil)
        });
        methods.add_method("run", |_, this, ()| {
            let _ = this.0.show();
            let _ = slint_interpreter::run_event_loop();
            Ok(())
        });
        methods.add_method("show", |_, this, ()| {
            if let Err(e) = this.0.show() {
                let _ = slint_interpreter::quit_event_loop();
                return Err(mlua::Error::RuntimeError(e));
            }
            Ok(())
        });
        methods.add_method("hide", |_, this, ()| {
            let _ = this.0.hide();
            Ok(())
        });
    }
}

fn install_ui(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let ui: Table = beca.get("ui")?;
    ui.set(
        "window",
        lua.create_function(|_, name: String| -> mlua::Result<GenericAppUserData> {
            match name.as_str() {
                "VoiceCaptureWindow" => {
                    let app = beca_ui::ui_loader::create("VoiceCaptureWindow")
                        .map_err(mlua::Error::RuntimeError)?;
                    apply_theme_voice(&app);
                    Ok(GenericAppUserData(GenericAppHandle(
                        WindowInstance::Interpreter(app),
                    )))
                }
                _ => Err(mlua::Error::RuntimeError(format!("unknown window: {name}"))),
            }
        })?,
    )?;
    ui.set(
        "listWindow",
        lua.create_function(|_lua, config: Table| -> mlua::Result<GenericAppUserData> {
            let app = beca_ui::ListWindow::new()
                .map_err(|e| mlua::Error::RuntimeError(format!("create ListWindow: {e}")))?;
            {
                let resolved = crate::config::load();
                let global = app.global::<beca_ui::Theme>();
                beca_ui::theme::apply_voice_theme_typed(&global, &resolved.theme.voice_theme());
            }

            if let Ok(title) = config.get::<String>("title") {
                app.set_window_title(title.into());
            }
            if let Ok(items) = config.get::<Table>("items") {
                let mut lines: Vec<String> = Vec::new();
                for item in items.sequence_values::<String>().flatten() {
                    lines.push(item);
                }
                app.set_items_text(lines.join("\n").into());
            }
            if let Ok(close_on_esc) = config.get::<bool>("close_on_esc") {
                app.set_close_on_esc(close_on_esc);
            }

            // Registra callback de fechamento
            if let Ok(on_closed) = config.get::<Function>("on_close") {
                let f = on_closed;
                app.on_closed(move || {
                    let _ = f.call::<()>(());
                });
            }

            // Registra callback de busca live
            if let Ok(on_search) = config.get::<Function>("on_search") {
                let f = on_search;
                app.on_search_changed(move |text| {
                    let _ = f.call::<()>((text.to_string(),));
                });
            }

            Ok(GenericAppUserData(GenericAppHandle(WindowInstance::List(
                app,
            ))))
        })?,
    )?;
    ui.set(
        "run",
        lua.create_function(|_, ()| {
            let _ = slint_interpreter::run_event_loop();
            Ok(())
        })?,
    )?;
    ui.set(
        "quit",
        lua.create_function(|_, ()| {
            let _ = slint_interpreter::quit_event_loop();
            Ok(())
        })?,
    )?;
    Ok(())
}

fn install_runtime(lua: &Lua, beca: &Table) -> mlua::Result<()> {
    let runtime = lua.create_table()?;

    runtime.set(
        "config",
        lua.create_function(|lua, ()| {
            let resolved = crate::config::load();
            let json = serde_json::to_value(&resolved.config).unwrap_or(serde_json::Value::Null);
            json_to_lua(lua, &json)
        })?,
    )?;

    runtime.set(
        "theme",
        lua.create_function(|lua, ()| {
            let resolved = crate::config::load();
            let json = serde_json::to_value(&resolved.theme).unwrap_or(serde_json::Value::Null);
            json_to_lua(lua, &json)
        })?,
    )?;

    runtime.set(
        "paths",
        lua.create_function(|lua, ()| {
            let p = crate::config::BecaPaths::resolve();
            let t = lua.create_table()?;
            t.set("config_dir", p.config_dir.to_string_lossy().to_string())?;
            t.set("config_file", p.config_file.to_string_lossy().to_string())?;
            t.set("themes_dir", p.themes_dir.to_string_lossy().to_string())?;
            t.set("scripts_dir", p.scripts_dir.to_string_lossy().to_string())?;
            Ok(t)
        })?,
    )?;

    runtime.set(
        "reload",
        lua.create_function(|lua, ()| {
            let beca: Table = lua.globals().get("beca")?;
            let runtime: Table = beca.get("runtime")?;
            let name: String = match runtime.get("_module") {
                Ok(s) => s,
                Err(_) => {
                    return Err(mlua::Error::RuntimeError(
                        "reload: no module context".into(),
                    ));
                }
            };
            let embedded: String = runtime.get("_embedded").unwrap_or_default();
            let code = load_module_script(&name, &embedded);

            if let Ok(hooks) = beca.get::<Table>("hooks") {
                if let Ok(f) = hooks.get::<Function>("on_unload") {
                    let _ = f.call::<()>(());
                }
            } else if let Ok(f) = beca.get::<Function>("on_unload") {
                let _ = f.call::<()>(());
            }
            lua.load(&code)
                .set_name(&name)
                .exec()
                .map_err(|e| mlua::Error::RuntimeError(format!("reload failed: {e}")))?;
            call_hook(lua, "on_load");
            Ok(())
        })?,
    )?;

    beca.set("runtime", runtime)?;
    Ok(())
}

pub fn install_beca_base(lua: &Lua) -> mlua::Result<mlua::Table> {
    let beca = lua.create_table()?;

    let ui = lua.create_table()?;
    let apps = lua.create_table()?;
    let voice = lua.create_table()?;
    let events = lua.create_table()?;
    let system = lua.create_table()?;
    let hyprland = lua.create_table()?;
    let hooks = lua.create_table()?;

    beca.set("ui", ui)?;
    beca.set("apps", apps)?;
    beca.set("voice", voice)?;
    beca.set("events", events)?;
    beca.set("system", system)?;
    beca.set("hyprland", hyprland)?;
    beca.set("hooks", hooks)?;

    lua.globals().set("beca", beca.clone())?;

    install_system(lua, &beca)?;
    install_voice(lua, &beca)?;
    install_events(lua, &beca)?;
    install_runtime(lua, &beca)?;
    install_hyprland(lua, &beca)?;
    install_ui(lua, &beca)?;

    Ok(beca)
}
