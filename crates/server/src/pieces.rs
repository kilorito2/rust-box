use bytes::{Buf, Bytes};
use rustbox_api::parts::{MAX_CHUNK, MAX_COUNT, Name};
use tokio::sync::mpsc;

use crate::fail::{Fail, invalid};

/// Reads an upload in chunks as it arrives. It blocks.
pub struct Pieces {
    /// It ends in `None`; if it's cut before that, the connection was lost.
    queue: mpsc::Receiver<Option<Bytes>>,
    now: Bytes,
}

impl Pieces {
    pub fn new(queue: mpsc::Receiver<Option<Bytes>>) -> Self {
        Self { queue, now: Bytes::new() }
    }

    fn fill(&mut self, mut out: &mut [u8]) -> Result<(), Fail> {
        while !out.is_empty() {
            if self.now.is_empty() {
                let piece = self.queue.blocking_recv().ok_or_else(|| invalid("request interrupted"))?;
                self.now = piece.ok_or_else(|| invalid("the content is incomplete"))?;
                continue;
            }
            let n = out.len().min(self.now.len());
            self.now.copy_to_slice(&mut out[..n]);
            out = &mut out[n..];
        }
        Ok(())
    }

    fn number(&mut self) -> Result<usize, Fail> {
        let mut raw = [0; 4];
        self.fill(&mut raw)?;
        Ok(u32::from_le_bytes(raw) as usize)
    }

    /// Every chunk of the content, and whether it's on its way.
    pub fn list(&mut self) -> Result<Vec<(Name, bool)>, Fail> {
        let count = self.number()?;
        if count > MAX_COUNT {
            return Err(invalid("the content has too many chunks"));
        }
        let mut list = Vec::new(); // it grows as it arrives, whatever `count` promises
        for _ in 0..count {
            let mut raw = [0; 33];
            self.fill(&mut raw)?;
            list.push((std::array::from_fn(|i| raw[i]), raw[32] != 0));
        }
        Ok(list)
    }

    pub fn chunk(&mut self) -> Result<Vec<u8>, Fail> {
        let size = self.number()?;
        if size > MAX_CHUNK {
            return Err(invalid("a chunk is too large"));
        }
        let mut chunk = vec![0; size];
        self.fill(&mut chunk)?;
        Ok(chunk)
    }
}
