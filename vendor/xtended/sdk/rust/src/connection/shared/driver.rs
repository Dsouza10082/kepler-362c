use std::collections::BTreeMap;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::runtime::Handle;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until};

use super::super::{
    CancelReply, Codec, CommitState, Completion, ConnectionError, DataResult, DataStats, Reply,
    ResultFrames, StreamFrame, StreamFrames, accept_data_reply, control, data, deadline_elapsed,
    g2_request,
};
use super::transport::Transport;
use super::{
    Command, DriverConfig, Event, SharedReadError, SharedWriteError, WriteRequest, allocate_id,
};

pub(super) async fn run(
    mut transport: Transport,
    mut commands: mpsc::Receiver<Command>,
    mut stop: watch::Receiver<bool>,
    config: DriverConfig,
) -> Result<(), Arc<ConnectionError>> {
    let mut routes = Routes::default();
    let outcome = drive(
        &mut transport,
        &mut commands,
        &mut stop,
        &config,
        &mut routes,
    )
    .await;
    drop(commands);
    match outcome {
        Ok(()) => {
            if let Some(write) = routes.write.take() {
                write.interrupt(Arc::new(ConnectionError::TransportClosed));
            }
            drop(routes);
            transport
                .close(config.close_timeout)
                .await
                .map_err(Arc::new)
        }
        Err(error) => {
            let error = Arc::new(error);
            if let Some(write) = routes.write.take() {
                write.interrupt(error.clone());
            }
            if let Some(status) = routes.status.take() {
                status.finish(Err(SharedReadError::Transport(error.clone())));
            }
            for lane in routes.lanes.values() {
                // There can be at most one credited frame in this two-slot inbox.
                let _ = lane
                    .output
                    .try_send(Event::Terminal(Err(SharedReadError::Transport(
                        error.clone(),
                    ))));
            }
            Err(error)
        }
    }
}

async fn drive(
    transport: &mut Transport,
    commands: &mut mpsc::Receiver<Command>,
    stop: &mut watch::Receiver<bool>,
    config: &DriverConfig,
    routes: &mut Routes,
) -> Result<(), ConnectionError> {
    let runtime = Handle::current();
    let mut watch_open = true;
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        routes.expire_write(transport, config)?;
        let deadline = routes.write.as_ref().and_then(|write| write.deadline);
        tokio::select! {
            reply = transport.recv() => {
                let reply = reply?;
                let codec = config.codec;
                let (next, outcome) = accept_data_reply(
                    &runtime,
                    std::mem::take(routes),
                    // Retain routes, including the write receipt receiver,
                    // if frame validation fails.
                    move |routes, reply, _| Ok(routes.accept(codec, reply)),
                    reply,
                    "",
                ).await?;
                *routes = next;
                if let Some((id, bytes)) = outcome? {
                    routes.expire_write(transport, config)?;
                    if routes.write.as_ref().is_some_and(|write| write.cancellation.is_none()) {
                        refund(transport, config, id, bytes)?;
                    }
                }
            }
            command = commands.recv() => match command {
                Some(command) => routes.command(transport, config, command)?,
                None => return Ok(()),
            },
            () = config.cancelled.notified() => routes.cancel(transport, config)?,
            () = wait_for_deadline(deadline) => {},
            changed = stop.changed(), if watch_open => watch_open = changed.is_ok(),
        }
    }
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

#[derive(Default)]
struct Routes {
    lanes: BTreeMap<u64, Lane>,
    acknowledgements: BTreeMap<u64, u64>,
    write: Option<WriteLane>,
    status: Option<StatusLane>,
}

struct WriteLane {
    id: u64,
    frames: ResultFrames,
    request: WriteRequest,
    // The execution deadline becomes a cleanup deadline once cancel is queued.
    deadline: Option<Instant>,
    cancellation: Option<Cancellation>,
    terminal: Option<Result<DataResult, SharedWriteError>>,
}

impl WriteLane {
    fn ready(&self) -> bool {
        self.terminal.is_some()
            && self
                .cancellation
                .as_ref()
                .is_none_or(|cancel| cancel.reply.acknowledged)
    }

    fn interrupt(self, error: Arc<ConnectionError>) {
        self.request.finish(
            self.terminal
                .unwrap_or(Err(SharedWriteError::OutcomeUnknown(error))),
        );
    }
}

struct StatusLane {
    id: u64,
    output: oneshot::Sender<Result<CommitState, SharedReadError>>,
    permit: OwnedSemaphorePermit,
}

impl StatusLane {
    fn finish(self, result: Result<CommitState, SharedReadError>) {
        drop(self.permit);
        let _ = self.output.send(result);
    }
}

struct Lane {
    frames: StreamFrames,
    credit: Credit,
    output: mpsc::Sender<Event>,
    permit: Arc<OwnedSemaphorePermit>,
    cancel: Arc<AtomicBool>,
    cancellation: Option<Cancellation>,
    terminal: Option<Result<DataStats, SharedReadError>>,
}

