import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { Icon } from "./icons";
import { Toggle } from "./ui";

export interface Nearby {
  name: string;
  address: string;
  port: number;
  pin: string;
}

/**
 * Group hosts announcing themselves on this network (ADR-0025). Information only: joining still
 * needs the join code from the host's owner, and announcements are never trusted for anything else.
 */
export function NearbyGroups() {
  const [found, setFound] = useState<Nearby[] | null>(null);
  const [looking, setLooking] = useState(false);
  const look = async () => {
    setLooking(true);
    try {
      setFound(await api.nearbyGroups());
    } catch {
      setFound([]);
    } finally {
      setLooking(false);
    }
  };
  useEffect(() => {
    void look();
  }, []);
  return (
    <div className="rounded-[6px] border border-line bg-surface-2 px-3 py-2.5 text-xs">
      <div className="flex items-center justify-between gap-3">
        <span className="font-medium text-ink">Groups on this network</span>
        <button type="button" className="text-ink-3 hover:text-ink" onClick={() => void look()} disabled={looking}>
          {looking ? "Looking…" : "Look again"}
        </button>
      </div>
      {looking && !found ? (
        <div className="mt-1.5 flex items-center gap-2 text-ink-2"><Icon.Spinner size={12} /> Looking for group hosts nearby…</div>
      ) : found && found.length > 0 ? (
        <ul className="mt-1.5 flex flex-col gap-1">
          {found.map((n) => (
            <li key={`${n.pin}/${n.address}`} className="flex items-center gap-2 text-ink-2">
              <Icon.Group size={13} />
              <span><span className="text-ink">{n.name}</span> hosts a group here. Ask its owner for the join code.</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="mt-1.5 text-ink-2">None found. Hosts on another network, or with announcing turned off, do not show here; their join code still works.</p>
      )}
    </div>
  );
}

/** Host side: announce this computer's group on the local network, or not. */
export function AnnounceSwitch() {
  const [state, setState] = useState<{ announce: boolean; announcing: boolean } | null>(null);
  useEffect(() => {
    api.discovery().then(setState).catch(() => setState(null));
  }, []);
  if (!state) return null;
  return (
    <div className="flex items-start justify-between gap-4">
      <div>
        <div className="text-[13px] text-ink">Show this group to computers on my network</div>
        <div className="text-xs text-ink-2">
          Shares only this computer's name, so people nearby know whom to ask for a join code, and lets members find this host again
          if its address changes. The join code itself is never announced.{state.announce && state.announcing ? " Announcing now." : ""}
        </div>
      </div>
      <Toggle label="Show this group on my network" checked={state.announce} onChange={async (v) => setState(await api.setDiscovery(v))} />
    </div>
  );
}
