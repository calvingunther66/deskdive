//! The daemon as seen by a client that outlives it.
use std::{io, sync::Arc, time::Duration};

use futures::future::BoxFuture;
use tokio::{sync::Mutex, time::Instant};

use super::{DaemonIpc, IpcRequest, IpcResponse};

type Start = dyn Fn() -> io::Result<()> + Send + Sync;

/// Losing the race to start a daemon means joining the winner's.
const JOIN_TIMEOUT: Duration = Duration::from_secs(20);

/// Starts the resident daemon again after it exits. Hosts such as Claude Desktop
/// keep one MCP server for days, and launch several copies of it together.
pub struct SharedDaemon {
    ipc: Arc<dyn DaemonIpc>,
    start: Arc<Start>,
    starting: Mutex<()>,
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

impl SharedDaemon {
    pub fn new(
        ipc: Arc<dyn DaemonIpc>,
        start: impl Fn() -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            ipc,
            start: Arc::new(start),
            starting: Mutex::new(()),
        }
    }

    async fn join(&self) -> io::Result<IpcResponse> {
        let _starting = self.starting.lock().await;
        // Another request may have started it while this one waited.
        match self.ipc.request(IpcRequest::StatusCurrent).await {
            Err(e) if absent(&e) => {}
            reply => return reply,
        }
        let start = self.start.clone();
        let started = tokio::task::spawn_blocking(move || start())
            .await
            .map_err(io::Error::other)?;
        let deadline = Instant::now() + JOIN_TIMEOUT;
        loop {
            match self.ipc.request(IpcRequest::StatusCurrent).await {
                Err(e) if absent(&e) => {}
                reply => return reply,
            }
            if Instant::now() >= deadline {
                let reason = started.map_or_else(|e| e.to_string(), |()| "it stopped again".into());
                return Err(io::Error::other(format!(
                    "Could not start the shared daemon: {reason}. Close any `deskdive run` or `deskdive mcp` that runs without --shared, then see `deskdive daemon logs`."
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl DaemonIpc for SharedDaemon {
    fn request(&self, request: IpcRequest) -> BoxFuture<'_, io::Result<IpcResponse>> {
        Box::pin(async move {
            // Only a look at the status may start a daemon. An action was meant
            // for the session that is gone.
            let looks = request == IpcRequest::StatusCurrent;
            match self.ipc.request(request).await {
                Err(e) if absent(&e) && looks => self.join().await,
                Err(e) if absent(&e) => Err(io::Error::new(
                    e.kind(),
                    "The DeskDive daemon is not running. Nothing was sent.",
                )),
                reply => reply,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    struct Daemon {
        up: AtomicBool,
        actions: AtomicUsize,
    }

    impl DaemonIpc for Daemon {
        fn request(&self, request: IpcRequest) -> BoxFuture<'_, io::Result<IpcResponse>> {
            Box::pin(async move {
                if request != IpcRequest::StatusCurrent {
                    self.actions.fetch_add(1, SeqCst);
                }
                if self.up.load(SeqCst) {
                    Ok(IpcResponse::Accepted)
                } else {
                    Err(io::ErrorKind::ConnectionRefused.into())
                }
            })
        }
    }

    #[tokio::test]
    async fn only_a_status_query_starts_a_missing_daemon_and_starts_it_once() {
        let daemon = Arc::new(Daemon::default());
        let starts = Arc::new(AtomicUsize::new(0));
        let (up, count) = (daemon.clone(), starts.clone());
        let shared = SharedDaemon::new(daemon.clone(), move || {
            count.fetch_add(1, SeqCst);
            up.up.store(true, SeqCst);
            Ok(())
        });
        let error = shared.request(IpcRequest::Stop).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        assert!(error.to_string().contains("not running"));
        assert_eq!(starts.load(SeqCst), 0);

        let status = || shared.request(IpcRequest::StatusCurrent);
        let (a, b) = tokio::join!(status(), status());
        assert_eq!(
            (a.unwrap(), b.unwrap()),
            (IpcResponse::Accepted, IpcResponse::Accepted)
        );
        assert_eq!(starts.load(SeqCst), 1);
        assert_eq!(
            daemon.actions.load(SeqCst),
            1,
            "the stop was never replayed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_that_cannot_start_reports_the_reason() {
        let shared = SharedDaemon::new(Arc::new(Daemon::default()), || {
            Err(io::Error::other("no room"))
        });
        let error = shared.request(IpcRequest::StatusCurrent).await.unwrap_err();
        assert!(error.to_string().contains("no room"), "{error}");
    }
}