impl Lane {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

#[derive(PartialEq, Eq)]
enum Credit {
    Header,
    Row,
    Held(usize),
}

struct Cancellation {
    id: u64,
    reply: CancelReply,
}

impl Routes {
    fn command(
        &mut self,
        transport: &Transport,
        config: &DriverConfig,
        command: Command,
    ) -> Result<(), ConnectionError> {
        match command {
            Command::Open {
                id,
                frame,
                output,
                permit,
                cancel,
                deadline,
            } => {
                // A live opener can set cancel at expiry and still be
                // waiting for its terminal event.
                let canceled = cancel.load(Ordering::Acquire);
                if deadline_elapsed(deadline) {
                    drop(permit);
                    return deliver(
                        &output,
                        Event::Terminal(Err(ConnectionError::QueryDeadlineElapsed.into())),
                    );
                }
                if canceled {
                    return Ok(());
                }
                self.lanes.insert(
                    id,
                    Lane {
                        frames: StreamFrames::default(),
                        credit: Credit::Header,
                        output,
                        permit,
                        cancel,
                        cancellation: None,
                        terminal: None,
                    },
                );
                transport.send(frame)
            }
            Command::Exec {
                id,
                frame,
                request,
                submitted,
                deadline,
            } => {
                if self.write.is_some() {
                    request.finish(Err(SharedWriteError::WriteInProgress));
                    return Ok(());
                }
                if deadline_elapsed(deadline) {
                    request.finish(Err(ConnectionError::ExecDeadlineElapsed.into()));
                    return Ok(());
                }
                if let Err(error) = transport.send(frame) {
                    request.finish(Err(SharedWriteError::NotSent(error)));
                    return Err(ConnectionError::TransportClosed);
                }
                submitted.store(true, Ordering::Release);
                self.write = Some(WriteLane {
                    id,
                    frames: ResultFrames::for_shared_exec(),
                    request,
                    deadline,
                    cancellation: None,
                    terminal: None,
                });
                Ok(())
            }
            Command::CommitStatus {
                id,
                frame,
                output,
                permit,
            } => {
                debug_assert!(self.status.is_none());
                self.status = Some(StatusLane { id, output, permit });
                transport.send(frame)
            }
            Command::Credit { id, bytes } => {
                let Some(lane) = self.lanes.get_mut(&id) else {
                    // A terminal may already have reached the router.
                    return Ok(());
                };
                if lane.cancelled() || lane.terminal.is_some() {
                    return Ok(());
                }
                if lane.credit != Credit::Held(bytes) {
                    return Err(data::invalid("shared query returned unexpected credit"));
                }
                refund(transport, config, id, bytes)?;
                lane.credit = Credit::Row;
                Ok(())
            }
        }
    }

    fn cancel(
        &mut self,
        transport: &Transport,
        config: &DriverConfig,
    ) -> Result<(), ConnectionError> {
        for (&id, lane) in &mut self.lanes {
            if lane.cancelled() && lane.cancellation.is_none() {
                let cancel = send_cancel(transport, config, id)?;
                self.acknowledgements.insert(cancel.id, id);
                lane.cancellation = Some(cancel);
            }
        }
        Ok(())
    }

    fn expire_write(
        &mut self,
        transport: &Transport,
        config: &DriverConfig,
    ) -> Result<(), ConnectionError> {
        let Some(write) = self
            .write
            .as_mut()
            .filter(|write| deadline_elapsed(write.deadline))
        else {
            return Ok(());
        };
        if write.cancellation.is_some() {
            return Err(ConnectionError::SharedWriteCancelTimeout);
        }
        write.cancellation = Some(send_cancel(transport, config, write.id)?);
        write.deadline = Instant::now().checked_add(config.close_timeout);
        Ok(())
    }

