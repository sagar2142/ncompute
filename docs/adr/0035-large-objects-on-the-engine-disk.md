# ADR-0035: Large shared objects on the engine's disk, and what limits a graphics card's memory

- Status: accepted
- Date: 2026-12-15
- Owners: agent, executor
- Changes: [ADR-0033](0033-engine-volumes-and-archive-environments.md) (its volumes now also hold objects)

## Context
Two items were open: shared objects "held in memory", and a limit on the graphics memory a job
takes.

**Objects.** A job that reads an object (an AI model, the result of an earlier step) got a copy in
its folder on the owner's computer. On Windows the engine runs in a virtual machine and reads
those folders through a share. Measured on the GPU laptop with a 300 MB file:

| How the job reads it | in order | memory-mapped, as model files are read |
|---|---|---|
| the job's folder (before) | 75 MB/s | 8 MB/s |
| a volume on the engine's disk | 4,800 MB/s | 5,700 MB/s |
| a folder in memory (tmpfs) | 5,900 MB/s | 7,100 MB/s |

The share does not keep what was read: the second and third time were as slow as the first. A model
of 0.95 GB took 84 s to load, at every start.

**Graphics memory.** The owner chooses how much of the card to share, but only the scheduler looked
at that number. Docker has no limit for it and consumer cards cannot be partitioned, so a running
job could take the whole card.

## Decision
1. **Large objects go to the engine's disk.** From 16 MiB on, an object a job reads is streamed from
   the content store into a volume, once per computer, and mounted read-only at the same path
   (`/nc/in/objects/<name>`). Jobs do not notice. The next job that reads it uses the same volume.
2. **No separate memory tier.** The engine's Linux keeps what was read from its own disk in memory for
   as long as there is room, and gives it back when a job needs it. A fixed share of memory held by
   Ncompute would gain almost nothing (see the table) and take memory from jobs.
3. **Only where it helps and fits**: on Windows and macOS; on Linux jobs read the owner's folders
   directly. It must fit under the owner's storage limit and leave 2 GiB of the disk free. Otherwise,
   or when the copy fails, the job gets its object in its folder as before.
4. **It goes again** when the group drops the object, 7 days after its last use, or, least recently
   used first, when the storage limit is reached. The same list and the same clean-up as for package
   environments; the space counts towards the owner's limit.
5. **PyTorch is told how much of the card it may use**: what the owner shares. A card runs one job at a
   time, so that is also the job's limit. The agent sets it in the job's environment
   (`PYTORCH_ALLOC_CONF`, `per_process_memory_fraction`), last, so the job's own settings for the
   allocator stay but cannot lift it. A job that needs more fails with PyTorch's "out of memory",
   which names the limit.
6. **Only a PyTorch that knows the setting gets it** (2.14 and later, read from the image's label).
   2.5.1 does not start with a setting it does not know.

## Alternatives
- *The limit is what the job asked for.* Stricter, but `ncompute run --gpu` asks for 512 MiB unless
  told otherwise, so scripts that work today would fail, and it protects nobody: no other job uses
  the card meanwhile.
- *Stop jobs that use more than they may.* The driver reports no memory per process for containers on
  Windows, and the job would lose its work instead of getting an error it can handle.

## Consequences
- An object on a computer takes its size twice while it is in use: in the store (compressed, for the
  group) and on the engine's disk.
- The first start on a computer includes one more copy. It is not lost time: reading the file once
  through the share took longer.
- The limit is PyTorch's own. It holds per process, and a program that does not use PyTorch, or is
  written to get around it, is not held back. CUDA itself takes a few hundred MB on top.

## Measured
GPU laptop (Windows 11, Docker Desktop), 2026-12-15, e2e `17-objects`: a 64 MiB object was read
memory-mapped at 3,001 MB/s by the first job and 3,897 MB/s by the second. Executor test on the RTX 3050: with a
quarter of the card shared, PyTorch stopped at 0.23 of it, also when the job asked for all of it.
