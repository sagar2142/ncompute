//! Resource model: requests and the five capacity layers
//! (`docs/architecture/06-scheduling.md` §1).

use crate::hardware::ComputeCapability;
use serde::{Deserialize, Serialize};

/// The five layers tracked for every resource quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Layers {
    /// What the hardware has.
    pub physical: u64,
    /// Physical minus what the OS and the owner's own applications use right now.
    pub available: u64,
    /// Owner-authorized ceiling for Ncompute.
    pub contributed: u64,
    /// Held by accepted reservations and running work.
    pub reserved: u64,
    /// Actually consumed by Ncompute workloads (measured).
    pub utilized: u64,
}

impl Layers {
    /// `min(contributed, available + reserved) − reserved`.
    ///
    /// `available` is measured *including* the usage of our own running workloads, so the
    /// headroom our reservations already occupy is added back before subtracting them.
    /// Without this, a running job would be double-counted against the device.
    pub fn schedulable(&self) -> u64 {
        let ceiling = self
            .contributed
            .min(self.available.saturating_add(self.utilized));
        ceiling.saturating_sub(self.reserved)
    }

    /// Scale the contribution by an admission fraction (health engine output).
    pub fn with_admission(mut self, fraction: f32) -> Self {
        let f = f64::from(fraction.clamp(0.0, 1.0));
        self.contributed = (self.contributed as f64 * f).floor() as u64;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GpuRequirement {
    pub vram_bytes: u64,
    pub min_compute_capability: Option<ComputeCapability>,
    /// Minimum CUDA driver API version, e.g. "12.1".
    pub min_cuda_driver: Option<String>,
}

/// What one task needs on a single device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ResourceRequest {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub storage_bytes: u64,
    pub gpu: Option<GpuRequirement>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuCapacity {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub shared: bool,
    /// 1 if the GPU slot is free for a new exclusive task, tracked as layers of {0,1}.
    pub slot: Layers,
    pub vram_bytes: Layers,
    pub compute_capability: Option<ComputeCapability>,
    pub cuda_driver_version: Option<String>,
}

/// Full capacity picture for one device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CapacityView {
    pub cpu_millicores: Layers,
    pub memory_bytes: Layers,
    pub storage_bytes: Layers,
    pub gpus: Vec<GpuCapacity>,
}

impl CapacityView {
    /// True if `req` fits within schedulable capacity on every resource kind.
    /// Returns the index of the GPU that would be used, if one is required.
    pub fn fits(&self, req: &ResourceRequest) -> Result<Option<u32>, FitFailure> {
        if req.cpu_millicores > self.cpu_millicores.schedulable() {
            return Err(FitFailure::Cpu {
                requested: req.cpu_millicores,
                schedulable: self.cpu_millicores.schedulable(),
            });
        }
        if req.memory_bytes > self.memory_bytes.schedulable() {
            return Err(FitFailure::Memory {
                requested: req.memory_bytes,
                schedulable: self.memory_bytes.schedulable(),
            });
        }
        if req.storage_bytes > self.storage_bytes.schedulable() {
            return Err(FitFailure::Storage {
                requested: req.storage_bytes,
                schedulable: self.storage_bytes.schedulable(),
            });
        }
        let Some(g) = &req.gpu else { return Ok(None) };
        let mut best: Option<(u32, u64)> = None;
        let mut last_reason = FitFailure::NoGpu;
        for gpu in &self.gpus {
            if !gpu.shared {
                last_reason = FitFailure::GpuNotShared { index: gpu.index };
                continue;
            }
            if gpu.slot.schedulable() == 0 {
                last_reason = FitFailure::GpuBusy { index: gpu.index };
                continue;
            }
            if let Some(min) = g.min_compute_capability {
                if gpu.compute_capability.is_none_or(|cc| cc < min) {
                    last_reason = FitFailure::ComputeCapability { index: gpu.index };
                    continue;
                }
            }
            if let Some(min) = &g.min_cuda_driver {
                let ok = gpu
                    .cuda_driver_version
                    .as_deref()
                    .is_some_and(|have| version_ge(have, min));
                if !ok {
                    last_reason = FitFailure::CudaDriver { index: gpu.index };
                    continue;
                }
            }
            let free = gpu.vram_bytes.schedulable();
            if g.vram_bytes > free {
                last_reason = FitFailure::Vram {
                    index: gpu.index,
                    requested: g.vram_bytes,
                    schedulable: free,
                };
                continue;
            }
            // Best fit: smallest sufficient free VRAM keeps large GPUs available.
            if best.is_none_or(|(_, f)| free < f) {
                best = Some((gpu.index, free));
            }
        }
        best.map(|(i, _)| Some(i)).ok_or(last_reason)
    }
}

/// Compare dotted numeric versions ("12.8" >= "12.1").
pub fn version_ge(have: &str, need: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    let (a, b) = (parse(have), parse(need));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "resource", rename_all = "snake_case")]
pub enum FitFailure {
    #[error("cpu: requested {requested}m > schedulable {schedulable}m")]
    Cpu { requested: u64, schedulable: u64 },
    #[error("memory: requested {requested} B > schedulable {schedulable} B")]
    Memory { requested: u64, schedulable: u64 },
    #[error("storage: requested {requested} B > schedulable {schedulable} B")]
    Storage { requested: u64, schedulable: u64 },
    #[error("no GPU on device")]
    NoGpu,
    #[error("gpu{index} not shared by owner")]
    GpuNotShared { index: u32 },
    #[error("gpu{index} slot busy")]
    GpuBusy { index: u32 },
    #[error("gpu{index} compute capability too low or unknown")]
    ComputeCapability { index: u32 },
    #[error("gpu{index} CUDA driver too old or unknown")]
    CudaDriver { index: u32 },
    #[error("gpu{index} VRAM: requested {requested} B > schedulable {schedulable} B")]
    Vram {
        index: u32,
        requested: u64,
        schedulable: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layers(
        physical: u64,
        available: u64,
        contributed: u64,
        reserved: u64,
        utilized: u64,
    ) -> Layers {
        Layers {
            physical,
            available,
            contributed,
            reserved,
            utilized,
        }
    }

    #[test]
    fn schedulable_respects_contribution_and_owner_usage() {
        // 16 cores, owner uses 4 (available 12), contributes 8, nothing reserved.
        assert_eq!(layers(16_000, 12_000, 8_000, 0, 0).schedulable(), 8_000);
        // Owner load grows: only 5 cores available → Ncompute yields.
        assert_eq!(layers(16_000, 5_000, 8_000, 0, 0).schedulable(), 5_000);
        // 3 cores reserved and in use by our job; available measured after our use.
        assert_eq!(
            layers(16_000, 9_000, 8_000, 3_000, 3_000).schedulable(),
            5_000
        );
        // Never negative.
        assert_eq!(layers(16_000, 0, 8_000, 8_000, 0).schedulable(), 0);
    }

    #[test]
    fn admission_scales_contribution() {
        let l = layers(100, 100, 80, 0, 0).with_admission(0.5);
        assert_eq!(l.contributed, 40);
        assert_eq!(l.schedulable(), 40);
    }

    #[test]
    fn version_compare() {
        assert!(version_ge("12.8", "12.1"));
        assert!(version_ge("12.10", "12.9"));
        assert!(!version_ge("11.8", "12.0"));
        assert!(version_ge("12", "12.0"));
    }

    #[test]
    fn gpu_fit_picks_best_fit_and_explains_failure() {
        let gpu = |index, free_vram: u64, shared| GpuCapacity {
            index,
            uuid: format!("GPU-{index}"),
            name: "test".into(),
            shared,
            slot: layers(1, 1, 1, 0, 0),
            vram_bytes: layers(8 << 30, free_vram, free_vram, 0, 0),
            compute_capability: Some(ComputeCapability { major: 8, minor: 6 }),
            cuda_driver_version: Some("12.8".into()),
        };
        let view = CapacityView {
            cpu_millicores: layers(8000, 8000, 8000, 0, 0),
            memory_bytes: layers(1 << 34, 1 << 34, 1 << 33, 0, 0),
            storage_bytes: layers(1 << 40, 1 << 40, 1 << 35, 0, 0),
            gpus: vec![
                gpu(0, 6 << 30, true),
                gpu(1, 3 << 30, true),
                gpu(2, 8 << 30, false),
            ],
        };
        let mut req = ResourceRequest {
            cpu_millicores: 1000,
            memory_bytes: 1 << 30,
            storage_bytes: 0,
            gpu: Some(GpuRequirement {
                vram_bytes: 2 << 30,
                ..Default::default()
            }),
        };
        assert_eq!(view.fits(&req), Ok(Some(1)));
        req.gpu.as_mut().unwrap().vram_bytes = 7 << 30;
        assert!(matches!(
            view.fits(&req),
            Err(FitFailure::GpuNotShared { index: 2 })
        ));
        req.gpu = None;
        req.cpu_millicores = 9000;
        assert!(matches!(view.fits(&req), Err(FitFailure::Cpu { .. })));
    }
}
