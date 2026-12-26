"""Add-ons (LoRA) for a ready model, and a way to hold the model itself in 4 bits.

Sent along with ``_finetune_model.py``, which trains an add-on, and ``_serve_model.py``, which
answers with one. An add-on is two thin matrices next to each big one of the model: some
megabytes instead of gigabytes, so it is quick to train, to copy between computers and to keep.
It is stored the way the PEFT library does, so other tools read it too.

Needs ``torch`` and ``transformers`` (which brings ``safetensors``).
"""

from __future__ import annotations

import glob
import json
import math
import os
from contextlib import contextmanager

import torch
import torch.nn.functional as F
from torch import nn

WEIGHTS = "adapter_model.safetensors"
CONFIG = "adapter_config.json"
_PREFIX = "base_model.model."

# The 16 values of NF4 (QLoRA, Dettmers et al. 2023): where the weights of a trained model lie
# close together, so do these.
NF4 = (-1.0, -0.6961928009986877, -0.5250730514526367, -0.39491748809814453, -0.28444138169288635,
       -0.18477343022823334, -0.09105003625154495, 0.0, 0.07958029955625534, 0.16093020141124725,
       0.24611230194568634, 0.33791524171829224, 0.44070982933044434, 0.5626170039176941,
       0.7229568362236023, 1.0)
BLOCK = 64  # weights that share one scale


class Linear4(nn.Module):
    """A linear layer whose weights do not change, held in 4 bits each. They are spread out
    while they are used, and never kept that way: not for the way back either."""

    def __init__(self, weight: torch.Tensor, bias: torch.Tensor | None, dtype: torch.dtype):
        super().__init__()
        self.out_features, self.in_features = weight.shape
        self.dtype = dtype
        blocks = F.pad(weight.float(), (0, -self.in_features % BLOCK)).view(self.out_features, -1, BLOCK)
        scale = blocks.abs().amax(2, keepdim=True)
        table = torch.tensor(NF4, device=weight.device)
        # The nearest of the 16 values: which of the 15 midpoints between them lie below.
        codes = torch.bucketize(blocks.div_(scale.clamp_min(1e-12)), (table[1:] + table[:-1]) / 2, out_int32=True).to(torch.uint8)
        self.register_buffer("codes", (codes[..., ::2] | codes[..., 1::2] << 4).view(self.out_features, -1))
        self.register_buffer("scale", scale.to(dtype))
        # Both values of a byte at once.
        self.register_buffer("pairs", torch.stack([table.repeat(16), table.repeat_interleave(16)], 1).to(dtype))
        self.register_buffer("bias", None if bias is None else bias.to(dtype))

    def dense(self) -> torch.Tensor:
        with torch.no_grad():
            values = F.embedding(self.codes.int(), self.pairs).view(self.out_features, -1, BLOCK).mul_(self.scale)
        return values.view(self.out_features, -1)[:, : self.in_features]

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        return _Through.apply(x, self)


class _Through(torch.autograd.Function):
    @staticmethod
    def forward(ctx, x, layer):
        ctx.layer = layer
        return F.linear(x, layer.dense(), layer.bias)

    @staticmethod
    def backward(ctx, grad):
        return grad @ ctx.layer.dense(), None


class LoRA(nn.Module):
    """A layer of the model, left as it is, and what was learned next to it."""

    def __init__(self, base: nn.Module, rank: int, scale: float):
        super().__init__()
        weight = base.codes if isinstance(base, Linear4) else base.weight
        dtype = base.dtype if isinstance(base, Linear4) else weight.dtype
        self.base = base
        self.scale = scale
        self.a = nn.Parameter(torch.zeros(rank, base.in_features, device=weight.device, dtype=dtype))
        self.b = nn.Parameter(torch.zeros(base.out_features, rank, device=weight.device, dtype=dtype))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        # scale goes into the smaller of the products
        return self.base(x) + F.linear(F.linear(x, self.a) * self.scale, self.b)


def _replace(model: nn.Module, path: str, layer: nn.Module) -> None:
    parent, _, name = path.rpartition(".")
    setattr(model.get_submodule(parent), name, layer)


