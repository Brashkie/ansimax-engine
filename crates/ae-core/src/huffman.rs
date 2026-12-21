//! Length-limited Huffman code construction.
//!
//! DEFLATE caps code lengths at 15 bits, and plain Huffman does not respect
//! a cap: a sufficiently skewed frequency distribution produces codes longer
//! than that. Every encoder has to deal with it, and there are two ways.
//!
//! **What zlib does.** Build the unlimited Huffman tree, then walk the
//! overflowing leaves upward, stealing depth from shallower siblings until
//! nothing exceeds the cap. Fast, and a heuristic: the result is valid,
//! usually close to optimal, and not optimal.
//!
//! **What this does.** Package-merge (Larmore & Hirschberg, 1990), which is
//! optimal: among all prefix codes with no code longer than `L` bits, it
//! finds one minimizing the total encoded length. Not approximately — it is
//! a solution to the coin collector's problem and the correspondence is
//! exact.
//!
//! The reduction: a symbol of frequency `f` becomes `L` coins, one of each
//! denomination 2^-1 … 2^-L, every one with numismatic value `f`. Choosing a
//! code is choosing, for total denomination exactly `n - 1`, the cheapest
//! set of coins where a symbol's coin of denomination 2^-d is only taken if
//! its 2^-(d-1) coin was. The number of coins taken for a symbol is its code
//! length, and the Kraft sum is the total denomination. Package-merge solves
//! that in O(nL), and the boundary variant used here does it in O(n) space
//! by keeping only two lookahead chains per level.
//!
//! ## Measured, and the answer was no
//!
//! The first version of this file claimed package-merge buys bytes. It does
//! not, on anything DEFLATE actually sees.
//!
//! Across this project's corpora — scanline ramps, text, source code, a
//! distribution deliberately skewed toward one byte — the 15-bit cap binds
//! on **0 of 6 alphabets**, and the deepest unlimited code is **14 bits**.
//! When the cap does not bind, the constrained and unconstrained problems
//! are the same problem, plain Huffman already solves it optimally, and
//! package-merge returns the identical code. The saving over the heuristic
//! was **0 bytes, 0.000%**. The test that measures it is in `deflate.rs`
//! and it prints both numbers, so the claim stays checked rather than
//! remembered.
//!
//! Making the cap bind takes Fibonacci-shaped frequencies, where each weight
//! is the sum of the two below it and the tree degenerates into a chain.
//! That is a thing data can be, and a compressor must not produce an invalid
//! code when it is.
//!
//! So the construction stayed and the order changed. [`length_limited`]
//! builds the plain two-queue Huffman code first and returns it when it fits
//! — which is essentially always, and when it fits it is already optimal.
//! Package-merge runs only when the cap actually binds. That took the
//! construction from **46 µs to 5.8 µs** per 288-symbol alphabet with no
//! change to a single output byte, and kept the guarantee for the input that
//! needs it. The net, not the road.

/// What DEFLATE allows for the literal/length and distance alphabets.
pub const MAX_BITS: usize = 15;
/// What it allows for the code-length alphabet, which is sent with 3-bit lengths.
pub const MAX_CLEN_BITS: usize = 7;

