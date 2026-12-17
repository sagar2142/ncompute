# ADR-0037: Several computers on one training, and programs built for the card

- Status: accepted
- Date: 2026-12-17
- Owners: sdk, control plane, agent, app
- Builds on: [ADR-0036](0036-teaching-a-ready-model.md) (teaching a model),
  [ADR-0030](0030-service-jobs-and-port-tunnels.md) (connections into a sandbox without a network)

## Context
A taught model is trained on one computer. With some hundred examples that takes a minute or two. With
some thousand long ones, or a larger model, it takes hours on a laptop, while the other laptops of the
group do nothing. Two things make it shorter:

- **PyTorch's compiler** (`torch.compile`) builds programs for this model and this card, instead of
  starting one prepared operation after another. It did not work in our sandbox.
- **More computers.** Between graphics cards in one machine, training is shared by exchanging all numbers
  after every step. Here a Wi-Fi with 44 to 100 Mbit/s lies between the cards (measured), and laptops
  are closed, moved and used for games in the middle.

## Decision

### Sharing one training
1. **The training stays an ordinary job that needs nobody.** Its spec says `team: { port }`: it listens for
   helpers on a port of its own sandbox. `Help: NAME` is a second job, with the same program, model, examples
   and packages, and `team: { port, helps: <the training> }`. Helpers can be there from the start or come
   later, and go at any time. There is no group of jobs that has to be started, kept or restarted as one.
2. **Every step is shared, not every round.** A step learns from 4 to 16 examples. Each computer works out
   what some of them have to say (the gradient), in proportion to its speed. The training's computer adds
   this up, changes the add-on once and checks it. So there is one add-on, one optimizer and one
   checkpoint. The way of our trainings in rounds, where each computer trains by itself for a while and
   the results are averaged, was tried first and learned much less (below).
3. **Little is sent.** A helper's part and the change of the add-on both go in 4 bits a number, with one
   scale for every 320 numbers. What was rounded away is kept and added to the next time. For a model of
   0.5 billion numbers that is 4.4 MB each way for every step, instead of 70 MB. With 1.6 bits (1.8 MB) the
   model learned less, and how much less was a matter of luck (below).
4. **While that is on its way, the training's computer works.** It takes as much of the step as it can do
   until the helpers' parts are back, so the network makes a helper's share smaller instead of making
   everybody wait. Helpers also work while the examples kept aside are checked.
5. **A helper gets nothing to do when it would not make the step at least a tenth shorter**: a slow
   computer, a slow network, or steps that are over before anything could be sent. What is measured with
   every step: the delay of the network, and for each computer the seconds for any part, however small (the
   thousands of operations have to be started), and those for each token. Counted only as seconds a token,
   a helper with little to do seemed slow and got less and less.
6. **Nobody is waited for who is gone.** If a part does not come back, the training's computer works it out
   itself. The helper's program waits up to 10 minutes for its training and starts again with the current
   add-on when it is back.
7. **What arrives is never trusted as a program.** Messages are a short JSON text and raw numbers of exactly
   the expected size. Python objects are not read (`pickle` could run code). No memory is set aside for a
   larger message that is only announced. Values that are not numbers end the connection, and a step changes
   the add-on by a bounded amount whatever a helper sends.

### Host and agent
- A helper may only name a training of the same member in the same group that has not ended.
- It waits until the training runs, and is never placed on a computer that works on it already. Computers
  with an older agent do not take helpers.
- The helper's agent connects the two sandboxes over the peer fabric: it asks the host where the training
  runs, and that computer's agent asks the host whether the caller runs a helper of it right now. When the
  training moves, the agent connects again. Neither sandbox gets a network.
- Helpers end with the training. When the training waits for a computer itself, they give theirs back after
  15 seconds: otherwise a helper could hold the only free card its training waits for.

### The compiler
- Triton, which writes the programs for the card, needs a C compiler for one small file: the connection to
  the card's driver. It is the same for every computer, so the image brings it ready-made (52 KB). What is
  built in the job is data for the card, so the sandbox's temporary folder can stay without the right to
  run programs.
- The layers of a model are alike, so one layer is compiled and used for all.
- Programs are built when the rest of the training would take longer than 6 minutes, after the first
  steps showed how long it takes. If building fails, the training goes on without.
- `torch.compile` now works in every job with the PyTorch GPU image.

## Measured
All on one RTX 3050 laptop (4 GB), 2026-12-17, with Qwen2.5-0.5B-Instruct.

**Does it learn as well?** SIMULATED: several computers on one card, one after another, with the real
rounding of what travels. Two lists of examples, 3 passes, steps of 8 examples.

