// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Zero-allocation bounded lock-free MPSC ring buffer for real-time OS input hooks.
//!
//! Low-level OS input callbacks (`WH_MOUSE_LL` on Windows, `CGEventTap` on macOS) run
//! synchronously on the desktop compositor's input path with strict kernel deadlines.
//! Allocating on the heap (`std::sync::mpsc::Sender::send` allocates a list node per
//! event) or taking locks inside those callbacks stalls pointer movement under high
//! CPU or memory contention. This module implements a fixed-capacity Vyukov ring
//! buffer sized for `Copy` `RawInput` values, reserving tail headroom for discrete
//! non-move events (`Button`, `Key`, `Wheel`, `GestureSwipe`, `EmergencyEscape`) so
//! a saturated `Move` burst never drops clicks or the emergency disarm chord.

use super::RawInput;
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;

/// Ring capacity (must remain a power of two).
pub const INPUT_QUEUE_CAPACITY: usize = 1024;
/// Tail slots reserved strictly for non-`Move` events (clicks, keys, escape).
pub const INPUT_QUEUE_NON_MOVE_RESERVE: usize = 64;
const MASK: usize = INPUT_QUEUE_CAPACITY - 1;

const _: () = assert!(INPUT_QUEUE_CAPACITY.is_power_of_two());
const _: () = assert!(INPUT_QUEUE_NON_MOVE_RESERVE < INPUT_QUEUE_CAPACITY);
const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<RawInput>();
};

#[repr(align(64))]
struct CachePadded<T>(T);

struct Slot {
    seq: AtomicUsize,
    val: UnsafeCell<MaybeUninit<RawInput>>,
}

struct Inner {
    enqueue_pos: CachePadded<AtomicUsize>,
    dequeue_pos: CachePadded<AtomicUsize>,
    slots: Box<[Slot]>,
    dropped_moves: AtomicU64,
    senders_alive: AtomicUsize,
    consumer_parked: AtomicBool,
    consumer_thread: OnceLock<Thread>,
}

// SAFETY: Slots are synchronized by Vyukov per-slot Acquire/Release sequence numbers;
// `enqueue_pos`/`dequeue_pos` use atomics; `RawInput: Copy + Send`.
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

/// Lock-free, allocation-free multi-producer handle for hook threads.
pub struct InputHookSender {
    inner: Arc<Inner>,
}

/// Single-consumer receiver for the input capture worker thread.
pub struct InputHookReceiver {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for InputHookSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputHookSender")
            .field("dropped_moves", &self.dropped_moves())
            .finish()
    }
}

impl std::fmt::Debug for InputHookReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputHookReceiver").finish_non_exhaustive()
    }
}

