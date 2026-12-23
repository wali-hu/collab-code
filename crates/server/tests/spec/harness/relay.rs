use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// A TCP connection to a real service that a test can cut or slow down.
pub struct Relay {
    pub port: u16,
    up: watch::Sender<bool>,
    delay_millis: Arc<AtomicU64>,
    accept: AbortHandle,
}

impl Relay {
    pub async fn start(target: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (up, is_up) = watch::channel(true);
        let delay_millis = Arc::new(AtomicU64::new(0));
        let delay = Arc::clone(&delay_millis);
        let accept = tokio::spawn(async move {
            while let Ok((inside, _)) = listener.accept().await {
                if !*is_up.borrow() {
                    continue;
                }
                let Ok(outside) = TcpStream::connect(&target).await else {
                    continue;
                };
                inside.set_nodelay(true).unwrap();
                outside.set_nodelay(true).unwrap();
                let (mut is_up, delay) = (is_up.clone(), Arc::clone(&delay));
                tokio::spawn(async move {
                    let (inside_read, inside_write) = inside.into_split();
                    let (outside_read, outside_write) = outside.into_split();
                    let none = Arc::new(AtomicU64::new(0));
                    tokio::select! {
                        () = copy(inside_read, outside_write, none) => {}
                        () = copy(outside_read, inside_write, delay) => {}
                        _ = is_up.wait_for(|up| !up) => {}
                    }
                });
            }
        })
        .abort_handle();
        Self {
            port,
            up,
            delay_millis,
            accept,
        }
    }

    /// Closes all connections and refuses new ones.
    pub fn cut(&self) {
        self.up.send_replace(false);
    }

    pub fn restore(&self) {
        self.up.send_replace(true);
    }

    /// Delays every answer from the service.
    pub fn delay(&self, delay: Duration) {
        self.delay_millis
            .store(delay.as_millis() as u64, Ordering::Relaxed);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.cut();
        self.accept.abort();
    }
}

async fn copy(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, delay_millis: Arc<AtomicU64>) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(length @ 1..) = from.read(&mut buffer).await {
        let delay = delay_millis.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if to.write_all(&buffer[..length]).await.is_err() {
            break;
        }
    }
}
