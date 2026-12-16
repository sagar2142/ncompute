# ADR-0034: An AI menu, and chat that opens no port

- Status: accepted
- Date: 2026-12-15
- Owners: desktop, agent, control plane
- Builds on: [ADR-0030](0030-service-jobs-and-port-tunnels.md) (services), [ADR-0010](0010-desktop-design-language.md)
  (navigation)

## Context
A group could already share a chat model, but only as one tile among fifteen in the job start
gallery. It then appeared as a job called `Model: OWNER/NAME`, next to the job that had downloaded
it. To use it, a member copied an API address into a program of their own; the app had nothing to
talk to it with. Training was spread over the same gallery and the Schedules page. People who come
for "our group's AI model" think neither in jobs nor in ports.

## Decision
1. **A section of its own: AI**, next to Run jobs, with three pages.
   - **Chat**: pick a running model and talk to it.
   - **Models**: what runs, where, and how much memory it holds; start, stop; the downloaded
     copies the group keeps.
   - **Train**: PyTorch on a processor or a graphics card, training on several computers,
     comparing settings, a model over many files, a PyTorch notebook; with their runs.

   Run jobs keeps scripts, folders, batches, sweeps, notebooks, web apps, datasets and schedules.
2. **One engine.** A model is still a service job and a training still a job: same scheduler,
   limits, isolation, log and job list. The AI pages are another view of them. `ncompute model` and
   the VS Code extension start the same jobs, and those show up on the Models page.
3. **`GET /v1/rooms/{id}/models`** lists a group's model servers (with their download and their
   speed) and its copies, so a page needs one request instead of reading the whole job history.
   A member sees the models shared with the group and their own.
4. **Chat opens no port.** `POST /v1/jobs/{id}/service/chat` on the local agent carries one request
   to the model over the encrypted peer tunnel, after the same access check as a forwarded
   connection, and passes the answer on while it is generated. A forward (ADR-0030) listens on
   127.0.0.1, where every program of that computer can use it. The app's chat does not need that.
   "Use it in your own programs" still opens one, when asked.
5. **Conversations stay on the person's computer**, in the app's own storage (100 at most, the
   oldest go first). The group host never sees them. The computer that runs the model reads a
   conversation while it answers, and stores and logs nothing of it. The page says so.
6. **One answer at a time, in order.** The model server answers questions in the order they came
   and tells each one its place in line (`: waiting 2`, a comment in the event stream that other
   clients ignore). When the person presses Stop, or their connection ends, the server stops
   generating; before, it finished the answer for nobody while others waited.
7. **Memory is worked out, not guessed.** The model's size comes from its name ("1.5B"), or else
   from the size of its files: 4 bytes per parameter on a processor and 2 on a graphics card, 10%
   more, plus 1 GiB on a processor or 0.6 GiB of graphics memory on a card. Before, every model got
   4 GiB, too little for two of the three suggested ones. The app, `ncompute model` and the
   extension use the same sums, and a test compares them.
8. **Copies are kept for 7 days after their last use** (before: one hour, like any published
   object), so a model stopped in the evening starts the next day without a download. Who
   downloaded a copy, or a group owner or admin, can remove it at any time unless it is in use.
9. **The one permission people stumble over is offered where it is missing.** A model needs a
   computer that may download it, which no computer allows by default. When the scheduler says that
   this is what is missing, the page offers **Let this PC download models**. It opens the network to
   Hugging Face only (`huggingface.co`, `*.huggingface.co`, `*.hf.co`) and allows package installs.
   If no computer allows the PyTorch environment, it offers **Let this PC run models** in the same
   way. Both are the ordinary settings under This PC → Sharing and can be turned off there.

## Alternatives
- **Leave it in the gallery.** Cheapest, but a model is used many times after it is started once,
  and the gallery only covers the start.
- **A separate AI engine** (its own scheduler for models, as in dedicated model servers). It would
  count the same memory and graphics cards twice, beside the job scheduler.
- **Chat through a forwarded port.** No new route in the agent, but the model would be open to
  every program on the computer for as long as the page is used.
- **Conversations on the group host**, so they follow a person to another computer. The host's
  owner could read them.

## Consequences
- Small models are weaker than the large services people know. The page says to check facts.
- A model holds its memory until someone stops it, also while nobody asks. The Models page shows
  how much, and who started it.
- One model answers one question at a time; a busy group waits in line, or starts a second model.
- The owner of the computer that runs the model could read conversations if they change what runs
  there (threat model T39).
- A group host older than this version has no list of models: the AI pages say that it needs an
  update. Jobs and `ncompute model` go on working with it.

## Measured
GPU laptop (i5-12500H, Windows 11, Docker Desktop), 2026-12-15, SmolLM2-135M on the processor with
2 cores, e2e `25-shared-model`: ready 144 s after the first start (download and packages
included) and 37 s after the second; the same question took 0.5 s through the chat route. After an
answer was stopped in the middle, the next question was answered in 0.6 s. The server's memory
peaked at 1.07 GiB; it had asked for 2 GiB. Larger models and a graphics card were not measured
with these sums yet.
