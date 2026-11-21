import { Card, Page } from "../components/ui";

/**
 * Explicitly unavailable features. These pages say plainly that the capability is not in
 * this build yet (CONTRIBUTING: no placeholder features disguised as complete).
 */
export function NotYet({ title, phase, what, needs }: { title: string; phase: string; what: string; needs: string[] }) {
  return (
    <Page title={title}>
      <Card>
        <div className="flex flex-col gap-3">
          <div className="inline-flex w-fit items-center gap-2 rounded-full border border-line-strong px-2.5 py-0.5 text-[11px] font-medium text-ink-2">
            Not available in this build · {phase}
          </div>
          <p className="max-w-[640px] text-[13px] text-ink">{what}</p>
          <div>
            <div className="mb-1 text-xs font-medium text-ink-2">Depends on</div>
            <ul className="list-disc pl-5 text-xs text-ink-2">
              {needs.map((n) => (
                <li key={n}>{n}</li>
              ))}
            </ul>
          </div>
        </div>
      </Card>
    </Page>
  );
}
