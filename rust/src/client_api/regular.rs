use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    task::{ready, Poll},
};

use super::{
    client_events::{ClientError, ClientRequest, ErrorKind, HostResponse},
    streaming::{
        ReassemblyBuffer, StreamError, WsStreamHandle, WsStreamSender, CHUNK_SIZE,
        MAX_CONCURRENT_STREAMS, MAX_TOTAL_CHUNKS,
    },
    Error, HostResult,
};
use futures::{stream::FuturesUnordered, Sink, SinkExt, Stream, StreamExt};
use tokio::{
    net::TcpStream,
    sync::mpsc::{self, error::SendError, OwnedPermit, Receiver, Sender},
};
use tokio_tungstenite::{
    tungstenite::{
        protocol::{frame::coding::CloseCode, CloseFrame},
        Message,
    },
    MaybeTlsStream, WebSocketStream,
};

type Connection = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A wait for room in the request channel.
type Reservation = Pin<
    Box<dyn Future<Output = Result<OwnedPermit<ClientRequest<'static>>, SendError<()>>> + Send>,
>;

/// How many responses the connection task holds for a caller that is not
/// reading them. At this limit it stops reading the socket, so a slow reader
/// still slows the node down.
///
/// While it is not reading, a caller waiting for the rest of a stream would wait
/// for ever. That takes this many other responses between the chunks of one
/// stream, and the node sends the chunks of a stream back to back.
const MAX_UNDELIVERED_RESPONSES: usize = 64;

/// The same limit by serialized size. It is checked before each read, so the
/// last response can go over it.
const MAX_UNDELIVERED_BYTES: usize = MAX_TOTAL_CHUNKS as usize * CHUNK_SIZE;

pub struct WebApi {
    request_tx: Sender<ClientRequest<'static>>,
    response_rx: Receiver<HostResult>,
    stream_rx: Receiver<WsStreamHandle>,
    /// How many responses have been taken from `response_rx`.
    responses_taken: u64,
    /// A stream taken from `stream_rx` while responses that the node sent before
    /// it were still to come. They go first.
    held_stream: Option<WsStreamHandle>,
    /// Requests accepted by the `Sink` side and not yet in `request_tx`.
    queue: VecDeque<ClientRequest<'static>>,
    /// The `Sink` side's wait for room in `request_tx`, if it is waiting. It can
    /// hold the channel's only slot, so anything else that sends on `request_tx`
    /// has to flush first, or it would wait for a slot that is never released.
    reservation: Option<Reservation>,
    pending_streams: FuturesUnordered<Pin<Box<dyn Future<Output = HostResult> + Send>>>,
}

impl Drop for WebApi {
    fn drop(&mut self) {
        let req = self.request_tx.clone();
        tokio::spawn(async move {
            let _ = req.send(ClientRequest::Close).await;
        });
    }
}

impl Stream for WebApi {
    type Item = HostResult;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        // Poll all pending stream assemblies concurrently.
        match self.pending_streams.poll_next_unpin(cx) {
            Poll::Ready(Some(result)) => return Poll::Ready(Some(result)),
            Poll::Ready(None) | Poll::Pending => {}
        }

        // Poll regular responses.
        //
        // A closed response channel is not terminal on its own: a
        // `WsStreamHandle` that `request_handler` queued before it ended can
        // still be waiting in `stream_rx`, and
        // assemblies may still be in flight. Returning `None` here discarded a
        // complete streamed response. Carry this poll's verdict down to the
        // stream arm instead, which ends the stream on the full joint
        // condition.
        //
        // The verdict has to come from THIS poll rather than a later
        // `is_closed()` check: that reports "every sender dropped", not
        // "drained", so between the two the handler could queue its final
        // result and drop both senders, and the stream would end with that
        // result still buffered. `Ready(None)` from `poll_recv` means closed
        // AND drained, observed atomically, and once closed nothing more can
        // arrive.
        let responses_finished = match self.response_rx.poll_recv(cx) {
            Poll::Ready(Some(result)) => {
                self.responses_taken += 1;
                return Poll::Ready(Some(result));
            }
            Poll::Ready(None) => true,
            Poll::Pending => false,
        };

        // Poll stream handles and spawn assembly as a pending future.
        let mut streams_finished = false;
        if self.held_stream.is_none() {
            match self.stream_rx.poll_recv(cx) {
                Poll::Ready(Some(handle)) => self.held_stream = Some(handle),
                Poll::Ready(None) => streams_finished = true,
                Poll::Pending => {}
            }
        }
        // A stream that is not due waits for a response, whose arrival wakes us.
        if let Some(handle) = self.take_due_stream(responses_finished) {
            let fut = Box::pin(async move {
                let complete = handle
                    .assemble()
                    .await
                    .map_err(|e| ClientError::from(format!("{e}")))?;
                let inner: HostResult = bincode::deserialize(&complete)
                    .map_err(|e| ClientError::from(format!("{e}")))?;
                inner
            });
            self.pending_streams.push(fut);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        // End the stream only when there is nothing left anywhere: no queued
        // handle, no assembly in flight, and no more responses coming. Without
        // the response conjunct a live connection whose response channel merely
        // happened to be empty would be reported as ended, which is what the
        // stream arm of `recv()` guards against. This is the only way the
        // stream can terminate, so every part of the condition matters.
        if streams_finished && responses_finished && self.pending_streams.is_empty() {
            return Poll::Ready(None);
        }
        Poll::Pending
    }
}

impl Sink<ClientRequest<'static>> for WebApi {
    type Error = ClientError;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        // Ready once the previous item is out of the queue. Flushing is what
        // moves it on and registers the waker; callers such as `feed` and
        // `forward` do not flush between items themselves.
        self.poll_flush(cx)
    }

    fn start_send(
        mut self: std::pin::Pin<&mut Self>,
        item: ClientRequest<'static>,
    ) -> Result<(), Self::Error> {
        self.queue.push_back(item);
        Ok(())
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        let this = &mut *self;
        while !this.queue.is_empty() {
            let reservation = this
                .reservation
                .get_or_insert_with(|| Box::pin(this.request_tx.clone().reserve_owned()));
            let permit = ready!(reservation.as_mut().poll(cx));
            this.reservation = None;
            let Ok(permit) = permit else {
                return Poll::Ready(Err(ErrorKind::ChannelClosed.into()));
            };
            if let Some(item) = this.queue.pop_front() {
                permit.send(item);
            }
        }
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        self.poll_flush(cx)
    }
}

impl WebApi {
    pub fn start(connection: Connection) -> Self {
        let (request_tx, request_rx) = mpsc::channel(1);
        let (response_tx, response_rx) = mpsc::channel(1);
        let (stream_tx, stream_rx) = mpsc::channel(MAX_CONCURRENT_STREAMS);
        tokio::spawn(request_handler(
            request_rx,
            response_tx,
            stream_tx,
            connection,
        ));
        Self {
            request_tx,
            response_rx,
            stream_rx,
            responses_taken: 0,
            held_stream: None,
            queue: VecDeque::new(),
            reservation: None,
            pending_streams: FuturesUnordered::new(),
        }
    }

    /// Build a `WebApi` directly over channel halves, so a test can drive
    /// `recv()` against a chosen channel state without a socket or a live
    /// request handler.
    #[cfg(test)]
    fn from_parts(
        request_tx: Sender<ClientRequest<'static>>,
        response_rx: Receiver<HostResult>,
        stream_rx: Receiver<WsStreamHandle>,
    ) -> Self {
        Self {
            request_tx,
            response_rx,
            stream_rx,
            responses_taken: 0,
            held_stream: None,
            queue: VecDeque::new(),
            reservation: None,
            pending_streams: FuturesUnordered::new(),
        }
    }

    /// Queue a request for the node.
    ///
    /// An error means that the connection has ended; [`recv()`](Self::recv)
    /// returns the reason.
    pub async fn send(&mut self, request: ClientRequest<'static>) -> Result<(), Error> {
        tracing::debug!(?request, "sending request");
        // Anything a cancelled `Sink` send left behind goes first.
        SinkExt::flush(self)
            .await
            .map_err(|e| Error::OtherError(e.into()))?;
        self.request_tx
            .send(request)
            .await
            .map_err(|_| ClientError::from(ErrorKind::ChannelClosed).into())
            .map_err(Error::OtherError)?;
        Ok(())
    }

