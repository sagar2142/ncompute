"""Download a Hugging Face model for a shared model service (`ncompute model`).

Runs as a job on a computer that allows network access. Fetches the model's files at one
commit into ``/nc/out/objects/model`` (published as object ``model`` when the job succeeds,
so the serving job, and later ones, get it from the group's computers instead of the
internet). Standard library and the bundled SDK only.

    python _fetch_model.py MODEL_ID [REVISION]
"""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

import ncompute

HUB = "https://huggingface.co"
OUT = os.path.join(ncompute.OUT_DIR, "objects", "model")
# Weights in other formats, or for other runtimes, are left out when safetensors exist.
SKIP = re.compile(r"(\.(bin|pt|pth|h5|msgpack|onnx|onnx_data|gguf|ot|tflite|mlmodel|ckpt)$)|(^|/)(original|onnx|openvino|coreml)/")
MODEL_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,95}/[A-Za-z0-9][A-Za-z0-9._-]{0,95}$")


def get(url: str, timeout: float = 60, start: int = 0):
    req = urllib.request.Request(url, headers={"User-Agent": "ncompute-model-fetch/1"})
    token = os.environ.get("HF_TOKEN")
    if token:
        # Not sent on to the host a download redirects to (the files are served elsewhere).
        req.add_unredirected_header("Authorization", f"Bearer {token}")
    if start:
        req.add_header("Range", f"bytes={start}-")
    return urllib.request.urlopen(req, timeout=timeout)


def fetch(url: str, dest: str, size: int | None, sha256: str | None, moved=lambda have: None) -> int:
    """Download to `dest`, checking size and SHA-256. A broken transfer continues where it
    stopped (HTTP range), so a slow link does not start a large file over. `moved` hears how
    many bytes of the file are here as they arrive."""
    part = dest + ".part"
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    for attempt in range(8):
        try:
            have = os.path.getsize(part) if os.path.exists(part) else 0
            if size is not None and have > size:
                os.remove(part)
                have = 0
            with get(url, timeout=120, start=have) as r:
                if have and r.status != 206:  # the server sent the whole file again
                    have = 0
                with open(part, "ab" if have else "wb") as f:
                    while True:
                        b = r.read(1 << 20)
                        if not b:
                            break
                        f.write(b)
                        moved(f.tell())
            n = os.path.getsize(part)
            if size is not None and n != size:
                raise OSError(f"got {n} bytes, expected {size}")
            if sha256:
                h = hashlib.sha256()
                with open(part, "rb") as f:
                    for b in iter(lambda: f.read(1 << 20), b""):
                        h.update(b)
                if h.hexdigest() != sha256:
                    os.remove(part)
                    raise OSError("checksum mismatch")
            os.replace(part, dest)
            return n
        except OSError as e:
            print(f"{os.path.basename(dest)}: {e}; retrying", file=sys.stderr, flush=True)
            time.sleep(min(30, 2 * (attempt + 1)))
    sys.exit(f"could not download {url}")


def model_info(url: str, attempts: int = 5, wait: float = 10) -> dict:
    """The hub's list of the model's files. A network that is not there yet (a computer just
    woken from sleep, a name that does not resolve for a moment) is tried again; an answer
    from the hub that the model is missing or not open to this token is not."""
    for attempt in range(1, attempts + 1):
        try:
            with get(url) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code in (401, 403, 404):
                sys.exit(f"the hub answered {e.code} {e.reason}: check the model's name and revision; "
                         "a private or gated model needs HF_TOKEN")
            error: Exception = e
        except (OSError, http.client.HTTPException, ValueError) as e:
            error = e
        if attempt == attempts:
            sys.exit(f"could not reach {HUB}: {error}")
        print(f"asking {HUB} failed ({error}); trying again", file=sys.stderr, flush=True)
        time.sleep(wait * attempt)
    raise AssertionError("unreachable")


def safe_name(name: str) -> bool:
    """A relative path inside the model folder: no hidden files, no `..`, nothing absolute."""
    if not isinstance(name, str) or not 0 < len(name) <= 512 or "\\" in name or "\0" in name:
        return False
    return all(p and not p.startswith(".") for p in name.split("/"))


def main(argv: list[str]) -> int:
    if not argv or not MODEL_ID.match(argv[0]):
        sys.exit("usage: _fetch_model.py OWNER/MODEL [REVISION]")
    model, revision = argv[0], (argv[1] if len(argv) > 1 else "main")
    quoted = urllib.parse.quote(model, safe="/")
    info = model_info(f"{HUB}/api/models/{quoted}/revision/{urllib.parse.quote(revision, safe='')}?blobs=true")
    commit = info.get("sha") or revision
    files = [s for s in info.get("siblings", []) if isinstance(s, dict) and s.get("rfilename")]
    names = {s["rfilename"] for s in files}
    has_safetensors = any(n.endswith(".safetensors") for n in names)
    wanted = [s for s in files
              if not (has_safetensors and SKIP.search(s["rfilename"]))
              and safe_name(s["rfilename"])]
    if not any(n["rfilename"] == "config.json" for n in wanted):
        sys.exit(f"{model} has no config.json: not a Transformers model")
    total = sum(int(s.get("size") or 0) for s in wanted)
    print(f"{model} at {commit[:12]}: {len(wanted)} files, {total / 2**20:.0f} MiB", flush=True)
    done, told = 0, 0.0

    def report(i: int, name: str, have: int = 0) -> None:
        """`have`: what is here of a file still on its way. Most of a model is one large file."""
        nonlocal told
        if have and time.monotonic() - told < 2:
            return
        told = time.monotonic()
        now = done + have
        ncompute.progress(min(1.0, now / total) if total else i / len(wanted),
                          step=i, message=f"{name} ({now / 2**20:.0f} of {total / 2**20:.0f} MiB)")

    for i, s in enumerate(wanted):
        name = s["rfilename"]
        lfs = s.get("lfs") or {}
        url = f"{HUB}/{quoted}/resolve/{urllib.parse.quote(commit, safe='')}/{urllib.parse.quote(name)}"
        done += fetch(url, os.path.join(OUT, name), s.get("size"), lfs.get("sha256"),
                      lambda have, i=i, name=name: report(i, name, have))
        report(i + 1, name)
    with open(os.path.join(OUT, "ncompute-model.json"), "w") as f:
        json.dump({"model": model, "revision": commit, "files": len(wanted), "bytes": done}, f)
    ncompute.result({"model": model, "revision": commit, "bytes": done})
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
