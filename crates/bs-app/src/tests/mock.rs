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

pub(crate) async fn assert_disconnected(socket: &mut TcpStream) {
    let mut buffer = [0];
    let result = timeout(Duration::from_secs(2), socket.read(&mut buffer))
        .await
        .expect("cancel did not close connection");
    assert!(matches!(result, Ok(0) | Err(_)));
}
