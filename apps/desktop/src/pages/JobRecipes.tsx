import { useRef, useState, type FormEvent } from "react";
import { Icon } from "../components/icons";
import { FilePick } from "../components/FilePick";
import { Button, Field, inputClass, Notice } from "../components/ui";
import { api } from "../lib/api";
import { bytes } from "../lib/format";
import { encodeFiles, MAX_FILE_BYTES, MAX_ITEMS } from "../lib/jobWorkspace";
import type { JobSpec, RoomView } from "../lib/types";
import { defaultJob } from "./JobComposer";

const summarize = `import csv, json
from collections import Counter
from pathlib import Path
import ncompute

with open("/nc/in/project/input.csv", encoding="utf-8-sig", newline="") as source:
    reader = csv.reader(source)
    columns = next(reader, [])
    if not columns or any(not c.strip() for c in columns) or len(set(columns)) != len(columns):
        raise ValueError("Use a CSV with unique, non-empty headers.")
    if len(columns) > 128:
        raise ValueError("Use a CSV with up to 128 columns.")
    missing = Counter()
    rows = 0
    for row in reader:
        if not row:
            continue
        if len(row) != len(columns):
            raise ValueError(f"Invalid number of fields on line {reader.line_num}.")
        rows += 1
        missing.update(column for column, value in zip(columns, row) if not value.strip())

summary = {"rows": rows, "columns": columns, "missing": dict(missing)}
Path("/nc/out/summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
ncompute.result({"rows": rows, "columns": len(columns), "empty_cells": sum(missing.values())})
`;

const resize = `import json, os, warnings
from pathlib import Path
from PIL import Image, ImageOps
import ncompute

Image.MAX_IMAGE_PIXELS = 12_000_000
warnings.simplefilter("error", Image.DecompressionBombWarning)
item = json.loads(os.environ["NC_BATCH_ITEM"])
source = Path("/nc/in/project") / item["path"]
with Image.open(source, formats=["JPEG", "PNG", "WEBP"]) as image:
    output = ImageOps.exif_transpose(image).convert("RGB")
    size = int(os.environ["NC_IMAGE_SIZE"])
    output.thumbnail((size, size), Image.Resampling.LANCZOS)
    output.save("/nc/out/resized.jpg", "JPEG", quality=88)
    ncompute.result({"file": source.name, "width": output.width, "height": output.height})
`;

export type Recipe = "csv" | "images";

export const RECIPES: Record<Recipe, { title: string; description: string }> = {
  csv: { title: "Summarize a CSV", description: "Row count, column names and empty cells per column." },
  images: { title: "Resize images", description: "Each image runs on its own and comes back as a JPEG." },
};

/** A ready-made job: choose files, run. The code is fixed and shown on request. */
export function JobRecipes({ room, recipe, onSubmitted, onCancel }: { room: RoomView; recipe: Recipe; onSubmitted: (id: string) => void; onCancel: () => void }) {
  const [inputs, setInputs] = useState<File[]>([]);
  const [size, setSize] = useState(1200);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showCode, setShowCode] = useState(false);
  const pending = useRef<string | null>(null);
  const total = inputs.reduce((sum, file) => sum + file.size, 0);
  const accepts = inputs.every(file => recipe === "csv" ? /\.csv$/i.test(file.name) : /\.(jpe?g|png|webp)$/i.test(file.name));
  const allowed = accepts && inputs.length > 0 && inputs.length <= MAX_ITEMS && total <= MAX_FILE_BYTES;
  const image = recipe === "images";

  async function run(event: FormEvent) {
    event.preventDefault();
    if (!allowed || busy) return;
    setBusy(true);
    setError(null);
    try {
      const files = inputs.map((file, i) => ({ path: image ? `image-${i + 1}.${file.name.split(".").at(-1)!.toLowerCase()}` : "input.csv", file }));
      const spec: JobSpec = {
        ...defaultJob,
        name: RECIPES[recipe].title,
        collect_outputs: true,
        project: { entry: null, snapshot: null },
        inline_files: { "main.py": image ? resize : summarize },
        plan: image ? { kind: "batch", items: files.map(({ path }) => ({ kind: "file", path })) } : null,
        mode: image ? "DISTRIBUTED" : "AUTO",
        partitions: image ? files.length : null,
        env: image ? { NC_IMAGE_SIZE: String(size) } : {},
      };
      const data = await encodeFiles(files);
      const job = await api.submitWorkspace(room.id, spec, data, pending.current ??= crypto.randomUUID());
      pending.current = null;
      onSubmitted(job.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="panel min-w-0">
      <div className="flex min-h-12 items-center gap-3 border-b border-line/40 px-5 py-2">
        <span className="flex size-8 items-center justify-center rounded-[6px] bg-accent-soft text-accent">{image ? <Icon.Image size={16} /> : <Icon.Table size={16} />}</span>
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-[13px] font-semibold text-ink">{RECIPES[recipe].title}</h2>
          <p className="truncate text-[11px] text-ink-3">{RECIPES[recipe].description}</p>
        </div>
        <Button variant="ghost" onClick={onCancel} disabled={busy}>Close</Button>
      </div>
      <form onSubmit={run} className="flex flex-col gap-4 p-5">
        <FilePick key={recipe} icon={image ? <Icon.Image size={16} /> : <Icon.Table size={16} />} button={inputs.length ? "Choose again" : image ? "Choose images" : "Choose CSV"}
          multiple={image} accept={image ? ".jpg,.jpeg,.png,.webp" : ".csv,text/csv"} disabled={busy}
          title={inputs.length ? `${inputs.length} ${inputs.length === 1 ? "file" : "files"} · ${bytes(total)}` : image ? "No images chosen" : "No CSV chosen"}
          detail={image ? `JPEG, PNG or WebP · up to ${MAX_ITEMS} images, 8 MiB in all` : "Unique, non-empty headers · up to 8 MiB"}
          onChange={e => { setInputs(Array.from(e.target.files ?? [])); setError(null); pending.current = null; }} />
        {image && <Field label="Longest edge (pixels)">
          <input className={`${inputClass} max-w-[200px]`} type="number" min={64} max={2000} required value={size} disabled={busy} onChange={e => { setSize(+e.target.value); pending.current = null; }} />
        </Field>}
        {inputs.length > 1 && <ul className="max-h-32 overflow-auto rounded-[6px] bg-surface-2 py-1 text-xs">{inputs.map((file, index) => <li key={index} className="flex justify-between gap-3 px-3 py-1">
          <span className="min-w-0 truncate font-mono text-ink">{file.name}</span><span className="num shrink-0 text-ink-3">{bytes(file.size)}</span></li>)}</ul>}
        {inputs.length > 0 && !allowed && <Notice tone="warn">Choose supported files totaling up to 8 MiB.</Notice>}
        {error && <Notice tone="error">{error}</Notice>}
        <div className="flex items-center gap-3">
          <Button type="submit" variant="primary" disabled={!allowed || busy}><Icon.Play size={12} /> {busy ? "Submitting…" : image && inputs.length > 1 ? `Run on ${inputs.length} images` : "Run job"}</Button>
          <button type="button" className="text-xs text-ink-2 hover:text-ink hover:underline" onClick={() => setShowCode(v => !v)}>{showCode ? "Hide code" : "Show the code it runs"}</button>
        </div>
        {showCode && <pre className="max-h-72 overflow-auto rounded-[6px] bg-surface-2 p-3 font-mono text-[11px] leading-5 text-ink">{image ? resize : summarize}</pre>}
      </form>
    </section>
  );
}
