# Connect a Linux worker

A 64-bit Linux server, mini PC, or ARM board such as a Raspberry Pi 4 or 5 can contribute CPU and RAM to a group. The Windows app can continue hosting the group and submitting jobs.

Use 64-bit Debian 12 or newer, Raspberry Pi OS based on Debian 12 or newer, or Ubuntu 24.04 or newer. The worker needs Docker Engine with the [containerd image store](https://docs.docker.com/engine/storage/containerd/), CPU and memory quotas, and process limits. Run it as a user that can access the local Docker socket. On Raspberry Pi OS 64-bit, use the [Debian ARM64 Docker packages](https://docs.docker.com/engine/install/debian/). Use a device with at least 2 GiB of RAM for the first test job.

1. Pick the Linux worker kit matching `uname -m`. Use `linux-arm64` for `aarch64` and `linux-amd64` for `x86_64`. Check the supplied SHA-256 and extract the kit.
2. In a terminal in the extracted `ncompute-worker` folder, run `./ncompute-worker run`. Leave that terminal open. The first start loads the supplied Python CPU environment.
3. In the Windows app open **My group → Groups & invites → Invite a device → Linux worker** and create a join code. In Ncompute 0.3.0 this button is called **Invite a computer**.
4. In a second terminal on the Linux device, run `./ncompute-worker join --name "Your name"` and paste the code at the prompt. Joining turns on CPU sharing with conservative limits. The worker appears under **My group → Computers** with its operating system and architecture.
5. Run `./ncompute-worker status`. When the Python runtime is ready, open **Jobs** in the desktop app and run the example Python job. Pick the Linux device under **Placement** to make sure it receives the work.

The worker reads CPU temperatures from Linux hwmon sensors or CPU and SoC thermal zones. When the kernel exposes no thermal signals, Ncompute limits how much the device can share and accepts only jobs with checkpoint support. This can occur in virtual machines. `./ncompute-worker status` reports any health restrictions on new jobs.

Both devices need a route to the group host. A group hosted at home normally uses the same local network and TCP port 47700 on the host. Inbound UDP 47620 on a worker enables direct peer transfers. The worker's management API is bound to loopback and uses a private token file. The join code stays out of command-line arguments.

Use `./ncompute-worker pause` to stop local jobs and pause sharing, and `./ncompute-worker resume` to use the saved limits again. The kit runs the pinned Python CPU environment. Dedicated accelerator runtimes and mobile worker apps need their own integrations.

## Start a worker at boot

Extract the archive into `~/.local/lib` so the launcher lives at `~/.local/lib/ncompute-worker/ncompute-worker`. Before enabling the service, stop the foreground worker with Ctrl+C.

```sh
mkdir -p ~/.config/systemd/user
cp ~/.local/lib/ncompute-worker/ncompute-worker.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now ncompute-worker.service
loginctl enable-linger "$USER"
```

Use `systemctl --user status ncompute-worker.service` and `journalctl --user -u ncompute-worker.service` to check status and logs. User service startup at boot uses [systemd user lingering](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html#enable-linger%20%5BUSER%E2%80%A6%5D).

The worker stores its identity, settings and job cache under `${XDG_DATA_HOME:-$HOME/.local/share}/ncompute-worker`. Use an absolute `NC_AGENT_DATA_DIR` to override this location in both the daemon and command sessions. The launcher uses `/var/run/docker.sock` by default. A local `DOCKER_HOST=unix:///...` can select another Unix socket.

## Build a kit from source

On a Linux build machine matching the destination architecture, install the repo's Rust toolchain, a C toolchain, Protobuf compiler, Docker with its containerd image store, and Python 3.11 or newer. From the repo root run `bash scripts/build-linux-worker.sh`. It writes the archive and SHA-256 file under `release/linux-worker`. Use a Debian 12 build environment when targeting older supported devices, so the compiled agent's glibc baseline matches them.
