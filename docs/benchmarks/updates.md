# Benchmarks: signed app updates (ADR-0020)

Device A, 2026-11-24. The installed app (per-user NSIS install) attached to the group host's
agent; releases made with `scripts\release.ps1` and served by the group host
(`--updates-dir`). The installer is 99.9 MB (app, agent and engine). The host is the same
laptop, so downloads cross loopback, not Wi-Fi.

| Test | Result |
|---|---|
| Relay with nothing published | `204 No Content` (the updater's "nothing new") |
| 0.1.1 → 0.1.2, published with `release.ps1` | ✅ found, downloaded (105 MB, 3 s), signature verified, agent stopped first, installer ran, app restarted on 0.1.2; **57 s** from app start to the new version running; the new version then reported "up to date" |
| Tampered 0.1.3 (one byte flipped, genuine 0.1.3 signature) | ✅ refused: "The signature verification failed"; nothing installed, app stays 0.1.2 |
| Genuine 0.1.3 | ✅ installed, **32 s**; the log shows `app v0.1.3` |
| Genuine 0.1.3 announced as 0.1.4 (replay under a newer number) | ✅ refused at the check: "announced as 0.1.4 but its signature is for 0.1.3" |
| Release build (`release.ps1`, version bump only) | ≈ 11 min (signed NSIS installer + `.sig` + `latest.json`) |

Not measured yet: an update over Wi-Fi to the friend's laptop (that laptop needs the first
updater version, 0.1.3, installed by hand once).
