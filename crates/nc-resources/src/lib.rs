//! Universal hardware resource manager.
//!
//! Combines four inputs into the five-layer [`CapacityView`]:
//! inventory (physical), telemetry (available), owner policy × health admission
//! (contributed), and this ledger (reserved), plus measured workload usage (utilized).
//!
//! Invariant (property-tested): the ledger never accepts a reservation that would push
//! `reserved` above `contributed` on any resource.

use chrono::{DateTime, Utc};
use nc_core::hardware::{HardwareInventory, TelemetrySample};
use nc_core::health::AdmissionPolicy;
use nc_core::policy::SharingPolicy;
use nc_core::resources::{CapacityView, FitFailure, GpuCapacity, Layers, ResourceRequest};
use nc_core::{Epoch, JobId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReservationId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationState {
    /// Held for an incoming job/migration; expires if not activated.
    Pending,
    /// Backing a running workload.
    Active,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reservation {
    pub id: ReservationId,
    pub job_id: JobId,
    pub epoch: Epoch,
    pub request: ResourceRequest,
    pub gpu_index: Option<u32>,
    pub state: ReservationState,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Processor load of others that is not taken off the capacity: 10% of the computer, at most one
/// core. Above that the allowance fades, and from twice as much on, all of it counts. No computer
/// is ever fully idle, so without this a job that asks for every shared core of a computer that
/// shares all of them would wait forever ("requested 2000m > schedulable 1940m"). The processor
/// is shared by time, unlike memory, so such a job just runs slightly slower.
const BACKGROUND_CPU_MAX_MILLICORES: u64 = 1000;

/// Processor capacity that is free, `ours` (measured use of our own jobs) still counted as used.
fn available_cpu(physical: u64, busy: u64, ours: u64) -> u64 {
    let background = (physical / 10).min(BACKGROUND_CPU_MAX_MILLICORES);
    let ours = ours.min(busy);
    let others = busy - ours;
    let counted = others.min(others.saturating_sub(background) * 2);
    physical.saturating_sub(ours + counted)
}

/// Measured consumption by Ncompute workloads (from container stats).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Utilization {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub storage_bytes: u64,
    /// Per GPU index: VRAM used by our workloads.
    pub gpu_vram_bytes: BTreeMap<u32, u64>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ReserveError {
    #[error("sharing is disabled by the owner")]
    SharingDisabled,
    #[error("health admission closed")]
    AdmissionClosed,
    #[error("does not fit: {0}")]
    DoesNotFit(#[from] FitFailure),
    #[error("job already holds reservation {0:?}")]
    Duplicate(ReservationId),
}

/// Inputs needed to compute capacity. Borrowed, so the ledger stays pure.
#[derive(Debug, Clone, Copy)]
pub struct CapacityInputs<'a> {
    pub inventory: &'a HardwareInventory,
    /// `None` = no telemetry yet: available capacity is treated as zero (conservative).
    pub sample: Option<&'a TelemetrySample>,
    pub policy: &'a SharingPolicy,
    pub admission: &'a AdmissionPolicy,
    pub utilized: &'a Utilization,
}

#[derive(Debug, Default, Clone)]
pub struct ResourceLedger {
    reservations: BTreeMap<ReservationId, Reservation>,
}

impl ResourceLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reservations(&self) -> impl Iterator<Item = &Reservation> {
        self.reservations.values()
    }

    pub fn get(&self, id: ReservationId) -> Option<&Reservation> {
        self.reservations.get(&id)
    }

    pub fn by_job(&self, job: JobId) -> Option<&Reservation> {
        self.reservations.values().find(|r| r.job_id == job)
    }

    /// Compute the five-layer view.
    pub fn view(&self, inp: CapacityInputs<'_>) -> CapacityView {
        let inv = inp.inventory;
        let pol = inp.policy;
        let adm = inp.admission;
        let frac = if pol.enabled && adm.allow_new_work {
            adm.max_fraction_of_contribution
        } else {
            0.0
        };
        let enabled = pol.enabled;

        let (mut res_cpu, mut res_mem, mut res_sto) = (0u64, 0u64, 0u64);
        let mut res_gpu_slots: BTreeMap<u32, u64> = BTreeMap::new();
        let mut res_gpu_vram: BTreeMap<u32, u64> = BTreeMap::new();
        for r in self.reservations.values() {
            res_cpu += r.request.cpu_millicores;
            res_mem += r.request.memory_bytes;
            res_sto += r.request.storage_bytes;
            if let (Some(i), Some(g)) = (r.gpu_index, &r.request.gpu) {
                *res_gpu_slots.entry(i).or_default() += 1;
                *res_gpu_vram.entry(i).or_default() += g.vram_bytes;
            }
        }

        let cpu_phys = u64::from(inv.cpu.logical_cores) * 1000;
        let cpu_avail = inp.sample.map_or(0, |s| {
            let busy = f64::from(s.cpu.utilization_pct).clamp(0.0, 100.0) / 100.0;
            available_cpu(
                cpu_phys,
                (cpu_phys as f64 * busy) as u64,
                inp.utilized.cpu_millicores,
            )
        });
        let cpu = Layers {
            physical: cpu_phys,
            available: cpu_avail,
            contributed: if enabled { pol.cpu_millicores() } else { 0 },
            reserved: res_cpu,
            utilized: inp.utilized.cpu_millicores,
        }
        .with_admission(frac);

        let memory = Layers {
            physical: inv.memory.total_bytes,
            available: inp.sample.map_or(0, |s| s.memory.available_bytes),
            contributed: if enabled { pol.memory.max_bytes } else { 0 },
            reserved: res_mem,
            utilized: inp.utilized.memory_bytes,
        }
        .with_admission(frac);

        let storage = Layers {
            physical: inp.sample.map_or(0, |s| s.storage.data_volume_total_bytes),
            available: inp
                .sample
                .map_or(0, |s| s.storage.data_volume_available_bytes),
            contributed: if enabled { pol.storage.max_bytes } else { 0 },
            reserved: res_sto,
            utilized: inp.utilized.storage_bytes,
        };
        // Storage is not thermally constrained; admission fraction does not apply.

        let gpus = inv
            .gpus
            .iter()
            .map(|g| {
                let share = pol.gpu_share(&g.uuid);
                let blocked = adm.blocked_gpus.contains(&g.index) || !adm.allow_new_work;
                let shared = share.is_some() && !blocked;
                let sample = inp
                    .sample
                    .and_then(|s| s.gpus.iter().find(|x| x.uuid == g.uuid));
                let vram_used = sample.and_then(|x| x.vram_used_bytes);
                let ours = inp
                    .utilized
                    .gpu_vram_bytes
                    .get(&g.index)
                    .copied()
                    .unwrap_or(0);
                GpuCapacity {
                    index: g.index,
                    uuid: g.uuid.clone(),
                    name: g.name.clone(),
                    shared,
                    slot: Layers {
                        physical: 1,
                        available: u64::from(sample.is_some_and(|x| x.error.is_none())),
                        contributed: u64::from(shared),
                        reserved: res_gpu_slots.get(&g.index).copied().unwrap_or(0),
                        utilized: u64::from(ours > 0),
                    },
                    vram_bytes: Layers {
                        physical: g.vram_total_bytes,
                        available: vram_used.map_or(0, |u| g.vram_total_bytes.saturating_sub(u)),
                        contributed: if shared {
                            share.map_or(0, |s| s.max_vram_bytes)
                        } else {
                            0
                        },
                        reserved: res_gpu_vram.get(&g.index).copied().unwrap_or(0),
                        utilized: ours,
                    },
                    compute_capability: g.compute_capability,
                    cuda_driver_version: g.cuda_driver_version.clone(),
                }
            })
            .collect();

        CapacityView {
            cpu_millicores: cpu,
            memory_bytes: memory,
            storage_bytes: storage,
            gpus,
        }
    }

    /// Reserve capacity for a job execution. Fails with an explanation if it doesn't fit.
    pub fn reserve(
        &mut self,
        inp: CapacityInputs<'_>,
        job_id: JobId,
        epoch: Epoch,
        request: ResourceRequest,
        now: DateTime<Utc>,
        ttl: Option<chrono::Duration>,
    ) -> Result<Reservation, ReserveError> {
        if !inp.policy.enabled {
            return Err(ReserveError::SharingDisabled);
        }
        if !inp.admission.allow_new_work {
            return Err(ReserveError::AdmissionClosed);
        }
        if let Some(existing) = self.by_job(job_id) {
            return Err(ReserveError::Duplicate(existing.id));
        }
        let view = self.view(inp);
        let gpu_index = view.fits(&request)?;
        let r = Reservation {
            id: ReservationId(Uuid::now_v7()),
            job_id,
            epoch,
            request,
            gpu_index,
            state: if ttl.is_some() {
                ReservationState::Pending
            } else {
                ReservationState::Active
            },
            created_at: now,
            expires_at: ttl.map(|t| now + t),
        };
        self.reservations.insert(r.id, r.clone());
        Ok(r)
    }

    pub fn activate(&mut self, id: ReservationId) -> bool {
        match self.reservations.get_mut(&id) {
            Some(r) => {
                r.state = ReservationState::Active;
                r.expires_at = None;
                true
            }
            None => false,
        }
    }

    pub fn release(&mut self, id: ReservationId) -> Option<Reservation> {
        self.reservations.remove(&id)
    }

    pub fn release_job(&mut self, job: JobId) -> Option<Reservation> {
        let id = self.by_job(job)?.id;
        self.release(id)
    }

    /// Drop pending reservations whose TTL passed.
    pub fn expire(&mut self, now: DateTime<Utc>) -> Vec<Reservation> {
        let expired: Vec<_> = self
            .reservations
            .values()
            .filter(|r| {
                r.state == ReservationState::Pending && r.expires_at.is_some_and(|e| e <= now)
            })
            .map(|r| r.id)
            .collect();
        expired
            .into_iter()
            .filter_map(|id| self.reservations.remove(&id))
            .collect()
    }

    /// Owner revocation path: which reservations must be evicted so that reserved ≤
    /// contributed again. Evicts newest first (least progress lost).
    ///
    /// Only the *owner's policy* is considered here. A closed health admission means "no new
    /// work", not "evict running work"; thermal pressure on running work is handled by the
    /// checkpoint/migration policy instead.
    pub fn over_contribution(&self, inp: CapacityInputs<'_>) -> Vec<ReservationId> {
        let open = AdmissionPolicy {
            allow_new_work: true,
            max_fraction_of_contribution: 1.0,
            only_checkpointable: false,
            max_new_job_minutes: None,
            concurrency_reduction: 0,
            blocked_gpus: Vec::new(),
        };
        let view = self.view(CapacityInputs {
            admission: &open,
            ..inp
        });
        let mut cpu_excess = view
            .cpu_millicores
            .reserved
            .saturating_sub(view.cpu_millicores.contributed);
        let mut mem_excess = view
            .memory_bytes
            .reserved
            .saturating_sub(view.memory_bytes.contributed);
        let blocked_gpus: Vec<u32> = view
            .gpus
            .iter()
            .filter(|g| {
                g.slot.reserved > g.slot.contributed
                    || g.vram_bytes.reserved > g.vram_bytes.contributed
            })
            .map(|g| g.index)
            .collect();

        let mut newest_first: Vec<&Reservation> = self.reservations.values().collect();
        newest_first.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let mut evict = Vec::new();
        for r in newest_first {
            let on_blocked_gpu = r.gpu_index.is_some_and(|i| blocked_gpus.contains(&i));
            if cpu_excess == 0 && mem_excess == 0 && !on_blocked_gpu {
                continue;
            }
            if on_blocked_gpu
                || (cpu_excess > 0 && r.request.cpu_millicores > 0)
                || (mem_excess > 0 && r.request.memory_bytes > 0)
            {
                cpu_excess = cpu_excess.saturating_sub(r.request.cpu_millicores);
                mem_excess = mem_excess.saturating_sub(r.request.memory_bytes);
                evict.push(r.id);
            }
        }
        evict
    }
}

#[cfg(test)]
mod tests;
