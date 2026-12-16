import { Page } from "../components/ui";
import { api } from "../lib/api";
import { usePoll } from "../lib/store";
import type { JobHistoryItem } from "../lib/types";
import { DatasetLibrary } from "./DatasetLibrary";
import { datasetHandoff, GroupPicker, noGroupPage, useJobRoom } from "./jobsShared";
import { Schedules } from "./Schedules";

/** Run jobs → Datasets: folders the group host keeps for jobs. */
export function Datasets({ go }: { go: (p: string) => void }) {
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const empty = noGroupPage("Datasets", signedIn, rooms, go);
  if (empty) return empty;
  return (
    <Page title="Datasets" subtitle={`Folders the group host keeps, ready for any job in ${room?.name ?? "the group"}.`} actions={<GroupPicker rooms={rooms} room={room} onChange={setRoomId} />}>
      {room && <DatasetLibrary key={room.id} room={room} onUse={(d) => { datasetHandoff.give(d); go("workloads"); }} />}
    </Page>
  );
}

/** Run jobs → Schedules: repeated jobs and workflows (training runs are under AI → Train). */
export function SchedulesPage({ go }: { go: (p: string) => void }) {
  const { signedIn, rooms, room, setRoomId } = useJobRoom();
  const history = usePoll(() => (room ? api.jobHistory(room.id).catch(() => [] as JobHistoryItem[]) : Promise.resolve([] as JobHistoryItem[])), 10000, [room?.id]);
  const empty = noGroupPage("Schedules", signedIn, rooms, go);
  if (empty) return empty;
  return (
    <Page title="Schedules" subtitle="Run completed jobs again on a timetable, or chain them into workflows." actions={<GroupPicker rooms={rooms} room={room} onChange={setRoomId} />}>
      {room && <Schedules key={room.id} room={room} history={history.data ?? []} onJob={(id) => go(`workloads/${id}`)} onTraining={() => go("train")} />}
    </Page>
  );
}
