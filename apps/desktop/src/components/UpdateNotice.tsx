import { useEffect, useState } from "react";
import { useUpdates } from "../lib/updates";
import { Icon } from "./icons";
import { Button, cx, Modal } from "./ui";

const SEEN_KEY = "nc-update-memo-seen";
export const UPDATED_KEY = "nc-updated-to";

function get(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function set(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* storage unavailable: the memo may show again */
  }
}

/** First line of the release notes, for small spaces. */
export function headline(notes: string | null | undefined): string {
  const line = (notes ?? "").split("\n").find((l) => l.trim()) ?? "";
  return line.trim() || "Improvements and fixes.";
}

/** The sidebar card (or, collapsed, an icon) while a newer version is ready. */
export function SidebarUpdate({ collapsed, onOpen }: { collapsed: boolean; onOpen: () => void }) {
  const { available } = useUpdates();
  if (!available) return null;
  if (collapsed)
    return (
      <div className="flex justify-center pb-2">
        <button onClick={onOpen} className="relative rounded-[6px] bg-accent p-2 text-accent-fg hover:bg-accent-hover" title={`Update to ${available.version}`} aria-label={`Update to ${available.version}`}>
          <Icon.Download size={16} />
        </button>
      </div>
    );
  return (
    <div className="mx-3 mb-3 rounded-[6px] border border-[var(--ok)]/40 bg-side-2 p-3">
      <div className="flex items-center gap-2 text-[12px] font-semibold text-side-ink">
        <span className="text-[var(--ok)]">
          <Icon.Download size={14} />
        </span>
        Update available
      </div>
      <div className="mt-1 text-[11px] text-side-ink">Version {available.version}</div>
      <div className="mt-0.5 line-clamp-2 text-[11px] leading-snug text-side-muted">{headline(available.notes)}</div>
      <button onClick={onOpen} className="mt-2.5 flex h-7 w-full items-center justify-center gap-1.5 rounded-[4px] bg-accent text-[12px] font-medium text-accent-fg hover:bg-accent-hover">
        Update now
      </button>
    </div>
  );
}

/** A one-time note when a new version appears: what changed, update now or later. */
export function UpdateMemo({ onOpen }: { onOpen: () => void }) {
  const { available } = useUpdates();
  const [seen, setSeen] = useState(() => get(SEEN_KEY));
  if (!available || seen === available.version) return null;
  const dismiss = () => {
    set(SEEN_KEY, available.version);
    setSeen(available.version);
  };
  return (
    <div role="status" className="fixed bottom-5 right-5 z-40 w-[360px] max-w-[calc(100vw-40px)] rounded-[var(--radius)] border border-line bg-surface shadow-2xl">
      <div className="flex items-start gap-3 p-4">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-accent text-accent-fg">
          <Icon.Download size={17} />
        </span>
        <div className="min-w-0 flex-1">
          <div className="text-[14px] font-semibold text-ink">Ncompute {available.version} is available</div>
          <p className="mt-1 line-clamp-4 whitespace-pre-line text-xs leading-relaxed text-ink-2">{available.notes?.trim() || "Improvements and fixes."}</p>
        </div>
        <button onClick={dismiss} className="rounded-[4px] p-1 text-ink-3 hover:bg-surface-2 hover:text-ink" aria-label="Close">
          <Icon.X size={14} />
        </button>
      </div>
      <div className="flex justify-end gap-2 border-t border-line px-4 py-2.5">
        <Button variant="ghost" onClick={dismiss}>
          Later
        </Button>
        <Button
          variant="primary"
          onClick={() => {
            dismiss();
            onOpen();
          }}
        >
          Update now
        </Button>
      </div>
    </div>
  );
}

/** After an update: what's new in the version now running (once). */
export function WhatsNew() {
  const { appVersion } = useUpdates();
  const [memo, setMemo] = useState<{ version: string; notes: string | null } | null>(null);
  useEffect(() => {
    if (!appVersion) return;
    const raw = get(UPDATED_KEY);
    if (!raw) return;
    try {
      const m = JSON.parse(raw) as { version: string; notes: string | null };
      if (m.version === appVersion) setMemo(m);
      else return;
    } catch {
      /* ignore a malformed entry */
    }
    set(UPDATED_KEY, null);
  }, [appVersion]);
  if (!memo) return null;
  return (
    <Modal title={`Updated to Ncompute ${memo.version}`} onClose={() => setMemo(null)} footer={<Button variant="primary" onClick={() => setMemo(null)}>Got it</Button>}>
      <div className="flex gap-3">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-ok-soft text-ok">
          <Icon.Check size={17} />
        </span>
        <div>
          <div className="text-[13px] font-semibold text-ink">What's new</div>
          <p className="mt-1 whitespace-pre-line text-[13px] leading-relaxed text-ink-2">{memo.notes?.trim() || "Improvements and fixes."}</p>
        </div>
      </div>
    </Modal>
  );
}

/** Small accent marker for the "About & updates" navigation item. */
export function UpdateDot({ className }: { className?: string }) {
  const { available } = useUpdates();
  if (!available) return null;
  return <span className={cx("size-2 rounded-[2px] bg-[var(--ok)]", className)} aria-label="Update available" />;
}
