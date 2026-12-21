//! Optimal parsing: the cheapest path through the match graph.
//!
//! ## What the greedy and lazy parsers cannot do
//!
//! A lazy matcher decides each position against the next one. That is a
//! local decision, and local decisions compound: taking a 6-byte match here
//! can forbid a 40-byte match two bytes along, and no amount of looking one
//! position ahead sees it.
//!
//! Phrased properly the problem is a shortest path. Each byte offset is a
//! node; a literal is an edge of length 1; a match of length `L` is an edge
//! of length `L`. The weight of an edge is what the symbol *actually costs
//! in bits* under the Huffman code the block will use. The cheapest parse is
//! then the cheapest path from 0 to `n`, and the graph is a DAG whose edges
//! only ever go forward — so one backward sweep solves it exactly, no
//! priority queue required.
//!
//! ## The circularity, and how it resolves
//!
//! The edge weights depend on the Huffman code, the Huffman code depends on
//! the symbol histogram, and the histogram depends on the parse. The usual
//! answer, and the one here, is to iterate: parse with an estimated cost
//! model, build the code the parse implies, re-parse under those costs, and
//! repeat. It converges quickly because each round's model is built from a
//! parse that was optimal under the previous one.
//!
//! The first round uses the fixed Huffman code of RFC 1951 §3.2.6 as its
//! estimate — not a flat guess, and already roughly the right shape.
//!
//! ## Why this is not slow
//!
//! The naive sweep considers every match length from 3 to 258 at every
//! position: 258 edges a node, which on 256 KB is 66 million relaxations a
//! round.
//!
//! It never needs to. DEFLATE codes a length as one of **29 buckets** plus
//! extra bits, and every length inside a bucket costs exactly the same
//! number of bits. Within a bucket the longest length therefore dominates:
//! same weight, and it lands further along, where the remaining cost is no
//! greater — `cost[j]` is non-increasing in `j`, since it is the cost of
//! encoding less data. So only the longest length in each bucket can ever
//! win, and the sweep considers at most 29 edges a node instead of 258.
//!
//! That is exact, not a heuristic. It is a 9x cut for no loss at all.

use crate::huffman::{length_limited, MAX_BITS};

/// Rounds of parse-then-rebuild-the-model.
///
/// Three, because the fourth changed nothing measurable on any corpus here
/// and each one costs a full sweep.
const ROUNDS: usize = 3;

/// The cost model: how many bits each symbol costs under some code.
pub(crate) struct Costs {
    /// Literal/length alphabet, indexed by symbol.
    lit: [u32; 288],
    /// Distance alphabet.
    dist: [u32; 30],
}

/// A symbol that cannot be coded under the current model is not merely
/// expensive, it is unusable — the code has no bits for it. This is large
/// enough to lose every comparison and small enough that summing a path's
/// worth of them cannot overflow.
const IMPOSSIBLE: u32 = 1 << 20;