/// Plain Huffman code lengths, with no limit.
///
/// Returns the depth of each present symbol. Optimal when unconstrained,
/// which is the whole point: if nothing it produces exceeds the cap, it is
/// optimal *under* the cap too, and the expensive construction can be
/// skipped.
///
/// Two queues rather than a heap. The leaves are sorted once, and internal
/// nodes come out of the merge already in weight order, so each step is two
/// front-peeks instead of a sift.
fn plain_lengths(leaves: &[(u64, usize)], out: &mut [u8]) -> u8 {
    let n = leaves.len();
    debug_assert!(n >= 2);

    // Arena of n leaves followed by n-1 internal nodes.
    let mut left = vec![usize::MAX; 2 * n - 1];
    let mut right = vec![usize::MAX; 2 * n - 1];
    let mut weight = vec![0u64; 2 * n - 1];
    for (i, &(w, _)) in leaves.iter().enumerate() {
        weight[i] = w;
    }

    // Front indices into the two queues: leaves 0..n, internals n..next.
    let mut leaf_at = 0usize;
    let mut int_at = n;
    let mut next = n;

    let take = |leaf_at: &mut usize, int_at: &mut usize, next: usize, weight: &[u64]| -> usize {
        let leaf_left = *leaf_at < n;
        let int_left = *int_at < next;
        if leaf_left && (!int_left || weight[*leaf_at] <= weight[*int_at]) {
            let i = *leaf_at;
            *leaf_at += 1;
            i
        } else {
            let i = *int_at;
            *int_at += 1;
            i
        }
    };

    while next < 2 * n - 1 {
        let a = take(&mut leaf_at, &mut int_at, next, &weight);
        let b = take(&mut leaf_at, &mut int_at, next, &weight);
        weight[next] = weight[a] + weight[b];
        left[next] = a;
        right[next] = b;
        next += 1;
    }

    // Depths, iteratively: the tree can be 200-odd deep on a pathological
    // distribution, which is exactly the case this function exists to detect,
    // and recursing there would risk the stack.
    let root = 2 * n - 2;
    let mut deepest = 0u8;
    let mut stack = vec![(root, 0u32)];
    while let Some((node, depth)) = stack.pop() {
        if left[node] == usize::MAX {
            let d = u8::try_from(depth.min(255)).unwrap_or(255);
            out[node] = d;
            deepest = deepest.max(d);
        } else {
            stack.push((left[node], depth + 1));
            stack.push((right[node], depth + 1));
        }
    }

    deepest
}

/// A link in a chain of packages at one level.
///
/// `count` is the number of leaves, taken from the front of the frequency-
/// sorted list, that this chain covers. That it is always a *prefix* is the
/// insight the whole algorithm turns on: the selected set at each level is
/// monotone in frequency, so membership never has to be tracked per symbol.
/// A first attempt here did track it, as a bitmap OR'd on merge, and was
/// wrong for exactly that reason — a package can cover the same symbol twice
/// and a set loses the multiplicity.
#[derive(Clone, Copy)]
struct Chain {
    weight: u64,
    count: usize,
    /// Index of the chain one level down, if any.
    tail: Option<u32>,
}

