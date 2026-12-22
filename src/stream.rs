//! One outgoing PCM body per admitted stream. No audio is retained for retries.
use crate::protocol::DRAIN_TIMEOUT;
use axum::body::{Body, Bytes};
use futures_util::stream;
use std::{io, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

enum Part {
    Audio(Bytes),
    Flush(oneshot::Sender<()>),
    End,
}

pub struct AudioStream {
    tx: mpsc::UnboundedSender<Part>,
    pub confirm: bool,
    bytes: u64,
}

impl AudioStream {
    pub fn new(confirm: bool) -> (Self, Body) {
        // The synchronous Higgs callback can produce one bounded clip (60 s).
        // Flush before synthesizing another part so slow readers can't accumulate clips.
        let (tx, rx) = mpsc::unbounded_channel();
        let body = Body::from_stream(stream::unfold(rx, |mut rx| async move {
            loop {
                match rx.recv().await {
                    Some(Part::Audio(bytes)) => return Some((Ok(bytes), rx)),
                    Some(Part::Flush(done)) => {
                        let _ = done.send(());
                    }
                    Some(Part::End) => return None,
                    None => return Some((Err(io::Error::from(io::ErrorKind::UnexpectedEof)), rx)),
                }
            }
        }));
        (
            Self {
                tx,
                confirm,
                bytes: 0,
            },
            body,
        )
    }

    pub fn closed(&self) -> bool {
        self.tx.is_closed()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        // Finish the current inference and any server playback even on disconnect.
        // The next flush detects a lost reader independently of server audio health.
        self.bytes += bytes.len() as u64;
        let _ = self.tx.send(Part::Audio(Bytes::copy_from_slice(bytes)));
    }

    // HTTP body consumption only guarantees transport buffering. A fast
    // synthesizer may queue several full clips before the player hears them.
    pub fn confirmation_timeout(&self) -> Duration {
        let audio_ms = self.bytes.div_ceil(crate::audio::BYTES_PER_MS as u64);
        DRAIN_TIMEOUT.max(Duration::from_millis(audio_ms) + Duration::from_secs(10))
    }

    pub async fn flush(&self) -> bool {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Part::Flush(tx)).is_ok()
            && matches!(timeout(DRAIN_TIMEOUT, rx).await, Ok(Ok(())))
    }

    pub fn end(self) -> bool {
        self.tx.send(Part::End).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_allows_the_entire_buffered_notification() {
        let (mut stream, _body) = AudioStream::new(true);
        assert_eq!(stream.confirmation_timeout(), DRAIN_TIMEOUT);
        let segment = vec![0; 24_000 * crate::audio::BYTES_PER_MS];
        for _ in 0..4 {
            stream.push(&segment);
        }
        assert_eq!(stream.confirmation_timeout(), Duration::from_secs(106));
    }
}
