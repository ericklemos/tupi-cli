use std::{path::PathBuf, time::Duration};
use tupi_acp::{McpStdio, ProcessSpec, open};
use tupi_kernel::agent::{AgentCommand, AgentEvent, AgentSession};

async fn connect(mode: &str) -> Result<AgentSession, tupi_acp::AcpError> {
    let cwd = std::env::current_dir().unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixture.py");
    open(
        ProcessSpec {
            executable: "python3".into(),
            args: vec![
                fixture.into_os_string(),
                mode.into(),
                cwd.clone().into_os_string(),
            ],
        },
        &cwd,
        McpStdio {
            executable: "/tmp/tupi".into(),
            args: vec!["__mcp-docs".into(), cwd.clone().into_os_string()],
        },
    )
    .await
}

async fn next(session: &mut AgentSession) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(8), session.events.recv())
        .await
        .expect("evento ACP excedeu o prazo")
        .expect("canal fechado antes do evento ACP")
}

async fn prompt(session: &AgentSession, input: &str) {
    session
        .commands
        .send(AgentCommand::Prompt(input.into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn preserves_session_and_streams() {
    let mut session = connect("stream").await.unwrap();
    for (input, output) in [("primeiro", "um"), ("segundo", "dois")] {
        prompt(&session, input).await;
        assert_eq!(next(&mut session).await, AgentEvent::Text(output.into()));
        assert_eq!(
            next(&mut session).await,
            AgentEvent::Finished("end_turn".into())
        );
    }
}

#[tokio::test]
async fn notice_outside_of_turn_is_not_fatal() {
    let mut session = connect("notice").await.unwrap();
    assert_eq!(
        next(&mut session).await,
        AgentEvent::Notice("tupi-docs indisponível — A sessão continua.".into())
    );
    prompt(&session, "primeiro").await;
    assert_eq!(next(&mut session).await, AgentEvent::Text("um".into()));
    assert_eq!(
        next(&mut session).await,
        AgentEvent::Finished("end_turn".into())
    );
}

#[tokio::test]
async fn permission_is_never_implicit() {
    let mut session = connect("permission").await.unwrap();
    prompt(&session, "primeiro").await;
    let AgentEvent::Permission {
        request_id,
        title,
        options,
    } = next(&mut session).await
    else {
        panic!("esperava pedido de permissão");
    };
    assert_eq!(title, "Escrever");
    assert_eq!(
        options.iter().map(|o| o.reject).collect::<Vec<_>>(),
        [false, true]
    );
    session
        .commands
        .send(AgentCommand::Permission {
            request_id,
            option_id: Some("inventada".into()),
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), session.events.recv())
            .await
            .is_err()
    );
    session
        .commands
        .send(AgentCommand::Permission {
            request_id,
            option_id: Some("yes".into()),
        })
        .await
        .unwrap();
    assert_eq!(next(&mut session).await, AgentEvent::Text("um".into()));
    assert_eq!(
        next(&mut session).await,
        AgentEvent::Finished("end_turn".into())
    );
}

#[tokio::test]
async fn cancel_discards_stale_updates() {
    for (mode, first) in [
        ("cancel", AgentEvent::Text("ready".into())),
        (
            "cancel-permission",
            AgentEvent::Permission {
                request_id: 0,
                title: String::new(),
                options: vec![],
            },
        ),
    ] {
        let mut session = connect(mode).await.unwrap();
        prompt(&session, "primeiro").await;
        let event = next(&mut session).await;
        if mode == "cancel" {
            assert_eq!(event, first);
        } else {
            assert!(matches!(event, AgentEvent::Permission { .. }));
        }
        session.commands.send(AgentCommand::Cancel).await.unwrap();
        assert_eq!(
            next(&mut session).await,
            AgentEvent::Finished("cancelled".into())
        );
        if mode == "cancel" {
            prompt(&session, "segundo").await;
            assert_eq!(next(&mut session).await, AgentEvent::Text("dois".into()));
            assert_eq!(
                next(&mut session).await,
                AgentEvent::Finished("end_turn".into())
            );
        }
    }
}

#[tokio::test]
async fn unresponsive_cancel_closes_session() {
    let mut session = connect("cancel-timeout").await.unwrap();
    prompt(&session, "primeiro").await;
    assert_eq!(next(&mut session).await, AgentEvent::Text("ready".into()));
    session.commands.send(AgentCommand::Cancel).await.unwrap();
    assert!(matches!(next(&mut session).await, AgentEvent::Failed(_)));
    assert_eq!(session.events.recv().await, None);
}

#[tokio::test]
async fn unexpected_eof_or_invalid_initialize_fails() {
    assert!(matches!(
        connect("version").await,
        Err(tupi_acp::AcpError::Protocol(_))
    ));
    let Err(auth) = connect("auth").await else {
        panic!("esperava erro de login")
    };
    assert!(matches!(auth, tupi_acp::AcpError::AuthRequired));
    assert!(!auth.to_string().contains("private-fixture"));
    let mut session = connect("eof").await.unwrap();
    prompt(&session, "primeiro").await;
    assert!(matches!(next(&mut session).await, AgentEvent::Failed(_)));
}