    /// Receive the next host response.
    ///
    /// If the server sends a streamed response (StreamHeader + StreamChunks),
    /// this method transparently reassembles the full payload and returns the
    /// complete [`HostResponse`] — the caller does not need to handle streaming.
    ///
    /// For incremental consumption, use [`recv_stream()`](Self::recv_stream) instead.
    ///
    /// # Important
    ///
    /// `recv()` and [`recv_stream()`](Self::recv_stream) both consume from the
    /// internal stream channel. Calling both concurrently or alternating between
    /// them may cause responses to be delivered to the wrong consumer. Choose
    /// one consumption pattern per `WebApi` instance.
    ///
    /// A closed connection is reported as [`ErrorKind::ChannelClosed`] only once
    /// nothing is left to deliver. Anything the handler queued before shutting
    /// down is returned first, so the final error or response is not replaced by
    /// a generic channel error.
    ///
    /// # Cancel safety
    ///
    /// This method is **not** cancellation-safe. If the returned future is
    /// dropped while a streamed response is being reassembled, that response is
    /// lost. Do not use `recv()` directly as a `select!` branch that can be
    /// cancelled; drive it to completion, or use
    /// [`recv_stream()`](Self::recv_stream) and own the handle yourself.
    pub async fn recv(&mut self) -> HostResult {
        // Neither channel closing is terminal on its own. `request_handler`
        // closes the stream channel and then delivers its remaining responses
        // and its final `HostResult` on `response_tx`, so from the caller's side
        // a buffered response and the closure of the stream channel can be ready
        // at the same time. Treating whichever arm won as authoritative
        // discarded the other one's pending value: roughly half the time the
        // caller got a generic "comm channel between client/host closed"
        // instead of the real error the handler had just queued. Report a
        // closed connection only once BOTH channels are exhausted.
        //
        // Deliberately NOT `biased`. Prioritising the response arm would starve
        // the stream arm: `response_tx` has capacity 1, so a busy handler simply
        // stays one response ahead and the arm is ready on every call, leaving a
        // queued handle to buffer its whole payload in the unbounded chunk
        // channel while never being delivered. Both `None` branches below mean
        // neither polling order can LOSE a value, so ordering is not worth
        // paying that price for. Non-streamed responses that the node sent before
        // a stream are always returned before it (`held_stream`): many can be
        // unread, and a client that keeps the latest state must not end up with
        // an old one. Polling order does still decide whether a stream or a
        // response sent after it comes first, which `recv()` has never promised.
        //
        // Known residual, pre-existing and not addressed here: if a handle is
        // queued whose chunk sender already died, it assembles to
        // `StreamError::Truncated`, and when a real error is buffered at the
        // same time the random pick surfaces the truncation instead about half
        // the time. Ordering the arms would trade that narrow case for the
        // starvation above, which is the worse deal.
        //
        // `Stream::poll_next` does return responses first, so the two paths
        // differ here. That is pre-existing and bounded rather than endorsed:
        // once `stream_rx` fills, `try_send` falls back to transparent
        // reassembly, so starved handles cost memory but lose nothing. Worth
        // revisiting if the two paths are ever unified.
        loop {
            if let Some(handle) = self.take_due_stream(false) {
                return Self::assemble_stream(handle).await;
            }
            tokio::select! {
                res = self.response_rx.recv() => {
                    if let Some(res) = res {
                        self.responses_taken += 1;
                        return res;
                    }
                    let handle = self.recv_stream().await.map_err(|_| ErrorKind::ChannelClosed)?;
                    return Self::assemble_stream(handle).await;
                }
                handle = self.stream_rx.recv(), if self.held_stream.is_none() => {
                    if handle.is_some() {
                        self.held_stream = handle;
                        continue;
                    }
                    let res = self.response_rx.recv().await.ok_or(ErrorKind::ChannelClosed)?;
                    self.responses_taken += 1;
                    return res;
                }
            }
        }
    }

    /// Take the held stream if every response sent before it has been taken, or
    /// if no more responses can come.
    fn take_due_stream(&mut self, responses_finished: bool) -> Option<WsStreamHandle> {
        let held = self.held_stream.as_ref()?;
        if responses_finished || held.responses_before <= self.responses_taken {
            self.held_stream.take()
        } else {
            None
        }
    }

    /// Reassemble a streamed response into the complete [`HostResult`] the
    /// server sent.
    async fn assemble_stream(handle: WsStreamHandle) -> HostResult {
        let complete = handle
            .assemble()
            .await
            .map_err(|e| ClientError::from(format!("{e}")))?;
        let inner: HostResult =
            bincode::deserialize(&complete).map_err(|e| ClientError::from(format!("{e}")))?;
        inner
    }

    /// Receive the next streamed response as a [`WsStreamHandle`].
    ///
    /// Returns a handle for incremental consumption of a streamed response.
    /// Use [`WsStreamHandle::into_stream()`] for chunk-by-chunk processing or
    /// [`WsStreamHandle::assemble()`] to wait for the complete payload.
    ///
    /// Only returns when the server sends a `StreamHeader`; non-streamed
    /// responses are delivered through [`recv()`](Self::recv). It does not wait
    /// for those, so a stream can be returned before older unread responses.
    ///
    /// # Important
    ///
    /// `recv_stream()` and [`recv()`](Self::recv) both consume from the internal
    /// stream channel. See [`recv()`](Self::recv) for details.
    pub async fn recv_stream(&mut self) -> Result<WsStreamHandle, Error> {
        if let Some(handle) = self.held_stream.take() {
            return Ok(handle);
        }
        self.stream_rx.recv().await.ok_or(Error::ChannelClosed)
    }

    #[doc(hidden)]
    pub async fn disconnect(mut self, cause: impl Into<Cow<'static, str>>) {
        let _ = SinkExt::flush(&mut self).await;
        let _ = self
            .request_tx
            .send(ClientRequest::Disconnect {
                cause: Some(cause.into()),
            })
            .await;
    }
}

/// Responses read from the socket that the caller has not taken yet.
#[derive(Default)]
struct Undelivered {
    /// Each response with its serialized size.
    responses: VecDeque<(HostResult, usize)>,
    bytes: usize,
    /// How many responses were ever pushed.
    pushed: u64,
}

impl Undelivered {
    fn push(&mut self, response: HostResult, size: usize) {
        self.bytes += size;
        self.pushed += 1;
        self.responses.push_back((response, size));
    }

    fn pop(&mut self) -> Option<HostResult> {
        let (response, size) = self.responses.pop_front()?;
        self.bytes -= size;
        Some(response)
    }

    fn is_empty(&self) -> bool {
        self.responses.is_empty()
    }

    fn is_full(&self) -> bool {
        self.responses.len() >= MAX_UNDELIVERED_RESPONSES || self.bytes >= MAX_UNDELIVERED_BYTES
    }
}

/// The receiving half of the connection task's state.
struct Incoming {
    undelivered: Undelivered,
    stream_tx: Sender<WsStreamHandle>,
    stream_senders: HashMap<u32, WsStreamSender>,
    /// Streams whose handle is gone before their last chunk. Their remaining
    /// chunks are discarded; an entry goes away with the stream's last chunk.
    abandoned: HashSet<u32>,
    /// Streams without a `StreamHeader`.
    reassembly: ReassemblyBuffer,
}

impl Incoming {
    fn new(stream_tx: Sender<WsStreamHandle>) -> Self {
        Self {
            undelivered: Undelivered::default(),
            stream_tx,
            stream_senders: HashMap::new(),
            abandoned: HashSet::new(),
            reassembly: ReassemblyBuffer::new(),
        }
    }
}

