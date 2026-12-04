use std::io::{self, Cursor, Read};

use reqwest::header;
use tokio::sync::mpsc;

use super::{HttpClient, Request, Response};
use crate::Error;

const DECODE_CHUNK_BYTES: usize = 32 * 1024;

/// A body as a synchronous decoder reads it.
pub type ResponseReader = Box<dyn Read + Send>;

impl HttpClient {
    /// Sends `request` and feeds its body to `decode` as it arrives, with the answer's
    /// headers. No byte cap: the decoder keeps only the fields it needs, so memory does not
    /// grow with the body. The total deadline still covers the body.
    pub async fn decoded<T: Send + 'static>(
        &self,
        request: Request<'_>,
        decode: impl FnOnce(ResponseReader) -> Result<T, Error> + Send + 'static,
    ) -> Result<(header::HeaderMap, T), Error> {
        let lease = request.lease;
        let response = self.get(request).await?;
        let headers = response.headers().clone();
        let decoded = response.decode(decode).await?;
        if let Some(lease) = lease {
            lease.check().await?;
        }
        Ok((headers, decoded))
    }
}

impl Response {
    /// Feeds a synchronous decoder directly, with one queued chunk and no response spool. No
    /// byte cap: what the decoder keeps bounds the memory.
    pub async fn decode<T: Send + 'static>(
        mut self,
        decode: impl FnOnce(ResponseReader) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (sender, receiver) = mpsc::channel(1);
        let pump = async move {
            while let Some(chunk) = self.next_chunk().await? {
                for part in chunk.chunks(DECODE_CHUNK_BYTES) {
                    let Ok(permit) = sender.reserve().await else {
                        return Ok(());
                    };
                    permit.send(part.to_vec());
                }
            }
            Ok(())
        };
        let worker = tokio::task::spawn_blocking(move || {
            decode(Box::new(Chunks {
                current: Cursor::new(Vec::new()),
                receiver,
            }))
        });
        let (_, decoded) = tokio::try_join!(pump, async {
            worker.await.map_err(|_| Error::Unavailable)?
        })?;
        Ok(decoded)
    }
}

struct Chunks {
    current: Cursor<Vec<u8>>,
    receiver: mpsc::Receiver<Vec<u8>>,
}

impl Read for Chunks {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let read = self.current.read(bytes)?;
        if read != 0 {
            return Ok(read);
        }
        let Some(next) = self.receiver.blocking_recv() else {
            return Ok(0);
        };
        self.current = Cursor::new(next);
        self.current.read(bytes)
    }
}
