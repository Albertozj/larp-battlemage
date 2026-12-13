import { useLauncher } from "../context";
import { ProfilesPanel, SaveSlotsPanel, SnapshotsPanel } from "../components/Saves";

export default function SavesPage() {
  const ctx = useLauncher();
  return (
    <div className="flex flex-col gap-4">
      <div>
        <h2 className="text-2xl font-black">Saves &amp; History</h2>
        <p className="text-sm mt-1" style={{ color: "var(--text-muted)" }}>
          Player profiles, live save slots and the snapshot timeline. Imports and restores always take a
          safety backup first
          {ctx.disabled ? " — writes are locked while the game is running (D4)." : "."}
        </p>
      </div>
      <ProfilesPanel />
      <SaveSlotsPanel />
      <SnapshotsPanel />
    </div>
  );
}
