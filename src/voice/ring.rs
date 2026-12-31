//! A queue of samples between a sound device's callback and the sound thread: one writes, the
//! other reads, and neither ever waits, locks or allocates.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

struct Ring {
    /// Each sample's bits. Atomic so that no unsafe code is needed; the counts below say which
    /// side may touch which.
    cells: Box<[AtomicU32]>,
    /// How many samples were ever written and read, wrapping. Only the writer moves the first,
    /// only the reader the second.
    written: AtomicUsize,
    read: AtomicUsize,
}

pub struct Writer(Arc<Ring>);
pub struct Reader(Arc<Ring>);

/// Room for at least `len` samples: rounded up to a power of two, so the counts can wrap.
pub fn ring(len: usize) -> (Writer, Reader) {
    let ring = Arc::new(Ring {
        cells: (0..len.next_power_of_two()).map(|_| AtomicU32::new(0)).collect(),
        written: AtomicUsize::new(0),
        read: AtomicUsize::new(0),
    });
    (Writer(ring.clone()), Reader(ring))
}

impl Ring {
    fn len(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    fn cell(&self, at: usize) -> &AtomicU32 {
        &self.cells[at & (self.cells.len() - 1)]
    }
}

impl Writer {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn room(&self) -> usize {
        self.0.cells.len() - self.0.len()
    }

    /// False when it's full, and the sample is lost.
    pub fn push(&mut self, sample: f32) -> bool {
        if self.room() == 0 {
            return false;
        }
        let at = self.0.written.load(Ordering::Relaxed);
        self.0.cell(at).store(sample.to_bits(), Ordering::Relaxed);
        self.0.written.store(at.wrapping_add(1), Ordering::Release);
        true
    }
}

impl Reader {
    pub fn pop(&mut self) -> Option<f32> {
        if self.0.len() == 0 {
            return None;
        }
        let at = self.0.read.load(Ordering::Relaxed);
        let sample = f32::from_bits(self.0.cell(at).load(Ordering::Relaxed));
        self.0.read.store(at.wrapping_add(1), Ordering::Release);
        Some(sample)
    }

    /// Left and right together, or neither: taking one alone would swap them from then on.
    pub fn pop_frame(&mut self) -> Option<[f32; 2]> {
        if self.0.len() < 2 {
            return None;
        }
        Some([self.pop()?, self.pop()?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_ring_refuses_and_an_empty_one_gives_nothing() {
        let (mut w, mut r) = ring(3);
        assert_eq!(r.pop(), None);
        assert!((0..4u8).all(|n| w.push(n.into())), "rounded up to four");
        assert!(!w.push(9.0));
        assert_eq!((w.len(), w.room()), (4, 0));
        assert_eq!(r.pop(), Some(0.0));
        assert!(w.push(4.0));
        assert_eq!(r.pop_frame(), Some([1.0, 2.0]));
        assert_eq!(std::iter::from_fn(|| r.pop()).collect::<Vec<_>>(), [3.0, 4.0]);
        w.push(5.0);
        assert_eq!(r.pop_frame(), None, "half a frame waits");
        assert_eq!(r.pop(), Some(5.0));
    }

    #[test]
    fn samples_cross_threads_whole_and_in_order() {
        let (mut w, mut r) = ring(64);
        let writer = std::thread::spawn(move || {
            for n in 0..50_000u16 {
                while !w.push(n.into()) {
                    std::thread::yield_now();
                }
            }
        });
        for n in 0..50_000u16 {
            let got = loop {
                match r.pop() {
                    Some(got) => break got,
                    None => std::thread::yield_now(),
                }
            };
            assert_eq!(got, f32::from(n));
        }
        writer.join().unwrap();
        assert_eq!(r.pop(), None);
    }
}
