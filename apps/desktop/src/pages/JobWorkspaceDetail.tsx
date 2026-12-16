import { useState } from "react";
import { fmt } from "../components/StepChart";
import { Button, Card, Notice, cx } from "../components/ui";
import { AgentError, api, isDesktop } from "../lib/api";
import { bytes } from "../lib/format";
import { planLabel, saveJobFile, saveJobText } from "../lib/jobWorkspace";
import { stoppedEarly } from "../lib/metrics";
import { usePoll } from "../lib/store";
import type { JobFileInfo, JobFileKind, JobView } from "../lib/types";

export function ResultDownload({ job }: { job: JobView }) {
  return <Button variant="ghost" onClick={() => saveJobText("result.json", JSON.stringify(job.result, null, 2))}>Download result</Button>;
}

export function JobFilesPanel({ job }: { job: JobView }) {
  const fileSet = usePoll(() => api.workspaceFiles(job.id), 0, [job.id, job.state]);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [artifact, setArtifact] = useState<{ name: string; files: JobFileInfo[] } | null>(null);

  async function download(kind: JobFileKind, index: number, info: JobFileInfo) {
    setPending(`${kind}/${index}`);
    setError(null);
    try {
      if (kind === "project" && info.bytes > 64 * 1024 * 1024) {
        await api.saveJobFile(job.id, null, index, info.path.split("/").at(-1)!);
      } else {
        const file = await api.workspaceDownload(job.id, kind, index);
        saveJobFile(file.path, file.data);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally { setPending(null); }
  }

  const archived = fileSet.error instanceof AgentError && fileSet.error.status === 404;
  if (archived) return (
    <Card title="Run files">
      {Object.entries(job.spec.inline_files).map(([path, text]) => (
        <div key={path} className="flex items-center justify-between gap-3 text-xs">
          <span className="break-all">{path}</span>
          <Button variant="ghost" onClick={() => saveJobText(path, text)}>Download</Button>
        </div>
      ))}
      {!Object.keys(job.spec.inline_files).length && <p className="text-xs text-ink-2">No files recorded for this run.</p>}
    </Card>
  );

  const groups: { title: string; kind: JobFileKind; files: JobFileInfo[] }[] = [
    { title: "Project snapshot", kind: "project", files: fileSet.data?.project ?? [] },
    { title: "Scripts and inputs", kind: "inline", files: fileSet.data?.inline ?? [] },
    { title: "Output files", kind: "output", files: fileSet.data?.outputs ?? [] },
  ];
  return (
    <Card title="Run files" aside={job.log_tail.length > 0 && <Button variant="ghost" onClick={() => saveJobText("job-log.txt", job.log_tail.join("\n"))}>Download log tail</Button>}>
      <div className="space-y-3">
        {fileSet.error && <Notice tone="error">{fileSet.error.message}</Notice>}
        {error && <Notice tone="error">{error}</Notice>}
        {fileSet.data?.output_warning && <Notice tone="warn">{fileSet.data.output_warning}</Notice>}
        {fileSet.loading && <p className="text-xs text-ink-2">Loading files…</p>}
        {fileSet.data && groups.map(group => (
          <section key={group.kind}>
            <h3 className="text-xs font-semibold text-ink">{group.title}</h3>
            {!group.files.length && <p className="mt-1 text-xs text-ink-2">No {group.kind === "output" ? "outputs saved" : "files"}.</p>}
            <ul className="mt-1 max-h-48 divide-y divide-line overflow-auto">
              {group.files.map((file, i) => (
                <li key={file.path} className="flex items-center gap-3 py-1 text-xs">
                  <span className="min-w-0 flex-1 break-all">{file.path}</span>
                  <span className="shrink-0 text-ink-2">{bytes(file.bytes)}</span>
                  <Button variant="ghost" disabled={pending !== null || (!isDesktop && group.kind === "project" && file.bytes > 64 * 1024 * 1024)} onClick={() => download(group.kind, i, file)}>{pending === `${group.kind}/${i}` ? "Downloading…" : "Download"}</Button>
                </li>
              ))}
            </ul>
          </section>
        ))}
        {!!job.objects?.length && <section>
          <h3 className="text-xs font-semibold text-ink">Shared artifacts</h3>
          {job.objects.map(object => <div key={object.id} className="flex items-center justify-between gap-2 py-1 text-xs">
            <span>{object.name} · {bytes(object.size_bytes)}</span>
            <Button variant="ghost" disabled={pending !== null} onClick={async () => {
              setPending(object.name); setError(null);
              try {
                setArtifact({ name: object.name, files: await api.artifactFiles(job.id, object.name) });
              } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
              finally { setPending(null); }
            }}>{pending === object.name ? "Retrieving…" : "View files"}</Button>
          </div>)}
          {artifact && <ul className="ml-2 max-h-40 divide-y divide-line overflow-auto">
            {artifact.files.map((file, index) => <li key={file.path} className="flex items-center justify-between gap-2 py-1 text-xs">
              <span>{artifact.name}/{file.path} · {bytes(file.bytes)}</span>
              <Button variant="ghost" disabled={!isDesktop || pending !== null} onClick={async () => {
                setPending(file.path); setError(null);
                try { await api.saveJobFile(job.id, artifact.name, index, file.path.split("/").at(-1)!); }
                catch (e) { setError(e instanceof Error ? e.message : String(e)); }
                finally { setPending(null); }
              }}>{pending === file.path ? "Downloading…" : "Download"}</Button>
            </li>)}
          </ul>}
        </section>}
      </div>
    </Card>
  );
}

type ItemResult = { index: number; result: unknown; error: string | null };

export function PlanResults({ job, onStage }: { job: JobView; onStage: (id: string) => void }) {
  const plan = job.spec.plan;
  if (!plan) return null;
  const result = job.result as { items?: ItemResult[] } | null;
  const items = Array.isArray(result?.items) ? result.items : [];
  const results = new Map(items.map(item => [item.index, item]));
  const stages = job.children?.filter(stage => stage.kind === "partition") ?? [];
  const metricSet = new Set<string>();
  for (const item of items) {
    if (item.result && typeof item.result === "object" && !Array.isArray(item.result)) {
      for (const [key, value] of Object.entries(item.result)) {
        if (typeof value === "number") metricSet.add(key);
      }
    }
  }
  const metrics = Array.from(metricSet).slice(0, 6);
  return (
    <Card title={plan.kind === "sweep" ? "Trial comparison" : "Batch results"}
      aside={job.result != null && <ResultDownload job={job} />}>
      {!stages.length ? <p className="text-xs text-ink-2">Waiting for runs.</p> : (
        <div className="max-h-[420px] overflow-auto">
          <table className="w-full text-left text-xs">
            <thead className="text-ink-2">
              <tr>
                <th className="p-2">{plan.kind === "sweep" ? "Parameters" : "Input"}</th><th className="p-2">State</th>
                {metrics.length ? metrics.map(name => <th className="p-2" key={name}>{name}</th>) : <th className="p-2">Result</th>}
              </tr>
            </thead>
            <tbody>
              {stages.map(stage => {
                const index = stage.partition ?? 0;
                const entry = results.get(index);
                const values = entry?.result as Record<string, unknown> | undefined;
                const why = entry?.error ?? stage.error;
                const early = stage.state === "CANCELLED" && stoppedEarly(why);
                return (
                  <tr key={stage.id} className="border-t border-line align-top">
                    <td className="p-2"><button type="button" className="text-left hover:underline" onClick={() => onStage(stage.id)}>{planLabel(plan, index)}</button></td>
                    <td className="p-2">{early ? "stopped early" : stage.state.toLowerCase()}{why && <p className={cx("mt-1", early ? "text-ink-3" : "text-critical")}>{early ? why.replace(/^Stopped early: b/, "B") : why}</p>}</td>
                    {metrics.length ? metrics.map(name => <td className="p-2 font-mono" key={name} title={typeof values?.[name] === "number" ? String(values[name]) : undefined}>{typeof values?.[name] === "number" ? fmt(values[name] as number) : "—"}</td>)
                      : <td className="max-w-48 truncate p-2">{entry?.result != null ? JSON.stringify(entry.result) : "—"}</td>}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </Card>
  );
}
