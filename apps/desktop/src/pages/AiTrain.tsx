import { useState } from "react";
import { Icon } from "../components/icons";
import { NotebookStart } from "../components/ServicePanel";
import { TaughtModels } from "../components/TaughtModels";
import { TileGroup, type Tile } from "../components/Tiles";
import { Button, Card, Columns, Empty, Notice, Page } from "../components/ui";
import { api } from "../lib/api";
import { ago } from "../lib/format";
import type { JobKind, RuntimeId } from "../lib/jobRuntimes";
import { gpuFor } from "../lib/models";
import { usePoll } from "../lib/store";
import type { JobHistoryItem, RoomView } from "../lib/types";
import { OLD_HOST, useModels } from "./AiModels";
import { JobComposer, RUNTIME_ICON } from "./JobComposer";
import { GroupPicker, noGroupPage, useJobRoom } from "./jobsShared";
import { AutomationList, useAutomations } from "./Schedules";
import { TeachModel } from "./TeachModel";
import { JobChip } from "./Workloads";

type Open = { kind: JobKind; runtime: RuntimeId } | "notebook" | "teach" | null;

/** AI → Train: teaching a ready model, PyTorch jobs, training on several computers, and how they are doing. */
export function AiTrain({ go }: { go: (p: string) => void }) {
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const [open, setOpen] = useState<Open>(null);
  const models = useModels(room);
  const empty = noGroupPage("Train", signedIn, rooms, go);
  if (empty) return empty;
  const canStart = !!room && room.my_role !== "viewer";
  if (open === "teach" && canStart) {
    return <TeachModel room={room} copies={models.data?.copies ?? []} taught={models.data?.taught ?? []} onBack={() => setOpen(null)} onStarted={() => { setOpen(null); void models.refresh(); }} />;
  }
  if (open && open !== "teach" && canStart) {
    const job = (id: string) => go(`workloads/${id}`);
    return (
      <Page title={open === "notebook" ? "PyTorch notebook" : "New training job"} subtitle={`Runs in ${room.name}, inside an isolated container, within each computer owner's limits.`}
        back={<button className="flex items-center gap-1.5 text-xs text-ink-2 hover:text-ink" onClick={() => setOpen(null)}><Icon.Back size={13} /> Train</button>}>
        {open === "notebook"
          ? <div className="@container max-w-[820px]"><NotebookStart room={room} withPytorch onStarted={job} onCancel={() => setOpen(null)} /></div>
          : <JobComposer key={`${open.kind}/${open.runtime}`} room={room} replay={null} initialKind={open.kind} initialRuntime={open.runtime} onCancel={() => setOpen(null)} onSubmitted={job} onTrainingSubmitted={() => setOpen(null)} />}
      </Page>
    );
  }
  return (
    <Page title="Train" subtitle={room ? `Teach a ready model from your own examples, or train with PyTorch, on the computers in ${room.name}.` : undefined}
      actions={<GroupPicker rooms={rooms} room={room} onChange={setRoomId} />}>
      {room && <Taught room={room} models={models} go={go} onTeach={canStart ? () => setOpen("teach") : undefined} />}
      {room && canStart && <Start room={room} onOpen={setOpen} />}
      {room && <Runs key={room.id} room={room} go={go} canStart={canStart} />}
    </Page>
  );
}

function Taught({ room, models, go, onTeach }: { room: RoomView; models: ReturnType<typeof useModels>; go: (p: string) => void; onTeach?: () => void }) {
  const { data, error } = models;
  // A host that does not know taught models would let go of what they learned after an hour.
  const old = error?.status === 404 || (!!data && !data.taught);
  const teach = onTeach && !old && data && <Button variant="primary" onClick={onTeach}><Icon.Sparkle size={13} /> Teach a model</Button>;
  return (
    <Card title="Taught models" pad={false} aside={!!data?.taught?.length && teach}>
      {old ? <div className="p-5"><Notice tone="warn">{error ? OLD_HOST : "The group host runs an older Ncompute that does not keep taught models. Update it to teach one."}</Notice></div>
        : !data ? <p className="p-5 text-xs text-ink-3">{error ? error.message : "Loading…"}</p>
        : data.taught!.length ? <TaughtModels room={room} models={data} go={go} onChanged={models.refresh} />
        : <div className="p-5"><Empty title="Teach a model what you know" action={teach}>Give a ready model your questions and the answers you want. It practises on a graphics card in the group for some minutes, and then you chat with it.</Empty></div>}
    </Card>
  );
}

