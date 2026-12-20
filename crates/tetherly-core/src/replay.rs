// SPDX-License-Identifier: Apache-2.0 OR MIT

const WINDOW_WORDS: usize = 16;
const WINDOW_BITS: u64 = (WINDOW_WORDS * 64) as u64;

/// O(1) 1024-bit sliding-window replay guard over monotonic wire `msg_id`s.
///
/// Tracks `max_id` (the highest accepted message ID) and a 1024-bit bitmap
/// covering `[max_id - 1023, max_id]`. Bit `0` of `window[0]` corresponds to
/// `max_id`; bit `k` corresponds to `max_id - k`.
#[derive(Debug, Default)]
pub struct ReplayGuard {
    max_id: Option<u64>,
    window: [u64; WINDOW_WORDS],
}

impl ReplayGuard {
    /// Accept and record a fresh `msg_id`; reject a replay or an id more than
    /// 1023 behind the high-water mark (`max_id`). Every arithmetic operation
    /// is overflow- and underflow-safe for arbitrary attacker-chosen `u64`s.
    pub fn check_and_record(&mut self, msg_id: u64) -> bool {
        let Some(max_id) = self.max_id else {
            self.max_id = Some(msg_id);
            self.window = [0u64; WINDOW_WORDS];
            self.window[0] = 1;
            return true;
        };

        if msg_id > max_id {
            let shift = msg_id - max_id;
            if shift >= WINDOW_BITS {
                self.window = [0u64; WINDOW_WORDS];
            } else {
                let word_shift = (shift / 64) as usize;
                let bit_shift = (shift % 64) as u32;
                if bit_shift == 0 {
                    for i in (word_shift..WINDOW_WORDS).rev() {
                        self.window[i] = self.window[i - word_shift];
                    }
                } else {
                    for i in (word_shift..WINDOW_WORDS).rev() {
                        let lo = self.window[i - word_shift] << bit_shift;
                        let hi = if i > word_shift {
                            self.window[i - word_shift - 1] >> (64 - bit_shift)
                        } else {
                            0
                        };
                        self.window[i] = lo | hi;
                    }
                }
                for w in &mut self.window[..word_shift] {
                    *w = 0;
                }
            }
            self.window[0] |= 1;
            self.max_id = Some(msg_id);
            return true;
        }

        let diff = max_id - msg_id;
        if diff >= WINDOW_BITS {
            return false;
        }
        let word = (diff / 64) as usize;
        let mask = 1u64 << (diff % 64);
        if (self.window[word] & mask) != 0 {
            return false;
        }
        self.window[word] |= mask;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_replay() {
        let mut g = ReplayGuard::default();
        assert!(g.check_and_record(1));
        assert!(!g.check_and_record(1));
        assert!(g.check_and_record(2));
    }

    #[test]
    fn rejects_id_far_behind_the_high_water_mark() {
        let mut g = ReplayGuard::default();
        assert!(g.check_and_record(4_000));
        // Much older than the 1024 window and never seen: stale, reject.
        assert!(!g.check_and_record(1_000));
        // Within the window: still fresh.
        assert!(g.check_and_record(3_500));
    }

    #[test]
    fn extreme_peer_ids_do_not_overflow() {
        let mut g = ReplayGuard::default();
        // u64::MAX must not overflow or panic and becomes the high-water mark.
        assert!(g.check_and_record(u64::MAX));
        assert!(!g.check_and_record(u64::MAX)); // replay of the same id
        assert!(!g.check_and_record(0)); // far behind now
        let mut g2 = ReplayGuard::default();
        // A near-`MAX` id is fine and becomes the new mark.
        assert!(g2.check_and_record(u64::MAX - 5));
        assert!(g2.check_and_record(u64::MAX));
        assert!(!g2.check_and_record(u64::MAX - 5));
    }

    /// Regression test: flooding 1023 older in-window IDs followed by `max + 1`
    /// previously evicted `5000` from the VecDeque and allowed replaying `5000`.
    #[test]
    fn window_fill_cannot_evict_high_water_id_for_replay() {
        let mut g = ReplayGuard::default();
        assert!(g.check_and_record(5_000));
        for id in 3_977..=4_999 {
            assert!(g.check_and_record(id), "in-window id {id} must be accepted");
        }
        assert!(g.check_and_record(5_001));
        assert!(
            !g.check_and_record(5_000),
            "5000 must remain marked seen and reject replay after 3977..=4999 + 5001"
        );
        // 3977 is now 1024 behind 5001 (just outside the 1024-bit window).
        assert!(!g.check_and_record(3_977));
        // 3978 is still inside the window and already seen.
        assert!(!g.check_and_record(3_978));
    }

    #[test]
    fn word_boundary_shifts_and_zero_id_behave_exact() {
        let mut g = ReplayGuard::default();
        assert!(g.check_and_record(0));
        assert!(!g.check_and_record(0));
        // Shift by 64 (exact word boundary).
        assert!(g.check_and_record(64));
        assert!(!g.check_and_record(0));
        assert!(g.check_and_record(63));
        // Shift by 65 (cross-word + bit shift).
        assert!(g.check_and_record(129));
        assert!(!g.check_and_record(0));
        assert!(!g.check_and_record(63));
        assert!(!g.check_and_record(64));
        assert!(g.check_and_record(1));
        // Shift by 1023 from 129 -> 1152; 129 is at offset 1023 (last bit).
        assert!(g.check_and_record(1_152));
        assert!(!g.check_and_record(129));
        // 128 is now offset 1024 -> stale.
        assert!(!g.check_and_record(128));
    }
}
