use musia::agent::{Agent, Event, Provider, Turn};
use musia::attachments::Attachment;
use musia::studio::{Caller, Studio};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [provider, exe, rest @ ..] = args.as_slice() else {
        return Err(io::Error::other(
            "Usage: conversa claude|codex|agy PATH_TO_MUSIA_EXE [--attach FILE]... [--] [PROMPT]",
        )
        .into());
    };
    let provider = match provider.to_str() {
        Some("claude") => Provider::Claude,
        Some("codex") => Provider::Codex,
        Some("agy") => Provider::Agy,
        _ => return Err(io::Error::other("Expected provider claude, codex or agy").into()),
    };
    let (paths, prompt) = prompt_args(rest)?;
    let exe = Path::new(exe).canonicalize()?;
    let folder = tempfile::tempdir()?;
    let mut attachments = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let id = i32::try_from(index)?;
        let prepared = Attachment::new(id, path)?.prepare(folder.path(), path)?;
        attachments.push(prepared);
    }
    let studio = Studio::open(folder.path(), false, |_| {})?;
    let connection = folder.path().join("connection.json");
    let _bridge = musia::bridge::serve(studio.clone(), &connection)?;
    let agent = Agent::new(folder.path().into(), exe, connection);
    let working_dir = std::env::current_dir()?;
    std::env::set_current_dir(folder.path())?;
    let result = converse(
        &agent,
        &studio,
        Turn {
            provider,
            prompt,
            model: None,
            api: false,
            attachments,
            studio: Some(studio.clone()),
        },
    );
    agent.shutdown();
    std::env::set_current_dir(working_dir)?;
    result
}

fn prompt_args(rest: &[OsString]) -> io::Result<(Vec<PathBuf>, String)> {
    let mut paths = Vec::new();
    let mut words = Vec::new();
    let mut rest = rest.iter();
    let mut options = true;
    while let Some(arg) = rest.next() {
        if options && arg == "--" {
            options = false;
        } else if options && arg == "--attach" {
            let path = rest
                .next()
                .ok_or_else(|| io::Error::other("Expected a path after --attach"))?;
            paths.push(PathBuf::from(path));
        } else {
            words.push(
                arg.to_str()
                    .ok_or_else(|| io::Error::other("Expected a Unicode prompt"))?,
            );
        }
    }
    let prompt = if !words.is_empty() {
        words.join(" ")
    } else if paths.is_empty() {
        "Use inspect_session no Musia e diga quantas faixas estão abertas.".into()
    } else {
        "Diga o que pode identificar nos anexos e confira a sessão aberta no Musia.".into()
    };
    Ok((paths, prompt))
}

fn converse(agent: &Agent, studio: &Studio, turn: Turn) -> Result<(), Box<dyn std::error::Error>> {
    let (tx, rx) = mpsc::channel();
    agent.send_turn(turn, move |event| {
        let _ = tx.send(event);
    })?;
    let failure = loop {
        match rx.recv()? {
            Event::Text(text) => {
                print!("{text}");
                io::stdout().flush()?;
            }
            Event::Tool(tool) => println!("\n[tool] {tool}"),
            Event::Done => {
                println!("\n[done]");
                break None;
            }
            Event::Failed(error) => {
                println!("\n[failed] {error}");
                break Some(error);
            }
        }
    };
    let session = studio.call(Caller::Person, "session.inspect", Value::Null)?;
    let tracks = session["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|track| {
            json!({"name": track["name"], "kind": track["kind"],
            "clips": track["clips"].as_array().map_or(0, Vec::len)})
        })
        .collect::<Vec<_>>();
    println!(
        "{}",
        json!({"name": session["name"], "dirty": session["dirty"],
        "length_samples": session["length_samples"], "tracks": tracks})
    );
    if let Some(error) = failure {
        return Err(io::Error::other(error).into());
    }
    Ok(())
}
