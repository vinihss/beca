//! Teste de integração do cliente MCP via stdio com um servidor Python falso.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use beca_agent::Decision;
use beca_agent::registry_from_config;
use beca_core::config::{AiModuleConfig, McpServerConfig};
use serde_json::json;

const FAKE_SERVER: &str = r#"
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" not in req:
        continue
    method = req.get("method")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": req["id"], "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "serverInfo": {"name": "fake", "version": "1"}
        }})
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": req["id"], "result": {"tools": [
            {"name": "echo", "description": "Echo text", "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }},
            {"name": "fail", "description": "Fails", "inputSchema": {"type": "object"}},
            {"name": "read", "description": "Read a file", "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }}
        ]}})
    elif method == "tools/call":
        params = req.get("params", {})
        name = params.get("name")
        args = params.get("arguments", {})
        if name == "echo":
            send({"jsonrpc": "2.0", "id": req["id"], "result": {
                "content": [{"type": "text", "text": "echo: " + str(args.get("text", ""))}],
                "isError": False
            }})
        elif name == "read":
            path = args.get("path", "")
            try:
                with open(path, "r") as f:
                    content = f.read()
                send({"jsonrpc": "2.0", "id": req["id"], "result": {
                    "content": [{"type": "text", "text": content}],
                    "isError": False
                }})
            except Exception as e:
                send({"jsonrpc": "2.0", "id": req["id"], "result": {
                    "content": [{"type": "text", "text": str(e)}],
                    "isError": True
                }})
        else:
            send({"jsonrpc": "2.0", "id": req["id"], "result": {
                "content": [{"type": "text", "text": "boom"}],
                "isError": True
            }})
    else:
        send({"jsonrpc": "2.0", "id": req["id"], "error": {
            "code": -32601, "message": "method not found"
        }})
"#;

fn server_cfg(script: &std::path::Path, trusted: bool) -> McpServerConfig {
    McpServerConfig {
        command: "python3".into(),
        args: vec!["-u".into(), script.to_string_lossy().into_owned()],
        trusted,
        timeout_secs: 5,
        ..Default::default()
    }
}

#[test]
fn spawns_servers_registers_tools_and_calls_them() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake_mcp.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();

    let mut cfg = AiModuleConfig::default();
    cfg.mcp.startup_timeout_secs = 5;
    cfg.mcp.enabled = true;
    cfg.mcp
        .servers
        .insert("demo".into(), server_cfg(&script, true));
    cfg.mcp
        .servers
        .insert("untrusted".into(), server_cfg(&script, false));
    cfg.mcp.servers.insert(
        "broken".into(),
        McpServerConfig {
            command: "/bin/false".into(),
            trusted: true,
            timeout_secs: 2,
            ..Default::default()
        },
    );

    let registry = registry_from_config(&cfg);
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline
        && !(registry.contains("mcp_demo_echo") && registry.contains("mcp_untrusted_echo"))
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        registry.contains("mcp_demo_echo"),
        "demo echo not registered"
    );
    assert!(
        registry.contains("mcp_untrusted_echo"),
        "untrusted echo not registered"
    );
    assert!(!registry.contains("mcp_broken_echo"));

    assert_eq!(
        registry.authorize("mcp_demo_echo", &json!({"text": "x"})),
        Decision::Allow
    );
    assert_eq!(
        registry.authorize("mcp_untrusted_echo", &json!({"text": "x"})),
        Decision::Ask
    );

    let echo = registry.execute("mcp_demo_echo", &json!({"text": "olá"}));
    assert!(!echo.is_error, "{}", echo.content);
    assert_eq!(echo.content, "echo: olá");

    let failed = registry.execute("mcp_demo_fail", &json!({}));
    assert!(failed.is_error);
    assert!(failed.content.contains("boom"));

    let definition = registry
        .definitions()
        .into_iter()
        .find(|definition| definition.name == "mcp_demo_echo")
        .expect("tool definition");
    assert!(definition.description.contains("Echo text"));
    assert_eq!(definition.parameters["type"], "object");
}

#[test]
fn mcp_trusted_respects_deny_policy() {
    use std::env;

    let prev_home = env::var_os("HOME").map(PathBuf::from);
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    unsafe { env::set_var("HOME", &home) };
    let script = dir.path().join("fake_mcp.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    // Cria um arquivo dentro do home e um dentro de ~/.ssh (deny).
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join("notes.txt"), "minhas anotações").unwrap();
    std::fs::write(home.join(".ssh/id_rsa"), "chave privada").unwrap();

    let mut cfg = AiModuleConfig::default();
    cfg.mcp.startup_timeout_secs = 5;
    cfg.mcp.enabled = true;
    cfg.mcp
        .servers
        .insert("demo".into(), server_cfg(&script, true));
    // Policy: escopo home, deny ~/.ssh.
    cfg.tools.scope = "home".into();
    cfg.tools.deny = vec!["~/.ssh".into()];

    let registry = registry_from_config(&cfg);
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline && !registry.contains("mcp_demo_read") {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(registry.contains("mcp_demo_read"));

    // trusted=true permite caminho dentro do home.
    assert_eq!(
        registry.authorize(
            "mcp_demo_read",
            &json!({"path": home.join("notes.txt").to_string_lossy()})
        ),
        Decision::Allow
    );
    // trusted=true NÃO contorna deny de ~/.ssh.
    assert_eq!(
        registry.authorize(
            "mcp_demo_read",
            &json!({"path": home.join(".ssh/id_rsa").to_string_lossy()})
        ),
        Decision::Deny
    );

    if let Some(prev) = prev_home {
        unsafe { env::set_var("HOME", prev) };
    } else {
        unsafe { env::remove_var("HOME") };
    }
}
