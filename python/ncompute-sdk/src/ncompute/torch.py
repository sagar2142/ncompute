"""PyTorch checkpoint adapter.

Saves *complete* training state so a job resumes exactly where it stopped: model weights,
optimizer, LR scheduler, GradScaler (mixed precision), Python / NumPy / Torch CPU / CUDA
RNG states, dataset sampler position, and step counters. Tensors are mapped to CPU on load
by default, so a checkpoint taken on a GPU restores on a CPU-only machine (and back).
Loading uses ``weights_only=True`` (no arbitrary pickle execution).
"""

from __future__ import annotations

import hashlib
import json
import os
import random
from typing import Any

import torch

FILE = "training_state.pt"
META = "meta.json"


def model_digest(model: torch.nn.Module) -> str:
    """SHA-256 of all parameters and buffers (CPU, contiguous). Bitwise state identity."""
    h = hashlib.sha256()
    for name, t in sorted(model.state_dict().items()):
        h.update(name.encode())
        h.update(t.detach().cpu().contiguous().numpy().tobytes())
    return h.hexdigest()


def _rng_state() -> dict[str, Any]:
    state: dict[str, Any] = {"python": list(random.getstate()[1]), "python_version": random.getstate()[0],
                             "python_gauss": random.getstate()[2], "torch": torch.get_rng_state()}
    try:
        import numpy as np

        kind, keys, pos, has_gauss, cached = np.random.get_state()
        state["numpy"] = {"kind": kind, "keys": torch.from_numpy(keys.astype("int64")), "pos": int(pos),
                          "has_gauss": int(has_gauss), "cached": float(cached)}
    except ImportError:
        pass
    if torch.cuda.is_available():
        state["cuda"] = torch.cuda.get_rng_state_all()
    return state


def _set_rng_state(state: dict[str, Any]) -> None:
    random.setstate((state["python_version"], tuple(state["python"]), state["python_gauss"]))
    torch.set_rng_state(state["torch"])
    if "numpy" in state:
        import numpy as np

        n = state["numpy"]
        np.random.set_state((n["kind"], n["keys"].numpy().astype("uint32"), n["pos"], n["has_gauss"], n["cached"]))
    if "cuda" in state and torch.cuda.is_available():
        torch.cuda.set_rng_state_all(state["cuda"])


def save_training_state(
    directory: str,
    model: torch.nn.Module,
    optimizer: torch.optim.Optimizer | None = None,
    scheduler: Any = None,
    scaler: Any = None,
    *,
    step: int,
    epoch: int = 0,
    sampler_position: int = 0,
    extra: dict[str, Any] | None = None,
) -> str:
    """Write the complete state into ``directory``. Returns the model digest."""
    digest = model_digest(model)
    torch.save(
        {
            "model": model.state_dict(),
            "optimizer": optimizer.state_dict() if optimizer is not None else None,
            "scheduler": scheduler.state_dict() if scheduler is not None else None,
            "scaler": scaler.state_dict() if scaler is not None else None,
            "rng": _rng_state(),
            "step": step,
            "epoch": epoch,
            "sampler_position": sampler_position,
        },
        os.path.join(directory, FILE),
    )
    with open(os.path.join(directory, META), "w", encoding="utf-8") as f:
        json.dump({"step": step, "epoch": epoch, "model_digest": digest, "torch": torch.__version__,
                   "extra": extra or {}}, f)
    return digest


def load_training_state(
    directory: str,
    model: torch.nn.Module,
    optimizer: torch.optim.Optimizer | None = None,
    scheduler: Any = None,
    scaler: Any = None,
    *,
    map_location: str | torch.device = "cpu",
) -> dict[str, Any]:
    """Restore state saved by ``save_training_state`` and verify the model digest."""
    blob = torch.load(os.path.join(directory, FILE), map_location=map_location, weights_only=True)
    with open(os.path.join(directory, META), encoding="utf-8") as f:
        meta = json.load(f)
    model.load_state_dict(blob["model"])
    if optimizer is not None and blob["optimizer"] is not None:
        optimizer.load_state_dict(blob["optimizer"])
    if scheduler is not None and blob["scheduler"] is not None:
        scheduler.load_state_dict(blob["scheduler"])
    if scaler is not None and blob["scaler"] is not None:
        scaler.load_state_dict(blob["scaler"])
    _set_rng_state(blob["rng"])
    got = model_digest(model)
    if got != meta["model_digest"]:
        raise RuntimeError(f"restored model digest {got} != saved {meta['model_digest']}")
    return {"step": blob["step"], "epoch": blob["epoch"], "sampler_position": blob["sampler_position"],
            "model_digest": got, "extra": meta.get("extra", {})}
