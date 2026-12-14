import { AlertTriangle } from "lucide-react";
import type { HardwareInfo } from "../ipc-contract";

export type WarmSpeedId = "auto" | "quiet" | "fast" | "max";

export function resolveWarmJobs(
  speed: WarmSpeedId,
  hardware: HardwareInfo | null
): number | undefined {
  const cores = Math.max(
    1,
    hardware?.logicalCores ?? (typeof navigator !== "undefined" ? navigator.hardwareConcurrency : 4) ?? 4
  );
  switch (speed) {
    case "auto":
      return undefined;
    case "quiet":
      return 4;
    case "fast":
      return Math.max(1, Math.floor(cores * 0.75));
    case "max":
      return cores;
  }
}

export function isLowRamForMaxWarm(
  speed: WarmSpeedId,
  hardware: HardwareInfo | null
): boolean {
  const ramMb = hardware?.totalRamMb ?? 0;
  return speed === "max" && ramMb > 0 && ramMb <= 18_432;
}

interface WarmSpeedSelectProps {
  value: WarmSpeedId;
  onChange: (next: WarmSpeedId) => void;
  disabled?: boolean;
  hardware: HardwareInfo | null;
  compact?: boolean;
}

export function WarmSpeedSelect({
  value,
  onChange,
  disabled,
  hardware,
  compact,
}: WarmSpeedSelectProps) {
  const cores = Math.max(
    1,
    hardware?.logicalCores ?? (typeof navigator !== "undefined" ? navigator.hardwareConcurrency : 4) ?? 4
  );
  const fastJobs = Math.max(1, Math.floor(cores * 0.75));
  const warnRam = isLowRamForMaxWarm(value, hardware);
  const warnMsg =
    "Max (All Threads) can spike RAM/commit usage on ≤ 16 GB systems; Auto or Quiet is safer.";

  return (
    <div className="inline-flex items-center gap-1.5 flex-wrap">
      <select
        className={`l-select ${compact ? "!py-1 !min-h-[30px] text-xs" : ""}`}
        value={value}
        disabled={disabled}
        aria-label="Shader compile speed"
        title={warnRam ? warnMsg : "Worker threads for offline shader pre-compilation (larp warm --jobs)"}
        onChange={(e) => onChange(e.target.value as WarmSpeedId)}
      >
        <option value="auto">Speed: Auto</option>
        <option value="quiet">Quiet (4 threads)</option>
        <option value="fast">Fast (75% CPU · {fastJobs}T)</option>
        <option value="max">Max (All · {cores}T)</option>
      </select>
      {warnRam && (
        <span
          className="inline-flex items-center gap-1 text-xs font-medium"
          style={{ color: "var(--warn)" }}
          title={warnMsg}
          role="note"
        >
          <AlertTriangle size={13} className="flex-none" />
          <span>≤16 GB RAM: Max may spike memory</span>
        </span>
      )}
    </div>
  );
}
