# ADR-0036: Teaching a ready model from a member's examples

- Status: accepted
- Date: 2026-12-17
- Owners: sdk, control plane, app
- Builds on: [ADR-0034](0034-ai-menu-and-chat-without-a-port.md) (shared models),
  [ADR-0035](0035-large-objects-on-the-engine-disk.md) (large objects on the engine's disk)

## Context
**AI → Train** offered PyTorch jobs: a page for people who write their own training code. What most
members want is a model that knows their own answers, from a list of questions, without code, on a
laptop's graphics card with 4 to 8 GB, in minutes.

Training a whole model does not fit there. Besides the model, it keeps a gradient and two running
averages for every number: about 16 bytes per number, 8 GB for a model of 0.5 billion.

## Decision
1. **Only a small add-on is trained** (LoRA, rank 16, on every linear layer but the last). The model
   stays as it was downloaded, so the group keeps one copy for any number of taught models, and what
   was learned is 20 to 80 MB. It is saved in the layout of the PEFT library.
2. **Two ordinary jobs, as for a shared model**: the download (only if the group has no copy) and
   `Teach: NAME`, which takes the model as an object and the examples as its files, and publishes the
   object `adapter`. Placement, packages, checkpoints, moving to another computer, curves and
   cancelling are those of every job. The server job takes both objects (`--adapter`).
3. **What makes it fast**: half precision; only the words of the answers are scored; examples of like
   length go through together; as much at once as fits, found out by trying, with less when memory
   runs short, also in the middle; parts of the way forward are computed again instead of kept only
   when nothing else helps.
4. **4 bits when the card is small.** The model is held in NF4, computed in half precision. The layer is
   our own (about 100 lines), so nothing but PyTorch and `transformers` is needed: the packages a group
   that runs models already has.
5. **It is checked on questions it never practised.** From 10 examples on, a tenth is kept aside (at most
   50). The newest version that answers those about as well as the best one is kept (loss at most 1.5
   times the lowest plus 0.1, and at most 2 in 100 words fewer right), and training stops after three
   checks in a row without such a version. The result shows how many of them it answers word for word,
   and answers from before and after.
6. **It keeps what it knew.** Trained on a shop's questions alone, the model answered that a shop's owner
   wrote Hamlet. So before training it answers 32 general questions, and these answers are practised along,
   at half the weight.
7. **What was learned is not let go.** A model can be downloaded again; what someone taught cannot. The host
   never releases these objects by age, and asks a second computer that shares with the group to hold a copy.
8. **Model files are read from front to back**, not mapped into memory. Where the owner's storage limit has
   no room for the model on the engine's disk (ADR-0035), the job reads the shared folder: 9 s instead of
   76 s for 1 GB. From the engine's disk it makes no difference (0.9 s and 0.6 s).
9. **A model answers where it was taught.** A server normally takes the whole model in 16 bits, so one
   taught in 2 GB could not be started on the same card. Where no shared card has room for all of it, a
   taught model is served in 4 bits too (`--bits 4`), more slowly.
10. **The same examples teach the same** (added 2026-12-26). Taught twice, the add-on is the same byte for
   byte. Before, the numbers it starts with were drawn anew every time, and two trainings differed by 2 or 3
   answers of 20. Now they come from a seed (`--seed`, 0 unless another try is wanted) and are drawn on the
   processor, so that every computer starts alike. On a card PyTorch is told to use only operations that add
   up in the same order every time; a model with an operation that has no such form is taught all the same,
   and the result says `exact: false`. The examples are read in the same order from every disk, and a
   training that goes on from a checkpoint ends like one that was never interrupted.

   The result has the add-on's SHA-256 and, under `how`, what its last digits depend on: the card or kind of
   processor, versions, precision, how much was computed at once, and from which step on. Two trainings with
   the same `how` can be compared. **Not the same:** on another model of card or with another PyTorch (neither
   PyTorch nor NVIDIA promises that), when less memory was free, and when other computers helped (ADR-0037:
   who does what depends on how fast each was).

## Measured
On a laptop with an RTX 3050 (4 GB), PyTorch 2.14, inside the job's sandbox:

| Model | held in | graphics memory | speed |
|---|---|---|---|
| 0.5 billion (Qwen2.5) | 16 bits | 2 GB | 3,300 tokens/s |
| 1.5 billion (Qwen2.5) | 4 bits | 2 GB | 40 examples in 2 min 50 s, with loading and checks |
| 1.5 billion (its shape, random numbers) | 4 bits | 2 GB | 600 to 760 tokens/s |
| 1.5 billion (same) | 4 bits | 3 GB | 940 tokens/s |
| 3 billion (same) | 4 bits | 3 GB | 330 tokens/s, short examples only |

Quality, with 40 invented examples about a shop and Qwen2.5-0.5B-Instruct: 20 questions about the shop in
new words, and 20 general ones. Runs with the same settings differed by 2 or 3 of 20 (before point 10; now
another `--seed` does that).

| Setting | shop | general | time |
|---|---|---|---|
| as it was downloaded | 0 of 20 | 19 of 20 | |
| **normal**, two runs | 18, 16 | 18, 18 | about 1 min |
| quick | 15 | 18 | 43 s |
| thorough (then 168 steps), two runs | 12, 15 | 16, 15 | 80 to 99 s |
| 120 steps, two runs | 16, 15 | 17, 17 | 80 s |
| held in 4 bits | 13 | 17 | 81 s |

Qwen2.5-1.5B-Instruct in 4 bits, one run on the same card: 3 of the 4 questions kept aside answered word for word,
the fourth right in meaning. Served from 2 GB of the card it answers with 5 to 7 tokens/s. Qwen2.5-0.5B: 23
tokens/s in 16 bits, 12 in 4 bits.

On a processor (4 threads, 0.5 billion, 40 examples, quick): 3 min, and up to 5 GB of memory with long examples.

The first rule kept the version with the lowest loss on the examples kept aside. Scored at every check, with
five other splits: that version came first at step 27 to 63 and answered 13 to 19 of 20, the last one 16 to 18.
The loss rises again a little while the answers still get better. With the first rule, the settings compared
were: without point 6, 13 and 16; learning rate 1e-4, 2e-4 and 4e-4: 9, 14 and 15; rank 8 and 32: 13 and 14.

## Alternatives
- *PEFT, bitsandbytes and TRL.* The usual way, and more complete. But three more packages with compiled
  parts to install for every group and to keep working with each PyTorch, for what is a few hundred lines here.
- *Training all numbers of a small model.* Needs several times the memory and loses more of what it knew.
- *Giving the model the examples with every question* (in the prompt). Needs no training and is better for a
  long text that changes often, but every answer gets slower with each example. May be added to Chat.
- *Several computers for one training.* Not part of this decision; built since, see
  [ADR-0037](0037-several-computers-on-one-training.md).

## Consequences
- A small model still makes things up. One of 0.5 billion numbers answered 16 to 18 of 20 reworded
  questions correctly, and the others with sentences that sound like the shop. The page says to look at the answers.
- Members of the group can see the examples: they are the job's files.
- Mixture-of-experts models whose experts are not linear layers, and models already stored in 4 or 8 bits
  (GPTQ, AWQ, GGUF), are refused or learn only in part. The original model is needed.
