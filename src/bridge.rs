//! Ponte entre o agente (Claude, Codex ou agy) e o estúdio aberto.
//!
//! O agente inicia `musia mcp`, que fala MCP com ele e repassa cada chamada por uma porta local
//! para a janela. A porta só aceita quem conhece o token do arquivo de conexão.

use crate::studio::{Caller, Studio};
use serde_json::{Value, json};
use soundcraft_automation::{Backend, mcp::Server};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

const MAX_LINE: u64 = 16 * 1024 * 1024;
/// Limites de quem ainda não mostrou o token: qualquer programa do computador alcança a porta.
const MAX_GREETING: u64 = 1024;
const GREETING_TIME: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_CONNECTIONS: usize = 16;

/// Abre a porta local e grava em `file` como chegar nela.
pub fn serve(studio: Studio, file: &Path) -> io::Result<Bridge> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut secret = [0_u8; 32];
    getrandom::fill(&mut secret).map_err(|e| io::Error::other(e.to_string()))?;
    let token: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let address = listener.local_addr()?;
    let connection = json!({"port": address.port(), "token": token});
    let mut output = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(file)?;
    writeln!(output, "{connection}")?;
    let closing = Arc::new(AtomicBool::new(false));
    let stopped = closing.clone();
    let accepting = Arc::new(Mutex::new(true));
    let gate = accepting.clone();
    std::thread::Builder::new()
        .name("ponte".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if Arc::strong_count(&gate) > MAX_CONNECTIONS + 2 {
                    continue;
                }
                let (studio, token, gate) = (studio.clone(), token.clone(), gate.clone());
                std::thread::spawn(move || {
                    let _ = attend(&studio, &token, &gate, stream);
                });
            }
        })?;
    Ok(Bridge {
        address,
        closing,
        accepting,
        file: file.to_owned(),
    })
}

pub struct Bridge {
    address: std::net::SocketAddr,
    closing: Arc<AtomicBool>,
    accepting: Arc<Mutex<bool>>,
    file: PathBuf,
}

pub struct StudioBackend(Studio);

impl StudioBackend {
    pub fn new(studio: Studio) -> Self {
        Self(studio)
    }
}

impl Backend for StudioBackend {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.0
            .call(Caller::Agent, method, params)
            .map_err(|error| error.to_string())
    }

    fn has_ui(&self) -> bool {
        false
    }

    fn describe(&self) -> String {
        "a janela aberta do Musia".into()
    }
}

impl Bridge {
    pub fn accept_calls(&self, accept: bool) {
        *self.accepting.lock().unwrap_or_else(|e| e.into_inner()) = accept;
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.address, std::time::Duration::from_millis(50));
        let _ = std::fs::remove_file(&self.file);
    }
}

fn attend(
    studio: &Studio,
    token: &str,
    accepting: &Mutex<bool>,
    mut stream: TcpStream,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    // No Windows o prazo vale só para esta cópia do soquete, a que lê.
    reader.get_ref().set_read_timeout(Some(GREETING_TIME))?;
    let auth = read_json(&mut reader, MAX_GREETING)?.unwrap_or_default();
    if !auth["token"]
        .as_str()
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
    {
        return Ok(());
    }
    reader.get_ref().set_read_timeout(None)?;
    let mut backend = StudioBackend::new(studio.clone());
    while let Some(call) = read_json(&mut reader, MAX_LINE)? {
        let method = call["method"].as_str().unwrap_or_default();
        if !*accepting.lock().unwrap_or_else(|e| e.into_inner()) {
            return Ok(());
        }
        let reply = match backend.call(method, call["params"].clone()) {
            Ok(result) => json!({"result": result}),
            Err(error) => json!({"error": error}),
        };
        writeln!(stream, "{reply}")?;
    }
    Ok(())
}

fn read_json(reader: &mut BufReader<TcpStream>, limit: u64) -> io::Result<Option<Value>> {
    let mut line = String::new();
    if reader.by_ref().take(limit + 1).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    if line.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    serde_json::from_str(&line)
        .map(Some)
        .map_err(io::Error::from)
}

/// O lado do agente: `musia mcp <arquivo de conexão>`.
pub fn run_mcp(file: &Path) -> io::Result<()> {
    let mut server = Server::new(Window {
        file: file.to_owned(),
        link: None,
    });
    server.serve(io::stdin().lock(), io::stdout().lock())
}

struct Window {
    file: PathBuf,
    link: Option<(TcpStream, BufReader<TcpStream>)>,
}

impl Window {
    fn connect(&self) -> io::Result<(TcpStream, BufReader<TcpStream>)> {
        let connection: Value = serde_json::from_str(&std::fs::read_to_string(&self.file)?)?;
        let port = connection["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        writeln!(stream, "{}", json!({"token": connection["token"]}))?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok((stream, reader))
    }

    fn exchange(&mut self, method: &str, params: &Value) -> io::Result<Value> {
        if self.link.is_none() {
            self.link = Some(self.connect()?);
        }
        let (stream, reader) = self.link.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        writeln!(stream, "{}", json!({"method": method, "params": params}))?;
        read_json(reader, MAX_LINE)?.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }
}

impl Backend for Window {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let reply = self.exchange(method, &params).map_err(|e| {
            self.link = None;
            format!("sem contato com a janela do Musia: {e}")
        })?;
        match reply.get("error").and_then(Value::as_str) {
            Some(error) => Err(error.to_owned()),
            None => Ok(reply["result"].clone()),
        }
    }

    fn has_ui(&self) -> bool {
        false
    }

    fn describe(&self) -> String {
        "a janela aberta do Musia".into()
    }
}
