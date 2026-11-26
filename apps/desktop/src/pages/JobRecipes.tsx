import { useRef, useState, type FormEvent } from "react";
import { Icon } from "../components/icons";
import { Button, Card, Field, inputClass, Notice } from "../components/ui";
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

export function JobRecipes({ room, onSubmitted }: { room: RoomView; onSubmitted: (id: string) => void }) {
  const [recipe, setRecipe] = useState<"csv" | "images">("csv");
  const [inputs, setInputs] = useState<File[]>([]);
  const [size, setSize] = useState(1200);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const pending = useRef<string | null>(null);
  const total = inputs.reduce((sum, file) => sum + file.size, 0);
  const accepts = inputs.every(file => recipe === "csv" ? /\.csv$/i.test(file.name) : /\.(jpe?g|png|webp)$/i.test(file.name));
  const allowed = accepts && inputs.length > 0 && inputs.length <= MAX_ITEMS && total <= MAX_FILE_BYTES;

  async function run(event: FormEvent) {
    event.preventDefault();
    if (!allowed || busy) return;
    setBusy(true);
    setError(null);
    try {
      const image = recipe === "images";
      const files = inputs.map((file, i) => ({ path: image ? `image-${i + 1}.${file.name.split(".").at(-1)!.toLowerCase()}` : "input.csv", file }));
      const spec: JobSpec = {
        ...defaultJob,
        name: image ? "Resize images" : "Summarize a CSV",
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
    <Card title="Ready-to-run jobs">
      <form onSubmit={run} className="space-y-4">
        <div className="grid gap-2 sm:grid-cols-2">
          <Button variant={recipe === "csv" ? "primary" : "ghost"} aria-pressed={recipe === "csv"} disabled={busy} onClick={() => { setRecipe("csv"); setInputs([]); setError(null); pending.current = null; }}>
            <Icon.Jobs size={15} /> Summarize a CSV
          </Button>
          <Button variant={recipe === "images" ? "primary" : "ghost"} aria-pressed={recipe === "images"} disabled={busy} onClick={() => { setRecipe("images"); setInputs([]); setError(null); pending.current = null; }}>
            <Icon.Box size={15} /> Resize images
          </Button>
        </div>
        <Field label={recipe === "csv" ? "CSV file" : "JPEG, PNG or WebP files"} hint={recipe === "csv" ? "Get a row count, column list, and empty-cell counts." : "Each image runs separately and produces a JPEG."}>
          <input key={recipe} type="file" multiple={recipe === "images"} accept={recipe === "csv" ? ".csv,text/csv" : ".jpg,.jpeg,.png,.webp"}
            className="w-full text-sm" disabled={busy} onChange={e => { setInputs(Array.from(e.target.files ?? [])); setError(null); pending.current = null; }} />
        </Field>
        {recipe === "images" && <Field label="Longest edge (pixels)">
          <input className={inputClass} type="number" min={64} max={2000} required value={size} disabled={busy} onChange={e => { setSize(+e.target.value); pending.current = null; }} />
        </Field>}
        {inputs.length > 0 && <div className="space-y-1 rounded-md bg-surface-2 p-3 text-xs">
          <p className="font-medium">{inputs.length} {inputs.length === 1 ? "file" : "files"} to share · {bytes(total)}</p>
          <ul className="max-h-28 space-y-1 overflow-auto text-ink-2">{inputs.map((file, index) => <li key={index} className="break-all">{file.name}</li>)}</ul>
        </div>}
        {inputs.length > 0 && !allowed && <Notice tone="warn">Choose supported files totaling up to 8 MiB.</Notice>}
        {error && <Notice tone="error">{error}</Notice>}
        <Button type="submit" variant="primary" disabled={!allowed || busy}>{busy ? "Submitting…" : "Run job"}</Button>
      </form>
    </Card>
  );
}
