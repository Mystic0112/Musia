use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::{thread, time::Duration};

use serde_json::json;

use crate::studio::Caller;

use super::*;

const KEY: &str = "secret-do-provedor-apenas-no-cabecalho";

struct Received {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

fn request(socket: &TcpStream) -> Received {
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    socket.read_line(&mut line).unwrap();
    let path = line.split_whitespace().nth(1).unwrap().to_owned();
    let mut headers = Vec::new();
    loop {
        line.clear();
        assert!(socket.read_line(&mut line).unwrap() > 0);
        if line.trim().is_empty() {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        headers.push((key.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let size = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .map(|(_, value)| value.parse().unwrap())
        .unwrap_or(0);
    let mut body = vec![0; size];
    socket.read_exact(&mut body).unwrap();
    Received {
        path,
        headers,
        body: if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        },
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\r\n\r\n"))
        .collect()
}

fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

fn response(socket: &mut TcpStream, status: &str, headers: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn chat(provider: Provider, first: &[Value], second: &[Value]) -> Vec<Received> {
    let endpoint = listener();
    let client = Client::local(provider, endpoint.local_addr().unwrap(), KEY).unwrap();
    let replies = [sse(first), sse(second)];
    let server = thread::spawn(move || {
        replies
            .into_iter()
            .map(|body| {
                let mut socket = endpoint.accept().unwrap().0;
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let received = request(&socket);
                response(
                    &mut socket,
                    "200 OK",
                    "Content-Type: text/event-stream\r\n",
                    &body,
                );
                received
            })
            .collect::<Vec<_>>()
    });
    let folder = tempfile::tempdir().unwrap();
    let studio = Studio::open(folder.path(), false, |_| {}).unwrap();
    let events = RefCell::new(Vec::new());
    drive(
        &client,
        Request {
            provider,
            key: KEY,
            model: Some("test-model"),
            system: "Produtor",
            prompt: "Crie uma faixa.",
            images: &[],
            studio: &studio,
            cancel: &AtomicBool::new(false),
            emit: &|event| events.borrow_mut().push(event),
        },
        &mut None,
    )
    .unwrap();
    assert!(events.into_inner().contains(&Event::Text("Pronto.".into())));
    let session = studio
        .call(Caller::Person, "session.inspect", json!({}))
        .unwrap();
    assert_eq!(session["tracks"][0]["name"], "Percussão");
    let requests = server.join().unwrap();
    let (name, value) = match provider {
        Provider::Claude => ("x-api-key", KEY.to_owned()),
        Provider::Codex => ("authorization", format!("Bearer {KEY}")),
        Provider::Agy => ("x-goog-api-key", KEY.to_owned()),
    };
    for received in &requests {
        assert!(
            received
                .headers
                .iter()
                .any(|(k, v)| k == name && v == &value)
        );
        assert!(!received.path.contains(KEY));
        assert!(!received.body.to_string().contains(KEY));
    }
    requests
}

fn tool_args() -> Value {
    json!({"command":"track.new", "params":{"kind":"instrument", "name":"Percussão"}})
}

#[test]
fn anthropic_stream_round_trips_thought_and_tool_blocks() {
    let tool_input = tool_args();
    let requests = chat(
        Provider::Claude,
        &[
            json!({"type": "message_start", "message": {"role": "assistant", "content": []}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type":"thinking", "thinking":""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type":"thinking_delta", "thinking":"Pensamento"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type":"signature_delta", "signature":"assinatura"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type":"tool_use", "id":"tool_1", "name":"execute", "input":{}}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type":"input_json_delta", "partial_json": tool_input.to_string()}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "message_stop"}),
        ],
        &[
            json!({"type": "content_block_start", "index": 0, "content_block": {"type":"text", "text":""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type":"text_delta", "text":"Pronto."}}),
            json!({"type":"message_stop"}),
        ],
    );
    assert_eq!(requests[0].path, "/v1/messages");
    assert!(
        requests[0]
            .headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01")
    );
    let body = requests[1].body.as_object().unwrap();
    assert_eq!(body["max_tokens"], 64_000);
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({"type":"thinking", "thinking":"Pensamento", "signature":"assinatura"})
    );
    assert_eq!(body["messages"][1]["content"][1]["input"], tool_input);
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "tool_1");
}

#[test]
fn openai_stream_round_trips_output_items_with_store_disabled() {
    let reasoning =
        json!({"type":"reasoning", "id":"rs_a", "summary":[], "encrypted_content":"carregado"});
    let function = json!({
        "type":"function_call","id":"fc_a","call_id":"call_a","name":"execute",
        "arguments":tool_args().to_string(),"status":"completed"
    });
    let requests = chat(
        Provider::Codex,
        &[
            json!({"type":"response.output_item.done","item":function}),
            json!({"type":"response.completed","response":{"output":[reasoning,function]}}),
        ],
        &[
            json!({"type":"response.output_text.delta","delta":"Pronto."}),
            json!({"type":"response.completed","response":{"output":[{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"Pronto."}]}]}}),
        ],
    );
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(requests[0].body["store"], false);
    let next = &requests[1].body["input"];
    assert_eq!(next[1], reasoning);
    assert_eq!(next[2], function);
    assert_eq!(next[3]["type"], "function_call_output");
    assert_eq!(next[3]["call_id"], "call_a");
}

#[test]
fn gemini_stream_round_trips_signed_parts() {
    let function = json!({
        "functionCall":{"id":"call_g","name":"execute","args":tool_args()},
        "thoughtSignature":"assinatura"
    });
    let requests = chat(
        Provider::Agy,
        &[
            json!({"candidates":[{"content":{"role":"model","parts":[function]}, "finishReason":"STOP"}]}),
        ],
        &[
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Pronto."}]}, "finishReason":"STOP"}]}),
        ],
    );
    assert_eq!(
        requests[0].path,
        "/v1beta/models/test-model:streamGenerateContent?alt=sse"
    );
    let next = &requests[1].body["contents"];
    assert_eq!(next[1]["parts"][0], function);
    assert_eq!(next[2]["parts"][0]["functionResponse"]["id"], "call_g");
    assert_eq!(next[2]["parts"][0]["functionResponse"]["name"], "execute");
}

#[test]
fn errors_and_debug_conceal_the_key_and_redirects_fail() {
    let endpoint = listener();
    let address = endpoint.local_addr().unwrap();
    let client = Client::local(Provider::Codex, address, KEY).unwrap();
    let server = thread::spawn(move || {
        for status in [
            "401 Unauthorized",
            "402 Payment Required",
            "429 Too Many Requests",
            "302 Found",
        ] {
            let mut socket = endpoint.accept().unwrap().0;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let _ = request(&socket);
            response(
                &mut socket,
                status,
                &format!("Location: http://{address}/forbidden\r\n"),
                KEY,
            );
        }
    });
    for expected in [
        Error::Unauthorized,
        Error::Billing,
        Error::RateLimit,
        Error::Redirect,
    ] {
        let error = client.post("/v1/responses", &json!({})).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&error),
            std::mem::discriminant(&expected)
        );
        assert!(!format!("{error} {error:?}").contains(KEY));
    }
    server.join().unwrap();
    assert!(matches!(
        Client::local(Provider::Codex, address, "secret\r\nhidden"),
        Err(Error::Credentials)
    ));
    assert!(gemini::path("evil?key=xyz", true).is_err());
}

#[test]
fn cancellation_unblocks_an_idle_stream() {
    let endpoint = listener();
    let client = Client::local(Provider::Codex, endpoint.local_addr().unwrap(), KEY).unwrap();
    let server = thread::spawn(move || {
        let mut socket = endpoint.accept().unwrap().0;
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let _ = request(&socket);
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nContent-Type: text/event-stream\r\n\r\n{}",
            sse(&[json!({"type":"response.output_text.delta","delta":"Aguarde"})])
        )
        .unwrap();
        let mut byte = [0_u8];
        match socket.read(&mut byte) {
            Ok(size) => assert_eq!(size, 0),
            Err(error) => assert!(matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::NotConnected
            )),
        }
    });
    let folder = tempfile::tempdir().unwrap();
    let studio = Studio::open(folder.path(), false, |_| {}).unwrap();
    let start = std::time::Instant::now();
    let cancel = AtomicBool::new(false);
    let outcome = drive(
        &client,
        Request {
            provider: Provider::Codex,
            key: KEY,
            model: None,
            system: "Produtor",
            prompt: "Toque.",
            images: &[],
            studio: &studio,
            cancel: &cancel,
            emit: &|_| cancel.store(true, Ordering::Release),
        },
        &mut None,
    );
    assert!(matches!(outcome, Err(Error::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(2));
    server.join().unwrap();
}

#[test]
fn the_next_message_carries_the_history_and_a_failed_turn_leaves_none() {
    let endpoint = listener();
    let client = Client::local(Provider::Claude, endpoint.local_addr().unwrap(), KEY).unwrap();
    let answer = |text: &str| {
        sse(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
            json!({"type":"message_stop"}),
        ])
    };
    let replies = [
        ("200 OK", answer("Oi.")),
        ("500 Internal Server Error", String::new()),
        ("200 OK", answer("Lembro.")),
    ];
    let server = thread::spawn(move || {
        replies.map(|(status, body)| {
            let mut socket = endpoint.accept().unwrap().0;
            let received = request(&socket);
            response(&mut socket, status, "", &body);
            received.body["messages"].clone()
        })
    });
    let folder = tempfile::tempdir().unwrap();
    let studio = Studio::open(folder.path(), false, |_| {}).unwrap();
    let mut chat = None;
    let outcomes = ["primeira", "falhou", "terceira"].map(|prompt| {
        let request = Request {
            provider: Provider::Claude,
            key: KEY,
            model: None,
            system: "Produtor",
            prompt,
            images: &[],
            studio: &studio,
            cancel: &AtomicBool::new(false),
            emit: &|_| {},
        };
        drive(&client, request, &mut chat).is_ok()
    });
    assert_eq!(outcomes, [true, false, true]);
    let [_, _, last] = server.join().unwrap();
    let texts: Vec<_> = last
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["primeira", "Oi.", "terceira"]);
}

#[test]
fn stopping_keeps_what_the_tools_already_did() {
    let endpoint = listener();
    let client = Client::local(Provider::Claude, endpoint.local_addr().unwrap(), KEY).unwrap();
    let tool = |index: u32| {
        [
            json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":format!("t{index}"),"name":"execute","input":{}}}),
            json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":tool_args().to_string()}}),
            json!({"type":"content_block_stop","index":index}),
        ]
    };
    let mut frames = [tool(0), tool(1)].concat();
    frames.push(json!({"type":"message_stop"}));
    let server = thread::spawn(move || {
        let mut socket = endpoint.accept().unwrap().0;
        request(&socket);
        response(&mut socket, "200 OK", "", &sse(&frames));
    });
    let folder = tempfile::tempdir().unwrap();
    let studio = Studio::open(folder.path(), false, |_| {}).unwrap();
    let cancel = AtomicBool::new(false);
    let mut chat = None;
    let outcome = drive(
        &client,
        Request {
            provider: Provider::Claude,
            key: KEY,
            model: None,
            system: "Produtor",
            prompt: "Crie duas faixas.",
            images: &[],
            studio: &studio,
            cancel: &cancel,
            // A pessoa para durante a primeira ferramenta.
            emit: &|_| cancel.store(true, Ordering::Release),
        },
        &mut chat,
    );
    server.join().unwrap();
    assert!(matches!(outcome, Err(Error::Cancelled)));
    let tracks = studio
        .call(Caller::Person, "session.inspect", json!({}))
        .unwrap()["tracks"]
        .clone();
    assert_eq!(tracks.as_array().unwrap().len(), 1);
    let mut chat = chat.unwrap();
    let history = chat.conversation.history();
    assert_eq!(history.len(), 3);
    let results = &history[2]["content"];
    assert_ne!(results[0]["is_error"], true);
    assert_eq!(results[1]["is_error"], true);
}
