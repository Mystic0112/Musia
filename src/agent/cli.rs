use super::{AgentError, Process, Provider};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::env;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(super) fn subscription_environment(cmd: &mut Command) {
    // Outra chave ou outro endereço no ambiente faria a assinatura cobrar ou falar com outro lugar.
    for name in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "CODEX_API_KEY",
        "CLAUDECODE",
    ] {
        cmd.env_remove(name);
    }
    for (name, _) in env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["ANTHROPIC_", "OPENAI_", "GEMINI_", "CLAUDE_CODE_"]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        {
            cmd.env_remove(name);
        }
    }
}

fn codex_script() -> Option<PathBuf> {
    let relative = Path::new("node_modules/@openai/codex/bin/codex.js");
    let path = env::var_os("PATH").unwrap_or_default();
    env::var_os("APPDATA")
        .map(|p| PathBuf::from(p).join("npm"))
        .into_iter()
        .chain(env::split_paths(&path))
        .map(|folder| folder.join(relative))
        .find(|path| path.is_file())
}

pub(super) fn command(provider: Provider) -> Result<Command, AgentError> {
    Ok(match provider {
        Provider::Claude => Command::new("claude"),
        Provider::Agy => Command::new("agy"),
        Provider::Codex => {
            let mut cmd = Command::new("node");
            cmd.arg(codex_script().ok_or(AgentError::Missing(provider))?);
            cmd
        }
    })
}

pub fn installed(provider: Provider) -> bool {
    let executable = match provider {
        Provider::Claude => "claude",
        Provider::Codex if codex_script().is_some() => "node",
        Provider::Codex => return false,
        Provider::Agy => "agy",
    };
    let dirs = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&dirs).any(|path| {
        if cfg!(windows) {
            ["exe", "cmd", "bat"]
                .iter()
                .any(|ext| path.join(executable).with_extension(ext).is_file())
        } else {
            path.join(executable).is_file()
        }
    })
}

pub fn login(provider: Provider, folder: &Path) -> Result<(), AgentError> {
    if !installed(provider) {
        return Err(AgentError::Missing(provider));
    }
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let line = match provider {
            Provider::Claude => "claude auth login",
            Provider::Codex => "codex login",
            Provider::Agy => "agy login",
        };
        let mut command = Command::new("cmd.exe");
        command
            .args(["/D", "/K", line])
            // Sem isto o cmd procura o programa primeiro na pasta atual.
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            .creation_flags(0x0000_0010);
        command
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut terminal = Command::new("x-terminal-emulator");
        terminal.args([
            "-e",
            match provider {
                Provider::Claude => "claude",
                Provider::Codex => "codex",
                Provider::Agy => "agy",
            },
        ]);
        if provider == Provider::Claude {
            terminal.arg("auth");
        }
        terminal.arg("login");
        terminal
    };
    subscription_environment(&mut cmd);
    cmd.current_dir(folder).spawn()?;
    Ok(())
}

pub fn subscription_models(provider: Provider, folder: &Path) -> Result<Vec<String>, AgentError> {
    match provider {
        Provider::Claude => Ok(["opus", "sonnet", "haiku"].map(str::to_owned).to_vec()),
        Provider::Codex => {
            let root = env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".codex")));
            let Some(path) = root.map(|root| root.join("models_cache.json")) else {
                return Ok(Vec::new());
            };
            let input = match std::fs::read(path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            };
            let value: Value = serde_json::from_slice(&input).map_err(io::Error::other)?;
            Ok(value["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["visibility"] != "hide" && v["visibility"] != "hidden")
                .filter_map(|v| v["slug"].as_str().map(str::to_owned))
                .collect())
        }
        Provider::Agy => {
            let mut cmd = command(provider)?;
            let mut process = Process::spawn(cmd.arg("models"), folder, provider)?;
            drop(process.stdin.take());
            let done = Arc::new(AtomicBool::new(false));
            let finished = done.clone();
            let cancelled = Arc::new(AtomicBool::new(false));
            let timeout = cancelled.clone();
            let timer = std::thread::spawn(move || {
                std::thread::park_timeout(Duration::from_secs(10));
                if !finished.load(Ordering::Acquire) {
                    timeout.store(true, Ordering::Release);
                }
            });
            let result = (|| {
                let mut output = String::new();
                while let Some(line) = process.next_line(&cancelled)? {
                    output.push_str(&line);
                    output.push('\n');
                }
                if !process.wait(&cancelled)?.success() {
                    return Err(process.failure(""));
                }
                Ok(parse_agy_models(&output))
            })();
            done.store(true, Ordering::Release);
            timer.thread().unpark();
            result
        }
    }
}

fn parse_agy_models(output: &str) -> Vec<String> {
    let value = serde_json::from_str::<Value>(output).unwrap_or_default();
    let models = value.as_array().or_else(|| value["models"].as_array());
    if let Some(models) = models {
        return models
            .iter()
            .filter_map(|value| {
                value
                    .as_str()
                    .or(value["id"].as_str())
                    .or(value["name"].as_str())
            })
            .map(str::to_owned)
            .collect();
    }
    let mut models = Vec::new();
    for line in output.lines() {
        let fields = line.trim().trim_matches(['│', '|']).split(['│', '|']);
        let field = fields.into_iter().next().unwrap_or_default().trim();
        let field = field
            .split_whitespace()
            .find(|word| word.contains('-'))
            .unwrap_or_default();
        if field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._/".contains(&c))
            && field.bytes().any(|c| c.is_ascii_alphabetic())
            && !models.iter().any(|value| value == field)
        {
            models.push(field.to_owned());
        }
    }
    models
}

pub(super) fn encode(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other(
            "O arquivo preparado excede o tamanho para envio.",
        ));
    }
    Ok(STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_does_not_inherit_api_credentials() {
        let mut cmd = Command::new("provider");
        subscription_environment(&mut cmd);
        let removed: Vec<_> = cmd
            .get_envs()
            .filter_map(|(key, value)| value.is_none().then_some(key))
            .collect();
        for key in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "CLAUDECODE",
        ] {
            assert!(removed.iter().any(|name| *name == key));
        }
    }
}
