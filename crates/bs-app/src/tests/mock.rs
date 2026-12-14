use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

pub(crate) async fn accept_request(server: &TcpListener, needle: &str) -> TcpStream {
    let (socket, body) = accept_request_body(server).await;
    assert!(body.contains(needle));
    socket
}

pub(crate) async fn accept_request_body(server: &TcpListener) -> (TcpStream, String) {
    timeout(Duration::from_secs(4), async {
        let (socket, _) = server.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            let line = line.trim().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await.unwrap();
        (reader.into_inner(), String::from_utf8(body).unwrap())
    })
    .await
    .expect("mock request timed out")
}

pub(crate) async fn reply(socket: &mut TcpStream, text: &str) {
    let body = format!(r#"{{"choices":[{{"message":{{"content":"{text}"}}}}]}}"#);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

/// Keep accepted requests independent. Tests control completion order explicitly by
/// retaining each socket, including the response that would arrive after cancellation.
pub(crate) enum Response<'a> {
    Slow(Duration, &'a str),
    Reject,
    Disconnect,
    Stall,
}

pub(crate) async fn respond(mut socket: TcpStream, response: Response<'_>) {
    match response {
        Response::Slow(delay, text) => {
            tokio::time::sleep(delay).await;
            reply(&mut socket, text).await;
        }
        Response::Reject => {
            socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 15\r\nConnection: close\r\n\r\nprivate fixture").await.unwrap();
        }
        Response::Disconnect => drop(socket),
        Response::Stall => assert_disconnected(&mut socket).await,
    }
}

#[tokio::test]
async fn local_service_completes_b_before_a_and_handles_disconnects_and_timeouts() {
    use super::{Fixture, MODULE, configure_mock};
    let fixture = Fixture::new(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    configure_mock(&fixture, &listener);
    let translate = |text: &'static str| {
        let service = fixture.service.clone();
        tokio::spawn(async move {
            service
                .network()
                .unwrap()
                .router
                .translate(&bs_providers::TranslationRequest {
                    text: text.into(),
                    source_language: "auto".into(),
                    target_language: "zh".into(),
                    model_id: None,
                    module_id: Some(MODULE),
                })
                .await
        })
    };
    let a = translate("request-a");
    let socket = accept_request(&listener, "request-a").await;
    let b = translate("request-b");
    reply(&mut accept_request(&listener, "request-b").await, "B").await;
    assert_eq!(b.await.unwrap().unwrap().translated_text, "B");
    assert!(!a.is_finished());
    respond(socket, Response::Slow(Duration::from_millis(10), "A")).await;
    assert_eq!(a.await.unwrap().unwrap().translated_text, "A");
    for response in [Response::Disconnect, Response::Reject] {
        let failed = translate("rejected");
        respond(accept_request(&listener, "rejected").await, response).await;
        let error = failed.await.unwrap().unwrap_err();
        assert!(!error.to_string().contains("private fixture"));
    }
    let mut late = translate("cancelled");
    let socket = accept_request(&listener, "cancelled").await;
    assert!(timeout(Duration::from_millis(20), &mut late).await.is_err());
    late.abort();
    assert!(late.await.unwrap_err().is_cancelled());
    respond(socket, Response::Stall).await;
}

pub(crate) async fn assert_disconnected(socket: &mut TcpStream) {
    let mut buffer = [0];
    let result = timeout(Duration::from_secs(2), socket.read(&mut buffer))
        .await
        .expect("cancel did not close connection");
    assert!(matches!(result, Ok(0) | Err(_)));
}