def add(model: nn.Module, rank: int, alpha: float, seed: int = 0) -> dict[str, LoRA]:
    """Put an empty add-on next to every linear layer but the last one. By path.

    One of its two matrices starts with random numbers (as in the PEFT library: evenly spread, less
    than one by the root of the layer's inputs). They are drawn on the processor: the same for the
    same seed on every computer and card, whatever else was drawn before."""
    head = model.get_output_embeddings()
    paths = [p for p, m in model.named_modules() if isinstance(m, (nn.Linear, Linear4)) and m is not head]
    draw = torch.Generator().manual_seed(seed)
    layers = {}
    for path in paths:
        layer = LoRA(model.get_submodule(path), rank, alpha / rank)
        most = 1 / math.sqrt(layer.base.in_features)
        with torch.no_grad():
            layer.a.copy_(torch.empty(layer.a.shape, dtype=torch.float32).uniform_(-most, most, generator=draw))
        layers[path] = layer
        _replace(model, path, layer)
    return layers


def state(layers: dict[str, LoRA]) -> dict[str, torch.Tensor]:
    out = {}
    for path, layer in layers.items():
        out[f"{_PREFIX}{path}.lora_A.weight"] = layer.a.detach()
        out[f"{_PREFIX}{path}.lora_B.weight"] = layer.b.detach()
    return out


def save(directory: str, tensors: dict[str, torch.Tensor], *, rank: int, alpha: float, base: str,
         revision: str | None) -> None:
    from safetensors.torch import save_file

    os.makedirs(directory, exist_ok=True)
    weights = os.path.join(directory, WEIGHTS)
    save_file({k: t.float().cpu().contiguous() for k, t in tensors.items()}, weights, metadata={"format": "pt"})
    # save_file leaves the file to its own user only. On Linux the agent, which keeps it for the
    # group, is another user than the sandbox.
    os.chmod(weights, 0o644)
    targets = sorted({k[len(_PREFIX):].rsplit(".lora_", 1)[0].rsplit(".", 1)[-1] for k in tensors})
    with open(os.path.join(directory, CONFIG), "w", encoding="utf-8") as f:
        json.dump({
            "peft_type": "LORA", "task_type": "CAUSAL_LM", "base_model_name_or_path": base, "revision": revision,
            "r": rank, "lora_alpha": alpha, "target_modules": targets, "lora_dropout": 0.0, "bias": "none",
            "fan_in_fan_out": False, "inference_mode": True, "modules_to_save": None, "use_dora": False,
            "use_rslora": False,
        }, f, indent=1)


def apply(model: nn.Module, directory: str) -> int:
    """Give a model what an add-on learned: mixed into its weights, or next to the layers that
    are held in 4 bits. Returns how many layers changed."""
    from safetensors.torch import load_file

    with open(os.path.join(directory, CONFIG), encoding="utf-8") as f:
        config = json.load(f)
    if config.get("peft_type") != "LORA" or any(config.get(k) for k in ("modules_to_save", "use_dora", "use_rslora")):
        raise ValueError("this add-on is of a kind that cannot be used here")
    rank, scale = int(config["r"]), float(config["lora_alpha"]) / int(config["r"])
    tensors = load_file(os.path.join(directory, WEIGHTS))
    paths = sorted({k.rsplit(".lora_", 1)[0] for k in tensors})
    for key in paths:
        path = key.removeprefix(_PREFIX)
        a, b = tensors[f"{key}.lora_A.weight"], tensors[f"{key}.lora_B.weight"]
        try:
            layer = model.get_submodule(path)
        except AttributeError:
            layer = None
        if not isinstance(layer, (nn.Linear, Linear4)) or a.shape != (rank, layer.in_features) or b.shape != (layer.out_features, rank):
            raise ValueError(f"this add-on was made for another model (its layer {path} does not fit)")
        if isinstance(layer, Linear4):
            lora = LoRA(layer, rank, scale)
            with torch.no_grad():
                lora.a.copy_(a)
                lora.b.copy_(b)
            _replace(model, path, lora.requires_grad_(False))
        else:
            w = layer.weight
            with torch.no_grad():
                w.copy_(w.float() + b.to(w.device).float() @ a.to(w.device).float() * scale)
    return len(paths)


