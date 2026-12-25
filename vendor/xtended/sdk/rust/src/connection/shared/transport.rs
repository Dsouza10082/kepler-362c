use std::time::Duration;

use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::super::{
    ConnectionError, FinishTask, Process, discard, read_data_reply, send_data_frame,
};

type Writer = JoinHandle<Result<(), ConnectionError>>;
type Reply = Result<Vec<u8>, ConnectionError>;

pub(super) struct Transport {
    requests: Option<mpsc::Sender<Vec<u8>>>,
    replies: mpsc::Receiver<Reply>,
    writer: Option<Writer>,
    finishing: FinishTask,
}

impl Transport {
    pub(super) fn start(
        mut process: Process,
        limit: u32,
        slots: usize,
    ) -> Result<Self, ConnectionError> {
        if !process.is_open() {
            return Err(ConnectionError::TransportClosed);
        }
        let stdin = process.stdin.take();
        let stdout = process.stdout.take();
        let finishing = process
            .finish_eof()
            .ok_or(ConnectionError::ProcessHandles)?;

        // Each read can queue a credit return and a cancellation. A separate
        // reply queue keeps stdout moving while the writer is blocked on stdin.
        let (requests, outgoing) = mpsc::channel(slots * 2 + 2);
        let (incoming, replies) = mpsc::channel(slots + 1);
        let (exited, reader_exit) = oneshot::channel();
        let writer = process
            .runtime
            .spawn(write_requests(stdin, outgoing, limit));
        process
            .runtime
            .spawn(read_replies(stdout, incoming, reader_exit, limit));
        let finishing = process.runtime.spawn(async move {
            let status = finishing.await.map_err(ConnectionError::WaitTask);
            let _ = exited.send(());
            status?
        });
        Ok(Self {
            requests: Some(requests),
            replies,
            writer: Some(writer),
            finishing,
        })
    }

    pub(super) fn send(&self, encoded: Vec<u8>) -> Result<(), ConnectionError> {
        self.requests
            .as_ref()
            .ok_or(ConnectionError::TransportClosed)?
            .try_send(encoded)
            .map_err(|_| ConnectionError::TransportClosed)
    }

    // Only the reader task can interrupt an in-progress frame read. Polling
    // this method only takes complete frames out of the channel.
    pub(super) async fn recv(&mut self) -> Reply {
        let writer = self
            .writer
            .as_mut()
            .ok_or(ConnectionError::TransportClosed)?;
        tokio::select! {
            biased;
            reply = self.replies.recv() => reply.unwrap_or(Err(ConnectionError::MissingDataReply)),
            outcome = writer => {
                self.writer = None;
                outcome.map_err(ConnectionError::WaitTask)??;
                Err(ConnectionError::TransportClosed)
            }
        }
    }

    pub(super) async fn close(mut self, budget: Duration) -> Result<(), ConnectionError> {
        // Drain stdout while the writer completes its queued frames and
        // drops stdin. Keep both tasks independent if the wait is interrupted.
        self.replies.close();
        drop(self.requests.take());
        tokio::time::timeout(budget, async {
            let written = match self.writer.as_mut() {
                Some(writer) => writer.await.map_err(ConnectionError::WaitTask).flatten(),
                None => Ok(()),
            };
            self.writer = None;

            let status = (&mut self.finishing)
                .await
                .map_err(ConnectionError::WaitTask)??;
            if !status.success() {
                return Err(ConnectionError::BridgeExit(status));
            }
            written
        })
        .await
        .map_err(|_| ConnectionError::CloseTimeout)?
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(writer) = &self.writer {
            // Unblock a pending pipe write by closing stdin. Dropping the
            // reply receiver starts stdout draining while the reaper waits.
            writer.abort();
        }
    }
}

async fn write_requests(
    mut stdin: Option<ChildStdin>,
    mut requests: mpsc::Receiver<Vec<u8>>,
    limit: u32,
) -> Result<(), ConnectionError> {
    while let Some(frame) = requests.recv().await {
        send_data_frame(&mut stdin, frame, limit).await?;
    }
    Ok(())
}

async fn read_replies(
    mut stdout: Option<ChildStdout>,
    replies: mpsc::Sender<Reply>,
    exited: oneshot::Receiver<()>,
    limit: u32,
) {
    loop {
        let reply = tokio::select! {
            biased;
            _ = replies.closed() => break,
            reply = read_data_reply(&mut stdout, limit) => reply,
        };
        let failed = reply.is_err();
        if replies.send(reply).await.is_err() || failed {
            break;
        }
    }

    drop(replies);

    // Once delivery stops, drain bytes even if framing failed or the reader
    // stopped halfway through a frame. A subprocess can inherit the pipe.
    if let Some(stdout) = stdout {
        tokio::select! {
            _ = discard(stdout) => {}
            _ = exited => {}
        }
    }
}