/// Assign a code length to each symbol, minimizing total encoded bits subject
/// to no length exceeding `limit`.
///
/// `freqs[sym]` is how often the symbol occurs; zero means absent, and absent
/// symbols get length 0. The returned vector is the same length as `freqs`.
///
/// # Panics
///
/// If `limit` is zero or above 32, or if the alphabet has more present
/// symbols than `2^limit` can address — neither is reachable from DEFLATE's
/// fixed alphabet sizes.
#[must_use]
pub fn length_limited(freqs: &[u32], limit: usize) -> Vec<u8> {
    assert!(
        limit > 0 && limit <= 32,
        "a code length limit of {limit} is not usable"
    );

    let mut lengths = vec![0u8; freqs.len()];

    // Only symbols that actually occur take part.
    let mut leaves: Vec<(u64, usize)> = freqs
        .iter()
        .enumerate()
        .filter(|&(_, &f)| f > 0)
        .map(|(sym, &f)| (u64::from(f), sym))
        .collect();

    match leaves.len() {
        0 => return lengths,
        // One symbol still needs one bit: a zero-bit code cannot be read.
        1 => {
            lengths[leaves[0].1] = 1;
            return lengths;
        }
        _ => {}
    }

    assert!(
        leaves.len() <= 1usize << limit.min(31),
        "{} symbols cannot fit in {limit}-bit codes",
        leaves.len()
    );

    // Ties broken by symbol index, so two runs over the same input produce
    // the same bytes. A compressor that is not deterministic cannot be
    // checked for byte-identity, and this project checks everything that way.
    leaves.sort_unstable();
    let n = leaves.len();

    // Plain Huffman first. On real DEFLATE alphabets the 15-bit cap does not
    // bind — measured at 0 of 6 alphabets across this project's corpora,
    // with the deepest unlimited code at 14 bits — so this is the path taken
    // essentially always, and when it is taken its answer is already optimal.
    // Package-merge below is the net, not the road.
    {
        let mut depths = vec![0u8; n];
        let deepest = plain_lengths(&leaves, &mut depths);
        if usize::from(deepest) <= limit {
            for (i, &(_, sym)) in leaves.iter().enumerate() {
                lengths[sym] = depths[i];
            }
            debug_assert!(is_valid_kraft(&lengths, limit));
            return lengths;
        }
    }

    // Each level keeps only its two most recent chains — that is the
    // "boundary" in boundary package-merge, and what turns the textbook
    // algorithm's O(nL) space into O(n).
    let mut pool: Vec<Chain> = Vec::with_capacity(2 * n * limit);
    pool.push(Chain {
        weight: leaves[0].0,
        count: 1,
        tail: None,
    });
    pool.push(Chain {
        weight: leaves[1].0,
        count: 2,
        tail: None,
    });
    let mut lists: Vec<[u32; 2]> = vec![[0, 1]; limit];

    // A code over n symbols has n-1 internal nodes; two chains already exist.
    for _ in 2..(2 * n - 2) {
        boundary_pm(&mut lists, &leaves, n, &mut pool, limit - 1);
    }

    // Walk the top chain down. Each link says how many of the sorted leaves
    // are still "alive" at that level, so each one adds a bit to that prefix.
    let mut node = Some(lists[limit - 1][1]);
    while let Some(index) = node {
        let chain = pool[index as usize];
        for &(_, sym) in leaves.iter().take(chain.count) {
            lengths[sym] += 1;
        }
        node = chain.tail;
    }

    debug_assert!(
        is_valid_kraft(&lengths, limit),
        "package-merge produced an invalid code for {freqs:?}"
    );
    lengths
}

/// Advance one level of the boundary package-merge.
///
/// Either the next leaf is cheaper than packaging the two chains below it —
/// in which case the leaf joins — or it is not, and the package does,
/// consuming the level below and recursing to refill it.
fn boundary_pm(
    lists: &mut [[u32; 2]],
    leaves: &[(u64, usize)],
    n: usize,
    pool: &mut Vec<Chain>,
    level: usize,
) {
    let last_count = pool[lists[level][1] as usize].count;

    // The bottom level has nothing to package; once it has taken every leaf
    // there is nothing left to do.
    if level == 0 && last_count >= n {
        return;
    }

    let old = lists[level][1];

    let fresh = if level == 0 {
        Chain {
            weight: leaves[last_count].0,
            count: last_count + 1,
            tail: None,
        }
    } else {
        let sum =
            pool[lists[level - 1][0] as usize].weight + pool[lists[level - 1][1] as usize].weight;

        if last_count < n && sum > leaves[last_count].0 {
            // The leaf is cheaper than the package, so it joins instead and
            // the level below keeps its two lookahead chains.
            Chain {
                weight: leaves[last_count].0,
                count: last_count + 1,
                tail: pool[old as usize].tail,
            }
        } else {
            let chain = Chain {
                weight: sum,
                count: last_count,
                tail: Some(lists[level - 1][1]),
            };
            // The package consumed both chains below; refill them.
            let index = u32::try_from(pool.len()).expect("pool fits in u32");
            pool.push(chain);
            lists[level] = [old, index];
            boundary_pm(lists, leaves, n, pool, level - 1);
            boundary_pm(lists, leaves, n, pool, level - 1);
            return;
        }
    };

    let index = u32::try_from(pool.len()).expect("pool fits in u32");
    pool.push(fresh);
    lists[level] = [old, index];
}

/// Kraft's equality: a complete prefix code's lengths satisfy
/// `sum(2^-len) == 1`. Checked in debug builds because a code that violates
/// it produces a stream no decoder will read, and the failure would surface
/// far from here.
fn is_valid_kraft(lengths: &[u8], limit: usize) -> bool {
    let mut sum: u64 = 0;
    let one: u64 = 1 << limit;
    for &len in lengths {
        if len == 0 {
            continue;
        }
        if len as usize > limit {
            return false;
        }
        sum += one >> len;
    }
    sum == one
}

