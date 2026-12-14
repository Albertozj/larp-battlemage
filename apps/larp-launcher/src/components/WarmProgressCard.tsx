import { CheckCircle2, Flame, Info, Loader2, Square, X, XCircle } from "lucide-react";
import { useLauncher } from "../context";

interface WarmProgressCardProps {
  compact?: boolean;
}

export function WarmProgressCard({ compact = false }: WarmProgressCardProps) {
  const ctx = useLauncher();
  const wp = ctx.warmProgress;

  if (!wp || wp.stage === "idle") {
    return null;
  }

  const isNoCatalog =
    wp.stage === "done" && wp.total === 0 && wp.message.toLowerCase().includes("no shader catalog");

  const stageTitle = (() => {
    switch (wp.stage) {
      case "shaders":
        return "Stage 1/2 · Translating Shaders";
      case "pipelines":
        return "Stage 2/2 · Compiling GPU Pipelines";
      case "done":
        return isNoCatalog ? "No catalog yet" : "Complete";
      case "cancelled":
        return "Cancelled";
      case "error":
        return "Pre-compilation Error";
      default:
        return "Pre-compiling Shaders";
    }
  })();

  const pct =
    wp.total > 0
      ? Math.min(100, Math.max(0, Math.round((wp.done / wp.total) * 100)))
      : wp.stage === "done" && !isNoCatalog
        ? 100
        : 0;

  const accentBorder =
    wp.stage === "error"
      ? "var(--danger)"
      : wp.stage === "cancelled" || isNoCatalog
        ? "var(--warn)"
        : wp.stage === "done"
          ? "var(--ok)"
          : "var(--accent)";

  const barFill =
    wp.stage === "error"
      ? "var(--danger)"
      : wp.stage === "cancelled"
        ? "var(--warn)"
        : wp.stage === "done"
          ? "var(--ok)"
          : "linear-gradient(90deg, var(--accent-deep), var(--accent), var(--accent-2))";

  const showBar = !isNoCatalog;
  const isIndeterminate = wp.running && wp.total === 0;

  return (
    <section
      className={`${compact ? "l-card-2 p-3" : "l-card p-4"} flex flex-col gap-2.5`}
      style={{ borderColor: accentBorder }}
      aria-live="polite"
    >
      <div className="flex items-center justify-between gap-3 flex-wrap">
        <div className="flex items-center gap-2 min-w-0">
          {wp.running ? (
            <Loader2 size={16} className="animate-spin flex-none" style={{ color: "var(--accent)" }} />
          ) : wp.stage === "error" ? (
            <XCircle size={16} className="flex-none" style={{ color: "var(--danger)" }} />
          ) : isNoCatalog || wp.stage === "cancelled" ? (
            <Info size={16} className="flex-none" style={{ color: "var(--warn)" }} />
          ) : (
            <CheckCircle2 size={16} className="flex-none" style={{ color: "var(--ok)" }} />
          )}
          <span className="font-bold text-sm truncate">{stageTitle}</span>
          {wp.running && (
            <span
              className="l-badge"
              style={{ color: "var(--accent-2)", borderColor: "var(--accent)", background: "var(--accent-soft)" }}
            >
              <Flame size={11} /> Offline Warm
            </span>
          )}
        </div>

        <div className="flex items-center gap-2.5 flex-none">
          {showBar && wp.total > 0 && (
            <span className="tnum text-sm font-bold" style={{ color: "var(--text)" }}>
              {pct}%
            </span>
          )}
          {wp.elapsedMs != null && !wp.running && !isNoCatalog && (
            <span className="tnum text-xs" style={{ color: "var(--text-muted)" }}>
              {(wp.elapsedMs / 1000).toFixed(1)}s
            </span>
          )}
          {wp.running ? (
            <button
              type="button"
              className="l-btn l-btn-danger !min-h-[28px] !px-2.5 !py-1 text-xs"
              onClick={() => void ctx.stopWarm()}
            >
              <Square size={12} /> Cancel
            </button>
          ) : (
            <button
              type="button"
              className="l-btn l-btn-ghost !min-h-[26px] !px-1.5"
              aria-label="Dismiss shader pre-compilation status"
              onClick={ctx.dismissWarm}
            >
              <X size={14} />
            </button>
          )}
        </div>
      </div>

      {showBar && (
        <div
          className="w-full h-2 rounded-full overflow-hidden"
          style={{ background: "var(--bg-input)", border: "1px solid var(--border)" }}
          role="progressbar"
          aria-valuenow={isIndeterminate ? undefined : pct}
          aria-valuemin={0}
          aria-valuemax={100}
        >
          <div
            className={isIndeterminate ? "h-full rounded-full l-warm-indeterminate" : "h-full rounded-full"}
            style={{
              width: isIndeterminate ? "36%" : `${pct}%`,
              background: barFill,
              transition: isIndeterminate ? undefined : "width 220ms ease-out",
            }}
          />
        </div>
      )}

      <div className="flex items-center justify-between gap-3 flex-wrap text-xs">
        <span style={{ color: wp.stage === "error" ? "var(--danger)" : "var(--text-muted)" }}>
          {wp.message}
        </span>
        {(wp.total > 0 || wp.cached > 0 || wp.built > 0 || wp.failed > 0) && (
          <div className="flex items-center gap-3 tnum flex-wrap" style={{ color: "var(--text-muted)" }}>
            <span>
              <strong style={{ color: "var(--text)" }}>{wp.done}</strong> / {wp.total}
            </span>
            <span>cached {wp.cached}</span>
            <span>new {wp.built}</span>
            <span style={wp.failed > 0 ? { color: "var(--danger)", fontWeight: 700 } : undefined}>
              failed {wp.failed}
            </span>
          </div>
        )}
      </div>
    </section>
  );
}
