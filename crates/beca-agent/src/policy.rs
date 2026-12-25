use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Resultado da avaliação de política para uma chamada de ferramenta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// Política de acesso das ferramentas.
///
/// - `scope = all` (ou `scope = home` com o caminho dentro de `home`): libera.
/// - caminho fora do escopo, ou que casa com `ask`: pede confirmação.
/// - caminho que casa com `deny`: nega sempre (vence `ask` e o escopo).
#[derive(Debug, Clone)]
pub struct ToolPolicy {
    pub scope_all: bool,
    pub home: PathBuf,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
}

impl ToolPolicy {
    pub fn new(home: PathBuf, scope: &str, deny: Vec<String>, ask: Vec<String>) -> Self {
        let home = std::fs::canonicalize(&home).unwrap_or(home);
        Self {
            scope_all: scope.trim().eq_ignore_ascii_case("all"),
            home,
            deny,
            ask,
        }
    }

    pub fn from_config(cfg: &beca_core::config::AiToolsConfig) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self::new(home, &cfg.scope, cfg.deny.clone(), cfg.ask.clone())
    }

    /// Resolve um caminho relativo contra o `home`.
    pub fn resolve(&self, raw: &str) -> PathBuf {
        let raw = raw.trim();
        if let Some(rest) = raw.strip_prefix("~/") {
            return self.home.join(rest);
        }
        if raw == "~" {
            return self.home.clone();
        }
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            self.home.join(path)
        }
    }

    /// Normaliza um caminho para comparação: canonicaliza o que existe e
    /// resolve `..` lexicalmente para destinos ainda inexistentes.
    pub fn normalize(&self, path: &Path) -> PathBuf {
        if let Ok(canonical) = std::fs::canonicalize(path) {
            return canonical;
        }
        // Para arquivo novo, canonicaliza o diretório pai mais próximo.
        let mut existing = path;
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        loop {
            if let Some(name) = existing.file_name() {
                tail.push(name.to_os_string());
            }
            match existing.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => {
                    if let Ok(canonical) = std::fs::canonicalize(parent) {
                        let mut out = canonical;
                        for part in tail.into_iter().rev() {
                            out.push(part);
                        }
                        return out;
                    }
                    existing = parent;
                }
                _ => break,
            }
        }
        lexical_clean(path)
    }

    pub fn decide_path(&self, path: &Path) -> Decision {
        let normalized = self.normalize(path);
        let display = normalized.to_string_lossy();
        if self
            .deny
            .iter()
            .any(|pattern| self.matches(pattern, &normalized, &display))
        {
            return Decision::Deny;
        }
        if self
            .ask
            .iter()
            .any(|pattern| self.matches(pattern, &normalized, &display))
        {
            return Decision::Ask;
        }
        if self.scope_all || normalized.starts_with(&self.home) {
            Decision::Allow
        } else {
            Decision::Ask
        }
    }

    /// Avalia um comando de shell de forma conservadora: `sudo` ou qualquer
    /// token com caminho fora do escopo pede confirmação; padrões `deny`
    /// presentes no comando negam.
    pub fn decide_command(&self, command: &str) -> Decision {
        let mut decision = Decision::Allow;
        for raw in command.split_whitespace() {
            let token = raw.trim_matches(|c: char| ",;|&()[]{}<>\"'".contains(c));
            if token.is_empty() {
                continue;
            }
            if token == "sudo" || token.starts_with("sudo=") {
                decision = max(decision, Decision::Ask);
                continue;
            }
            // Só inspeciona tokens que claramente apontam para caminho.
            let looks_like_path = token.starts_with('/')
                || token.starts_with('~')
                || token.starts_with("./")
                || token.starts_with("../");
            if !looks_like_path {
                continue;
            }
            let cleaned = token.split(':').next().unwrap_or(token);
            let cleaned = cleaned.rsplit('=').next().unwrap_or(cleaned);
            let path = self.resolve(cleaned);
            decision = max(decision, self.decide_path(&path));
            if decision == Decision::Deny {
                return decision;
            }
        }
        decision
    }

    fn matches(&self, pattern: &str, normalized: &Path, display: &str) -> bool {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return false;
        }
        let expanded = if let Some(rest) = pattern.strip_prefix("~/") {
            self.home.join(rest).to_string_lossy().into_owned()
        } else if pattern.starts_with('/') {
            pattern.to_string()
        } else if pattern.starts_with("*.") {
            // Extensão: compara só o nome do arquivo.
            let suffix = &pattern[1..];
            return normalized
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(suffix));
        } else {
            pattern.to_string()
        };
        if expanded.contains(['*', '?', '[']) {
            if let Ok(glob) = glob::Pattern::new(&expanded) {
                return glob.matches_path(normalized) || glob.matches(display);
            }
            return false;
        }
        let expanded_path = Path::new(&expanded);
        let expanded_norm = self.normalize(expanded_path);
        let expanded_display = expanded_norm.to_string_lossy();
        // Padrão de diretório casa com ele mesmo e com qualquer descendente.
        normalized.starts_with(&expanded_norm)
            || display == expanded_display
            || normalized == expanded_norm
    }
}

