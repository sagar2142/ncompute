# 07 — Content-Addressed Storage, Distributed Objects, Checkpoints

## 1. Content-addressed store (`nc-cas`)

- **Chunking:** FastCDC content-defined chunks (min 256 KiB, avg 1 MiB, max 4 MiB). Content-
  defined boundaries let consecutive checkpoints of the same model deduplicate unchanged
  regions even when offsets shift.
- **Address:** `BLAKE3(raw chunk bytes)`, 32 bytes, hex encoded in paths.
- **Compression:** zstd level 3 per chunk. If compressed ≥ 95% of raw, the chunk is stored raw
  (tensors are often incompressible). The flag is recorded per object.
- **Layout:** `<data_dir>/cas/objects/ab/cd/<hash>`. Writes go to `tmp/`, are fsynced, then
  renamed. The rename is atomic, so a crash never leaves a half-written object under a valid
  name.
- **Verification:** every read path that crosses a trust boundary (network receive, restore)
  re-hashes and compares the result.
- **Quotas and eviction:** see §1.4 below.
- **Manifests** describe trees of files as chunk lists. A manifest is itself canonical JSON
  stored as a CAS object, and its hash is the identity of the tree.

```jsonc
{ "format": "nc-manifest/1",
  "files": [{ "path": "model.pt", "size": 104857600, "mode": 420,
              "chunks": ["8f1c…", "02ab…"] }],
  "meta": { … } }
```

### Replication and recovery

A job's checkpoint policy sets `replicas` (default 2: the worker plus one other room device
chosen by free storage and link quality). The control plane tracks replica locations in
`checkpoint_replicas`. If a holder disappears, restore uses any surviving replica. Missing
chunks are fetched from any peer that has them.

### 1.4 Retention, garbage collection, owner cap

The control plane decides what each device keeps; the device decides when to delete.

- **Retention (control plane).** Each device keeps replicas of the newest `--checkpoint-retain`
  (default 3) checkpoints per job. Replicas of a finished job are released `--checkpoint-linger-s`
  (default 1 h) after it finished. A checkpoint an active migration uses is never released.
  Releasing deletes `checkpoint_replicas` rows; the `checkpoints` records stay for history.
- **Retain list.** Every heartbeat response carries `retain`: the manifests the device is a
  registered holder of. An agent without a list younger than 10 minutes collects nothing, so
  an offline device never deletes data the room may still need.
- **Garbage collection (agent, every 5 min).** Mark and sweep from `retain` plus every
  manifest stored or received in the last hour (checkpoints not yet registered, transfers in
  progress). An object is deleted only if no root reaches it **and** it was last written or
  deduplicated more than an hour ago. A dedup hit refreshes the object's mtime, so a chunk a
  new checkpoint is reusing is never swept from under it, even before its manifest exists. The
  sweep holds the store's lock exclusively; writers share it. A pass opens every folder of the
  store (about 2.5 s for 20,000 objects), so a tick runs one only if it could find something
  new: the retain list, the room under the cap or the stored objects changed, the last pass
  ended above the cap or with something missing, or it was half an hour ago. The store's size
  is counted once and then kept in memory (writes add to it, each sweep sets it). Folders left
  empty are removed.
