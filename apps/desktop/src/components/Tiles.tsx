import type { ReactNode } from "react";
import { Tag } from "./ui";

export type Tile = { icon: ReactNode; title: string; text: string; tags: string[]; go: () => void };

/** Things to start, three across once there is room (give every group three, so rows stay full). */
export function TileGroup({ label, tiles }: { label: string; tiles: Tile[] }) {
  return (
    <div className="flex flex-col gap-2">
      <h3 className="text-[11px] font-medium uppercase tracking-[0.06em] text-ink-3">{label}</h3>
      <div className="grid gap-2.5 @min-[620px]:grid-cols-3">
        {tiles.map((t) => (
          <button key={t.title} type="button" onClick={t.go}
            className="group flex min-w-0 items-start gap-3 rounded-[8px] bg-surface-2 p-3 text-left transition-colors hover:bg-surface-3">
            <span className="flex size-9 shrink-0 items-center justify-center rounded-[6px] bg-surface text-ink-2 transition-colors group-hover:bg-accent group-hover:text-accent-fg">{t.icon}</span>
            <span className="flex min-w-0 flex-1 flex-col self-stretch">
              <span className="text-[13px] font-semibold text-ink">{t.title}</span>
              <span className="mt-0.5 block text-xs leading-relaxed text-ink-2">{t.text}</span>
              <span className="mt-auto flex flex-wrap gap-1 pt-2">{t.tags.map((tag) => <Tag key={tag}>{tag}</Tag>)}</span>
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}
