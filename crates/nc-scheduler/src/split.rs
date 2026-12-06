//! How many partitions a DISTRIBUTED job with an automatic split runs as
//! (`06-scheduling.md` §3): the number k whose estimated completion time (ECT_k) is lowest,
//! taken only if it beats the best single computer by the margin; otherwise one partition.

use crate::{Candidate, JobRequest, WARM_START_S, filter, score};
use serde::Serialize;

/// Split only if the split is estimated to finish in under this fraction of the time on the
/// best single computer. The margin absorbs estimation error.
pub const SPLIT_MARGIN: f64 = 0.8;
/// Each partition is a job of its own (placed, leased, reported): a small cost per partition,
/// so of two splits that finish at about the same time the one with fewer partitions wins.
pub const PER_PARTITION_S: f64 = 0.5;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SplitChoice {
    /// Partitions to run (1: not split).
    pub partitions: u32,
    /// Estimated completion on the best single computer, if any computer can take the job.
    pub ect_one_s: Option<f64>,
    /// Estimated completion of the chosen split (equal to `ect_one_s` when not split).
    pub ect_s: Option<f64>,
    /// Computers the estimate spreads the chosen partitions over.
    pub computers: u32,
    pub summary: String,
}

/// One computer that can take a partition now.
struct Lane<'a> {
    name: &'a str,
    /// Queueing, transfer and startup: paid once per computer before its first partition.
    overhead_s: f64,
    /// Compute time of the whole job on this computer.
    compute_s: f64,
    /// Partitions it can run at once (its free capacity over one partition's request).
    slots: u64,
}

/// `req.spec` is one partition's spec (resources of one partition) whose
/// `estimate.reference_runtime_s` is the time of the *whole* job on a reference computer.
pub fn choose_partitions(
    req: &JobRequest<'_>,
    candidates: &[Candidate],
    max: u32,
    reduce: bool,
) -> SplitChoice {
    let max = max.max(1);
    let r = &req.spec.resources;
    let lanes: Vec<Lane<'_>> = candidates
        .iter()
        .filter_map(|c| {
            let gpu = filter(req, c).ok()?;
            let t = score(req, c, gpu);
            let cpu = c.capacity.cpu_millicores.schedulable() / r.cpu_millicores.max(1);
            let mem = c.capacity.memory_bytes.schedulable() / r.memory_bytes.max(1);
            let mut slots = cpu.min(mem);
            if r.gpu.is_some() {
                slots = slots.min(1); // one partition per granted GPU
            }
            Some(Lane {
                name: &c.name,
                overhead_s: t.ect_s - t.compute_s,
                compute_s: t.compute_s,
                slots: slots.clamp(1, u64::from(max)),
            })
        })
        .collect();

    // The group's own costs, the same whether or not it splits.
    let tail_s = PER_PARTITION_S + if reduce { WARM_START_S } else { 0.0 };
    let Some(best) = lanes
        .iter()
        .min_by(|a, b| (a.overhead_s + a.compute_s).total_cmp(&(b.overhead_s + b.compute_s)))
    else {
        let k = max.min(candidates.len().max(1) as u32);
        return SplitChoice {
            partitions: k,
            ect_one_s: None,
            ect_s: None,
            computers: 0,
            summary: format!(
                "No computer can take a partition right now: split into {k}, one per computer in the group"
            ),
        };
    };
    let ect_one = best.overhead_s + best.compute_s + tail_s;

    // ECT_k: list scheduling of k equal parts, each to the computer where it would finish
    // first. Parts beyond a computer's slots queue behind its earlier ones.
    let split = |k: u32| -> (f64, u32) {
        let mut parts = vec![0u64; lanes.len()];
        let finish = |i: usize, n: u64| {
            let l = &lanes[i];
            l.overhead_s + n.div_ceil(l.slots) as f64 * l.compute_s / f64::from(k)
        };
        for _ in 0..k {
            let i = (0..lanes.len())
                .min_by(|&a, &b| finish(a, parts[a] + 1).total_cmp(&finish(b, parts[b] + 1)))
                .unwrap_or(0);
            parts[i] += 1;
        }
        let makespan = (0..lanes.len())
            .filter(|&i| parts[i] > 0)
            .map(|i| finish(i, parts[i]))
            .fold(0.0, f64::max);
        let used = parts.iter().filter(|&&n| n > 0).count() as u32;
        (makespan + tail_s + PER_PARTITION_S * f64::from(k - 1), used)
    };
    let (mut k, mut ect, mut used) = (1, ect_one, 1);
    for n in 2..=max {
        let (e, u) = split(n);
        if e < ect - 1e-9 {
            (k, ect, used) = (n, e, u);
        }
    }
    if k > 1 && ect < SPLIT_MARGIN * ect_one {
        return SplitChoice {
            partitions: k,
            ect_one_s: Some(ect_one),
            ect_s: Some(ect),
            computers: used,
            summary: format!(
                "Split into {k} partitions over {used} computer{}: about {ect:.0} s, against {ect_one:.0} s on {} alone",
                if used == 1 { "" } else { "s" },
                best.name
            ),
        };
    }
    let summary = if k > 1 {
        format!(
            "Not split: {} alone takes about {ect_one:.0} s, and the best split ({k} partitions, {ect:.0} s) is not 20% faster",
            best.name
        )
    } else {
        format!(
            "Not split: {} alone finishes soonest (about {ect_one:.0} s)",
            best.name
        )
    };
    SplitChoice {
        partitions: 1,
        ect_one_s: Some(ect_one),
        ect_s: Some(ect_one),
        computers: 1,
        summary,
    }
}