impl Costs {
    /// The fixed code of §3.2.6, used to seed the first round.
    fn fixed() -> Self {
        let mut lit = [0u32; 288];
        for (sym, cost) in lit.iter_mut().enumerate() {
            *cost = match sym {
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        Self {
            lit,
            dist: [5u32; 30],
        }
    }

    /// Build from the histogram a parse produced.
    fn from_histogram(lit_freqs: &[u32; 288], dist_freqs: &[u32; 30]) -> Self {
        let lit_lengths = length_limited(lit_freqs, MAX_BITS);
        let dist_lengths = length_limited(dist_freqs, MAX_BITS);

        let mut lit = [IMPOSSIBLE; 288];
        for (sym, &len) in lit_lengths.iter().enumerate() {
            if len > 0 {
                lit[sym] = u32::from(len);
            }
        }
        let mut dist = [IMPOSSIBLE; 30];
        for (sym, &len) in dist_lengths.iter().enumerate() {
            if len > 0 {
                dist[sym] = u32::from(len);
            }
        }
        Self { lit, dist }
    }

    #[inline]
    fn literal(&self, byte: u8) -> u32 {
        self.lit[usize::from(byte)]
    }

    #[inline]
    fn matched(
        &self,
        length_code: usize,
        length_extra: u32,
        dist_code: usize,
        dist_extra: u32,
    ) -> u32 {
        self.lit[257 + length_code] + length_extra + self.dist[dist_code] + dist_extra
    }
}

/// One edge chosen by the sweep: a literal, or a match of this length at
/// this distance.
#[derive(Clone, Copy)]
pub(crate) struct Step {
    pub length: u16,
    pub distance: u16,
}

/// The longest length in each of the 29 length buckets, so the sweep can
/// consider one candidate a bucket rather than every length.
const BUCKET_TOP: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 16, 18, 22, 26, 30, 34, 42, 50, 58, 66, 82, 98, 114, 130, 162,
    194, 226, 257, 258,
];

/// Run the sweep once under a fixed cost model.
///
/// `best_len[i]` and `best_dist[i]` describe the longest match found at
/// position `i`; any shorter length at the same distance is also a valid
/// match, which is what lets one pair per position cover every edge.
fn sweep(
    data: &[u8],
    best_len: &[u16],
    best_dist: &[u16],
    costs: &Costs,
    // Both return `(code, extra_bits)` — how many extra bits the code
    // carries, not their value. The distinction is the whole cost model.
    length_bits: &dyn Fn(usize) -> (usize, u32),
    distance_bits: &dyn Fn(usize) -> (usize, u32),
) -> Vec<Step> {
    let n = data.len();
    // `cost[i]` is the cheapest way to encode `data[i..]`, in bits.
    let mut cost = vec![u32::MAX; n + 1];
    let mut choice = vec![
        Step {
            length: 1,
            distance: 0
        };
        n + 1
    ];
    cost[n] = 0;

    for i in (0..n).rev() {
        // A literal is always available, so the path can never dead-end.
        let mut best = cost[i + 1].saturating_add(costs.literal(data[i]));
        let mut best_step = Step {
            length: 1,
            distance: 0,
        };

        let reach = usize::from(best_len[i]);
        if reach >= 3 {
            let distance = usize::from(best_dist[i]);
            let (dcode, dextra) = distance_bits(distance);

            for &top in &BUCKET_TOP {
                let length = usize::from(top).min(reach);
                if length < 3 {
                    continue;
                }
                let (lcode, lextra) = length_bits(length);
                let here =
                    cost[i + length].saturating_add(costs.matched(lcode, lextra, dcode, dextra));
                if here < best {
                    best = here;
                    best_step = Step {
                        length: u16::try_from(length).expect("length <= 258"),
                        distance: best_dist[i],
                    };
                }
                if usize::from(top) >= reach {
                    break;
                }
            }
        }

        cost[i] = best;
        choice[i] = best_step;
    }

    // Walk the chosen edges forward into a parse.
    let mut steps = Vec::with_capacity(n / 2 + 1);
    let mut at = 0usize;
    while at < n {
        let step = choice[at];
        steps.push(step);
        at += usize::from(step.length);
    }
    steps
}

/// Parse `data` optimally, iterating the cost model until it settles.
///
/// `best_len` and `best_dist` come from the match finder and do not depend
/// on costs, so they are computed once and reused across rounds — which is
/// what keeps the iteration affordable.
pub(crate) fn parse(
    data: &[u8],
    best_len: &[u16],
    best_dist: &[u16],
    length_bits: &dyn Fn(usize) -> (usize, u32),
    distance_bits: &dyn Fn(usize) -> (usize, u32),
) -> Vec<Step> {
    let mut costs = Costs::fixed();
    let mut steps = sweep(
        data,
        best_len,
        best_dist,
        &costs,
        length_bits,
        distance_bits,
    );

    for _ in 1..ROUNDS {
        let mut lit_freqs = [0u32; 288];
        let mut dist_freqs = [0u32; 30];
        let mut at = 0usize;
        for step in &steps {
            if step.length == 1 {
                lit_freqs[usize::from(data[at])] += 1;
            } else {
                let (lcode, _) = length_bits(usize::from(step.length));
                lit_freqs[257 + lcode] += 1;
                let (dcode, _) = distance_bits(usize::from(step.distance));
                dist_freqs[dcode] += 1;
            }
            at += usize::from(step.length);
        }
        lit_freqs[256] += 1;

        costs = Costs::from_histogram(&lit_freqs, &dist_freqs);
        let next = sweep(
            data,
            best_len,
            best_dist,
            &costs,
            length_bits,
            distance_bits,
        );

        // Settled: another round would rebuild the same model from the same
        // parse and return here unchanged.
        let same = next.len() == steps.len()
            && next
                .iter()
                .zip(&steps)
                .all(|(a, b)| a.length == b.length && a.distance == b.distance);
        steps = next;
        if same {
            break;
        }
    }

    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bucket tops must be exactly the lengths where the length code
    /// changes. If this drifts from the RFC's table the sweep silently
    /// considers the wrong candidates and still produces a valid stream,
    /// which is the worst way for it to be wrong.
    #[test]
    fn bucket_tops_match_the_rfc_length_codes() {
        let base: [u16; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        for code in 0..29 {
            let top = BUCKET_TOP[code];
            // The top of a bucket is one below the next bucket's base, and
            // the last bucket is the single length 258.
            let want = if code == 28 {
                258
            } else if code == 27 {
                // Code 27 runs 227..=257; 258 has its own code.
                257
            } else {
                base[code + 1] - 1
            };
            assert_eq!(top, want, "bucket {code}");
        }
    }

    #[test]
    fn bucket_tops_are_increasing() {
        for pair in BUCKET_TOP.windows(2) {
            assert!(pair[0] < pair[1], "{pair:?}");
        }
    }

    #[test]
    fn the_fixed_model_matches_the_rfc() {
        let c = Costs::fixed();
        assert_eq!(c.literal(0), 8);
        assert_eq!(c.literal(143), 8);
        assert_eq!(c.literal(144), 9);
        assert_eq!(c.literal(255), 9);
        assert_eq!(c.lit[256], 7);
        assert_eq!(c.lit[279], 7);
        assert_eq!(c.lit[280], 8);
        assert_eq!(c.dist[0], 5);
    }
}
