use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use url::Url;

pub struct Server {
    pub origin: Url,
    pub requests: mpsc::UnboundedReceiver<String>,
    pub headers_sent: CancellationToken,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn start(headers: &'static str, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!(
            "http://{}/api/v10/",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let (requests, receiver) = mpsc::unbounded_channel();
        let headers_sent = CancellationToken::new();
        let task = {
            let headers_sent = headers_sent.clone();
            tokio::spawn(async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        accepted = listener.accept() => {
                            let (socket, _) = accepted.unwrap();
                            let requests = requests.clone();
                            let headers_sent = headers_sent.clone();
                            connections.spawn(async move {
                                let _ = respond(socket, requests, headers, body, headers_sent).await;
                            });
                        }
                        Some(result) = connections.join_next(), if !connections.is_empty() => {
                            result.unwrap();
                        }
                    }
                }
            })
        };
        Self {
            origin,
            requests: receiver,
            headers_sent,
            task,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn respond(
    socket: TcpStream,
    requests: mpsc::UnboundedSender<String>,
    headers: &str,
    body: &str,
    headers_sent: CancellationToken,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(socket);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let destination = request_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .split('/')
        .nth(4)
        .unwrap()
        .to_owned();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; content_length]).await?;
    let _ = requests.send(destination.clone());
    let socket = reader.get_mut();
    if destination == "000" {
        let response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len(),
        );
        socket.write_all(response.as_bytes()).await?;
        socket.flush().await?;
        headers_sent.cancel();
        std::future::pending::<()>().await;
    } else {
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await?;
    }
    socket.shutdown().await
}
