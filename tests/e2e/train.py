"""Deterministic PyTorch training job used by the migration test.

Same seed, same data, same order: an uninterrupted run and a run that is checkpointed,
migrated to another computer, and restored must end with bitwise-identical weights.
TRAIN_DEVICE=cuda trains on the granted GPU (Phase 6); data and the shuffle are generated
on the CPU either way, so only the arithmetic moves.
"""
import os
import time

import ncompute
import torch
from ncompute.checkpoint import Checkpointer
from ncompute.torch import load_training_state, model_digest, save_training_state

STEPS = 400
# Pacing only (wall-clock length of the job); does not change any computed value.
STEP_SLEEP_S = float(os.environ.get("TRAIN_STEP_SLEEP_S", "0.08"))
BATCH = 64
DEVICE = torch.device(os.environ.get("TRAIN_DEVICE", "cpu"))
torch.manual_seed(1234)
torch.use_deterministic_algorithms(True)

# Synthetic regression data (generated from the seed, identical everywhere).
g = torch.Generator().manual_seed(42)
X = torch.randn(4096, 32, generator=g)
w_true = torch.randn(32, 1, generator=g)
Y = X @ w_true + 0.1 * torch.randn(4096, 1, generator=g)
X, Y = X.to(DEVICE), Y.to(DEVICE)

model = torch.nn.Sequential(torch.nn.Linear(32, 64), torch.nn.Tanh(), torch.nn.Linear(64, 1)).to(DEVICE)
opt = torch.optim.AdamW(model.parameters(), lr=3e-3, weight_decay=1e-2)
sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=STEPS)

ck = Checkpointer()
step, epoch, pos = 0, 0, 0
perm = None
resumed_from = None
restored_dir = ck.restore()
if restored_dir:
    st = load_training_state(restored_dir, model, opt, sched)
    step, epoch, pos = st["step"], st["epoch"], st["sampler_position"]
    resumed_from = step
    ncompute.log(f"resumed at step {step} (epoch {epoch}, position {pos}), model digest {st['model_digest'][:16]}")

steps_here = 0
loss = None
while step < STEPS:
    if perm is None or pos >= len(X):
        # A finished epoch starts the next one. This includes a run resumed from a checkpoint
        # taken exactly at an epoch's end (pos == len(X)): it must not redo that epoch's
        # shuffle and train once on an empty batch, which broke bitwise identity at steps 64k.
        if pos >= len(X):
            epoch, pos = epoch + 1, 0
        # Shuffle with the global RNG: its state is part of the checkpoint.
        torch.manual_seed(1000 + epoch)
        perm = torch.randperm(len(X))
    idx = perm[pos : pos + BATCH].to(DEVICE)
    pos += BATCH
    loss = torch.nn.functional.mse_loss(model(X[idx]), Y[idx])
    opt.zero_grad()
    loss.backward()
    opt.step()
    sched.step()
    step += 1
    steps_here += 1
    time.sleep(STEP_SLEEP_S)  # make the job long enough to migrate mid-way
    if step % 10 == 0:
        ncompute.progress(step / STEPS, step=step, message=f"loss {loss.item():.5f}")
    if ck.should_checkpoint():
        ck.save(lambda d: save_training_state(d, model, opt, sched, step=step, epoch=epoch, sampler_position=pos), step=step)

ncompute.result({
    "steps": step,
    "final_loss": round(loss.item(), 8),
    "model_digest": model_digest(model),
    "resumed_from_step": resumed_from,
    "steps_run_in_this_execution": steps_here,
    "execution_epoch": ncompute.epoch(),
    "device": torch.cuda.get_device_name(0) if DEVICE.type == "cuda" else "cpu",
})
