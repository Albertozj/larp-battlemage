import { useState } from "react";
import { open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import {
  CheckCircle2,
  Download,
  FolderOpen,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
  Upload,
} from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type SnapshotInfo } from "../ipc-contract";
import { errText, fmtBytes, fmtEpoch, fmtKb } from "../lib/format";
import { Card, Modal } from "./ui";

export function ProfilesPanel() {
  const ctx = useLauncher();
  const [newName, setNewName] = useState("");
  const [busy, setBusy] = useState(false);

  const create = async () => {
    const name = newName.trim();
    if (!name) return;
    setBusy(true);
    try {
      const profiles = await ipc.createProfile(name);
      ctx.setProfiles(profiles);
      setNewName("");
      ctx.notify(`Profile "${name}" created.`);
      await ctx.refreshSaves();
    } catch (e) {
      ctx.notify(`Create profile failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const switchTo = async (name: string) => {
    if (ctx.disabled || name === ctx.state?.activeProfile) return;
    setBusy(true);
    try {
      const r = await ipc.switchProfile(name);
      ctx.setProfiles(r.profiles);
      ctx.setSlots(r.slots);
      void ctx.refreshBootstrap();
      ctx.notify(
        `Switched to "${r.activeProfile}"${r.backupSnapshotId ? ` (backup ${r.backupSnapshotId})` : ""}.`
      );
    } catch (e) {
      ctx.notify(`Switch profile failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card
      title="Player Profiles"
      subtitle="SARC save containers are grouped per profile."
      right={
        <div className="flex gap-2">
          <input
            className="l-input w-36"
            placeholder="New profile name"
            value={newName}
            disabled={ctx.disabled || busy}
            onChange={(e) => setNewName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void create();
            }}
            aria-label="New profile name"
          />
          <button
            type="button"
            className="l-btn"
            disabled={ctx.disabled || busy || !newName.trim()}
            onClick={() => void create()}
          >
            <Plus size={14} /> New Profile
          </button>
        </div>
      }
    >
      {ctx.profiles.length === 0 ? (
        <p className="text-sm" style={{ color: "var(--text-muted)" }}>
          No profiles found yet — launch once or import saves.
        </p>
      ) : (
        <ul className="flex flex-col gap-2">
          {ctx.profiles.map((p) => (
            <li
              key={p.name}
              className="flex items-center justify-between gap-3 l-card-2 px-3 py-2"
            >
              <div className="min-w-0">
                <span className="font-semibold">{p.name}</span>{" "}
                {p.active && (
                  <span
                    className="l-badge"
                    style={{ color: "var(--accent-text)", background: "var(--accent)", borderColor: "var(--accent)" }}
                  >
                    IN USE
                  </span>
                )}
                <div className="text-xs" style={{ color: "var(--text-muted)" }}>
                  {p.slotCount} slot{p.slotCount === 1 ? "" : "s"} · last modified {fmtEpoch(p.lastModifiedEpoch)}
                </div>
              </div>
              {!p.active && (
                <button
                  type="button"
                  className="l-btn"
                  disabled={ctx.disabled || busy}
                  onClick={() => void switchTo(p.name)}
                >
                  Switch
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

export function SaveSlotsPanel() {
  const ctx = useLauncher();
  const [busy, setBusy] = useState(false);

  const importZip = async () => {
    try {
      const picked = await open({
        multiple: false,
        filters: [{ name: "Save ZIP", extensions: ["zip"] }],
      });
      if (!picked || Array.isArray(picked)) return;
      setBusy(true);
      const r = await ipc.importSavesZip(picked);
      ctx.notify(
        `Imported ${r.importedFiles} files (${r.slotsFound} slots, ${fmtBytes(r.totalBytes)})${r.backupSnapshotId ? ` — pre-import backup ${r.backupSnapshotId}` : ""}.`
      );
      await ctx.refreshSaves();
    } catch (e) {
      ctx.notify(`Import ZIP failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const importFolder = async () => {
    try {
      const picked = await open({ directory: true, multiple: false });
      if (!picked || Array.isArray(picked)) return;
      setBusy(true);
      const r = await ipc.importSavesFolder(picked);
      ctx.notify(
        `Imported ${r.importedFiles} files (${r.slotsFound} slots, ${fmtBytes(r.totalBytes)}).`
      );
      await ctx.refreshSaves();
    } catch (e) {
      ctx.notify(`Import folder failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const exportZip = async () => {
    try {
      const dest = await saveDialog({ filters: [{ name: "Save ZIP", extensions: ["zip"] }] });
      if (!dest) return;
      setBusy(true);
      const r = await ipc.exportSavesZip(dest);
      ctx.notify(`Exported ${r.fileCount} files (${fmtBytes(r.totalBytes)}) to ${dest}.`);
    } catch (e) {
      ctx.notify(`Export ZIP failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card
      title="Save Files"
      subtitle="Live SARC slots in your saves folder."
      right={
        <>
          <button type="button" className="l-btn" disabled={busy} onClick={() => void ctx.refreshSaves()}>
            <RefreshCw size={14} /> Refresh
          </button>
          <button type="button" className="l-btn" disabled={ctx.disabled || busy} onClick={() => void importZip()}>
            <Upload size={14} /> Import ZIP
          </button>
          <button type="button" className="l-btn" disabled={ctx.disabled || busy} onClick={() => void importFolder()}>
            <FolderOpen size={14} /> Import Folder
          </button>
          <button type="button" className="l-btn" disabled={busy} onClick={() => void exportZip()}>
            <Download size={14} /> Export ZIP
          </button>
        </>
      }
    >
      {ctx.slots.length === 0 ? (
        <p className="text-sm" style={{ color: "var(--text-muted)" }}>
          No save slots found. Configure the Data folder, then Refresh.
        </p>
      ) : (
        <ul className="flex flex-col divide-y" style={{ borderColor: "var(--border)" }}>
          {ctx.slots.map((s) => (
            <li key={`${s.xuid}:${s.scid}:${s.containerName}`} className="py-2 flex items-start justify-between gap-3">
              <div className="min-w-0">
                <div className="font-semibold text-[13px] truncate">
                  {s.label || s.displayName || s.containerName}
                  {s.isSarc && (
                    <span className="l-badge ml-2" style={{ color: "var(--accent-2)" }}>
                      SARC
                    </span>
                  )}
                </div>
                <div className="text-xs truncate" style={{ color: "var(--text-muted)" }}>
                  {s.containerName} · v{s.version} · {s.xuid}/{s.scid}
                </div>
              </div>
              <div className="text-right flex-none">
                <div className="tnum text-[13px]">{fmtKb(s.sizeKib)}</div>
                <div className="text-xs tnum" style={{ color: "var(--text-muted)" }}>
                  {fmtEpoch(s.modifiedEpoch)}
                </div>
              </div>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

const TRIGGER_LABELS: Record<string, string> = {
  "before-launch": "Before launch",
  "live-commit": "Live commit",
  "after-clean-exit": "After clean exit",
  manual: "Manual",
  "pre-import": "Pre-import backup",
  "pre-profile-switch": "Before profile switch",
  "pre-restore": "Before restore",
};

export function triggerLabel(trigger: string): string {
  return TRIGGER_LABELS[trigger] ?? trigger;
}

export function SnapshotsPanel() {
  const ctx = useLauncher();
  const [busyId, setBusyId] = useState<string | null>(null);
  const [restoreTarget, setRestoreTarget] = useState<SnapshotInfo | null>(null);
  const [verifyMsg, setVerifyMsg] = useState<string | null>(null);

  const manual = async () => {
    setBusyId("manual");
    try {
      const s = await ipc.createManualSnapshot("Manual");
      if (s) ctx.notify(`Snapshot created: ${s.id}`);
      await ctx.refreshSaves();
    } catch (e) {
      ctx.notify(`Manual snapshot failed: ${errText(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const verify = async (s: SnapshotInfo) => {
    setBusyId(s.id);
    try {
      const r = await ipc.verifySnapshot(s.id);
      setVerifyMsg(
        r.ok
          ? `${s.id}: SHA-256 verified OK (${r.checkedFiles} files).`
          : `${s.id}: FAILED — missing [${r.missingFiles.join(", ")}], mismatched [${r.mismatchedFiles.join(", ")}], unexpected [${r.unexpectedFiles.join(", ")}]`
      );
    } catch (e) {
      setVerifyMsg(`Verify ${s.id} failed: ${errText(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const doRestore = async () => {
    if (!restoreTarget) return;
    const target = restoreTarget;
    setRestoreTarget(null);
    setBusyId(target.id);
    try {
      const r = await ipc.restoreSnapshot(target.id);
      ctx.notify(
        `Restored ${r.restoredContainers} container(s), ${r.restoredFiles} files${r.backupSnapshotId ? ` (pre-restore backup ${r.backupSnapshotId})` : ""}.`
      );
      await ctx.refreshSaves();
    } catch (e) {
      ctx.notify(`Restore failed: ${errText(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <>
      <Card
        title="Save History"
        subtitle="Point-in-time snapshots with SHA-256 verification."
        right={
          <>
            <button type="button" className="l-btn" disabled={ctx.disabled || busyId !== null} onClick={() => void manual()}>
              <Plus size={14} /> Manual Snapshot
            </button>
            <button type="button" className="l-btn" disabled={busyId !== null} onClick={() => void ctx.refreshSaves()}>
              <RefreshCw size={14} /> Refresh
            </button>
          </>
        }
      >
        {verifyMsg && (
          <p className="text-sm mb-3 flex gap-2 items-start" style={{ color: "var(--text-muted)" }}>
            <ShieldCheck size={16} className="flex-none mt-0.5" /> {verifyMsg}
          </p>
        )}
        {ctx.snapshots.length === 0 ? (
          <p className="text-sm" style={{ color: "var(--text-muted)" }}>
            No snapshots yet. One is taken automatically before launch, on live commits, and after clean exits.
          </p>
        ) : (
          <ul className="flex flex-col divide-y">
            {ctx.snapshots.map((s) => (
              <li key={s.id} className="py-2.5 flex items-start justify-between gap-3 flex-wrap">
                <div className="min-w-0">
                  <div className="font-semibold text-[13px]">
                    {triggerLabel(s.trigger)}
                    <span className="tnum font-normal ml-2" style={{ color: "var(--text-muted)" }}>
                      {fmtEpoch(s.createdEpoch)}
                    </span>
                  </div>
                  <div className="text-xs truncate" style={{ color: "var(--text-muted)" }}>
                    {s.id} · {s.fileCount} files · {fmtBytes(s.totalBytes)}
                  </div>
                </div>
                <div className="flex gap-2 flex-none">
                  <button
                    type="button"
                    className="l-btn"
                    disabled={busyId !== null}
                    onClick={() => void verify(s)}
                  >
                    <CheckCircle2 size={14} /> Verify
                  </button>
                  <button
                    type="button"
                    className="l-btn l-btn-danger"
                    disabled={ctx.disabled || busyId !== null}
                    onClick={() => setRestoreTarget(s)}
                  >
                    <Trash2 size={14} /> Restore
                  </button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </Card>

      {restoreTarget && (
        <Modal title="Restore this snapshot?" onClose={() => setRestoreTarget(null)}>
          <p className="text-sm leading-relaxed">
            Restoring <strong>{triggerLabel(restoreTarget.trigger)}</strong> (
            <span className="tnum">{restoreTarget.id}</span>, {fmtEpoch(restoreTarget.createdEpoch)}) will
            replace your live saves. A fresh pre-restore backup snapshot is taken first, so this is reversible.
          </p>
          <div className="flex gap-2 justify-end mt-5">
            <button type="button" className="l-btn" onClick={() => setRestoreTarget(null)}>
              Cancel
            </button>
            <button type="button" className="l-btn l-btn-danger" onClick={() => void doRestore()}>
              Restore snapshot
            </button>
          </div>
        </Modal>
      )}
    </>
  );
}
