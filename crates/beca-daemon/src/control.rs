use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::state::{is_pid_alive, state};

fn runtime_path(name: &str) -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("beca").join(name)
    } else {
        beca_core::config::BecaPaths::resolve()
            .config_dir
            .join(name)
    }
}

/// Resolves the `beca` executable to spawn module processes with.
///
/// After an atomic upgrade (`cp beca.new && mv beca.new beca`) the running
/// daemon's `current_exe` points at the unlinked inode, reported as
/// `<path> (deleted)`. Spawning that path fails with ENOENT, so the suffix is
/// stripped to reuse the freshly installed binary.
fn beca_executable() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if exe.exists() {
            return exe;
        }
        if let Some(path) = exe.to_string_lossy().strip_suffix(" (deleted)") {
            let installed = PathBuf::from(path);
            if installed.exists() {
                return installed;
            }
        }
    }
    PathBuf::from("beca")
}

/// Spawns `beca mod --local <target>` with the daemon bypass flag set.
pub fn spawn_local_mod(target: &str, args: &[String]) -> Result<u32, String> {
    let mut cmd = Command::new(beca_executable());
    cmd.env("BECA_NO_DAEMON", "1");
    cmd.arg("mod").arg("--local").arg(target);
    cmd.args(args);
    let child = cmd
        .spawn()
        .map_err(|error| format!("spawn failed: {error}"))?;
    let pid = child.id();
    track_child(child);
    Ok(pid)
}

fn tracked_children() -> &'static Mutex<Vec<Child>> {
    static CHILDREN: OnceLock<Mutex<Vec<Child>>> = OnceLock::new();
    CHILDREN.get_or_init(|| Mutex::new(Vec::new()))
}

/// Keeps a handle so the daemon can reap children instead of leaving zombies.
fn track_child(child: Child) {
    if let Ok(mut children) = tracked_children().lock() {
        children.push(child);
    }
    ensure_reaper();
}

/// Starts a single background thread that reaps every child spawned by the
/// daemon. Only tracked children are waited on, so `Command::status()` calls
/// running concurrently with `hyprctl`/`kill` are unaffected.
pub fn ensure_reaper() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                if let Ok(mut children) = tracked_children().lock() {
                    children.retain_mut(|child| match child.try_wait() {
                        Ok(Some(_)) => false,
                        Ok(None) => true,
                        Err(_) => false,
                    });
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    });
}

pub fn launcher_ctl_path() -> PathBuf {
    runtime_path("launcher.ctl")
}

pub fn voice_ctl_path() -> PathBuf {
    runtime_path("voice.ctl")
}

pub fn ai_ctl_path() -> PathBuf {
    beca_ai::control_socket_path()
}

pub fn notify_ctl_path() -> PathBuf {
    beca_notify::control_socket_path()
}

fn send_control(path: &PathBuf, cmd: &str) -> Result<(), String> {
    let mut stream = UnixStream::connect(path).map_err(|error| error.to_string())?;
    writeln!(stream, "{cmd}").map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())
}

pub fn send_launcher_control(cmd: &str) -> Result<(), String> {
    send_control(&launcher_ctl_path(), cmd)
}

pub fn send_voice_control(cmd: &str) -> Result<(), String> {
    send_control(&voice_ctl_path(), cmd)
}

/// Sends a control command to the resident voice server and waits for its
/// one-line response (used by runtime wake-word toggles).
pub fn send_voice_control_read(cmd: &str) -> Result<String, String> {
    let mut stream = UnixStream::connect(voice_ctl_path()).map_err(|error| error.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    writeln!(stream, "{cmd}").map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())?;
    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).map_err(|error| error.to_string())?;
    Ok(line.trim().to_string())
}

pub fn send_ai_control(cmd: &str) -> Result<(), String> {
    send_control(&ai_ctl_path(), cmd)
}

pub fn send_notify_control(cmd: &str) -> Result<(), String> {
    send_control(&notify_ctl_path(), cmd)
}

pub fn send_notify_json(value: &serde_json::Value) -> Result<Value, String> {
    let mut stream = UnixStream::connect(notify_ctl_path()).map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut stream, value).map_err(|error| error.to_string())?;
    stream.write_all(b"\n").map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())?;
    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).map_err(|error| error.to_string())?;
    serde_json::from_str(line.trim()).map_err(|error| error.to_string())
}

fn ctl_alive(path: &PathBuf) -> bool {
    if !path.exists() {
        return false;
    }
    match UnixStream::connect(path) {
        Ok(_) => true,
        Err(_) => {
            let _ = std::fs::remove_file(path);
            false
        }
    }
}

pub fn launcher_ctl_alive() -> bool {
    ctl_alive(&launcher_ctl_path())
}

pub fn voice_ctl_alive() -> bool {
    ctl_alive(&voice_ctl_path())
}

pub fn ai_ctl_alive() -> bool {
    ctl_alive(&ai_ctl_path())
}

pub fn notify_ctl_alive() -> bool {
    ctl_alive(&notify_ctl_path())
}

pub fn launcher_status_inner() -> Value {
    let mut st = state().lock().unwrap();
    if let Some(pid) = st.launcher_pid {
        if is_pid_alive(pid) && launcher_ctl_path().exists() {
            return json!({"running": true, "pid": pid, "resident": true});
        }
        st.launcher_pid = None;
    }
    drop(st);
    if launcher_ctl_alive() {
        return json!({"running": true, "resident": true, "pid": null});
    }
    json!({"running": false, "resident": false})
}