async fn request_handler(
    mut request_rx: Receiver<ClientRequest<'static>>,
    response_tx: Sender<HostResult>,
    stream_tx: Sender<WsStreamHandle>,
    mut conn: Connection,
) {
    let mut incoming = Incoming::new(stream_tx);
    let mut next_stream_id: u32 = 0;

    // Never wait here for the caller to take a response: a caller that is in
    // `send()` would be blocked too, and would never get to `recv()`.
    let error = loop {
        tokio::select! {
            req = request_rx.recv() => {
                match process_request(&mut conn, req, &mut next_stream_id).await {
                    Ok(_) => continue,
                    Err(err) => break err,
                }
            }
            permit = response_tx.reserve(), if !incoming.undelivered.is_empty() => {
                match permit {
                    Ok(permit) => {
                        if let Some(response) = incoming.undelivered.pop() {
                            permit.send(response);
                        }
                    }
                    // The `WebApi` was dropped. Nobody wants these, but requests
                    // it sent before its final `Close` still have to go out.
                    Err(_) => incoming.undelivered = Undelivered::default(),
                }
            }
            res = conn.next(), if !incoming.undelivered.is_full() => {
                match process_response(&mut conn, res, &mut incoming).await {
                    Ok(_) => continue,
                    Err(err) => break err,
                }
            }
        }
    };
    tracing::debug!(?error, "request handler error");
    let error = match error {
        Error::ChannelClosed => ErrorKind::ChannelClosed.into(),
        Error::ConnectionClosed => ErrorKind::Disconnect.into(),
        other => ClientError::from(format!("{other}")),
    };
    // The sends below wait until the caller has read everything before them, so
    // first let go of whatever else the caller could be waiting for:
    // - `stream_senders`, or a stream cut off by the closed connection would
    //   never end and its `assemble()` would hang;
    // - `stream_tx`, or `recv_stream()` would hang;
    // - `request_rx`, or `send()` would hang once the request channel is full.
    //
    // `recv()` and `poll_next` treat one channel closing as "check the other",
    // so `stream_tx` may close before `response_tx`, but must not outlive it:
    // that would turn a `ChannelClosed` return into an indefinite wait. Do not
    // move either into a longer-lived task.
    let Incoming {
        mut undelivered,
        stream_tx,
        stream_senders,
        ..
    } = incoming;
    drop(stream_senders);
    drop(stream_tx);
    drop(request_rx);
    drop(conn);
    while let Some(response) = undelivered.pop() {
        if response_tx.send(response).await.is_err() {
            return;
        }
    }
    let _ = response_tx.send(Err(error)).await;
}

async fn process_request(
    conn: &mut Connection,
    req: Option<ClientRequest<'static>>,
    next_stream_id: &mut u32,
) -> Result<(), Error> {
    use super::streaming::{chunk_request, ensure_chunkable, CHUNK_THRESHOLD};

    let req = req.ok_or(Error::ChannelClosed)?;
    let msg = bincode::serialize(&req)
        .map_err(Into::into)
        .map_err(Error::OtherError)?;

    if msg.len() > CHUNK_THRESHOLD {
        // Fail fast if the payload would exceed the node's reassembly cap
        // (ReassemblyBuffer::receive_chunk rejects total > MAX_TOTAL_CHUNKS on the
        // first chunk). Refuse to send anything rather than streaming the whole
        // oversized payload just to have the node reject it.
        //
        // Returning `Err` here breaks the request_handler loop (`break err`),
        // which tears down the WebApi connection. That is intentional and
        // acceptable: an over-cap request is unsendable and out-of-spec (>64 MiB,
        // already above the 50 MiB MAX_STATE_SIZE), and the error is still
        // delivered to the caller via `recv()` before teardown. (The browser/wasm
        // path surfaces the same error to the JS caller without tearing down the
        // connection.) We deliberately do not thread `response_tx` through here to
        // report the error per-request; the extra plumbing isn't worth it for a
        // request that cannot be sent regardless.
        ensure_chunkable(msg.len()).map_err(|e| Error::OtherError(e.into()))?;
        let stream_id = *next_stream_id;
        *next_stream_id = next_stream_id.wrapping_add(1);
        let chunks = chunk_request(msg, stream_id);
        for chunk in chunks {
            let chunk_bytes = bincode::serialize(&chunk)
                .map_err(Into::into)
                .map_err(Error::OtherError)?;
            conn.send(Message::Binary(chunk_bytes.into())).await?;
        }
    } else {
        conn.send(Message::Binary(msg.into())).await?;
    }

    if let ClientRequest::Disconnect { cause } = req {
        conn.close(cause.map(|c| CloseFrame {
            code: CloseCode::Normal,
            reason: format!("{c}").into(),
        }))
        .await?;
        return Err(Error::ConnectionClosed);
    } else if let ClientRequest::Close = req {
        conn.close(None).await?;
        return Err(Error::ConnectionClosed);
    }
    Ok(())
}

async fn process_response(
    conn: &mut Connection,
    res: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    incoming: &mut Incoming,
) -> Result<(), Error> {
    let res = res.ok_or(Error::ConnectionClosed)??;
    match res {
        Message::Binary(binary) => handle_response_payload(&binary, incoming),
        Message::Text(text) => handle_response_payload(text.as_bytes(), incoming),
        Message::Ping(ping) => {
            conn.send(Message::Pong(ping)).await?;
            Ok(())
        }
        Message::Pong(_) => Ok(()),
        Message::Close(_) => Err(Error::ConnectionClosed),
        _ => Ok(()),
    }
}

fn handle_response_payload(bytes: &[u8], incoming: &mut Incoming) -> Result<(), Error> {
    let Incoming {
        undelivered,
        stream_tx,
        stream_senders,
        abandoned,
        reassembly,
    } = incoming;
    let response: HostResult = bincode::deserialize(bytes)?;
    match response {
        Ok(HostResponse::StreamHeader {
            stream_id,
            total_bytes,
            content,
        }) => {
            abandoned.remove(&stream_id);
            stream_senders.remove(&stream_id);
            let (mut handle, sender) = super::streaming::ws_stream_pair(content, total_bytes);
            handle.responses_before = undelivered.pushed;
            match stream_tx.try_send(handle) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Without a sender, its chunks go through ReassemblyBuffer.
                    tracing::warn!(
                        stream_id,
                        "stream_tx full, falling back to transparent reassembly"
                    );
                    return Ok(());
                }
                // The `WebApi` was dropped. Requests it sent before its final
                // `Close` still have to go out, so this must not end the task.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    abandoned.insert(stream_id);
                    return Ok(());
                }
            }
            // Cap open streams to prevent unbounded growth from abandoned
            // streams. Give up one whose handle is gone, if there is one.
            if stream_senders.len() >= MAX_CONCURRENT_STREAMS {
                let evict = stream_senders
                    .iter()
                    .find(|(_, sender)| sender.is_closed())
                    .or_else(|| stream_senders.iter().next())
                    .map(|(&id, _)| id);
                if let Some(id) = evict {
                    tracing::warn!(stream_id = id, "too many open streams, discarding one");
                    stream_senders.remove(&id);
                    abandoned.insert(id);
                }
            }
            stream_senders.insert(stream_id, sender);
            Ok(())
        }
        Ok(HostResponse::StreamChunk {
            stream_id,
            index,
            total,
            data,
        }) => {
            // If we have a sender for this stream_id, it was preceded by a StreamHeader
            // → route chunks to the WsStreamSender for app-level streaming.
            if let Some(sender) = stream_senders.get(&stream_id) {
                if let Err(e) = sender.send_chunk(data) {
                    tracing::debug!(stream_id, "stream handle dropped, discarding the rest: {e}");
                    stream_senders.remove(&stream_id);
                    if index + 1 != total {
                        abandoned.insert(stream_id);
                    }
                    return Ok(());
                }
                // Drop sender on last chunk so the handle's rx closes
                if index + 1 == total {
                    stream_senders.remove(&stream_id);
                }
                Ok(())
            } else if abandoned.contains(&stream_id) {
                if index + 1 == total {
                    abandoned.remove(&stream_id);
                }
                Ok(())
            } else {
                // No StreamHeader seen → transparent reassembly (backward compat)
                match reassembly.receive_chunk(stream_id, index, total, data) {
                    Ok(Some(complete)) => {
                        let inner: HostResult = bincode::deserialize(&complete)?;
                        undelivered.push(inner, complete.len());
                        Ok(())
                    }
                    Ok(None) => Ok(()),
                    // One response is lost, but the connection is fine.
                    Err(e @ StreamError::Expired { .. }) => {
                        undelivered.push(Err(ClientError::from(format!("{e}"))), 0);
                        Ok(())
                    }
                    Err(e) => Err(Error::OtherError(e.into())),
                }
            }
        }
        other => {
            undelivered.push(other, bytes.len());
            Ok(())
        }
    }
}