impl Decision {
    /// Combina duas decisões: `Deny` vence `Ask`, que vence `Allow`.
    pub fn max(self, other: Self) -> Self {
        let rank = |decision: Decision| match decision {
            Decision::Allow => 0,
            Decision::Ask => 1,
            Decision::Deny => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

fn max(a: Decision, b: Decision) -> Decision {
    a.max(b)
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        use std::path::Component;
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(home: &Path) -> ToolPolicy {
        ToolPolicy::new(
            home.to_path_buf(),
            "home",
            vec!["~/.ssh".into(), "*.pem".into()],
            vec!["~/.config".into()],
        )
    }

    #[test]
    fn allows_inside_home_and_asks_outside() {
        let home = tempfile::tempdir().unwrap();
        let policy = policy(home.path());
        assert_eq!(
            policy.decide_path(&home.path().join("notes.txt")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide_path(Path::new("/etc/hostname")),
            Decision::Ask
        );
        assert_eq!(policy.decide_path(Path::new("/usr/bin")), Decision::Ask);
    }

    #[test]
    fn deny_and_ask_patterns_win() {
        let home = tempfile::tempdir().unwrap();
        let policy = policy(home.path());
        assert_eq!(
            policy.decide_path(&home.path().join(".ssh/id_ed25519")),
            Decision::Deny
        );
        assert_eq!(
            policy.decide_path(&home.path().join("key.pem")),
            Decision::Deny
        );
        assert_eq!(
            policy.decide_path(&home.path().join(".config/beca/config.toml")),
            Decision::Ask
        );
    }

    #[test]
    fn traversal_cannot_escape_home() {
        let home = tempfile::tempdir().unwrap();
        let policy = policy(home.path());
        let escaped = home.path().join("../../etc/passwd");
        assert_eq!(policy.decide_path(&escaped), Decision::Ask);
    }

    #[test]
    fn scope_all_allows_outside_unless_denied() {
        let home = tempfile::tempdir().unwrap();
        let mut p = policy(home.path());
        p.scope_all = true;
        assert_eq!(p.decide_path(Path::new("/etc/hostname")), Decision::Allow);
        assert_eq!(
            p.decide_path(&home.path().join(".ssh/id_rsa")),
            Decision::Deny
        );
    }

    #[test]
    fn commands_with_sudo_or_outside_paths_ask() {
        let home = tempfile::tempdir().unwrap();
        let policy = policy(home.path());
        assert_eq!(
            policy.decide_command("echo hi > notes.txt"),
            Decision::Allow
        );
        assert_eq!(
            policy.decide_command("sudo systemctl restart bluetooth"),
            Decision::Ask
        );
        assert_eq!(policy.decide_command("cat /etc/hostname"), Decision::Ask);
        assert_eq!(
            policy.decide_command("cat ~/.ssh/id_ed25519"),
            Decision::Deny
        );
    }
}
