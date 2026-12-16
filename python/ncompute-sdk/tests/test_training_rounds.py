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

    def test_a_round_can_average_models_trained_for_many_steps(self):
        """The pattern of the app's starter: each worker trains a copy, and the gradient it sends
        is what the copy learned. An SGD step with learning rate 1 is then the average."""
        import copy

        from ncompute.training import run_round

        x = torch.arange(20, dtype=torch.float32).view(10, 2) / 10
        y = (x[:, :1] * 3) - x[:, 1:]
        shards = [(x[:4], y[:4]), (x[4:], y[4:])]  # uneven: 4 and 6 samples

        def initialize():
            torch.manual_seed(5)
            model = torch.nn.Sequential(torch.nn.Linear(2, 8), torch.nn.Tanh(), torch.nn.Linear(8, 1))
            return model, torch.optim.SGD(model.parameters(), lr=1.0)

        def train(model, rank):
            local = copy.deepcopy(model)
            steps = torch.optim.AdamW(local.parameters(), lr=0.01)
            for _ in range(25):
                loss = torch.nn.functional.mse_loss(local(shards[rank][0]), shards[rank][1])
                steps.zero_grad()
                loss.backward()
                steps.step()
            return local, loss.detach()

        def train_shard(model, rank, workers):
            local, loss = train(model, rank)
            learned = sum((p * (p - q).detach()).sum() for p, q in zip(model.parameters(), local.parameters()))
            return learned - learned.detach() + loss, len(shards[rank][0])

        trained = [train(initialize()[0], rank) for rank in (0, 1)]
        with tempfile.TemporaryDirectory() as dirname:
            inputs, outputs = Path(dirname) / "in", Path(dirname) / "out"
            with patch.dict(os.environ, {"NC_TRAINING_ROUND": "1", "NC_PARTITIONS": "2"}), \
                 patch("ncompute.objects.IN_DIR", str(inputs)), \
                 patch("ncompute.objects.OUT_DIR", str(outputs)), \
                 patch("ncompute.training.result") as result:
                for rank in (0, 1):
                    with patch.dict(os.environ, {"NC_PARTITION": str(rank), "NC_REDUCE": "0"}):
                        run_round(*initialize(), train_shard)
                    self.assertAlmostEqual(result.call_args.args[0]["loss"], trained[rank][1].item(), places=5)
                    shutil.copytree(outputs / "objects" / f"gradient-{rank}", inputs / "objects" / f"gradient-{rank}")
                with patch.dict(os.environ, {"NC_REDUCE": "1"}):
                    run_round(*initialize(), train_shard)
            state = torch.load(outputs / "objects" / "training-state" / "state.pt", weights_only=True)
        for (name, got), a, b in zip(state["model"].items(), trained[0][0].state_dict().values(), trained[1][0].state_dict().values()):
            torch.testing.assert_close(got, 0.4 * a + 0.6 * b, msg=lambda m, name=name: f"{name}: {m}")


if __name__ == "__main__":
    unittest.main()
