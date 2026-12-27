//! One immutable, loopback-only origin per side and a third for the controller.
use crate::snapshot;
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{Duration, timeout},
};
use uuid::Uuid;

type Assets = BTreeMap<&'static str, String>;
pub struct Server {
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(files: Assets, policy: String) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let host = listener.local_addr()?.to_string();
        let prefix = format!("/{}/", Uuid::new_v4().simple());
        let url = format!("http://{host}{prefix}");
        let site = Arc::new(Site {
            files,
            policy,
            host,
            prefix,
        });
        let task = tokio::spawn(async move {
            let mut active = JoinSet::new();
            while let Ok((socket, _)) = listener.accept().await {
                while active.try_join_next().is_some() {}
                if active.len() >= 32 {
                    continue;
                }
                let site = site.clone();
                active.spawn(async move {
                    let _ = timeout(Duration::from_secs(5), site.serve(socket)).await;
                });
            }
        });
        Ok(Self { url, task })
    }
    pub async fn standalone(html: String) -> Result<Self> {
        Self::start(Assets::from([("",html)]), "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'".into()).await
    }
    pub async fn fixture(b: bool) -> Result<(Self, String)> {
        let (css, js) = if b {
            (
                include_str!("../fixtures/b.css"),
                include_str!("../fixtures/b.js"),
            )
        } else {
            (
                include_str!("../fixtures/a.css"),
                include_str!("../fixtures/a.js"),
            )
        };
        let files = Assets::from([
            ("", include_str!("../fixtures/index.html").into()),
            (
                "mix.css",
                format!("{}\n{css}", include_str!("../fixtures/mix.css")),
            ),
            ("model.js", js.into()),
            if b {
                ("fine.js", "export const step = 1;".into())
            } else {
                ("coarse.js", "export const step = 10;".into())
            },
        ]);
        let id = snapshot::hash(files.iter().map(|(k, v)| (*k, false, v.as_bytes())));
        Ok((Self::start(files,"default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'".into()).await?,id))
    }
    pub async fn controller(urls: &[String; 2]) -> Result<Self> {
        let origin = |url: &String| url.split('/').take(3).collect::<Vec<_>>().join("/");
        let policy = format!(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; frame-src {} {}; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            origin(&urls[0]),
            origin(&urls[1])
        );
        Self::start(
            Assets::from([
                (
                    "",
                    include_str!("../tools/browser/review.html")
                        .replace("<!-- mark-symbol -->", include_str!("../assets/mark.svg")),
                ),
                (
                    "review.js",
                    include_str!("../tools/browser/review.js").into(),
                ),
                (
                    "review.css",
                    include_str!("../tools/browser/review.css").into(),
                ),
            ]),
            policy,
        )
        .await
    }
}
struct Site {
    files: Assets,
    host: String,
    prefix: String,
    policy: String,
}
impl Site {
    async fn serve(&self, mut socket: TcpStream) -> Result<()> {
        let mut bytes = [0u8; 8192];
        let mut n = 0;
        while !bytes[..n].windows(4).any(|s| s == b"\r\n\r\n") {
            let read = socket.read(&mut bytes[n..]).await?;
            ensure!(read > 0, "Invalid request");
            n += read;
        }
        let mut lines = std::str::from_utf8(&bytes[..n])?.lines();
        let path = lines
            .next()
            .and_then(|l| l.strip_prefix("GET "))
            .and_then(|s| s.strip_suffix(" HTTP/1.1"))
            .and_then(|p| p.strip_prefix(&self.prefix));
        let hosts: Vec<_> = lines
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.trim())
            .collect();
        let (status, mime, body) = match path.and_then(|p| self.files.get(p).map(|file| (p, file)))
        {
            Some((p, data)) if hosts == [self.host.as_str()] => (
                "200 OK",
                if p.ends_with(".js") {
                    "text/javascript"
                } else if p.ends_with(".css") {
                    "text/css"
                } else {
                    "text/html"
                },
                data.as_str(),
            ),
            _ => ("404 Not Found", "text/plain", "Not found"),
        };
        let headers = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {}\r\n\r\n",
            body.len(),
            self.policy
        );
        socket.write_all(headers.as_bytes()).await?;
        socket.write_all(body.as_bytes()).await?;
        socket.shutdown().await?;
        Ok(())
    }
}