#[cfg(test)]
mod test {
    use crate::client_api::HostResponse;

    use super::*;
    use std::{net::Ipv4Addr, time::Duration};
    use tokio::net::TcpListener;

    /// Poll a future exactly once, without a runtime waking it.
    ///
    /// Lets a test assert that a future is still pending at a chosen point,
    /// instead of racing a concurrent task and depending on which branch a
    /// combinator happens to poll first.
    fn poll_once<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        fut.poll(&mut cx)
    }

    /// Bind to an OS-assigned port and return the listener + port.
    async fn bind_free_port() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0u16))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    struct Server {
        recv: bool,
        listener: TcpListener,
    }

    impl Server {
        async fn new(listener: TcpListener, recv: bool) -> Self {
            Server { recv, listener }
        }

        async fn listen(
            self,
            tx: tokio::sync::oneshot::Sender<()>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let (stream, _) =
                tokio::time::timeout(Duration::from_secs(5), self.listener.accept()).await??;
            let mut stream = tokio_tungstenite::accept_async(stream).await?;

            if !self.recv {
                let res: HostResult = Ok(HostResponse::Ok);
                let bytes = bincode::serialize(&res)?;
                stream.send(Message::Binary(bytes.into())).await?;
            }

            let Message::Binary(msg) = stream.next().await.ok_or_else(|| "no msg".to_owned())??
            else {
                return Err("wrong msg".to_owned().into());
            };

            let _req: ClientRequest = bincode::deserialize(&msg)?;
            tx.send(()).map_err(|_| "couldn't error".to_owned())?;
            Ok(())
        }
    }

    /// Build a serialized GetResponse payload of the given size and fill byte.
    fn build_test_payload(
        payload_size: usize,
        fill: u8,
    ) -> (Vec<u8>, crate::contract_interface::ContractKey) {
        use crate::contract_interface::{ContractCode, ContractKey, WrappedState};
        use crate::parameters::Parameters;

        let state = WrappedState::new(vec![fill; payload_size]);
        let code = ContractCode::from(vec![1, 2, 3]);
        let key = ContractKey::from_params_and_code(Parameters::from(vec![]), &code);
        let res: HostResult = Ok(HostResponse::ContractResponse(
            crate::client_api::ContractResponse::GetResponse {
                key,
                contract: None,
                state,
            },
        ));
        (bincode::serialize(&res).unwrap(), key)
    }

    /// Accept a WS connection and send chunks (optionally preceded by a StreamHeader).
    async fn serve_chunked_response(
        listener: TcpListener,
        payload_size: usize,
        fill: u8,
        send_header: bool,
        tx: tokio::sync::oneshot::Sender<()>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::client_api::streaming;

        let (tcp_stream, _) =
            tokio::time::timeout(Duration::from_secs(5), listener.accept()).await??;
        let mut stream = tokio_tungstenite::accept_async(tcp_stream).await?;

        let (serialized, key) = build_test_payload(payload_size, fill);
        let stream_id = 0u32;

        if send_header {
            use crate::client_api::client_events::StreamContent;
            let header: HostResult = Ok(HostResponse::StreamHeader {
                stream_id,
                total_bytes: serialized.len() as u64,
                content: StreamContent::GetResponse {
                    key,
                    includes_contract: false,
                },
            });
            let header_bytes = bincode::serialize(&header)?;
            stream.send(Message::Binary(header_bytes.into())).await?;
        }

        let chunks = streaming::chunk_response(serialized, stream_id);
        assert!(chunks.len() > 1, "payload should produce multiple chunks");
        for chunk in chunks {
            let chunk_result: HostResult = Ok(chunk);
            let chunk_bytes = bincode::serialize(&chunk_result)?;
            stream.send(Message::Binary(chunk_bytes.into())).await?;
        }

        let msg = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
        drop(msg);
        tx.send(()).map_err(|_| "signal failed".to_owned())?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_recv_chunked() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::client_api::ContractResponse;

        let payload_size = 600 * 1024;
        let (listener, port) = bind_free_port().await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_result = tokio::task::spawn(serve_chunked_response(
            listener,
            payload_size,
            0xAB,
            false,
            tx,
        ));
        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        let response = client.recv().await?;
        match response {
            HostResponse::ContractResponse(ContractResponse::GetResponse { state, .. }) => {
                assert_eq!(state.size(), payload_size);
                assert!(state.as_ref().iter().all(|&b| b == 0xAB));
            }
            other => panic!("expected GetResponse, got {other:?}"),
        }

        client
            .send(ClientRequest::Disconnect { cause: None })
            .await?;
        tokio::time::timeout(Duration::from_secs(5), rx).await??;
        tokio::time::timeout(Duration::from_secs(5), server_result).await???;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_recv_stream_header() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::client_api::ContractResponse;

        let payload_size = 600 * 1024;
        let (listener, port) = bind_free_port().await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_result = tokio::task::spawn(serve_chunked_response(
            listener,
            payload_size,
            0xCD,
            true,
            tx,
        ));
        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        // Use recv_stream() to get the handle
        let handle = client.recv_stream().await.unwrap();
        assert!(handle.total_bytes() >= payload_size as u64);

        // Assemble and verify
        let complete = handle.assemble().await.unwrap();
        let inner: HostResult = bincode::deserialize(&complete)?;
        match inner? {
            HostResponse::ContractResponse(ContractResponse::GetResponse { state, .. }) => {
                assert_eq!(state.size(), payload_size);
                assert!(state.as_ref().iter().all(|&b| b == 0xCD));
            }
            other => panic!("expected GetResponse, got {other:?}"),
        }

        client
            .send(ClientRequest::Disconnect { cause: None })
            .await?;
        tokio::time::timeout(Duration::from_secs(5), rx).await??;
        tokio::time::timeout(Duration::from_secs(5), server_result).await???;
        Ok(())
    }

    /// Tests that recv() transparently assembles StreamHeader+StreamChunk flows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_recv_transparent_stream_header(
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::client_api::ContractResponse;

        let payload_size = 600 * 1024;
        let (listener, port) = bind_free_port().await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_result = tokio::task::spawn(serve_chunked_response(
            listener,
            payload_size,
            0xCD,
            true,
            tx,
        ));
        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        // Use recv() which should auto-assemble the stream
        let response = client.recv().await?;
        match response {
            HostResponse::ContractResponse(ContractResponse::GetResponse { state, .. }) => {
                assert_eq!(state.size(), payload_size);
                assert!(state.as_ref().iter().all(|&b| b == 0xCD));
            }
            other => panic!("expected GetResponse, got {other:?}"),
        }

        client
            .send(ClientRequest::Disconnect { cause: None })
            .await?;
        tokio::time::timeout(Duration::from_secs(5), rx).await??;
        tokio::time::timeout(Duration::from_secs(5), server_result).await???;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_send() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (listener, port) = bind_free_port().await;
        let server = Server::new(listener, true).await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_result = tokio::task::spawn(server.listen(tx));
        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        client
            .send(ClientRequest::Disconnect { cause: None })
            .await?;
        tokio::time::timeout(Duration::from_secs(5), rx).await??;
        tokio::time::timeout(Duration::from_secs(5), server_result).await???;
        Ok(())
    }

    /// Regression test pinning the send-path chunk-limit guard in
    /// `process_request`. An oversized request (serialized length above the
    /// 64 MiB `MAX_TOTAL_CHUNKS * CHUNK_SIZE` cap) must be rejected locally with a
    /// `TotalChunksTooLarge` error *before* any chunk is streamed.
    ///
    /// Acceptance criterion: if the `ensure_chunkable(...)` call is removed from
    /// `process_request`, the client instead streams the whole payload and the
    /// delivered error no longer mentions "exceeds maximum", so this test fails.
    /// (Verified by temporarily removing the guard.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_send_oversized_rejected_before_streaming(
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::client_api::streaming::{CHUNK_SIZE, MAX_TOTAL_CHUNKS};
        use crate::client_api::ContractRequest;
        use crate::prelude::{
            ContractCode, ContractContainer, ContractWasmAPIVersion, Parameters, RelatedContracts,
            WrappedContract, WrappedState,
        };
        use std::sync::Arc;

        let (listener, port) = bind_free_port().await;
        // The server only completes the WS handshake, then drains anything the
        // client sends until the client disconnects or a short idle window
        // elapses, then drops. With the guard present the client sends nothing (it
        // fails locally); if the guard were removed it would stream ~64 MiB of
        // chunks, which this drain loop absorbs so the send path can't deadlock.
        let server = tokio::task::spawn(async move {
            let (tcp, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("accept timed out")
                .expect("accept failed");
            let mut ws = tokio_tungstenite::accept_async(tcp)
                .await
                .expect("ws handshake failed");
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(Ok(_)) = ws.next().await {}
            })
            .await;
        });

        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        // A Put whose state is one byte over the 64 MiB (256 * 256 KiB) chunk cap;
        // serialization overhead only makes it larger, so it needs more than
        // MAX_TOTAL_CHUNKS chunks. This is the single deliberate ~64 MiB alloc.
        let oversized_state = MAX_TOTAL_CHUNKS as usize * CHUNK_SIZE + 1;
        let code = Arc::new(ContractCode::from(vec![1, 2, 3]));
        let contract = ContractContainer::Wasm(ContractWasmAPIVersion::V1(WrappedContract::new(
            code,
            Parameters::from(Vec::new()),
        )));
        let request = ClientRequest::ContractOp(ContractRequest::Put {
            contract,
            state: WrappedState::new(vec![0u8; oversized_state]),
            related_contracts: RelatedContracts::new(),
            subscribe: false,
            blocking_subscribe: false,
        });

        client.send(request).await?;
        let err = client
            .recv()
            .await
            .expect_err("oversized request must be rejected, not streamed");
        let msg = format!("{err}");
        assert!(
            msg.contains("exceeds maximum"),
            "expected a TotalChunksTooLarge error from the send-path guard, got: {msg}"
        );

        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        Ok(())
    }

    /// `recv()` must not throw away a delivered response because the *other*
    /// internal channel closed first.
    ///
    /// `request_handler` sends its final `HostResult` on `response_tx` and only
    /// then returns, dropping both senders. Whenever the caller is scheduled
    /// after the handler has finished (the normal case on a loaded machine)
    /// both arms of `recv()`'s `select!` are ready at once. The old code treated
    /// a closed `stream_rx` as terminal, so `select!`'s random pick discarded
    /// the real error sitting in `response_rx` about half the time. That is what
    /// made `test_send_oversized_rejected_before_streaming` fail 6 runs in 25 of
    /// the full suite under load, reporting "comm channel between client/host
    /// closed" in place of the guard's own message.
    ///
    /// This reproduces that interleaving directly rather than racing for it:
    /// the response is buffered and both senders are dropped *before* `recv()`
    /// is called, so the failing state is set up deterministically. The loop
    /// keeps the pin sharp against a partial revert that restores the random
    /// pick: one iteration would catch that only half the time, 200 make a
    /// false pass a 2^-200 event.
    #[tokio::test]
    async fn recv_delivers_buffered_response_when_stream_channel_closes_first() {
        for i in 0..200 {
            let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
            let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
            let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);

            // Exactly the shutdown ordering `request_handler` performs: deliver
            // the final result, then drop the senders on task exit.
            response_tx
                .send(Err(ClientError::from(
                    "request exceeds maximum".to_string(),
                )))
                .await
                .expect("buffering the response must succeed");
            drop(response_tx);
            drop(stream_tx);

            let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
            let err = client
                .recv()
                .await
                .expect_err("the buffered error must be delivered");
            assert!(
                format!("{err}").contains("request exceeds maximum"),
                "iteration {i}: recv() discarded the buffered response and reported a closed \
                 channel instead, got: {err}"
            );
        }
    }

    /// The mirror case: a stream handle queued before shutdown must survive the
    /// response channel closing and draining first.
    ///
    /// This is the other half of the fix, and the more valuable half: what is
    /// recovered here is a complete streamed *success* response, not just an
    /// error string. It is also the only test that reaches the response arm's
    /// `None` branch, since the test above always leaves a response buffered.
    /// Without it, replacing that branch with the old terminal `ChannelClosed`
    /// leaves the whole suite green.
    ///
    /// Reachable in production: `handle_response_payload` queues a handle on
    /// `stream_tx` when a `StreamHeader` arrives, and the connection can then
    /// close before the caller has consumed it.
    ///
    /// Looped for the same reason as the test above: both arms are ready here,
    /// so a single iteration would only take the response arm (the one being
    /// pinned) about half the time.
    #[tokio::test]
    async fn recv_delivers_queued_stream_after_response_channel_closes() {
        for i in 0..200 {
            let (handle, sender) = queued_stream("streamed payload");
            drop(sender);

            let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
            let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
            let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
            stream_tx
                .send(handle)
                .await
                .expect("queueing the handle must succeed");
            // The response channel closes empty while the handle is still queued.
            drop(response_tx);
            drop(stream_tx);

            let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
            let err = client
                .recv()
                .await
                .expect_err("the queued stream must be assembled and delivered");
            assert!(
                format!("{err}").contains("streamed payload"),
                "iteration {i}: recv() discarded the queued stream handle and reported a \
                 closed channel instead, got: {err}"
            );
        }
    }

    /// Build a complete, ready-to-assemble stream handle carrying `marker`.
    ///
    /// Mirrors what `handle_response_payload` produces: a handle from
    /// `ws_stream_pair` whose chunks encode a `HostResult`. The caller drops the
    /// returned sender to close the stream.
    fn queued_stream(
        marker: &str,
    ) -> (WsStreamHandle, crate::client_api::streaming::WsStreamSender) {
        use crate::client_api::client_events::StreamContent;
        use crate::client_api::streaming::ws_stream_pair;

        let payload: HostResult = Err(ClientError::from(marker.to_string()));
        let encoded = bincode::serialize(&payload).expect("serialize the streamed HostResult");
        let (handle, sender) = ws_stream_pair(StreamContent::Raw, encoded.len() as u64);
        sender
            .send_chunk(encoded.into())
            .expect("feeding the stream must succeed");
        (handle, sender)
    }

    /// The same precedence, through the other public consumption path.
    ///
    /// `WebApi` is also a [`Stream`], and `poll_next` had its own copy of the
    /// bug: it returned `Poll::Ready(None)` the moment `response_rx` closed,
    /// without checking whether a handle was still queued in `stream_rx` or an
    /// assembly was still in flight. There it was deterministic rather than a
    /// 50/50 race, so it discarded a complete streamed response every time.
    #[tokio::test]
    async fn poll_next_delivers_queued_stream_after_response_channel_closes() {
        let (handle, sender) = queued_stream("streamed payload");
        drop(sender);

        let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
        let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
        let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
        stream_tx
            .send(handle)
            .await
            .expect("queueing the handle must succeed");
        drop(response_tx);
        drop(stream_tx);

        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
        let item = client
            .next()
            .await
            .expect("the stream must yield the queued response, not end");
        let err = item.expect_err("the streamed payload is an Err in this fixture");
        assert!(
            format!("{err}").contains("streamed payload"),
            "poll_next ended the stream and discarded the queued handle, got: {err}"
        );
    }

    /// A closed stream channel must not end a still-live connection.
    ///
    /// This pins the stream arm's `None` branch: "the stream side is finished"
    /// has to mean "keep waiting for responses", not "report the connection
    /// closed", because the response channel is still open and about to
    /// deliver. Reporting `ChannelClosed` here would drop a healthy connection.
    ///
    /// The first poll is driven explicitly rather than racing a concurrent
    /// sender, so the pin does not depend on which branch a `join!` happens to
    /// poll first: `recv()` must still be pending at a point where the reverted
    /// code would already have returned.
    #[tokio::test]
    async fn recv_keeps_waiting_for_responses_after_the_stream_channel_closes() {
        let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
        let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
        let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
        // The stream side is done; the response side is still open and empty.
        drop(stream_tx);

        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
        let mut receiving = std::pin::pin!(client.recv());
        assert!(
            poll_once(receiving.as_mut()).is_pending(),
            "recv() gave up on a live response channel because the stream channel closed"
        );

        response_tx
            .send(Err(ClientError::from("late response".to_string())))
            .await
            .expect("sending the late response must succeed");

        // Bounded so a regression that never resolves fails the test instead of
        // hanging the suite.
        let err = tokio::time::timeout(Duration::from_secs(5), receiving)
            .await
            .expect("recv() must resolve once the response is queued")
            .expect_err("the late response is an Err in this fixture");
        assert!(
            format!("{err}").contains("late response"),
            "recv() did not deliver the response that arrived after the stream channel \
             closed, got: {err}"
        );
    }

    /// The `Stream` counterpart of the two tests above: `poll_next` must not end
    /// the stream while the response channel is still live, and must end it once
    /// nothing is left anywhere.
    ///
    /// This pins both halves of `poll_next`'s terminal condition, which the
    /// fall-through above made the only way the stream can ever finish. Getting
    /// it wrong in one direction hangs a consumer's `while let Some(_)` loop
    /// forever; in the other it silently truncates a live connection.
    #[tokio::test]
    async fn poll_next_ends_only_when_nothing_is_left_anywhere() {
        let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
        let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
        let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
        drop(stream_tx);

        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
        {
            let mut next = std::pin::pin!(client.next());
            assert!(
                poll_once(next.as_mut()).is_pending(),
                "the stream ended while the response channel was still open"
            );
        }

        // Now nothing can arrive from either side. Bounded for the same reason:
        // the failure mode this guards against is a stream that never ends.
        drop(response_tx);
        let ended = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("the stream must end rather than hang");
        assert!(
            ended.is_none(),
            "the stream must end once both channels are closed and drained"
        );
    }

    /// An assembly still in flight also keeps the stream alive.
    ///
    /// Pins the `pending_streams.is_empty()` half of the terminal condition.
    /// The other `poll_next` tests all queue a handle whose payload is already
    /// complete, so their assemblies finish on the first poll and never leave
    /// anything pending for the guard to see.
    #[tokio::test]
    async fn poll_next_waits_for_an_assembly_still_in_flight() {
        // Keep the chunk sender alive, so the payload is incomplete and the
        // assembly cannot finish yet.
        let (handle, sender) = queued_stream("streamed payload");

        let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
        let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
        let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
        stream_tx
            .send(handle)
            .await
            .expect("queueing the handle must succeed");
        drop(response_tx);
        drop(stream_tx);

        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
        {
            // Two polls: the first moves the handle into `pending_streams`, the
            // second finds every channel closed with the assembly unfinished.
            let mut next = std::pin::pin!(client.next());
            assert!(
                poll_once(next.as_mut()).is_pending(),
                "the first poll only moves the handle into pending_streams"
            );
            assert!(
                poll_once(next.as_mut()).is_pending(),
                "the stream ended while an assembly was still in flight"
            );
        }

        // Completing the stream lets it drain normally.
        drop(sender);
        let item = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("the stream must resolve once the assembly can finish")
            .expect("the assembled response must be delivered");
        let err = item.expect_err("the streamed payload is an Err in this fixture");
        assert!(
            format!("{err}").contains("streamed payload"),
            "the in-flight assembly was dropped instead of delivered, got: {err}"
        );
    }

    /// `ChannelClosed` is still what a caller gets once genuinely nothing is
    /// left to deliver, so the tests above cannot be satisfied by never
    /// reporting a closed connection at all.
    #[tokio::test]
    async fn recv_reports_closed_only_when_both_channels_are_exhausted() {
        let (request_tx, _request_rx) = mpsc::channel::<ClientRequest<'static>>(1);
        let (response_tx, response_rx) = mpsc::channel::<HostResult>(1);
        let (stream_tx, stream_rx) = mpsc::channel::<WsStreamHandle>(1);
        drop(response_tx);
        drop(stream_tx);

        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);
        let err = client
            .recv()
            .await
            .expect_err("both channels closed and empty must surface as ChannelClosed");
        assert!(
            format!("{err}").contains("comm channel between client/host closed"),
            "expected the channel-closed error once nothing is left to deliver, got: {err}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_recv() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (listener, port) = bind_free_port().await;
        let server = Server::new(listener, false).await;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_result = tokio::task::spawn(server.listen(tx));
        let (ws_conn, _) =
            tokio_tungstenite::connect_async(format!("ws://localhost:{port}/")).await?;
        let mut client = WebApi::start(ws_conn);

        let _res = client.recv().await;
        client
            .send(ClientRequest::Disconnect { cause: None })
            .await?;
        tokio::time::timeout(Duration::from_secs(5), rx).await??;
        tokio::time::timeout(Duration::from_secs(5), server_result).await???;
        Ok(())
    }

    /// Limit on any single wait below, so that a hang fails the test.
    const WAIT: Duration = Duration::from_secs(5);

    async fn within<F: Future>(what: &str, fut: F) -> F::Output {
        tokio::time::timeout(WAIT, fut)
            .await
            .unwrap_or_else(|_| panic!("{what} hung"))
    }

    /// A started client and the node's end of its WebSocket.
    async fn connected_client() -> (WebApi, WebSocketStream<TcpStream>) {
        let (listener, port) = bind_free_port().await;
        let url = format!("ws://localhost:{port}/");
        let (client, node) = tokio::join!(tokio_tungstenite::connect_async(url), async {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap()
        });
        (WebApi::start(client.unwrap().0), node)
    }

    async fn node_sends(node: &mut WebSocketStream<TcpStream>, response: HostResult) {
        let bytes = bincode::serialize(&response).unwrap();
        within("the node's send", node.send(Message::Binary(bytes.into())))
            .await
            .unwrap();
    }

    async fn node_receives(node: &mut WebSocketStream<TcpStream>) -> ClientRequest<'static> {
        match within("the node's receive", node.next()).await {
            Some(Ok(Message::Binary(bytes))) => bincode::deserialize::<ClientRequest>(&bytes)
                .unwrap()
                .into_owned(),
            other => panic!("expected a request, got {other:?}"),
        }
    }

    /// A response the tests can tell apart from the others.
    fn numbered(n: usize) -> HostResult {
        Err(ClientError::from(format!("response {n}.")))
    }

    fn assert_numbered(response: HostResult, n: usize) {
        let err = response.expect_err("numbered responses are errors");
        assert!(
            format!("{err}").contains(&format!("response {n}.")),
            "expected response {n}, got: {err}"
        );
    }

    fn request(n: usize) -> ClientRequest<'static> {
        ClientRequest::Authenticate {
            token: n.to_string(),
        }
    }

    fn assert_request(req: ClientRequest<'static>, n: usize) {
        match req {
            ClientRequest::Authenticate { token } => assert_eq!(token, n.to_string()),
            other => panic!("expected request {n}, got {other:?}"),
        }
    }

    fn header(stream_id: u32, total_bytes: u64) -> HostResult {
        Ok(HostResponse::StreamHeader {
            stream_id,
            total_bytes,
            content: crate::client_api::client_events::StreamContent::Raw,
        })
    }

    fn stream_chunk(stream_id: u32, index: u32, total: u32) -> HostResult {
        Ok(HostResponse::StreamChunk {
            stream_id,
            index,
            total,
            data: bytes::Bytes::from_static(&[0xFF; 10]),
        })
    }

    /// Give the connection task time to read what the node has sent.
    async fn let_client_read() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    #[tokio::test]
    async fn unread_responses_do_not_block_send() {
        let (mut client, mut node) = connected_client().await;
        for n in 0..4 {
            node_sends(&mut node, numbered(n)).await;
        }
        let_client_read().await;

        for n in 0..4 {
            within("send()", client.send(request(n))).await.unwrap();
        }
        for n in 0..4 {
            assert_request(node_receives(&mut node).await, n);
        }
        for n in 0..4 {
            assert_numbered(within("recv()", client.recv()).await, n);
        }
    }

    /// Reading resumes after the undelivered-response limit stopped it.
    #[tokio::test]
    async fn a_slow_reader_gets_every_response_in_order() {
        let (mut client, mut node) = connected_client().await;
        let count = MAX_UNDELIVERED_RESPONSES * 3;
        for n in 0..count {
            node_sends(&mut node, numbered(n)).await;
        }
        let_client_read().await;
        for n in 0..count {
            assert_numbered(within("recv()", client.recv()).await, n);
        }
    }

    #[test]
    fn undelivered_responses_are_limited_by_count_and_size() {
        let mut undelivered = Undelivered::default();
        for n in 0..MAX_UNDELIVERED_RESPONSES {
            assert!(!undelivered.is_full());
            undelivered.push(numbered(n), 1);
        }
        assert!(undelivered.is_full());
        assert_numbered(undelivered.pop().unwrap(), 0);
        assert!(!undelivered.is_full());

        let mut undelivered = Undelivered::default();
        undelivered.push(numbered(0), MAX_UNDELIVERED_BYTES);
        assert!(undelivered.is_full());
        undelivered.pop();
        assert!(!undelivered.is_full());
    }

    /// The connection closes in the middle of a stream while the caller has
    /// unread responses. Nothing the caller can wait for may hang, and the
    /// responses and the reason still arrive.
    #[tokio::test]
    async fn close_mid_stream_with_unread_responses_hangs_nothing() {
        let (mut client, mut node) = connected_client().await;
        for n in 0..3 {
            node_sends(&mut node, numbered(n)).await;
        }
        node_sends(&mut node, header(0, 20)).await;
        node_sends(&mut node, stream_chunk(0, 0, 2)).await;
        node.close(None).await.unwrap();
        let_client_read().await;

        let handle = within("recv_stream()", client.recv_stream()).await.unwrap();
        let err = within("assemble()", handle.assemble()).await.unwrap_err();
        assert!(matches!(err, StreamError::Truncated { .. }), "got {err}");
        assert!(within("recv_stream()", client.recv_stream()).await.is_err());
        for n in 0..3 {
            assert!(within("send()", client.send(request(n))).await.is_err());
        }

        for n in 0..3 {
            assert_numbered(within("recv()", client.recv()).await, n);
        }
        let reason = within("recv()", client.recv()).await.unwrap_err();
        assert!(
            matches!(reason.kind(), ErrorKind::Disconnect),
            "got {reason}"
        );
        let closed = within("recv()", client.recv()).await.unwrap_err();
        assert!(
            matches!(closed.kind(), ErrorKind::ChannelClosed),
            "got {closed}"
        );
    }

    /// Responses 0 to 9, then response 10 as a stream.
    async fn node_sends_ten_and_a_stream(node: &mut WebSocketStream<TcpStream>) {
        for n in 0..10 {
            node_sends(node, numbered(n)).await;
        }
        let data = bincode::serialize(&numbered(10)).unwrap();
        node_sends(node, header(0, data.len() as u64)).await;
        let chunk = HostResponse::StreamChunk {
            stream_id: 0,
            index: 0,
            total: 1,
            data: data.into(),
        };
        node_sends(node, Ok(chunk)).await;
        let_client_read().await;
    }

    /// A streamed response must not overtake older unread ones, or a client that
    /// keeps the latest state ends up with an old one.
    #[tokio::test]
    async fn recv_returns_a_stream_after_the_responses_before_it() {
        let (mut client, mut node) = connected_client().await;
        node_sends_ten_and_a_stream(&mut node).await;
        for n in 0..=10 {
            assert_numbered(within("recv()", client.recv()).await, n);
        }
    }

    #[tokio::test]
    async fn poll_next_returns_a_stream_after_the_responses_before_it() {
        // Several rounds: whether a stream can overtake depends on timing.
        for _ in 0..5 {
            let (mut client, mut node) = connected_client().await;
            node_sends_ten_and_a_stream(&mut node).await;
            for n in 0..=10 {
                assert_numbered(within("next()", client.next()).await.unwrap(), n);
            }
        }
    }

    /// `recv_stream()` skips unread responses, also for a stream that `recv()`
    /// has already set aside.
    #[tokio::test]
    async fn recv_stream_does_not_wait_for_unread_responses() {
        let (mut client, mut node) = connected_client().await;
        node_sends_ten_and_a_stream(&mut node).await;
        while client.held_stream.is_none() {
            within("recv()", client.recv()).await.unwrap_err();
        }
        within("recv_stream()", client.recv_stream()).await.unwrap();
    }

    /// At the limit the client stops reading the socket, so that a slow reader
    /// slows the node down. Taking one response starts it again.
    #[tokio::test]
    async fn the_socket_is_not_read_while_too_many_responses_are_unread() {
        let (mut client, mut node) = connected_client().await;
        // One more than the limit, for the slot in the response channel.
        for n in 0..=MAX_UNDELIVERED_RESPONSES {
            node_sends(&mut node, numbered(n)).await;
        }
        node_sends(&mut node, header(0, 20)).await;
        let early = tokio::time::timeout(Duration::from_millis(300), client.recv_stream()).await;
        assert!(early.is_err(), "the client read past the limit");
        assert_numbered(within("recv()", client.recv()).await, 0);
        within("recv_stream()", client.recv_stream()).await.unwrap();
    }

    #[tokio::test]
    async fn dropped_stream_handles_do_not_close_the_connection() {
        let (mut client, mut node) = connected_client().await;
        for id in 0..MAX_CONCURRENT_STREAMS as u32 + 1 {
            node_sends(&mut node, header(id, 30)).await;
            drop(within("recv_stream()", client.recv_stream()).await.unwrap());
            // One chunk short, so that the streams would pile up.
            for index in 0..2 {
                node_sends(&mut node, stream_chunk(id, index, 4)).await;
            }
        }
        node_sends(&mut node, numbered(7)).await;
        assert_numbered(within("recv()", client.recv()).await, 7);
    }

    /// With one stream too many open, one is cut off. Its remaining chunks must
    /// not be taken for a response of their own.
    #[tokio::test]
    async fn a_stream_cut_off_by_the_limit_does_not_close_the_connection() {
        let (mut client, mut node) = connected_client().await;
        let count = MAX_CONCURRENT_STREAMS as u32 + 1;
        let mut handles = Vec::new();
        for id in 0..count {
            node_sends(&mut node, header(id, 20)).await;
            handles.push(within("recv_stream()", client.recv_stream()).await.unwrap());
        }
        for id in 0..count {
            for index in 0..2 {
                node_sends(&mut node, stream_chunk(id, index, 2)).await;
            }
        }
        node_sends(&mut node, numbered(7)).await;
        assert_numbered(within("recv()", client.recv()).await, 7);

        let mut complete = 0;
        for handle in handles {
            match within("assemble()", handle.assemble()).await {
                Ok(data) => {
                    assert_eq!(data.len(), 20);
                    complete += 1;
                }
                Err(e) => assert!(matches!(e, StreamError::Truncated { .. }), "got {e}"),
            }
        }
        assert_eq!(complete, MAX_CONCURRENT_STREAMS);
    }

    /// At the stream limit, a stream nobody listens to is given up first.
    #[tokio::test]
    async fn the_stream_limit_spares_streams_in_use() {
        let (mut client, mut node) = connected_client().await;
        let count = MAX_CONCURRENT_STREAMS as u32 + 1;
        let mut handles = Vec::new();
        for id in 0..count {
            node_sends(&mut node, header(id, 10)).await;
            let handle = within("recv_stream()", client.recv_stream()).await.unwrap();
            if id != 3 {
                handles.push(handle);
            }
        }
        for id in 0..count {
            node_sends(&mut node, stream_chunk(id, 0, 1)).await;
        }
        for handle in handles {
            within("assemble()", handle.assemble()).await.unwrap();
        }
    }

    /// A stream that falls back to reassembly needs no sender, so it must not
    /// cost another stream its own.
    #[test]
    fn a_stream_that_falls_back_to_reassembly_evicts_nothing() {
        let (stream_tx, _stream_rx) = mpsc::channel(MAX_CONCURRENT_STREAMS);
        let mut incoming = Incoming::new(stream_tx);
        for id in 0..=MAX_CONCURRENT_STREAMS as u32 {
            let header = bincode::serialize(&header(id, 20)).unwrap();
            handle_response_payload(&header, &mut incoming).unwrap();
        }
        assert_eq!(incoming.stream_senders.len(), MAX_CONCURRENT_STREAMS);
        assert!(incoming.abandoned.is_empty());
    }

    /// A stream that begins after the `WebApi` was dropped must not end the
    /// task, which may still have requests to send.
    #[test]
    fn a_stream_for_a_dropped_client_is_discarded() {
        let (stream_tx, stream_rx) = mpsc::channel(1);
        drop(stream_rx);
        let mut incoming = Incoming::new(stream_tx);
        for response in [header(1, 20), stream_chunk(1, 0, 2), stream_chunk(1, 1, 2)] {
            handle_response_payload(&bincode::serialize(&response).unwrap(), &mut incoming)
                .unwrap();
        }
        assert!(incoming.abandoned.is_empty());
        assert!(incoming.undelivered.is_empty());
    }

    #[test]
    fn abandoned_streams_are_forgotten_after_their_last_chunk() {
        let (stream_tx, mut stream_rx) = mpsc::channel(1);
        let mut incoming = Incoming::new(stream_tx);
        let mut handle = |r: HostResult| {
            handle_response_payload(&bincode::serialize(&r).unwrap(), &mut incoming)
        };
        handle(header(5, 30)).unwrap();
        drop(stream_rx.try_recv().unwrap());
        for index in 0..3 {
            handle(stream_chunk(5, index, 3)).unwrap();
        }
        assert!(incoming.abandoned.is_empty());
        assert!(incoming.stream_senders.is_empty());
        assert!(incoming.undelivered.is_empty());
    }

    /// An expired transfer is reported as one failed response, and the
    /// connection stays open.
    #[test]
    fn an_expired_stream_is_one_failed_response() {
        let (stream_tx, _stream_rx) = mpsc::channel(1);
        let mut incoming = Incoming::new(stream_tx);
        let receive = |incoming: &mut Incoming, r: HostResult| {
            handle_response_payload(&bincode::serialize(&r).unwrap(), incoming).unwrap()
        };
        receive(&mut incoming, stream_chunk(1, 0, 4));
        incoming.reassembly.age(Duration::from_secs(60));
        receive(&mut incoming, stream_chunk(2, 0, 2)); // evicts stream 1
        for index in 1..4 {
            receive(&mut incoming, stream_chunk(1, index, 4));
        }
        let err = incoming.undelivered.pop().unwrap().unwrap_err();
        assert!(format!("{err}").contains("expired"), "got {err}");
        assert!(incoming.undelivered.is_empty());
    }

    /// A caller that sends and drops the client without reading the responses
    /// still gets its requests out.
    #[tokio::test]
    async fn requests_sent_before_drop_go_out_despite_unread_responses() {
        let (mut client, mut node) = connected_client().await;
        for n in 0..4 {
            node_sends(&mut node, numbered(n)).await;
        }
        let_client_read().await;
        within("send()", client.send(request(0))).await.unwrap();
        within("send()", client.send(request(1))).await.unwrap();
        drop(client);
        assert_request(node_receives(&mut node).await, 0);
        assert_request(node_receives(&mut node).await, 1);
        assert!(matches!(
            node_receives(&mut node).await,
            ClientRequest::Close
        ));
    }

    #[tokio::test]
    async fn sink_sends_many_items_without_explicit_flushes() {
        let (mut client, mut node) = connected_client().await;
        let mut requests = futures::stream::iter((0..5).map(|n| Ok(request(n))));
        within("send_all()", client.send_all(&mut requests))
            .await
            .unwrap();
        for n in 0..5 {
            assert_request(node_receives(&mut node).await, n);
        }
    }

    #[derive(Default)]
    struct CountingWaker(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for CountingWaker {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A full request channel must neither spin the task (issue #141) nor leave
    /// it asleep once there is room again.
    #[tokio::test]
    async fn a_full_sink_wakes_its_task_only_when_there_is_room() {
        let (request_tx, mut request_rx) = mpsc::channel(1);
        let (_response_tx, response_rx) = mpsc::channel(1);
        let (_stream_tx, stream_rx) = mpsc::channel(1);
        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);

        let count = std::sync::Arc::new(CountingWaker::default());
        let wakes = || count.0.load(std::sync::atomic::Ordering::SeqCst);
        let waker = std::task::Waker::from(count.clone());
        let cx = &mut std::task::Context::from_waker(&waker);

        client.start_send_unpin(request(0)).unwrap();
        assert!(client.poll_flush_unpin(cx).is_ready());
        client.start_send_unpin(request(1)).unwrap();
        assert!(client.poll_flush_unpin(cx).is_pending());
        assert!(client.poll_ready_unpin(cx).is_pending());
        assert_eq!(wakes(), 0, "a full sink must not wake itself");

        assert_request(request_rx.recv().await.unwrap(), 0);
        assert_eq!(wakes(), 1, "room in the channel must wake the sink");
        assert!(client.poll_ready_unpin(cx).is_ready());
        assert_request(request_rx.recv().await.unwrap(), 1);

        drop(request_rx);
        client.start_send_unpin(request(2)).unwrap();
        assert!(matches!(client.poll_flush_unpin(cx), Poll::Ready(Err(_))));
    }

    /// A cancelled `Sink` send can leave its item queued and hold the channel's
    /// only slot. `send()` has to move that item on, not wait behind it.
    #[tokio::test]
    async fn send_works_after_a_cancelled_sink_send() {
        let (request_tx, mut request_rx) = mpsc::channel(1);
        let (_response_tx, response_rx) = mpsc::channel(1);
        let (_stream_tx, stream_rx) = mpsc::channel(1);
        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);

        client.send(request(0)).await.unwrap();
        {
            let mut cancelled = std::pin::pin!(SinkExt::send(&mut client, request(1)));
            assert!(poll_once(cancelled.as_mut()).is_pending());
        }
        // Frees the slot, which goes to the cancelled send.
        assert_request(request_rx.recv().await.unwrap(), 0);

        let (sent, ()) = tokio::join!(within("send()", client.send(request(2))), async {
            assert_request(within("request 1", request_rx.recv()).await.unwrap(), 1);
            assert_request(within("request 2", request_rx.recv()).await.unwrap(), 2);
        });
        sent.unwrap();
    }

    /// The same for `disconnect()`.
    #[tokio::test]
    async fn disconnect_works_after_a_cancelled_sink_send() {
        let (request_tx, mut request_rx) = mpsc::channel(1);
        let (_response_tx, response_rx) = mpsc::channel(1);
        let (_stream_tx, stream_rx) = mpsc::channel(1);
        let mut client = WebApi::from_parts(request_tx, response_rx, stream_rx);

        client.send(request(0)).await.unwrap();
        {
            let mut cancelled = std::pin::pin!(SinkExt::send(&mut client, request(1)));
            assert!(poll_once(cancelled.as_mut()).is_pending());
        }
        assert_request(request_rx.recv().await.unwrap(), 0);

        tokio::join!(within("disconnect()", client.disconnect("done")), async {
            assert_request(within("request 1", request_rx.recv()).await.unwrap(), 1);
            let last = within("the disconnect", request_rx.recv()).await.unwrap();
            assert!(matches!(last, ClientRequest::Disconnect { .. }));
        });
    }
}
