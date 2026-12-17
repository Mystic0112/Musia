use musia::agent::{Provider, StreamEvent, parse_event};

#[test]
fn claude_stream_json_has_session_text_tool_and_result() {
    let expected = [
        StreamEvent::Session("00000000-0000-4000-8000-000000000001".into()),
        StreamEvent::Tool("Olhando a música"),
        StreamEvent::Text("A sessão ".into()),
        StreamEvent::Text("está vazia.".into()),
        StreamEvent::Done,
    ];
    let events: Vec<_> = include_str!("fixtures/claude.jsonl")
        .lines()
        .filter_map(|line| parse_event(Provider::Claude, line).unwrap())
        .collect();
    assert_eq!(events, expected);
    assert_eq!(parse_event(Provider::Claude, r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Not logged in"]}"#).unwrap(),
        Some(StreamEvent::Error("error_during_execution Not logged in".into())));
}

#[test]
fn codex_jsonl_has_session_text_tool_and_result() {
    let expected = [
        StreamEvent::Session("00000000-0000-4000-8000-000000000002".into()),
        StreamEvent::Tool("Olhando a música"),
        StreamEvent::Text("Não há faixas abertas.".into()),
        StreamEvent::Done,
    ];
    let events: Vec<_> = include_str!("fixtures/codex.jsonl")
        .lines()
        .filter_map(|line| parse_event(Provider::Codex, line).unwrap())
        .collect();
    assert_eq!(events, expected);
    assert_eq!(
        parse_event(
            Provider::Codex,
            r#"{"type":"turn.failed","error":{"message":"Usage limit reached"}}"#
        )
        .unwrap(),
        Some(StreamEvent::Error("Usage limit reached".into()))
    );
}

#[test]
fn recorded_stdout_lines_match_the_parser() {
    // https://github.com/anthropics/claude-code/issues/7325
    let claude = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"}"}},"session_id":"d31c0e9e-2f01-49cc-8d98-b288f4c43e6b","parent_tool_use_id":"toolu_01JEB67jPtRQZ5jxyMz2pU2z","uuid":"09c8a557-2cfc-42ab-b6b6-8d4bd72d85a2"}"#;
    assert_eq!(parse_event(Provider::Claude, claude).unwrap(), None);

    // https://github.com/openai/codex/issues/19689
    let codex = [
        r#"{"type":"thread.started","thread_id":"thread_issue_1696"}"#,
        r#"{"type":"item.completed","item":{"id":"item_115","type":"error","message":"in-process app-server event stream lagged; dropped 133 events"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_419","type":"agent_message","text":"Done. PR is updated and ready for review."}}"#,
        r#"{"type":"turn.completed","usage":{"input_tokens":26436275,"cached_input_tokens":26045952,"output_tokens":63343}}"#,
    ];
    let events: Vec<_> = codex
        .into_iter()
        .filter_map(|line| parse_event(Provider::Codex, line).unwrap())
        .collect();
    assert_eq!(
        events,
        [
            StreamEvent::Session("thread_issue_1696".into()),
            StreamEvent::Text("Done. PR is updated and ready for review.".into()),
            StreamEvent::Done,
        ]
    );
}