pub fn voice_status_inner() -> Value {
    let mut st = state().lock().unwrap();
    if let Some(pid) = st.voice_pid {
        if is_pid_alive(pid) && voice_ctl_path().exists() {
            return json!({"running": true, "pid": pid, "resident": true});
        }
        st.voice_pid = None;
    }
    drop(st);
    if voice_ctl_alive() {
        return json!({"running": true, "resident": true, "pid": null});
    }
    json!({"running": false, "resident": false})
}

pub fn ai_status_inner() -> Value {
    let mut st = state().lock().unwrap();
    if let Some(pid) = st.ai_pid {
        if is_pid_alive(pid) && ai_ctl_path().exists() {
            return json!({"running": true, "pid": pid, "resident": true});
        }
        st.ai_pid = None;
    }
    drop(st);
    if ai_ctl_alive() {
        return json!({"running": true, "resident": true, "pid": null});
    }
    json!({"running": false, "resident": false})
}

pub fn notify_status_inner() -> Value {
    let mut st = state().lock().unwrap();
    if let Some(pid) = st.notify_pid {
        if is_pid_alive(pid) && notify_ctl_path().exists() {
            return json!({"running": true, "pid": pid, "resident": true});
        }
        st.notify_pid = None;
    }
    drop(st);
    if notify_ctl_alive() {
        return json!({"running": true, "resident": true, "pid": null});
    }
    json!({"running": false, "resident": false})
}

/// Returns the resident launcher pid, starting it when needed.
pub fn ensure_resident_launcher() -> Result<u32, String> {
    {
        let mut st = state().lock().unwrap();
        if let Some(pid) = st.launcher_pid {
            if is_pid_alive(pid) && launcher_ctl_alive() {
                return Ok(pid);
            }
            st.launcher_pid = None;
        }
    }

    if launcher_ctl_alive() {
        return Ok(0);
    }
    let _ = std::fs::remove_file(launcher_ctl_path());
    let pid = spawn_local_mod("launcher:serve", &[])?;

    let ctl = launcher_ctl_path();
    for _ in 0..100 {
        if ctl.exists() && send_launcher_control("show").is_ok() {
            // The resident server expects an initial command before it is ready.
        }
        if ctl.exists() && UnixStream::connect(&ctl).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    if UnixStream::connect(&ctl).is_err() {
        return Err("resident launcher started but control socket not ready".to_string());
    }
    state().lock().unwrap().launcher_pid = Some(pid);
    Ok(pid)
}

/// Returns the resident AI pid, starting it when needed.
pub fn ensure_resident_ai() -> Result<u32, String> {
    {
        let mut st = state().lock().unwrap();
        if let Some(pid) = st.ai_pid {
            if is_pid_alive(pid) && ai_ctl_alive() {
                return Ok(pid);
            }
            st.ai_pid = None;
        }
    }

    if ai_ctl_alive() {
        return Ok(0);
    }
    let _ = std::fs::remove_file(ai_ctl_path());
    let pid = spawn_local_mod("ai:serve", &[])?;

    let ctl = ai_ctl_path();
    for _ in 0..100 {
        if ctl.exists() && UnixStream::connect(&ctl).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if UnixStream::connect(&ctl).is_err() {
        return Err("resident AI started but control socket not ready".to_string());
    }
    state().lock().unwrap().ai_pid = Some(pid);
    Ok(pid)
}

/// Returns the resident notify overlays pid, starting it when needed.
pub fn ensure_resident_notify() -> Result<u32, String> {
    {
        let mut st = state().lock().unwrap();
        if let Some(pid) = st.notify_pid {
            if is_pid_alive(pid) && notify_ctl_alive() {
                return Ok(pid);
            }
            st.notify_pid = None;
        }
    }

    if notify_ctl_alive() {
        return Ok(0);
    }
    let _ = std::fs::remove_file(notify_ctl_path());
    let pid = spawn_local_mod("notify:serve", &[])?;

    let ctl = notify_ctl_path();
    for _ in 0..100 {
        if ctl.exists() && UnixStream::connect(&ctl).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if UnixStream::connect(&ctl).is_err() {
        return Err("resident notify started but control socket not ready".to_string());
    }
    state().lock().unwrap().notify_pid = Some(pid);
    Ok(pid)
}

/// Returns the resident voice pid, starting it when needed.
pub fn ensure_resident_voice() -> Result<u32, String> {
    {
        let mut st = state().lock().unwrap();
        if let Some(pid) = st.voice_pid {
            if is_pid_alive(pid) && voice_ctl_alive() {
                return Ok(pid);
            }
            st.voice_pid = None;
        }
    }

    if voice_ctl_alive() {
        return Ok(0);
    }
    let _ = std::fs::remove_file(voice_ctl_path());
    let pid = spawn_local_mod("voice:serve", &[])?;

    let ctl = voice_ctl_path();
    for _ in 0..100 {
        if ctl.exists() && UnixStream::connect(&ctl).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if UnixStream::connect(&ctl).is_err() {
        return Err("resident voice started but control socket not ready".to_string());
    }
    state().lock().unwrap().voice_pid = Some(pid);
    Ok(pid)
}
