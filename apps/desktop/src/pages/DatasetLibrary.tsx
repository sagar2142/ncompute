import { useRef, useState, type FormEvent } from "react";
import { FilePick } from "../components/FilePick";
import { Icon } from "../components/icons";
import { Button, Card, Empty, Field, inputClass, Notice, Modal } from "../components/ui";
import { api } from "../lib/api";
import { bytes } from "../lib/format";
import { base64, folderFiles, MAX_FILES, type DraftFile } from "../lib/jobWorkspace";
import { usePoll } from "../lib/store";
import type { Dataset, DatasetFile, RoomView } from "../lib/types";

const CHUNK = 2 * 1024 * 1024;
const LIMIT = 2 * 1024 * 1024 * 1024;

export function DatasetLibrary({ room, onUse }: { room: RoomView; onUse: (dataset: Dataset) => void }) {
  const library = usePoll(() => api.datasets(room.id), 5000, [room.id], "datasets");
  const [files, setFiles] = useState<DraftFile[]>([]);
  const [skipped, setSkipped] = useState(0);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [remove, setRemove] = useState<Dataset | null>(null);
  const request = useRef<string | null>(null);
  const [resuming, setResuming] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  const total = files.reduce((sum, file) => sum + file.file.size, 0);
  const accepted = files.length > 0 && files.length <= MAX_FILES && total <= LIMIT;

  function resetUpload() {
    request.current = null;
    setName("");
    setFiles([]);
    setSkipped(0);
    setResuming(false);
    if (picker.current) picker.current.value = "";
  }

  async function upload(event: FormEvent) {
    event.preventDefault();
    if (!accepted || busy) return;
    setBusy(true);
    setError(null);
    setProgress("Checking file fingerprints…");
    try {
      const manifest: DatasetFile[] = [];
      const content = new Map<string, Blob>();
      for (const { file, path } of files) {
        const chunks: string[] = [];
        for (let offset = 0; offset < file.size; offset += CHUNK) {
          const blob = file.slice(offset, offset + CHUNK);
          const hash = await crypto.subtle.digest("SHA-256", await blob.arrayBuffer());
          const fingerprint = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, "0")).join("");
          chunks.push(fingerprint);
          content.set(fingerprint, blob);
        }
        manifest.push({ path, bytes: file.size, chunks });
      }
      const id = request.current ??= crypto.randomUUID();
      const missing = await api.prepareDataset(room.id, id, name.trim(), manifest);
      for (const [index, hash] of missing.entries()) {
        const block = content.get(hash);
        if (!block) throw new Error("The host requested an unknown chunk.");
        setProgress(`Uploading chunk ${index + 1} of ${missing.length}…`);
        await api.uploadDatasetChunk(room.id, id, hash, base64(await block.arrayBuffer()));
      }
      await api.publishDataset(room.id, id);
      setProgress(`Dataset published · ${content.size - missing.length} chunks reused`);
      resetUpload();
      await library.refresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setProgress("");
      await library.refresh();
    } finally {
      setBusy(false);
    }
  }

  const uploadCard = (
    <Card title={resuming ? "Resume upload" : "Upload a dataset"}>
      <form onSubmit={upload} className="flex flex-col gap-3">
        {error && <Notice tone="error">{error}</Notice>}
        {progress && <Notice tone="info">{progress}</Notice>}
        <Field label="Name"><input className={inputClass} required maxLength={80} value={name} disabled={busy || resuming} onChange={event => { setName(event.target.value); request.current = null; }} /></Field>
        <FilePick icon={<Icon.Folder size={16} />} button={files.length ? "Choose another" : "Choose folder"} directory multiple disabled={busy} inputRef={picker}
          title={files.length ? `${files.length} files · ${bytes(total)}` : "No folder chosen"}
          detail={resuming ? "Choose the same files: only missing chunks are sent." : `Up to ${MAX_FILES} files and 2 GiB${skipped > 0 ? ` · ${skipped} skipped` : ""}`}
          onChange={event => {
            if (!event.target.files?.length) return;
            const result = folderFiles(event.target.files, false);
            setFiles(result.reviewed); setSkipped(result.skipped); setProgress(""); setError(null);
            if (!resuming) request.current = null;
          }} />
        {files.length > 0 && <ul className="max-h-48 overflow-auto rounded-[6px] bg-surface-2 py-1 text-xs">{files.map(({ path, file }, i) => <li key={`${path}/${i}`} className="flex items-center gap-2 px-3 py-1 hover:bg-surface-3">
          <span className="min-w-0 flex-1 truncate font-mono text-ink">{path}</span><span className="num shrink-0 text-ink-3">{bytes(file.size)}</span>
          <button type="button" disabled={busy} className="shrink-0 text-ink-3 hover:text-ink" aria-label={`Exclude ${path}`} title="Exclude" onClick={() => {
            setFiles(old => old.filter((_, index) => index !== i));
            if (!resuming) request.current = null;
          }}><Icon.X size={12} /></button>
        </li>)}</ul>}
        <div className="flex gap-2">
          <Button type="submit" variant="primary" disabled={!accepted || busy}>{resuming ? "Resume upload" : "Upload dataset"}</Button>
          {resuming && <Button type="button" disabled={busy} onClick={() => { resetUpload(); setError(null); }}>Cancel</Button>}
        </div>
        <p className="text-[11px] leading-relaxed text-ink-3">The group host keeps the files. Chunks it already has are not sent again.</p>
      </form>
    </Card>
  );

  return (
    <div className="grid items-stretch gap-5 @min-[820px]:grid-cols-[minmax(0,1fr)_400px]">
      <Card title="Datasets" aside={library.data && <span className="num">{library.data.length}</span>} pad={false}>
        {library.error ? <div className="p-5"><Notice tone="error">{library.error.status === 404 ? "Update the group host to use datasets." : library.error.message}</Notice></div>
          : !library.data ? <p className="p-5 text-xs text-ink-3">Loading…</p>
          : !library.data.length ? <div className="p-5"><Empty title="No datasets yet">Upload a folder once and use it in any job in this group.</Empty></div>
          : <ul className="divide-y divide-line/60">{library.data.map(dataset => <li key={dataset.id} className="flex flex-wrap items-center gap-3 px-5 py-3">
            <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-surface-3 text-ink-2"><Icon.Database size={16} /></span>
            <div className="min-w-0 flex-1">
              <div className="truncate text-[13px] font-medium text-ink">{dataset.name}</div>
              <div className="num mt-0.5 text-xs text-ink-3">{dataset.files.length} files · {bytes(dataset.files.reduce((sum, file) => sum + file.bytes, 0))}{!dataset.published && " · upload incomplete"}</div>
            </div>
            <div className="flex gap-2">
              {dataset.published && room.my_role !== "viewer" && <Button variant="primary" disabled={busy} onClick={() => onUse(dataset)}><Icon.Play size={12} /> Use in a job</Button>}
              {!dataset.published && dataset.can_resume && <Button disabled={busy} onClick={() => {
                request.current = dataset.id; setName(dataset.name); setFiles([]); setProgress(""); setError(null); setResuming(true);
                if (picker.current) { picker.current.value = ""; picker.current.click(); }
              }}>Resume</Button>}
              {dataset.can_remove && <Button variant="ghost" disabled={busy} onClick={() => setRemove(dataset)}>Remove</Button>}
            </div>
          </li>)}</ul>}
      </Card>
      {room.my_role !== "viewer" && !library.error && uploadCard}
      {remove && <Modal title={`Remove ${remove.name}?`} onClose={() => setRemove(null)} footer={<>
        <Button onClick={() => setRemove(null)} disabled={busy}>Cancel</Button>
        <Button variant="danger" disabled={busy} onClick={async () => {
          setBusy(true); setError(null);
          try {
            await api.removeDataset(room.id, remove.id);
            if (request.current === remove.id) resetUpload();
            await library.refresh();
          } catch (err) {
            setError(err instanceof Error ? err.message : String(err));
          } finally {
            setBusy(false); setRemove(null);
          }
        }}>Remove dataset</Button>
      </>}>
        <p className="text-sm text-ink-2">Datasets attached to job history are kept with those jobs.</p>
      </Modal>}
    </div>
  );
}
