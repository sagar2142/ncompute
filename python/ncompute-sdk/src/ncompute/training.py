"""Synchronous PyTorch training with Ncompute's partition and reduce stages.

Each worker calculates gradients over a disjoint shard. The reducer averages
them by sample count and performs one optimizer update. The next round loads
the resulting weights and optimizer state from a verified Ncompute artifact.
"""

from __future__ import annotations

import math
import os
from pathlib import Path
from typing import Callable

import torch

from . import is_reduce, partition, result
from .objects import input_dir, inputs, output_dir


def run_round(
    model: torch.nn.Module,
    optimizer: torch.optim.Optimizer,
    shard_loss: Callable[[torch.nn.Module, int, int], tuple[torch.Tensor, int]],
) -> None:
    """Run one data-parallel update with a deterministic initial model.

    ``shard_loss(model, rank, world_size)`` returns a scalar mean loss and its
    sample count. The function is called only by workers. Initialize the same
    model on every worker and keep mutable model buffers out of the round.
    """
    round_number = int(os.environ["NC_TRAINING_ROUND"])
    workers = int(os.environ["NC_PARTITIONS"])
    if round_number < 1 or workers < 2:
        raise ValueError("Submit this script as an Ncompute training run.")
    parameters = {name: p for name, p in model.named_parameters() if p.requires_grad}
    if not parameters or next(model.buffers(), None) is not None:
        raise ValueError("The round helper requires trainable parameters and a model without buffers.")
    if round_number > 1:
        state = torch.load(Path(input_dir("training-state")) / "state.pt", map_location="cpu", weights_only=True)
        if state["round"] != round_number - 1:
            raise ValueError("The supplied checkpoint does not match the previous round.")
        model.load_state_dict(state["model"])
        if is_reduce():
            optimizer.load_state_dict(state["optimizer"])
    optimizer.zero_grad(set_to_none=True)
    if is_reduce():
        _reduce(model, optimizer, parameters, round_number, workers)
    else:
        rank = partition()
        if rank is None or not 0 <= rank[0] < workers:
            raise ValueError("The worker has no valid partition.")
        loss, count = shard_loss(model, rank[0], workers)
        if type(count) is not int or count < 1 or loss.ndim != 0 or not torch.isfinite(loss):
            raise ValueError("Return a finite scalar mean loss and a positive sample count.")
        loss.backward()
        gradients = {name: _gradient(p, p.grad).cpu() for name, p in parameters.items()}
        torch.save({"round": round_number, "samples": count, "loss": loss.item(), "gradients": gradients},
                   Path(output_dir(f"gradient-{rank[0]}")) / "gradients.pt")
        result({"rank": rank[0], "samples": count, "loss": loss.item()})


def _gradient(parameter: torch.nn.Parameter, grad: torch.Tensor | None) -> torch.Tensor:
    if not isinstance(grad, torch.Tensor) or grad.layout != torch.strided or grad.shape != parameter.shape or grad.dtype != parameter.dtype:
        raise ValueError("A worker produced a missing or incompatible gradient.")
    if not torch.isfinite(grad).all():
        raise ValueError("A worker produced a non-finite gradient.")
    return grad.detach()


def _reduce(model, optimizer, parameters, round_number, workers):
    expected = [f"gradient-{rank}" for rank in range(workers)]
    if set(expected) != {name for name in inputs() if name.startswith("gradient-")}:
        raise ValueError("The reducer needs one gradient artifact from every worker.")
    totals = {name: torch.zeros_like(p, dtype=torch.float64, device="cpu") for name, p in parameters.items()}
    samples = 0
    loss_total = 0.0
    for name in expected:
        update = torch.load(Path(input_dir(name)) / "gradients.pt", map_location="cpu", weights_only=True)
        count, loss, gradients = update["samples"], update["loss"], update["gradients"]
        if update["round"] != round_number or type(count) is not int or count < 1 or not math.isfinite(loss):
            raise ValueError("A worker produced an invalid training update.")
        if gradients.keys() != parameters.keys():
            raise ValueError("The workers used different model parameters.")
        for key, p in parameters.items():
            totals[key].add_(_gradient(p, gradients[key]).to(totals[key]), alpha=count)
        samples += count
        loss_total += loss * count
    for key, p in parameters.items():
        p.grad = _gradient(p, (totals[key] / samples).to(p))
    optimizer.step()
    target = Path(output_dir("training-state"))
    torch.save({"round": round_number, "model": model.state_dict(), "optimizer": optimizer.state_dict()}, target / "state.pt")
    torch.save(model.state_dict(), target / "model.pt")
    result({"round": round_number, "workers": workers, "samples": samples, "mean_loss": loss_total / samples})