@contextmanager
def _weights_left_out():
    """Build a model without memory for its weights (the rest of it is real)."""
    register = nn.Module.register_parameter

    def bare(self, name, param):
        if param is not None and param.device.type != "meta":
            param = nn.Parameter(param.to("meta"), requires_grad=param.requires_grad)
        register(self, name, param)

    nn.Module.register_parameter = bare
    try:
        yield
    finally:
        nn.Module.register_parameter = register


_TYPES = {"F64": torch.float64, "F32": torch.float32, "F16": torch.float16, "BF16": torch.bfloat16, "I64": torch.int64,
          "I32": torch.int32, "I16": torch.int16, "I8": torch.int8, "U8": torch.uint8, "BOOL": torch.bool}


def tensors(file: str, wanted: set[str]):
    """The tensors of a safetensors file as (name, tensor), read from front to back.

    The usual way maps the file into memory and jumps about in it. Where the computer has no room
    for the model on the engine's own disk, the job reads it from a shared folder, and that took
    ten times as long (docs/adr/0035)."""
    with open(file, "rb") as f:
        size = int.from_bytes(f.read(8), "little")
        head = json.loads(f.read(size))
        for name, about in sorted(((n, a) for n, a in head.items() if n in wanted), key=lambda x: x[1]["data_offsets"]):
            begin, end = about["data_offsets"]
            f.seek(8 + size + begin)
            data = bytearray(end - begin)
            if f.readinto(data) != len(data):
                raise ValueError(f"{os.path.basename(file)} is cut off")
            kind = _TYPES[about["dtype"]]
            yield name, (torch.frombuffer(data, dtype=kind) if data else torch.empty(0, dtype=kind)).reshape(about["shape"])


def load(path: str, device: str, dtype: torch.dtype, bits: int = 16) -> nn.Module:
    """A model for text, one tensor after another from the disk to where it is used: it needs
    no second copy in normal memory, where a model as large as the card often has no room."""
    from transformers import AutoConfig, AutoModelForCausalLM, GenerationConfig

    config = AutoConfig.from_pretrained(path)
    if getattr(config, "quantization_config", None):
        raise ValueError("this model was made smaller already (GPTQ, AWQ or similar): choose the original one")
    files = sorted(glob.glob(os.path.join(path, "*.safetensors")))
    with _weights_left_out():
        model = AutoModelForCausalLM.from_config(config, dtype=dtype)
    head = model.get_output_embeddings()
    names = {n for n, _ in model.named_parameters(remove_duplicate=False)} | {n for n, _ in model.named_buffers()}
    for file in files:
        for name, tensor in tensors(file, names):
            parent, _, last = name.rpartition(".")
            owner = model.get_submodule(parent)
            tensor = tensor.to(device, dtype) if tensor.is_floating_point() else tensor.to(device)
            if bits == 4 and last == "weight" and isinstance(owner, nn.Linear) and owner is not head:
                bias = owner.bias if owner.bias is not None and owner.bias.device.type != "meta" else None
                _replace(model, parent, Linear4(tensor, bias, dtype))
            elif isinstance(owner, Linear4):
                owner.bias = tensor  # it comes after the weight
            elif last in owner._parameters:
                owner._parameters[last] = nn.Parameter(tensor, requires_grad=False)
            else:
                owner._buffers[last] = tensor
    model.tie_weights()
    missing = [n for n, p in model.named_parameters() if p.device.type == "meta"]
    if missing:
        if bits == 4:
            raise ValueError("this kind of model cannot be held in 4 bits here")
        model = AutoModelForCausalLM.from_pretrained(path, dtype=dtype)
    model.to(device)
    try:
        model.generation_config = GenerationConfig.from_pretrained(path)
    except OSError:
        pass
    return model.requires_grad_(False).eval()
