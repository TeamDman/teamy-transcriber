//! Best effort, local-only display stream. The capture producer never
//! waits for preview inference. The final uses the complete saved window.
use super::tiny::TinyModel;
use eyre::Result;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;

pub(crate) struct Preview {
    sender: Option<SyncSender<(u64, Vec<f32>)>>,
    epoch: Arc<AtomicU64>,
    update: Arc<Mutex<Option<String>>>,
    worker: Option<JoinHandle<()>>,
    overloaded: bool,
    #[cfg(test)]
    depth: Arc<AtomicUsize>,
    #[cfg(test)]
    high_water: usize,
    // Ten 32 ms blocks mirror the recorder's 320 ms pre-roll. Never grow a
    // decoding session indefinitely while waiting for speech in a quiet room.
    pending: std::collections::VecDeque<Vec<f32>>,
}

impl Preview {
    pub fn start(model: Arc<TinyModel>) -> Result<Self> {
        // At most 512 ms of queued normalized samples per source.
        #[cfg(test)]
        let depth = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let queued = Arc::clone(&depth);
        let (sender, receiver) = sync_channel::<(u64, Vec<f32>)>(16);
        let epoch = Arc::new(AtomicU64::new(0));
        let update = Arc::new(Mutex::new(None));
        let generation = Arc::clone(&epoch);
        let latest = Arc::clone(&update);
        let worker = std::thread::Builder::new()
            .name("tinyasr-draft".into())
            .spawn(move || {
                // The decoder borrows immutable weights. Its state belongs to just this source.
                let mut current = None;
                let mut active = None;
                while let Ok((id, block)) = receiver.recv() {
                    #[cfg(test)]
                    if !block.is_empty() {
                        queued.fetch_sub(1, Ordering::Relaxed);
                    }
                    if block.is_empty() || generation.load(Ordering::Acquire) != id {
                        // Reset even when no more speech follows. Stale queued
                        // blocks cannot repopulate the previous draft.
                        current = None;
                        active = None;
                        continue;
                    }
                    if current != Some(id) {
                        let Ok(stream) = model.models.live_preview("en") else {
                            break;
                        };
                        active = Some(stream);
                        current = Some(id);
                    }
                    let Some(decode) = active.as_mut() else {
                        continue;
                    };
                    if let Some(text) = decode(&block)
                        && let Ok(mut guard) = latest.lock()
                        && generation.load(Ordering::Acquire) == id
                    {
                        *guard = Some(text);
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            epoch,
            update,
            worker: Some(worker),
            overloaded: false,
            #[cfg(test)]
            depth,
            #[cfg(test)]
            high_water: 0,
            pending: std::collections::VecDeque::with_capacity(10),
        })
    }

    pub fn push(&mut self, block: &[f32], speech: bool) {
        if self.overloaded {
            return;
        }
        if !speech {
            if self.pending.len() == 10 {
                self.pending.pop_front();
            }
            self.pending.push_back(block.to_vec());
            return;
        }
        while let Some(block) = self.pending.pop_front() {
            if !self.send(block) {
                return;
            }
        }
        self.send(block.to_vec());
    }

    fn send(&mut self, block: Vec<f32>) -> bool {
        #[cfg(test)]
        let depth = self.depth.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(sender) = &self.sender
            && sender
                .try_send((self.epoch.load(Ordering::Relaxed), block))
                .is_err()
        {
            #[cfg(test)]
            self.depth.fetch_sub(1, Ordering::Relaxed);
            // Never splice across dropped audio. Only previews are shed.
            self.clear();
            self.overloaded = true;
            return false;
        }
        #[cfg(test)]
        self.observe_depth(depth);
        true
    }

    #[cfg(test)]
    fn observe_depth(&mut self, depth: usize) {
        self.high_water = self.high_water.max(depth);
    }

    pub fn take(&self) -> Option<String> {
        self.update.lock().ok()?.take()
    }

    pub fn clear(&mut self) {
        let next = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        // Wake an idle decoder. If full, its next stale block also resets it.
        if let Some(sender) = &self.sender {
            let _ = sender.try_send((next, Vec::new()));
        }
        self.overloaded = false;
        self.pending.clear();
        if let Ok(mut update) = self.update.lock() {
            *update = Some(String::new());
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.clear();
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
