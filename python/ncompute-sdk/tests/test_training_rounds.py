import os
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

try:
    import torch
except ImportError:
    torch = None


@unittest.skipIf(torch is None, "PyTorch is not installed")
class TrainingRounds(unittest.TestCase):
    def test_rejects_model_buffers_before_running_the_shard(self):
        from ncompute.training import run_round

        model = torch.nn.Linear(2, 1)
        optimizer = torch.optim.SGD(model.parameters(), lr=0.1)
        for buffer_size in (1, 2):
            model.register_buffer("running_total", torch.zeros(buffer_size))
            with patch.dict(os.environ, {"NC_TRAINING_ROUND": "1", "NC_PARTITIONS": "2"}), \
                 self.assertRaisesRegex(ValueError, "model without buffers"):
                run_round(model, optimizer, lambda *_: self.fail("The shard should not run"))

    def test_two_uneven_shards_match_two_full_batch_updates(self):
        from ncompute.training import run_round

        x = torch.arange(10, dtype=torch.float32).view(5, 2) / 10
        y = (x[:, :1] * 3) - x[:, 1:]

        def initialize():
            torch.manual_seed(123)
            model = torch.nn.Linear(2, 1)
            return model, torch.optim.SGD(model.parameters(), lr=0.1, momentum=0.9)

        def compute(model, rank, workers):
            start, end = len(x) * rank // workers, len(x) * (rank + 1) // workers
            return torch.nn.functional.mse_loss(model(x[start:end]), y[start:end]), end - start

        reference, optimizer = initialize()
        with tempfile.TemporaryDirectory() as dirname:
            root = Path(dirname)
            inputs = root / "in"
            outputs = root / "out"
            for number in (1, 2):
                optimizer.zero_grad(set_to_none=True)
                compute(reference, 0, 1)[0].backward()
                optimizer.step()

                with patch.dict(os.environ, {"NC_TRAINING_ROUND": str(number), "NC_PARTITIONS": "2"}), \
                     patch("ncompute.objects.IN_DIR", str(inputs)), \
                     patch("ncompute.objects.OUT_DIR", str(outputs)), \
                     patch("ncompute.training.result"):
                    for rank in (0, 1):
                        with patch.dict(os.environ, {"NC_PARTITION": str(rank), "NC_REDUCE": "0"}):
                            run_round(*initialize(), compute)
                        name = f"gradient-{rank}"
                        shutil.copytree(outputs / "objects" / name, inputs / "objects" / name, dirs_exist_ok=True)
                    with patch.dict(os.environ, {"NC_REDUCE": "1"}):
                        run_round(*initialize(), compute)

                checkpoint = outputs / "objects" / "training-state"
                state = torch.load(checkpoint / "state.pt", weights_only=True)
                self.assertEqual(state["round"], number)
                for name, weight in reference.state_dict().items():
                    torch.testing.assert_close(state["model"][name], weight)
                shutil.copytree(checkpoint, inputs / "objects" / "training-state", dirs_exist_ok=True)


if __name__ == "__main__":
    unittest.main()
