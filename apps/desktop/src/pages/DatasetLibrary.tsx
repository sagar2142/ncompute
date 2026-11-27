import { useRef, useState, type FormEvent } from "react";
import { Button, Card, Field, inputClass, Notice, Modal } from "../components/ui";
import { api } from "../lib/api";
import { bytes } from "../lib/format";
import { base64, folderFiles, MAX_FILES, type DraftFile } from "../lib/jobWorkspace";
import { usePoll } from "../lib/store";
import type { Dataset, DatasetFile, RoomView } from "../lib/types";

const CHUNK = 2 * 1024 * 1024;
const LIMIT = 2 * 1024 * 1024 * 1024;

export function DatasetLibrary({ room, onUse }: { room: RoomView; onUse: (dataset: Dataset) => void }) {
  const library = usePoll(() => api.datasets(room.id), 5000);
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

  return (
    <Card title="Dataset library">
      <div className="space-y-4">
        {library.error && <Notice tone="error">{library.error.status === 404 ? "Update the group host to use datasets." : library.error.message}</Notice>}
        {error && <Notice tone="error">{error}</Notice>}
        {progress && <Notice tone="info">{progress}</Notice>}
        {room.my_role !== "viewer" && !library.error && <form onSubmit={upload} className="space-y-3">
          <Field label="Dataset name"><input className={inputClass} required maxLength={80} value={name} disabled={busy || resuming} onChange={event => { setName(event.target.value); request.current = null; }} /></Field>
          <Field label="Dataset folder" hint={resuming ? "Select the same files. The host will request only the chunks still missing." : "Review up to 512 files and 2 GiB. The host reuses matching chunks."}>
            <input ref={picker} className="w-full text-sm" type="file" multiple {...{ webkitdirectory: "" }} disabled={busy} onChange={event => {
              if (!event.target.files?.length) return;
              const result = folderFiles(event.target.files, false);
              setFiles(result.reviewed); setSkipped(result.skipped); setProgress(""); setError(null);
              if (!resuming) request.current = null;
            }} />
          </Field>
          {files.length > 0 && <div className="space-y-1 rounded-md bg-surface-2 p-3 text-xs">
            <p>{files.length} files · {bytes(total)}{skipped > 0 && ` · ${skipped} skipped`}</p>
            <ul className="max-h-32 space-y-1 overflow-auto">{files.map(({ path, file }, i) => <li key={`${path}/${i}`} className="flex items-start gap-2">
              <span className="min-w-0 flex-1 break-all">{path}</span><span>{bytes(file.size)}</span>
              <button type="button" disabled={busy} className="text-accent hover:underline" onClick={() => {
                setFiles(old => old.filter((_, index) => index !== i));
                if (!resuming) request.current = null;
              }}>Exclude</button>
            </li>)}</ul>
          </div>}
          <div className="flex gap-2">
            <Button type="submit" variant="primary" disabled={!accepted || busy}>{resuming ? "Resume upload" : "Upload dataset"}</Button>
            {resuming && <Button type="button" disabled={busy} onClick={() => { resetUpload(); setError(null); }}>Cancel resume</Button>}
          </div>
        </form>}
        {!library.data?.length && !library.error && <p className="text-sm text-ink-2">No saved datasets in this group.</p>}
        {library.data?.map(dataset => <div key={dataset.id} className="flex flex-wrap items-center justify-between gap-3 border-t border-line pt-3">
          <div>
            <div className="text-sm font-medium">{dataset.name}</div>
            <div className="mt-1 text-xs text-ink-2">{dataset.files.length} files · {bytes(dataset.files.reduce((total, file) => total + file.bytes, 0))}
              {!dataset.published && " · Upload incomplete"}
            </div>
          </div>
          <div className="flex gap-1">
            {dataset.published && room.my_role !== "viewer" && <Button disabled={busy} onClick={() => onUse(dataset)}>Use in a job</Button>}
            {!dataset.published && dataset.can_resume && <Button disabled={busy} onClick={() => {
              request.current = dataset.id; setName(dataset.name); setFiles([]); setProgress(""); setError(null); setResuming(true);
              if (picker.current) { picker.current.value = ""; picker.current.focus(); }
            }}>Resume</Button>}
            {dataset.can_remove && <Button variant="ghost" disabled={busy} onClick={() => setRemove(dataset)}>Remove</Button>}
          </div>
        </div>)}
      </div>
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
    </Card>
  );
}
