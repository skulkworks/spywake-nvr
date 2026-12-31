//! A connection between two ends and its streams.
use crate::{Closed, Key};
use futures_util::StreamExt;
use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};

/// One connection, whose other end has proved its key.
#[derive(Clone)]
pub struct Link {
    connection: Connection,
    key: Key,
    relayed: watch::Receiver<bool>,
}

impl Link {
    pub(crate) fn new(connection: Connection) -> Self {
        let selected = |paths: &iroh::endpoint::PathList<'_>| {
            // Between two paths, or before the first: as if relayed, so that nothing big is sent too early.
            paths
                .iter()
                .find(|p| p.is_selected())
                .is_none_or(|p| p.is_relay())
        };
        let (tell, relayed) = watch::channel(selected(&connection.paths()));
        let watched = connection.clone();
        tokio::spawn(async move {
            let mut paths = watched.paths_stream();
            while let Some(now) = paths.next().await {
                let now = selected(&now);
                tell.send_if_modified(|was| std::mem::replace(was, now) != now);
            }
        });
        Self {
            key: *connection.remote_id().as_bytes(),
            connection,
            relayed,
        }
    }

    /// The other end's key.
    pub fn key(&self) -> &Key {
        &self.key
    }

    /// Whether what this end sends goes through the relay right now. It changes when a direct path is found or lost.
    pub fn relayed(&self) -> watch::Receiver<bool> {
        self.relayed.clone()
    }

    /// How many packets have come from the other end. Each end keeps its paths alive once a second, so this stands still
    /// only when nothing gets through.
    pub fn heard(&self) -> u64 {
        self.connection.stats().udp_rx.datagrams
    }

    /// The next stream the other end opens. `None` once the connection is closed.
    pub async fn accept(&self) -> Option<Stream> {
        let (send, receive) = self.connection.accept_bi().await.ok()?;
        Some(Stream { send, receive })
    }

    /// Open a stream. The other end sees it with the first bytes sent.
    pub async fn open(&self) -> io::Result<Stream> {
        let (send, receive) = self.connection.open_bi().await?;
        Ok(Stream { send, receive })
    }

    /// Close the connection and all its streams at once.
    pub fn close(&self, why: Closed) {
        self.connection.close(VarInt::from_u32(why as u32), b"");
    }

    /// Wait until the connection is closed. Gives the other end's number when it was the one who closed it.
    pub async fn closed(&self) -> Option<u64> {
        match self.connection.closed().await {
            iroh::endpoint::ConnectionError::ApplicationClosed(close) => {
                Some(close.error_code.into_inner())
            }
            _ => None,
        }
    }

    /// A number that tells this connection from every other one of this process.
    pub fn id(&self) -> usize {
        self.connection.stable_id()
    }
}

/// A stream in both directions, used like a TCP connection.
pub struct Stream {
    send: SendStream,
    receive: RecvStream,
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.receive), cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.send), cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.send), cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.send), cx)
    }
}