/// Turn code lengths into canonical codes, as RFC 1951 §3.2.2 defines them.
///
/// Returned codes are MSB-first; the writer emits them reversed, because
/// DEFLATE packs Huffman codes starting from the most significant bit while
/// everything else in the format is LSB-first.
#[must_use]
pub fn canonical_codes(lengths: &[u8], limit: usize) -> Vec<u16> {
    let mut count = vec![0u16; limit + 1];
    for &len in lengths {
        if len > 0 {
            count[len as usize] += 1;
        }
    }

    let mut next = vec![0u16; limit + 2];
    let mut code: u16 = 0;
    for len in 1..=limit {
        code = (code + count[len - 1]) << 1;
        next[len] = code;
    }

    let mut codes = vec![0u16; lengths.len()];
    for (sym, &len) in lengths.iter().enumerate() {
        if len > 0 {
            codes[sym] = next[len as usize];
            next[len as usize] += 1;
        }
    }
    codes
}

/// A stand-in for zlib's approach, kept so the optimal construction has
/// something honest to be better than: plain Huffman by repeated merge, then
/// overflowing lengths clamped and the code re-balanced until Kraft holds.
///
/// Never used to encode anything. It exists only to be measured against, in
/// `huffman`'s property test and in `deflate`'s histogram comparison — an
/// optimization with no baseline beside it is a claim, not a measurement.
#[must_use]
pub fn greedy_limited_for_comparison(freqs: &[u32], limit: usize) -> Vec<u8> {
    #[derive(Clone)]
    struct Node {
        weight: u64,
        leaves: Vec<usize>,
    }

    let present: Vec<usize> = (0..freqs.len()).filter(|&i| freqs[i] > 0).collect();
    let mut lengths = vec![0u8; freqs.len()];
    if present.len() < 2 {
        if let Some(&only) = present.first() {
            lengths[only] = 1;
        }
        return lengths;
    }

    let mut nodes: Vec<Node> = present
        .iter()
        .map(|&s| Node {
            weight: u64::from(freqs[s]),
            leaves: vec![s],
        })
        .collect();
    while nodes.len() > 1 {
        nodes.sort_by_key(|n| n.weight);
        let a = nodes.remove(0);
        let b = nodes.remove(0);
        for &leaf in a.leaves.iter().chain(&b.leaves) {
            lengths[leaf] += 1;
        }
        let mut leaves = a.leaves;
        leaves.extend(b.leaves);
        nodes.push(Node {
            weight: a.weight + b.weight,
            leaves,
        });
    }

    for len in &mut lengths {
        if (*len as usize) > limit {
            #[allow(clippy::cast_possible_truncation, reason = "limit <= 32")]
            {
                *len = limit as u8;
            }
        }
    }
    let one: i64 = 1 << limit;
    let mut sum: i64 = lengths.iter().filter(|&&l| l > 0).map(|&l| one >> l).sum();
    while sum > one {
        let victim = lengths
            .iter()
            .enumerate()
            .filter(|&(_, &l)| l > 0 && (l as usize) < limit)
            .min_by_key(|&(_, &l)| l)
            .map(|(i, _)| i);
        match victim {
            Some(i) => {
                sum -= one >> lengths[i];
                lengths[i] += 1;
                sum += one >> lengths[i];
            }
            None => break,
        }
    }
    lengths
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Total bits a code costs for a given frequency distribution.
    fn cost(freqs: &[u32], lengths: &[u8]) -> u64 {
        freqs
            .iter()
            .zip(lengths)
            .map(|(&f, &l)| u64::from(f) * u64::from(l))
            .sum()
    }

    #[test]
    fn empty_and_single_symbol_alphabets() {
        assert_eq!(length_limited(&[], 15), Vec::<u8>::new());
        assert_eq!(length_limited(&[0, 0, 0], 15), vec![0, 0, 0]);
        // One symbol still gets one bit.
        assert_eq!(length_limited(&[0, 7, 0], 15), vec![0, 1, 0]);
    }

    #[test]
    fn two_symbols_get_one_bit_each() {
        assert_eq!(length_limited(&[1, 1], 15), vec![1, 1]);
        assert_eq!(length_limited(&[100, 1], 15), vec![1, 1]);
    }

    #[test]
    fn produces_a_complete_code() {
        // Kraft equality is the property that makes a code decodable at all.
        let cases: &[&[u32]] = &[
            &[1, 1, 1, 1],
            &[5, 3, 2, 1],
            &[1, 2, 4, 8, 16, 32, 64, 128],
            &[100, 1, 1, 1, 1, 1, 1, 1, 1, 1],
        ];
        for freqs in cases {
            let lengths = length_limited(freqs, 15);
            assert!(
                is_valid_kraft(&lengths, 15),
                "freqs {freqs:?} -> {lengths:?}"
            );
        }
    }

    #[test]
    fn respects_the_limit_on_a_distribution_that_would_overflow_it() {
        // Fibonacci frequencies are the classic worst case: plain Huffman
        // gives the rarest symbol a code as long as the alphabet.
        let mut freqs = vec![1u32, 1];
        while freqs.len() < 20 {
            let next = freqs[freqs.len() - 1] + freqs[freqs.len() - 2];
            freqs.push(next);
        }
        for limit in [7usize, 9, 15] {
            let lengths = length_limited(&freqs, limit);
            assert!(
                lengths.iter().all(|&l| (l as usize) <= limit),
                "limit {limit} violated: {lengths:?}"
            );
            assert!(is_valid_kraft(&lengths, limit), "limit {limit}");
        }
    }

    #[test]
    fn matches_plain_huffman_when_the_limit_does_not_bind() {
        // With a limit nothing reaches, package-merge must find the plain
        // Huffman cost exactly — it is optimal, and so is Huffman there.
        let freqs = [8u32, 6, 5, 3, 2, 1];
        let lengths = length_limited(&freqs, 15);
        // Huffman cost is the sum of the internal node weights along the
        // merge order: 1+2=3, 3+3=6, 5+6=11, 6+8=14, 11+14=25. That totals
        // 59, not the 61 written here first — the arithmetic was mine and
        // the algorithm was right.
        assert_eq!(cost(&freqs, &lengths), 59);
    }

    #[test]
    fn is_never_worse_than_the_greedy_heuristic() {
        // The claim the whole module rests on. `greedy` is zlib's shape:
        // plain Huffman, then push overflowing leaves up.
        let mut seed = 0x9E37_79B9u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };

        for round in 0..200 {
            let n = 4 + (next() % 60) as usize;
            let freqs: Vec<u32> = (0..n).map(|_| 1 + next() % 10_000).collect();
            let limit = 7 + (next() % 9) as usize;

            let optimal = length_limited(&freqs, limit);
            let heuristic = greedy_limited(&freqs, limit);

            assert!(is_valid_kraft(&optimal, limit), "round {round}");
            assert!(
                cost(&freqs, &optimal) <= cost(&freqs, &heuristic),
                "round {round}: package-merge {} > greedy {}",
                cost(&freqs, &optimal),
                cost(&freqs, &heuristic),
            );
        }
    }

    use super::greedy_limited_for_comparison as greedy_limited;

    #[test]
    fn canonical_codes_are_prefix_free() {
        let lengths = length_limited(&[8, 6, 5, 3, 2, 1], 15);
        let codes = canonical_codes(&lengths, 15);
        // No code may be a prefix of another.
        for (i, (&ci, &li)) in codes.iter().zip(&lengths).enumerate() {
            if li == 0 {
                continue;
            }
            for (j, (&cj, &lj)) in codes.iter().zip(&lengths).enumerate() {
                if i == j || lj == 0 || lj < li {
                    continue;
                }
                let shifted = cj >> (lj - li);
                assert_ne!(shifted, ci, "code {j} has code {i} as a prefix");
            }
        }
    }
}
