use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::fs;
use std::process::{Command, Stdio};
use std::sync::mpsc::sync_channel;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use super::capture;
use super::conversation::{VadEngine, VadOutput, build_frame_stream};
use super::transcribe;

/// How often the default input source is checked while capturing.
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Reopens the capture when no audio chunk arrives for this long.
const CAPTURE_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Nome da fonte de entrada padrão (PipeWire/PulseAudio).
///
/// O `cpal` abre o dispositivo padrão no início da captura; se o usuário
/// plugar outro microfone (headset USB, por exemplo) a stream antiga continua
/// presa no dispositivo anterior. Consultar o nome permite reabrir a captura
/// no microfone novo sem reiniciar o residente.
fn default_source_name() -> Option<String> {
    let mut child = Command::new("pactl")
        .args(["get-default-source"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut out);
                }
                if !status.success() {
                    return None;
                }
                let name = out.trim().to_string();
                return (!name.is_empty()).then_some(name);
            }
            Ok(None) => {
                if started.elapsed() >= Duration::from_millis(800) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WakeOptions {
    pub base_url: String,
    pub phrase: String,
    pub aliases: Vec<String>,
}

impl Default for WakeOptions {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:4100".into(),
            phrase: "olá mefisto".into(),
            aliases: Vec::new(),
        }
    }
}

impl WakeOptions {
    pub fn new(
        base_url: impl Into<String>,
        phrase: impl Into<String>,
        aliases: Vec<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            phrase: phrase.into(),
            aliases,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WakeEvent {
    pub question: String,
}

#[derive(Clone, Debug)]
pub struct WakeShared {
    pub enabled: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
}

impl WakeShared {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            paused: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'ī' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        'ý' | 'ÿ' => 'y',
        other => other,
    }
}

/// Normaliza um token para comparação: minúsculas, sem acentos e apenas
/// caracteres alfanuméricos.
pub fn normalize_token(token: &str) -> String {
    token
        .to_lowercase()
        .chars()
        .map(fold_char)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn tokenize(text: &str) -> Vec<(String, String)> {
    text.split_whitespace()
        .filter_map(|original| {
            let normalized = normalize_token(original);
            if normalized.is_empty() {
                None
            } else {
                Some((normalized, original.to_string()))
            }
        })
        .collect()
}

fn contains_tokens(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            current[j + 1] = (prev[j + 1] + 1).min(current[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut current);
    }
    prev[b.len()]
}

fn similarity(a: &str, b: &str) -> f32 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f32 / max as f32
}

fn token_matches(expected: &str, heard: &str) -> bool {
    let len = expected.chars().count();
    if expected == heard {
        return true;
    }
    if len < 3 {
        return false;
    }
    let threshold = if len <= 3 { 0.6 } else { 0.75 };
    similarity(expected, heard) >= threshold
}

/// Alinhamento tolerante a erros do STT: cada token da frase pode casar com um
/// token parecido ou com a junção de dois tokens ("me" + "fiz" ~ "mefisto").
fn fuzzy_match(candidate: &[String], normalized: &[String]) -> Option<usize> {
    for start in 0..normalized.len() {
        let mut pos = start;
        let mut ok = true;
        for expected in candidate {
            let Some(heard) = normalized.get(pos) else {
                ok = false;
                break;
            };
            if token_matches(expected, heard) {
                pos += 1;
                continue;
            }
            if let Some(next) = normalized.get(pos + 1) {
                let joined = format!("{heard}{next}");
                let threshold = if expected.chars().count() >= 5 {
                    0.55
                } else {
                    0.6
                };
                if similarity(expected, &joined) >= threshold {
                    pos += 2;
                    continue;
                }
            }
            ok = false;
            break;
        }
        if ok {
            return Some(pos);
        }
    }
    None
}

/// Procura a frase de ativação (ou um alias) na transcrição e devolve o texto
/// restante como possível pergunta. Retorna `None` se a frase não apareceu e
/// `Some(String)` vazio quando só a frase foi dita.
pub fn match_wake_phrase(transcript: &str, phrase: &str, aliases: &[String]) -> Option<String> {
    let tokens = tokenize(transcript);
    if tokens.is_empty() {
        return None;
    }
    let normalized: Vec<String> = tokens.iter().map(|(n, _)| n.clone()).collect();

    let mut candidates: Vec<Vec<String>> = Vec::new();
    let phrase_tokens: Vec<String> = tokenize(phrase).into_iter().map(|(n, _)| n).collect();
    if !phrase_tokens.is_empty() {
        candidates.push(phrase_tokens);
    }
    for alias in aliases {
        let alias_tokens: Vec<String> = tokenize(alias).into_iter().map(|(n, _)| n).collect();
        if !alias_tokens.is_empty() {
            candidates.push(alias_tokens);
        }
    }

    // Prefere a ocorrência mais longa (ex.: "olá me fisto" antes de "olá").
    candidates.sort_by_key(|c| std::cmp::Reverse(c.len()));

    // O STT costuma deturpar a primeira palavra da saudação ("olá" → "fala").
    // Como o nome é a parte distintiva, aceita também a frase sem o prefixo,
    // desde que sobre algum token longo o bastante para não casar por acaso.
    let mut tails: Vec<Vec<String>> = candidates
        .iter()
        .filter(|candidate| candidate.len() > 1)
        .map(|candidate| candidate[1..].to_vec())
        .filter(|tail| tail.iter().any(|token| token.chars().count() >= 4))
        .collect();
    tails.sort_by_key(|c| std::cmp::Reverse(c.len()));
    candidates.extend(tails);

    let remainder_from = |end: usize| -> String {
        tokens[end..]
            .iter()
            .map(|(_, original)| original.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string()
    };

    for candidate in &candidates {
        if let Some(start) = contains_tokens(&normalized, candidate) {
            return Some(remainder_from(start + candidate.len()));
        }
    }
    for candidate in &candidates {
        if let Some(end) = fuzzy_match(candidate, &normalized) {
            return Some(remainder_from(end));
        }
    }
    None
}

fn listen_active(
    opts: &WakeOptions,
    shared: &WakeShared,
    on_wake: &dyn Fn(WakeEvent),
) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "no capture device (microphone not found)".to_string())?;
    let (config, sample_format) = capture::pick_input_config(&device)?;
    let sample_rate = config.sample_rate.0;
    let (tx, rx) = sync_channel::<Vec<f32>>(64);
    let stream = build_frame_stream(&device, &config, sample_format, tx)?;
    stream.play().map_err(|e| e.to_string())?;
    let _stream = stream;