- **Owner cap.** With `storage.max_bytes` > 0, the agent evicts retained replicas oldest first
  (by the manifest's `created_at`) until the store fits. Checkpoints of jobs running or held on
  the device, and anything from the last hour, are never evicted; if only those remain, the
  store stays above the cap and the Sharing page says so. `0` means no cap.
- **Reporting.** Retained manifests the device no longer holds completely (evicted, or lost)
  go out with the next heartbeat as `dropped_checkpoints`; the control plane deletes those
  replica rows, so restore never picks a holder without the data.

### Host-file isolation

The CAS stores only bytes that were explicitly uploaded as artifacts or produced by
workloads. Nothing under the user's home directory is ever exposed. Workloads see only
`/nc/in` (read-only, materialized from manifests), `/nc/out`, `/nc/ckpt` and `/nc/scratch`.

## 2. Distributed object memory (Phase 12)

Remote memory is a **separate tier** that is slower than local RAM, and the API makes that
explicit:

```rust
trait ObjectMemory {
    async fn put(&self, obj: Bytes, hints: PlacementHints) -> ObjectRef;   // returns id + location set
    async fn get(&self, r: &ObjectRef) -> Bytes;                            // may be a network fetch
    async fn prefetch(&self, refs: &[ObjectRef]);
    async fn pin(&self, r: &ObjectRef, near: DeviceId);
}
```

Placement puts objects on the device that will consume them (consumer hint, or the device
running the job). The scheduler counts object locality in its transfer term. Memory
reservations for objects go through the same ledger as job memory. Transparent remote RAM
(page-level DSM) is out of scope. The trait is the hook for future research.

> **Implemented (Phase 12)** as named, immutable, content-addressed objects
> (`services/nc-control-plane/src/objects.rs`, SDK `ncompute.objects`):
>
> | Trait operation | How it is done |
> |---|---|
> | `put` | the workload fills `/nc/out/objects/<name>/`; when it exits successfully the agent ingests the directory into its CAS and publishes `(scope, name) → manifest` (`POST /v1/executions/{job}/{epoch}/objects`, fenced by epoch). Scope: the job, or the DISTRIBUTED group of a stage. Republishing a name (a retried execution) replaces it |
> | `get` | a job lists `spec.objects`; it is placed only once all exist; its agent asks `GET /v1/jobs/{id}/inputs` for the holders, fetches peer-to-peer (multi-source, BLAKE3-verified, dedup) and mounts each read-only at `/nc/in/objects/<name>` before the workload starts. A group's reduce stage gets every object its partitions published |
> | `prefetch` | implicit: inputs are fetched before the workload starts, never on first access |
> | `pin(r, near)` | `POST /v1/jobs/{scope}/objects/{name}/pin {device_id}` sends `ReplicateObject`; the device fetches it and becomes a holder |
>
> Placement locality: the transfer term counts the input bytes; devices holding all inputs
> (or else the largest one) pay no transfer. Objects follow checkpoint retention: they live as
> long as their scope job plus the linger, holders keep them through the `retain` list, and
> evicted or lost copies are reported and removed as holders. On Windows and macOS, objects of
> 16 MiB and more are mounted from a volume on the engine's disk, whose Linux keeps them in memory
> while there is room, so there is no separate memory tier (ADR-0035). Not done: a byte-range `get`.

## 3. Checkpoint engine (`nc-checkpoint`)

### Adapter contract

```rust
#[async_trait]
trait CheckpointAdapter {
    async fn prepare_checkpoint(&self, ctx: &CkptContext) -> Result<Prepared>;     // quiesce or request
    async fn create_checkpoint(&self, ctx: &CkptContext, p: Prepared) -> Result<RawCheckpoint>;
    async fn validate_checkpoint(&self, m: &CheckpointManifest) -> Result<Validation>;
    async fn restore_checkpoint(&self, m: &CheckpointManifest, dst: &RestoreTarget) -> Result<Restored>;
    async fn verify_restored_state(&self, r: &Restored) -> Result<Verification>;
}
```

| Adapter | Status | Mechanism |
|---|---|---|
| `app-protocol` | **primary** | the workload cooperates. It announces `checkpoint_ready`; the agent writes `/nc/control/checkpoint.json` (`{seq, pause}`), which the workload polls at safe points; the workload writes `/nc/ckpt/<seq>.tmp/`, renames it to `<seq>/`, and prints `##NC {"event":"checkpoint","seq":…,"state_digest":…}`. **No signals:** SIGUSR1 killed workloads that had not yet installed, or had already dropped, their handler (exit 138, measured) |
| `pytorch` | primary (Python SDK) | built on app-protocol. Saves model, optimizer, LR scheduler, GradScaler (AMP), Python/NumPy/Torch CPU and CUDA RNG states, sampler epoch and position, and step counters. Writes the `state_digest` used to verify a restore |
| `criu` | experimental, Linux only | `criu dump` of the container's process tree (via Docker checkpoint) |
| `cuda-checkpoint` | experimental, Linux only | NVIDIA `cuda-checkpoint --toggle` before CRIU, for single-process CUDA apps on supported drivers |

### Atomicity and integrity

1. The workload writes into `<seq>.tmp/` and renames it on completion. The agent ignores
   `.tmp` directories.
2. The agent chunks the directory into the CAS, builds a manifest with metadata (`job_id`,
   `epoch`, `seq`, `step`, adapter, framework versions, `state_digest`, `created_at`), and
   stores the manifest.
3. The agent registers `(job_id, epoch, seq, manifest_hash)` with the control plane. The
   insert succeeds **only if `epoch` is still current**. Only registered checkpoints are valid
   restore sources.
4. Validation re-hashes every chunk and checks the manifest schema and adapter-specific
   invariants (the PyTorch adapter checks that every required key is present).

**Incremental** checkpoints fall out of CDC dedup: unchanged chunks are not stored or sent
again. We do not do delta encoding inside chunks. A checkpoint is always a complete logical
tree, so restore never depends on applying a chain of patches.

### Measured per checkpoint

Creation duration (workload-side and agent-side ingest are split), logical size, new bytes
after dedup, compression ratio, and validation time. These are stored in `checkpoints.meta`
and shown on the Performance page.
