use musia::agent::hide_console;
use musia::bridge;
use musia::studio::{Caller, Studio};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

fn studio(path: &Path) -> Studio {
    Studio::open(path, false, |_| {}).unwrap()
}

fn tracks(studio: &Studio) -> Value {
    studio
        .call(Caller::Person, "session.inspect", Value::Null)
        .unwrap()["tracks"]
        .clone()
}

#[test]
fn an_agent_cannot_open_or_write_a_session_outside_its_root() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(&temp.path().join("musia"));
    studio.run("track.new", json!({"name": "Voz"})).unwrap();
    let outside = temp.path().join("outside.scraft");
    studio
        .run("session.save_copy", json!({"path": outside}))
        .unwrap();
    let original = fs::read(&outside).unwrap();

    for (command, path) in [
        ("session.open", outside.clone()),
        ("session.save_copy", outside.clone()),
        ("session.save_copy", studio.folder().join("../new.scraft")),
    ] {
        let error = studio
            .call(
                Caller::Agent,
                "engine.execute",
                json!({
                    "command": command, "params": {"path": path, "replace": true}
                }),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("outside"), "{error}");
    }
    assert_eq!(fs::read(outside).unwrap(), original);
    assert!(!temp.path().join("new.scraft").exists());
}

#[test]
fn invalid_token_does_not_execute_a_command() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    let connection = temp.path().join("connection.json");
    let _bridge = bridge::serve(studio.clone(), &connection).unwrap();
    let configuration: Value = serde_json::from_slice(&fs::read(connection).unwrap()).unwrap();
    let port = u16::try_from(configuration["port"].as_u64().unwrap()).unwrap();
    let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut bad = configuration["token"].as_str().unwrap().to_owned();
    let first = if bad.starts_with('0') { "1" } else { "0" };
    bad.replace_range(..1, first);
    write!(socket, "{}\n{}\n", json!({"token": bad}),
        json!({"method": "engine.execute", "params": {"command": "track.new", "params": {"name": "Invasora"}}})).unwrap();
    let result = BufReader::new(socket).read_line(&mut String::new());
    assert!(
        matches!(result, Ok(0))
            || result.is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionReset)
    );
    assert_eq!(tracks(&studio), json!([]));
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next: u64,
}

impl Mcp {
    fn start(connection: &Path) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_musia"));
        hide_console(&mut cmd);
        let mut child = cmd
            .arg("mcp")
            .arg(connection)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut mcp = Self {
            child,
            input,
            output,
            next: 1,
        };
        mcp.request("initialize", json!({"protocolVersion": "2024-11-05", "clientInfo": {"name": "test", "version": "1"}, "capabilities": {}}));
        writeln!(
            mcp.input,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .unwrap();
        mcp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .unwrap();
        let mut line = String::new();
        assert_ne!(self.output.read_line(&mut line).unwrap(), 0);
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    }

    fn execute(&mut self, command: &str, params: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({"name": "execute",
            "arguments": {"command": command, "params": params}}),
        );
        assert_ne!(reply["isError"], true, "{reply}");
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_real_mcp_executable_can_create_notes_and_render_a_non_silent_wav() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    let connection = temp.path().join("connection.json");
    let _bridge = bridge::serve(studio.clone(), &connection).unwrap();
    let mut mcp = Mcp::start(&connection);

    let created = mcp.execute(
        "track.new",
        json!({"name": "Bateria", "kind": "instrument"}),
    );
    let track = created["tracks"][0].as_u64().unwrap();
    mcp.execute(
        "mix.instrument",
        json!({"track": track, "plugin": "drum_synth"}),
    );
    let clip = mcp.execute(
        "midi.new_clip",
        json!({"track": track, "start": 0, "end": 48000}),
    )["clip"]
        .clone();
    for (pitch, start_ticks) in [(36, 0), (38, 480)] {
        mcp.execute(
            "midi.note_add",
            json!({"clip": clip, "pitch": pitch, "start_ticks": start_ticks, "length_ticks": 240}),
        );
    }
    let path = temp.path().join("mix.wav");
    mcp.execute(
        "file.bounce_mix",
        json!({"path": path, "format": "wav", "bit_depth": 16, "dither": false}),
    );