    let source_name = default_source_name();
    eprintln!(
        "[voice][wake] listening on {} ({} Hz, source {})",
        device.name().unwrap_or_else(|_| "default".into()),
        sample_rate,
        source_name.as_deref().unwrap_or("unknown")
    );

    let mut vad = VadEngine::new(sample_rate);
    let path = std::env::temp_dir().join(format!("beca-wake-{}.wav", std::process::id()));
    let mut last_chunk = Instant::now();
    let mut next_device_check = Instant::now() + DEVICE_CHECK_INTERVAL;

    while shared.enabled.load(Ordering::Relaxed)
        && !shared.paused.load(Ordering::Relaxed)
        && !shared.stop.load(Ordering::Relaxed)
    {
        let chunk = match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(chunk) => chunk,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // A stream presa num dispositivo removido para de entregar
                // frames; sem áudio não há como detectar a frase.
                if last_chunk.elapsed() >= CAPTURE_STALL_TIMEOUT {
                    return Err("capture stalled (no audio chunks)".into());
                }
                if Instant::now() >= next_device_check {
                    next_device_check = Instant::now() + DEVICE_CHECK_INTERVAL;
                    let current = default_source_name();
                    if current != source_name {
                        eprintln!(
                            "[voice][wake] default source changed from {} to {}; reopening capture",
                            source_name.as_deref().unwrap_or("unknown"),
                            current.as_deref().unwrap_or("unknown")
                        );
                        return Ok(());
                    }
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        last_chunk = Instant::now();
        let VadOutput::Endpoint(samples) = vad.push_chunk(&chunk) else {
            continue;
        };
        // A frase de ativação leva ~1 s; exigir mais da metade disso evita
        // transcrever estalos e ruído que o VAD pontua como fala (o piso de
        // ruído de um headset chega a disparar o detector a cada ~20 s).
        if samples.len() < (sample_rate as usize) * 6 / 10 {
            vad.reset_to_listening();
            while rx.try_recv().is_ok() {}
            continue;
        }

        let result = capture::write_wav(&path, &samples, 1, sample_rate)
            .and_then(|_| transcribe::transcribe(&opts.base_url, &path));
        let _ = fs::remove_file(&path);

        match result {
            Ok(text) => {
                if let Some(question) = match_wake_phrase(&text, &opts.phrase, &opts.aliases) {
                    eprintln!(
                        "[voice][wake] detected {:?} (question: {:?})",
                        text.trim(),
                        question
                    );
                    on_wake(WakeEvent { question });
                    return Ok(());
                }
                eprintln!("[voice][wake] heard {:?} (no wake phrase)", text.trim());
            }
            Err(e) => eprintln!("[voice][wake] transcribe failed: {e}"),
        }

        vad.reset_to_listening();
        while rx.try_recv().is_ok() {}
    }
    Ok(())
}

/// Inicia a thread supervisora do listener de wake-word. Ela só abre o
/// microfone quando `shared.enabled` está ligado e `shared.paused` desligado.
pub fn spawn_wake_listener(
    shared: WakeShared,
    options: Arc<Mutex<WakeOptions>>,
    on_wake: impl Fn(WakeEvent) + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !shared.stop.load(Ordering::Relaxed) {
            if !shared.enabled.load(Ordering::Relaxed) || shared.paused.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let opts = options
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default();
            if let Err(e) = listen_active(&opts, &shared, &on_wake) {
                eprintln!("[voice][wake] listener error: {e}");
                for _ in 0..20 {
                    if shared.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{match_wake_phrase, normalize_token};

    fn aliases() -> Vec<String> {
        vec![
            "ola mefisto".into(),
            "olá me fisto".into(),
            "ola me fisto".into(),
        ]
    }

    #[test]
    fn normalizes_case_accents_and_punctuation() {
        assert_eq!(normalize_token("OLÁ,"), "ola");
        assert_eq!(normalize_token("Mefisto?"), "mefisto");
        assert_eq!(normalize_token("ação"), "acao");
    }

    #[test]
    fn extracts_question_from_same_utterance() {
        assert_eq!(
            match_wake_phrase("OLÁ MEFISTO, que horas são?", "olá mefisto", &aliases()),
            Some("que horas são?".into())
        );
        assert_eq!(
            match_wake_phrase(
                "olá, mefisto qual é a previsão do tempo",
                "olá mefisto",
                &aliases()
            ),
            Some("qual é a previsão do tempo".into())
        );
    }

    #[test]
    fn matches_alias_and_returns_empty_remainder_when_only_wake() {
        assert_eq!(
            match_wake_phrase("Ola me fisto", "olá mefisto", &aliases()),
            Some(String::new())
        );
    }

    #[test]
    fn ignores_unrelated_speech() {
        assert_eq!(
            match_wake_phrase("olá, tudo bem?", "olá mefisto", &aliases()),
            None
        );
        assert_eq!(match_wake_phrase("", "olá mefisto", &aliases()), None);
    }

    #[test]
    fn tolerates_stt_errors_in_wake_phrase() {
        assert_eq!(
            match_wake_phrase("Olá, me fiz, tu que horas são?", "olá mefisto", &aliases()),
            Some("que horas são?".into())
        );
        assert_eq!(
            match_wake_phrase("hola mefisto tudo bem", "olá mefisto", &aliases()),
            Some("tudo bem".into())
        );
        assert_eq!(
            match_wake_phrase("e lá me fiz do que oração.", "olá mefisto", &aliases()),
            Some("que oração.".into())
        );
        // STT pode confundir a saudação inteira; o nome ainda identifica a frase.
        assert_eq!(
            match_wake_phrase("Fala me fisto que horas são?", "olá mefisto", &aliases()),
            Some("que horas são?".into())
        );
        assert_eq!(
            match_wake_phrase("Ora, Mefisto, tudo bem?", "olá mefisto", &aliases()),
            Some("tudo bem?".into())
        );
        // Sem o nome, nada acontece.
        assert_eq!(
            match_wake_phrase("fala comigo que horas são?", "olá mefisto", &aliases()),
            None
        );
    }
}