function Start({ room, onOpen }: { room: RoomView; onOpen: (o: Open) => void }) {
  // Comparing and running over files use a graphics card when the group has one.
  const best: RuntimeId = gpuFor(room, 1024) ? "cuda" : "pytorch";
  const job = (kind: JobKind, runtime: RuntimeId) => () => onOpen({ kind, runtime });
  const train: Tile[] = [
    { icon: RUNTIME_ICON.pytorch(17), title: "PyTorch on the CPU", text: "Train or run a model without a graphics card.", tags: ["PyTorch 2.14"], go: job("script", "pytorch") },
    { icon: RUNTIME_ICON.cuda(17), title: "PyTorch on a GPU", text: "CUDA training with checkpoints that survive a move.", tags: ["CUDA 13"], go: job("script", "cuda") },
    { icon: <Icon.Network size={17} />, title: "Multi-PC training", text: "One model trained on 2 to 8 GPU computers.", tags: ["CUDA 13"], go: job("training", "cuda") },
  ];
  const explore: Tile[] = [
    { icon: <Icon.Grid size={17} />, title: "Compare settings", text: "One training per combination of values, side by side.", tags: ["Sweep"], go: job("sweep", best) },
    { icon: <Icon.Layers size={17} />, title: "Run over many files", text: "A model applied to each file or CSV row, on many computers.", tags: ["Batch"], go: job("batch", best) },
    { icon: <Icon.Code size={17} />, title: "PyTorch notebook", text: "JupyterLab on a group computer, opened here.", tags: ["Jupyter"], go: () => onOpen("notebook") },
  ];
  return (
    <Card title="Write your own training">
      <div className="@container flex flex-col gap-5">
        <TileGroup label="Train a model" tiles={train} />
        <TileGroup label="Try and compare" tiles={explore} />
      </div>
    </Card>
  );
}

function Runs({ room, go, canStart }: { room: RoomView; go: (p: string) => void; canStart: boolean }) {
  const jobs = usePoll(() => api.pytorchJobs(room.id), 5000, [room.id], "pytorch jobs");
  const automations = useAutomations(room);
  const runs = automations.data?.filter((a) => a.training_rounds);
  return (
    <Columns side="even">
      <Card title="Recent PyTorch jobs" pad={false}>
        {jobs.error ? <div className="p-5"><Notice tone="error">{jobs.error.message}</Notice></div>
          : !jobs.data ? <p className="p-5 text-xs text-ink-3">Loading…</p>
          : !jobs.data.length ? <div className="p-5"><Empty title="No PyTorch jobs yet">{canStart ? "Start one above; it appears here while it runs and after it ends." : "Jobs of this group appear here."}</Empty></div>
          : <ul className="divide-y divide-line/60">{jobs.data.map((j) => <JobRow key={j.id} job={j} onOpen={() => go(`workloads/${j.id}`)} />)}</ul>}
      </Card>
      <Card title="Multi-PC training runs" pad={false}>
        {automations.error ? <div className="p-5"><Notice tone="error">{automations.error.status === 404 ? "Update the group host to train on several computers." : automations.error.message}</Notice></div>
          : !runs ? <p className="p-5 text-xs text-ink-3">Loading…</p>
          : !runs.length ? <div className="p-5"><Empty title="No training runs yet">One model, trained in rounds on 2 to 8 computers with NVIDIA graphics cards. Each round is kept, so a run can go on after a computer drops out.</Empty></div>
          : <AutomationList items={runs} room={room} onJob={(id) => go(`workloads/${id}`)} onChanged={automations.refresh} />}
      </Card>
    </Columns>
  );
}

function JobRow({ job: j, onOpen }: { job: JobHistoryItem; onOpen: () => void }) {
  const parts = j.partitions != null && `${j.partitions} ${j.plan_kind === "sweep" ? "trials" : j.plan_kind === "batch" ? "items" : "parts"}`;
  return (
    <li>
      <button type="button" onClick={onOpen} className="flex w-full items-center gap-3 px-5 py-3 text-left transition-colors hover:bg-surface-2">
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[13px] font-medium text-ink">{j.name}</span>
          <span className="num block truncate text-xs text-ink-3">{[j.device_name, parts, ago(j.created_at), j.state === "RUNNING" && j.progress && `${Math.round(j.progress.fraction * 100)}%`].filter(Boolean).join(" · ")}</span>
        </span>
        <JobChip state={j.state} />
      </button>
    </li>
  );
}