/// Create a bounded lock-free hook channel carrying `RawInput` events.
pub fn input_hook_channel() -> (InputHookSender, InputHookReceiver) {
    let slots = (0..INPUT_QUEUE_CAPACITY)
        .map(|i| Slot {
            seq: AtomicUsize::new(i),
            val: UnsafeCell::new(MaybeUninit::uninit()),
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let inner = Arc::new(Inner {
        enqueue_pos: CachePadded(AtomicUsize::new(0)),
        dequeue_pos: CachePadded(AtomicUsize::new(0)),
        slots,
        dropped_moves: AtomicU64::new(0),
        senders_alive: AtomicUsize::new(1),
        consumer_parked: AtomicBool::new(false),
        consumer_thread: OnceLock::new(),
    });
    (
        InputHookSender {
            inner: Arc::clone(&inner),
        },
        InputHookReceiver { inner },
    )
}

impl Clone for InputHookSender {
    fn clone(&self) -> Self {
        self.inner.senders_alive.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Drop for InputHookSender {
    fn drop(&mut self) {
        if self.inner.senders_alive.fetch_sub(1, Ordering::AcqRel) == 1 {
            fence(Ordering::SeqCst);
            self.inner.wake_consumer();
        }
    }
}

impl Inner {
    #[inline]
    fn wake_consumer(&self) {
        if self.consumer_parked.load(Ordering::Relaxed)
            && self.consumer_parked.swap(false, Ordering::AcqRel)
        {
            if let Some(thread) = self.consumer_thread.get() {
                thread.unpark();
            }
        }
    }
}

impl InputHookSender {
    /// Non-blocking enqueue safe inside OS low-level hook / `CGEventTap` callbacks.
    ///
    /// Performs zero heap allocations and takes zero locks. Returns `false` if the
    /// ring is saturated (for `RawInput::Move`, once only the discrete-event reserve
    /// remains).
    pub fn send(&self, ev: RawInput) -> bool {
        let is_move = matches!(ev, RawInput::Move { .. });
        let mut pos = self.inner.enqueue_pos.0.load(Ordering::Relaxed);
        let mut spins = 0u32;
        loop {
            let slot = &self.inner.slots[pos & MASK];
            let seq = slot.seq.load(Ordering::Acquire);
            let dif = seq.wrapping_sub(pos) as isize;
            if dif == 0 {
                if is_move {
                    let deq = self.inner.dequeue_pos.0.load(Ordering::Relaxed);
                    if (pos.wrapping_sub(deq) as isize)
                        >= (INPUT_QUEUE_CAPACITY - INPUT_QUEUE_NON_MOVE_RESERVE) as isize
                    {
                        self.inner.dropped_moves.fetch_add(1, Ordering::Relaxed);
                        return false;
                    }
                }
                match self.inner.enqueue_pos.0.compare_exchange_weak(
                    pos,
                    pos.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: Exclusive claim of `slot` at sequence `pos` until we
                        // publish `pos + 1` with `Ordering::Release`.
                        unsafe {
                            (*slot.val.get()).write(ev);
                        }
                        slot.seq.store(pos.wrapping_add(1), Ordering::Release);
                        fence(Ordering::SeqCst);
                        self.inner.wake_consumer();
                        return true;
                    }
                    Err(actual) => pos = actual,
                }
            } else if dif < 0 {
                if is_move {
                    self.inner.dropped_moves.fetch_add(1, Ordering::Relaxed);
                }
                return false;
            } else {
                pos = self.inner.enqueue_pos.0.load(Ordering::Relaxed);
            }
            spins += 1;
            if spins >= 64 {
                if is_move {
                    self.inner.dropped_moves.fetch_add(1, Ordering::Relaxed);
                }
                return false;
            }
            std::hint::spin_loop();
        }
    }

    /// Number of `RawInput::Move` events shed due to move-watermark or ring saturation.
    pub fn dropped_moves(&self) -> u64 {
        self.inner.dropped_moves.load(Ordering::Relaxed)
    }
}

impl InputHookReceiver {
    /// Non-blocking dequeue for batch coalescing on the capture consumer thread.
    pub fn try_recv(&self) -> Option<RawInput> {
        let pos = self.inner.dequeue_pos.0.load(Ordering::Relaxed);
        let slot = &self.inner.slots[pos & MASK];
        let seq = slot.seq.load(Ordering::Acquire);
        if seq != pos.wrapping_add(1) {
            return None;
        }
        // SAFETY: Single consumer owns reads once `slot.seq == pos + 1`.
        let ev = unsafe { (*slot.val.get()).assume_init_read() };
        slot.seq
            .store(pos.wrapping_add(INPUT_QUEUE_CAPACITY), Ordering::Release);
        self.inner
            .dequeue_pos
            .0
            .store(pos.wrapping_add(1), Ordering::Release);
        Some(ev)
    }

    /// Block until the next `RawInput` arrives or all senders have been dropped.
    pub fn recv(&self) -> Option<RawInput> {
        let _ = self.inner.consumer_thread.get_or_init(std::thread::current);
        loop {
            if let Some(ev) = self.try_recv() {
                return Some(ev);
            }
            if self.inner.senders_alive.load(Ordering::Acquire) == 0 {
                return self.try_recv();
            }
            self.inner.consumer_parked.store(true, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if let Some(ev) = self.try_recv() {
                self.inner.consumer_parked.store(false, Ordering::Relaxed);
                return Some(ev);
            }
            if self.inner.senders_alive.load(Ordering::Acquire) == 0 {
                self.inner.consumer_parked.store(false, Ordering::Relaxed);
                return self.try_recv();
            }
            std::thread::park();
            self.inner.consumer_parked.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_order_and_wraparound() {
        let (tx, rx) = input_hook_channel();
        for round in 0..3000i32 {
            let ev = if round % 5 == 0 {
                RawInput::Key {
                    code: (round % 200) as u16,
                    down: round % 2 == 0,
                }
            } else {
                RawInput::Move {
                    x: round,
                    y: round * 2,
                    dx: 1,
                    dy: -1,
                }
            };
            assert!(tx.send(ev), "send should succeed at round {round}");
            assert_eq!(rx.try_recv(), Some(ev));
        }
        assert_eq!(rx.try_recv(), None);
        assert_eq!(tx.dropped_moves(), 0);
    }

    #[test]
    fn move_flood_reserves_headroom_for_discrete_events() {
        let (tx, rx) = input_hook_channel();
        let move_cap = INPUT_QUEUE_CAPACITY - INPUT_QUEUE_NON_MOVE_RESERVE;
        for i in 0..(move_cap + 200) as i32 {
            let accepted = tx.send(RawInput::Move {
                x: i,
                y: i,
                dx: 1,
                dy: 0,
            });
            if (i as usize) < move_cap {
                assert!(accepted, "move {i} below watermark must be accepted");
            } else {
                assert!(!accepted, "move {i} above watermark must shed");
            }
        }
        assert_eq!(tx.dropped_moves(), 200);

        // Discrete events MUST still fit inside the reserved headroom.
        let btn = RawInput::Button {
            mask: 1,
            down: true,
        };
        let key = RawInput::Key {
            code: 0x41,
            down: true,
        };
        let esc = RawInput::EmergencyEscape;
        assert!(tx.send(btn));
        assert!(tx.send(key));
        assert!(tx.send(esc));

        for i in 0..move_cap as i32 {
            assert_eq!(
                rx.try_recv(),
                Some(RawInput::Move {
                    x: i,
                    y: i,
                    dx: 1,
                    dy: 0
                })
            );
        }
        assert_eq!(rx.try_recv(), Some(btn));
        assert_eq!(rx.try_recv(), Some(key));
        assert_eq!(rx.try_recv(), Some(esc));
        assert_eq!(rx.try_recv(), None);
    }

    #[test]
    fn concurrent_mpsc_wakeup_never_loses_events() {
        let (tx1, rx) = input_hook_channel();
        let tx2 = tx1.clone();
        let consumer = std::thread::spawn(move || {
            let mut key_count = 0usize;
            while let Some(ev) = rx.recv() {
                if matches!(ev, RawInput::Key { .. }) {
                    key_count += 1;
                }
            }
            key_count
        });

        let p1 = std::thread::spawn(move || {
            for i in 0..2500u16 {
                let _ = tx1.send(RawInput::Move {
                    x: i as i32,
                    y: i as i32,
                    dx: 1,
                    dy: 1,
                });
                while !tx1.send(RawInput::Key {
                    code: i % 100,
                    down: true,
                }) {
                    std::thread::yield_now();
                }
                if i % 250 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        });
        let p2 = std::thread::spawn(move || {
            for i in 0..2500u16 {
                while !tx2.send(RawInput::Key {
                    code: (i % 100) + 100,
                    down: false,
                }) {
                    std::thread::yield_now();
                }
            }
        });

        p1.join().expect("p1");
        p2.join().expect("p2");
        let keys = consumer.join().expect("consumer");
        assert_eq!(keys, 5000);
    }
}
