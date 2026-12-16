# ADR-0033: Packages as one archive, unpacked on the engine's disk

- Status: accepted
- Date: 2026-12-15
- Owners: agent, control plane, executor
- Changes: [ADR-0029](0029-package-environments.md) (how an environment is installed, stored and mounted)

## Context
A package environment (ADR-0029) was a folder object: the installing job wrote it to its `out`
folder, the content store kept every file as its own entry, and each job copied all of them into
its `in` folder. `out` and `in` are folders of the host, mounted into the container. On Windows
every file operation through such a mount is slow, and an environment is thousands of small files
(transformers about 15,000). Measured on the GPU laptop (i5-12500H,
Windows 11, Docker Desktop) on 2026-12-13:

- installing transformers took about 15 minutes, JupyterLab about 27, nearly all of it waiting
  for the mount (about 8 files a second), not for the network or the processor;
- each job then spent most of a minute copying the files out, and Python read them back through
  the same mount: `import jupyterlab` took 38.7 s.

Both computers that install and those that only run jobs paid this, on every start.

## Decision
- **Install on the engine's disk.** An installing job gets a scratch volume at `/nc/build`
  (`NC_BUILD_DIR`), on the engine's own file system. It is removed with the container.
- **One file.** The job packs the result into one archive, `env.tar`, and publishes that as its
  object `env`. The archive is deterministic (sorted, time 0, owner root), so the same packages
  give the same content. It is not compressed: wheels are mostly compiled code and the peer
  connection is fast; the store's chunks still deduplicate.
- **Compile once.** The job writes Python's `.pyc` files itself, marked "unchecked", so no job
  compiles or checks them again (a job sees its packages read-only and could not save them).
- **Unpack once per computer.** The agent fetches the archive like any object, verifies it, and
  unpacks it into an engine volume, `nc-env-<agent>-<content>`. Every job that lists the same
  packages mounts that volume read-only at `/nc/in/env` (Python) or `/nc/in/node_modules`
  (Node.js): the paths jobs already use. A second job starts without any copying.
- **Filling a volume** needs no running container: the agent creates one that is never started,
  with the volume mounted, and streams the archive through the engine's "put archive" call.
- **Keeping.** The volume is dropped when no job used it for 7 days, or, oldest first, while the
  computer is above the owner's storage cap. Volumes in use stay. The archive in the store fills
  it again in seconds. Volumes count in `GET /v1/storage` (`environments_bytes`) and are shown on
  *This PC → Engine*.
- **The key says the format** (`ENV_FORMAT`), so an environment of another format is installed
  again instead of being misread. No released version has package environments, so nothing has to
  be migrated.

The content store got faster in the same change, for every kind of object: it stores chunks in
parallel batches, writes copied-out files in parallel (half the processor's cores, at most four)
and no longer flushes each copied-out file to disk. Such a copy is temporary and can be made again; what
the store itself keeps is flushed as before.

## Security
- The archive comes from a member's job, so the agent does not hand it to the engine as it is. It
  rewrites it on the way: only plain files and folders, with clean relative paths, owned by root,
  without special mode bits. An archive with anything else in it (links, devices, absolute paths,
  `..`) is refused.
- Volumes are mounted read-only, without exception: the mount type has no other form.
- The volume's name holds the content hash, and only a completely filled volume is recorded. An
  interrupted fill is removed and done again.
- The scratch volume belongs to one installing job. Such a job already runs the packages' own
  build code with its network limited to the registries (ADR-0029); nothing changes there.

## Consequences
Measured on the same laptop on 2026-12-15 (debug builds of the agents, real readings):

| | before | after |
|---|---|---|
| JupyterLab, first start on the group (install included) | about 27 min | 93 s |
| Shared model, first start (installs transformers, downloads the model) | about 24 min | 135 s |
| Shared model, second start | 234 s | 37 s |
| `import jupyterlab` in a job | 38.7 s | 3.5 s |
| Store 3,000 small files and a 300 MiB file (release build) | 16.8 s | 10.5 s |
| Copy them out again (release build) | 9.1 s | 1.9 s |

- An environment takes its space twice on a computer that runs jobs with it: the archive in the
  store and the unpacked volume. The owner's storage cap covers both; volumes go first when the
  computer is above it.
- A symbolic link inside a package is left out. None of the packages tried needs one.
- Linux hosts gain less: their mounts were never slow. The steps saved are the same.