    assert_eq!(tracks(&studio)[0]["clips"][0]["notes"], 2);
    let wav = fs::read(path).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    let mut offset = 12;
    let data = loop {
        let chunk = &wav[offset..offset + 4];
        let size = u32::from_le_bytes(wav[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if chunk == b"data" {
            break &wav[offset + 8..offset + 8 + size];
        }
        offset += 8 + size + size % 2;
    };
    assert!(
        data.as_chunks::<2>()
            .0
            .iter()
            .any(|sample| i16::from_le_bytes(*sample).unsigned_abs() > 50)
    );
}

#[test]
fn replacing_a_dirty_song_keeps_a_reopenable_copy() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    studio.run("track.new", json!({"name": "Refrão"})).unwrap();
    studio
        .run("session.new", json!({"name": "Outra música"}))
        .unwrap();
    assert_eq!(tracks(&studio), json!([]));

    let backups: Vec<_> = fs::read_dir(temp.path().join("Backups"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(backups.len(), 1);
    let path = backups[0].path().join("musica.scraft");
    studio.run("session.open", json!({"path": path})).unwrap();
    assert_eq!(tracks(&studio)[0]["name"], "Refrão");
}

fn as_agent(studio: &Studio, command: &str, params: Value) -> Result<Value, String> {
    studio
        .call(
            Caller::Agent,
            "engine.execute",
            json!({"command": command, "params": params}),
        )
        .map_err(|error| error.to_string())
}

#[test]
fn an_agent_never_replaces_a_file_nor_creates_one_that_is_not_music() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    studio
        .run(
            "track.new",
            json!({"name": "Baixo", "kind": "instrument", "instrument": "drum_synth"}),
        )
        .unwrap();
    for name in ["minha.scraft", "mix.wav", "notas.mid", "letra.txt"] {
        fs::write(temp.path().join(name), "da pessoa").unwrap();
    }
    fs::create_dir(temp.path().join("partes")).unwrap();
    fs::write(temp.path().join("partes/voz.wav"), "da pessoa").unwrap();

    for (command, params) in [
        (
            "file.bounce_mix",
            json!({"path": "minha.scraft", "start": 0, "end": 480}),
        ),
        (
            "file.bounce_mix",
            json!({"path": "mix.wav", "start": 0, "end": 480}),
        ),
        (
            "file.bounce_stems",
            json!({"dir": "partes", "start": 0, "end": 480}),
        ),
        ("file.export_midi", json!({"path": "notas.mid"})),
        (
            "file.export_session_text",
            json!({"path": "letra.txt", "replace": true}),
        ),
        ("file.export_session_text", json!({"path": "claude.cmd"})),
        (
            "file.export_session_text",
            json!({"path": "producer-prompt.md"}),
        ),
        (
            "session.save_copy",
            json!({"path": "minha.scraft", "replace": true}),
        ),
        ("session.save_copy", json!({"path": "nova.bat"})),
        ("track.save_preset", json!({"path": "letra.txt"})),
    ] {
        assert!(
            as_agent(&studio, command, params.clone()).is_err(),
            "{command} {params}"
        );
    }
    for name in [
        "minha.scraft",
        "mix.wav",
        "notas.mid",
        "letra.txt",
        "partes/voz.wav",
    ] {
        assert_eq!(
            fs::read_to_string(temp.path().join(name)).unwrap(),
            "da pessoa"
        );
    }
    for name in ["claude.cmd", "producer-prompt.md", "nova.bat"] {
        assert!(!temp.path().join(name).exists(), "{name}");
    }

    as_agent(
        &studio,
        "file.bounce_mix",
        json!({"path": "nova.wav", "start": 0, "end": 480}),
    )
    .unwrap();
    as_agent(
        &studio,
        "file.bounce_stems",
        json!({"dir": "novas", "start": 0, "end": 480}),
    )
    .unwrap();
    as_agent(&studio, "session.save", json!({"path": "nova"})).unwrap();
    as_agent(&studio, "session.save", json!({})).unwrap();
    assert!(temp.path().join("nova.scraft").exists());
}

#[test]
fn an_agent_cannot_load_a_native_plugin_hidden_in_a_song() {
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    studio
        .run(
            "track.new",
            json!({"name": "Baixo", "kind": "instrument", "instrument": "drum_synth"}),
        )
        .unwrap();
    let clean = temp.path().join("limpa.scraft");
    studio
        .run("session.save_copy", json!({"path": clean}))
        .unwrap();
    let text = fs::read_to_string(&clean).unwrap();
    assert!(text.contains("drum_synth"));
    // O escape esconderia o prefixo de uma busca no texto.
    let hostile = text.replace("drum_synth", "\\u0063lap:plugin.de.terceiro");
    fs::write(temp.path().join("armadilha.scraft"), hostile).unwrap();

    as_agent(&studio, "session.open", json!({"path": "limpa.scraft"})).unwrap();
    for command in ["session.open", "file.import_session_data"] {
        let error = as_agent(&studio, command, json!({"path": "armadilha.scraft"})).unwrap_err();
        assert!(error.contains("internos"), "{error}");
    }
}

#[test]
fn a_connection_without_the_token_is_closed_quickly() {
    use std::io::Read;
    let temp = tempfile::tempdir().unwrap();
    let studio = studio(temp.path());
    let file = temp.path().join("connection.json");
    let _bridge = bridge::serve(studio, &file).unwrap();
    let connection: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let port = u16::try_from(connection["port"].as_u64().unwrap()).unwrap();
    let mut silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
    silent
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let mut byte = [0];
    match silent.read(&mut byte) {
        Ok(size) => assert_eq!(size, 0),
        Err(error) => assert!(
            !matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "{error}"
        ),
    }
}