    // A materializing write returns credit without waiting for the caller.
    // Reads still return credit when their consumer advances.
    fn accept(
        &mut self,
        codec: Codec,
        reply: &[u8],
    ) -> Result<Option<(u64, usize)>, ConnectionError> {
        let envelope = data::decode_envelope(codec, reply)?;
        if envelope.id.is_empty() {
            return match StreamFrames::default().accept_envelope(codec, envelope, "")? {
                StreamFrame::Fatal(error) => Err(ConnectionError::FatalRequest(error)),
                _ => Err(data::invalid("missing shared query response ID")),
            };
        }
        let (id, wire_id) = parse_request_id(envelope.id)?;
        if self.status.as_ref().is_some_and(|status| status.id == id) {
            let result = match control::decode_reply(codec, wire_id, reply, control::status_end)
                .map_err(ConnectionError::InvalidControlReply)?
            {
                Completion::End(status) => Ok(status),
                Completion::Request(error) => Err(ConnectionError::Request(error).into()),
                Completion::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
            };
            self.status
                .take()
                .expect("completing a live commit status")
                .finish(result);
            return Ok(None);
        }
        if let Some(&target) = self.acknowledgements.get(&id) {
            let cancellation = self
                .lanes
                .get_mut(&target)
                .and_then(|lane| lane.cancellation.as_mut())
                .expect("cancel acknowledgement points to a live lane");
            cancellation.reply.accept_ack(codec, reply)?;
            return self.complete(target).map(|()| None);
        }

        if let Some(cancel) = self
            .write
            .as_mut()
            .and_then(|write| write.cancellation.as_mut())
            .filter(|cancel| cancel.id == id)
        {
            cancel.reply.accept_ack(codec, reply)?;
            self.complete_write();
            return Ok(None);
        }

        if let Some(write) = self.write.as_mut().filter(|write| write.id == id) {
            if write.terminal.is_some() {
                return Err(data::invalid("response after shared write completion"));
            }
            let result =
                match write
                    .frames
                    .accept_result_envelope(codec, envelope, reply.len(), true)?
                {
                    Reply::Credit => return Ok(Some((id, reply.len()))),
                    Reply::End(result) => {
                        if write.frames.exceeded_limit() {
                            Err(SharedWriteError::ResultLimit(Box::new(result)))
                        } else {
                            Ok(result)
                        }
                    }
                    Reply::Error(error) => Err(SharedWriteError::Request(error)),
                    Reply::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
                };
            write.terminal = Some(result);
            self.complete_write();
            return Ok(None);
        }

        let lane = self
            .lanes
            .get_mut(&id)
            .ok_or_else(|| data::invalid("unexpected shared query response ID"))?;
        if lane.terminal.is_some() {
            return Err(data::invalid("response after shared query completion"));
        }
        let terminal = match lane.frames.accept_envelope(codec, envelope, wire_id)? {
            StreamFrame::Header(columns) if lane.credit == Credit::Header => {
                lane.credit = Credit::Held(reply.len());
                return if lane.cancelled() {
                    Ok(None)
                } else {
                    deliver(&lane.output, Event::Header(columns, reply.len())).map(|()| None)
                };
            }
            StreamFrame::Row(row) if lane.credit == Credit::Row => {
                lane.credit = Credit::Held(reply.len());
                return if lane.cancelled() {
                    Ok(None)
                } else {
                    deliver(&lane.output, Event::Row(row, reply.len())).map(|()| None)
                };
            }
            StreamFrame::End(stats) => Ok(stats),
            StreamFrame::Error(error) => Err(ConnectionError::DataRequest(error).into()),
            _ => return Err(data::invalid("unexpected inline shared query frame")),
        };
        lane.terminal = Some(terminal);
        self.complete(id).map(|()| None)
    }

    fn complete_write(&mut self) {
        if self.write.as_ref().is_some_and(WriteLane::ready) {
            let write = self.write.take().expect("completing a live write");
            write.request.finish(
                write
                    .terminal
                    .expect("write completion has a terminal reply"),
            );
        }
    }

    fn complete(&mut self, id: u64) -> Result<(), ConnectionError> {
        let lane = &self.lanes[&id];
        if lane.terminal.is_none() {
            return Ok(());
        }
        if let Some(cancel) = &lane.cancellation {
            if !cancel.reply.acknowledged {
                return Ok(());
            }
            self.acknowledgements.remove(&cancel.id);
        }
        let lane = self.lanes.remove(&id).expect("completing a live lane");
        let terminal = lane.terminal.expect("completion has a terminal reply");
        // A task that sees the terminal can immediately open a replacement.
        drop(lane.permit);
        deliver(&lane.output, Event::Terminal(terminal))
    }
}

fn send_cancel(
    transport: &Transport,
    config: &DriverConfig,
    target: u64,
) -> Result<Cancellation, ConnectionError> {
    let id = allocate_id(&config.ids)?;
    let target = target.to_string();
    let wire_id = id.to_string();
    let frame = match config.codec {
        Codec::Json1 => data::encode_cancel(id, &target),
        Codec::G2Bin1 => {
            g2_request::string_control(&wire_id, "cancel", "target", &target, config.limit)
                .map_err(ConnectionError::DataEncode)?
        }
    };
    transport.send(frame)?;
    Ok(Cancellation {
        id,
        reply: CancelReply::new(wire_id),
    })
}

fn refund(
    transport: &Transport,
    config: &DriverConfig,
    id: u64,
    bytes: usize,
) -> Result<(), ConnectionError> {
    let sequence = allocate_id(&config.ids)?;
    let frame = match config.codec {
        Codec::Json1 => data::encode_credit(sequence, id, bytes),
        Codec::G2Bin1 => g2_request::credit(sequence, id, bytes, config.limit)
            .map_err(ConnectionError::DataEncode)?,
    };
    transport.send(frame)
}

fn parse_request_id(bytes: &[u8]) -> Result<(u64, &str), ConnectionError> {
    if matches!(bytes.first(), Some(b'1'..=b'9'))
        && let Ok(text) = std::str::from_utf8(bytes)
        && let Ok(id) = text.parse()
    {
        return Ok((id, text));
    }
    Err(data::invalid("invalid shared query response ID"))
}

fn deliver(output: &mpsc::Sender<Event>, event: Event) -> Result<(), ConnectionError> {
    match output.try_send(event) {
        Ok(()) | Err(TrySendError::Closed(_)) => Ok(()),
        Err(TrySendError::Full(_)) => Err(data::invalid("shared query inbox exceeded its credit")),
    }
}