| | Computers | Error on examples kept aside at the end | Answered word for word |
|---|---|---|---|
| 880 invented facts to learn by heart, from two fixed starts | 1 | 0.085 and 0.075 | 56 and 56 of 80 |
| | 2 | 0.093 and 0.076 | 53 and 61 of 80 |
| | 3 | 0.058 and 0.081 | 61 and 56 of 80 |
| | 2, with 1.6 bits a number (one start) | 0.109 | 43 of 80 |
| | 3, with 1.6 bits a number | 0.107 and 0.193 | 53 and 29 of 80 |
| 1,200 questions of all kinds (Dolly) | 1 | 2.454 | |
| | 3, with 1.6 bits a number | 2.348 | |

In these runs sharing a training cost no learning. Two starts are few: runs of the facts differ by about 10 of
80 from one to the next, also on one computer. On ordinary examples even the coarser format made no difference.

**Is it faster?** SIMULATED: two programs on this card, each slowed down to a third of its speed and waiting
for the other to leave the card, joined by a wire of 75 Mbit/s with a delay of 12 ms there and back (as
measured between two of our laptops). The model in 4 bits, the whole training with loading and checks:

| Examples | One computer | Two alike | The helper's part |
|---|---|---|---|
| 300 long ones, about 3,700 tokens a step | 335 s | 231 s (1.5 times as fast; the steps 1.6 times) | 50 % |
| 500 short ones, about 1,200 tokens a step (with 1.6 bits a number) | about 1.1 s + 1 ms a token, for every step | hardly faster | 26 % |

Both learned the same (error 1.955 and 1.957 on the long ones). A step costs each computer some time however
small its part is, and the network 1.0 s (with 1.6 bits a number 0.7 s, and 223 s for the whole training). So
what counts is how long a step takes: with long examples or a larger model a second computer is worth it, with
short questions and the smallest model it is not.

**The real thing.** Two agents and the group host on this laptop, `32-teach-on-two-computers.mjs` with a small
model on the processor (SmolLM2-135M): the helper joined, did 40 to 46 % of the work, was stopped (the
training went on alone after about 10 s), came back, and took part again after the training's computer
stopped sharing and the training moved to the other one at step 42 of 120. The same by clicking **Add a
computer** in the app. Also on the graphics card, which both agents share there (136 examples, 248 steps):
the move at step 91 took about 45 s from the last step on one computer to the first on the other, and 12 of 13
questions it never practised were answered word for word. The helpers did only 5 to 20 % of the
work there: a step of this small model takes a third of a second on the card, so there is little to share.

**The compiler.** The same training of 1,600 examples as two jobs in the sandbox (2 cores, 3 GB of memory):

| | Without | With programs built for the card |
|---|---|---|
| Whole training | 361 s | 331 s, of which 51 s building |
| Steps alone | 1 | 1.3 times as fast |
| Model in 4 bits, 2 GB of the card (the program alone) | 1,520 tokens/s | 2,100 tokens/s |

The programs take 16 MB. The first image had a driver that could not be loaded, and the training said "built"
all the same. Now the image build checks the driver, and a training says in one line when it goes on without.

**Not measured:** several real laptops over Wi-Fi. The others were not online.

## Alternatives
- *Every computer trains by itself for some steps, then the add-ons are averaged* (local SGD, as in our
  trainings in rounds). Needs a tenth of the network. With a list of facts to learn, 2 computers with 10
  steps each between two averages knew 12 of 80 at the end where one computer knows 53 to 63; with a higher
  learning rate 34. A short fine-tuning has few steps, and averaging wastes a part of each.
- *Larger steps for more computers.* Twice the examples in half the steps: 16 of 80, with a higher learning
  rate 23. The number of changes to the add-on is what counts.
- *Helpers one step ahead*, so that nobody waits for the network. With the add-on as it was one step before:
  24 of 80, where the same without working ahead knew 48. With the add-on as it will probably be by then
  (the optimizer's movement continued): 1 of 80. This was built and taken out again.
- *1.6 bits a number* (only whether it is large, and which way). Enough for ordinary examples, not for
  learning by heart: 12 to 53 of 80 with three computers where one knows 56 to 69. This was built and
  replaced before the first release.
- *Sending only the largest numbers* (8 of 256): 48 of 80, for more bytes than 1.6 bits for every number.
- *PyTorch's DDP or FSDP*, or DeepSpeed. They send everything at every step, wait for the slowest, and stop when
  one computer leaves. For a wired cluster they are right.
- *Splitting the model instead of the examples* (pipeline). Needed when a model fits on no card. Here every
  computer has the whole model, and less has to travel.
- *A C compiler in the image*, for Triton. Then every sandbox has a compiler, and the folder it writes to
  would have to allow running programs.

## Consequences
- Short questions with the smallest model gain nothing: the steps are over before the network has answered.
  The app says so, and one computer stays the default.
- Each computer needs room for the whole model. A model that fits on no card of the group cannot be taught
  this way.
- Helpers hold a computer each for the whole training, also when the network makes them of little use.
- The host and the agents must be on this version. Older ones run a training alone.
- The job image for NVIDIA cards changes: about 3 GB once for every computer with a card. With the old one
  everything works, without the compiler.
