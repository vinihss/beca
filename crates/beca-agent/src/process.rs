use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Resultado de um comando externo com timeout.
#[derive(Debug, Clone)]
pub struct Captured {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Executa `program` capturando stdout/stderr e matando o processo após
/// `timeout`. Diferente de `Command::output`, nunca bloqueia indefinidamente
/// num serviço travado (os pipes são drenados em threads e, no timeout, o
/// processo é morto sem esperar indefinidamente por descendentes).
pub fn run_command(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    timeout: Duration,
) -> Result<Captured, String> {
    run_with_options(program, args, cwd, timeout, None, true)
}

/// Como `run_command`, enviando `input` pelo stdin do processo.
pub fn run_command_with_input(
    program: &str,
    args: &[String],
    input: &[u8],
    timeout: Duration,
) -> Result<Captured, String> {
    run_with_options(program, args, None, timeout, Some(input), true)
}

/// Como `run_command_with_input`, mas descarta stdout/stderr (útil para
/// helpers que daemonizam, como `wl-copy`, e podem manter pipes herdados).
pub fn run_command_with_input_silent(
    program: &str,
    args: &[String],
    input: &[u8],
    timeout: Duration,
) -> Result<Captured, String> {
    run_with_options(program, args, None, timeout, Some(input), false)
}

fn run_with_options(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    timeout: Duration,
    input: Option<&[u8]>,
    capture: bool,
) -> Result<Captured, String> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if input.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    if capture {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("spawn {program} failed: {error}"))?;

    let input_writer = match (input, child.stdin.take()) {
        (Some(data), Some(mut stdin)) => {
            let data = data.to_vec();
            Some(thread::spawn(move || {
                let _ = stdin.write_all(&data);
            }))
        }
        _ => None,
    };
    let stdout_reader = child.stdout.take().map(spawn_reader);
    let stderr_reader = child.stderr.take().map(spawn_reader);

    let started = Instant::now();
    let (status, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Some(status), false),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break (None, true);
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait {program} failed: {error}"));
            }
        }
    };

    if let Some(handle) = input_writer
        && !timed_out
    {
        let _ = handle.join();
    }
    let stdout = finish_reader(stdout_reader, timed_out);
    let stderr = finish_reader(stderr_reader, timed_out);

    Ok(Captured {
        success: status.is_some_and(|status| status.success()),
        code: status.and_then(|status| status.code()),
        stdout,
        stderr,
        timed_out,
    })
}

fn spawn_reader<R: Read + Send + 'static>(mut pipe: R) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Espera a thread de leitura terminar por um curto período; se um
/// descendente ainda segurar o pipe aberto, destaca a thread em vez de
/// bloquear o chamador.
fn finish_reader(handle: Option<JoinHandle<String>>, timed_out: bool) -> String {
    let Some(handle) = handle else {
        return String::new();
    };
    let grace = if timed_out {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(500)
    };
    let started = Instant::now();
    while !handle.is_finished() && started.elapsed() < grace {
        thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        handle.join().unwrap_or_default()
    } else {
        String::new()
    }
}

/// Trunca texto em fronteira de caractere, acrescentando marca de corte.
pub fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[truncated {} bytes]", &text[..end], text.len() - end)
}
