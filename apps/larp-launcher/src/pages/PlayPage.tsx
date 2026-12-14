import { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Activity,
  ArrowRight,
  ChevronDown,
  ChevronRight,
  Flame,
  FolderOpen,
  History,
  Play,
  Square,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type ConfiguredPaths, type LaunchMode, type PathValidationKind } from "../ipc-contract";
import { errText, fmtBytes, fmtEpoch, fmtPlaytime } from "../lib/format";
import { Card, SegmentedControl, StreamBudgetControl } from "../components/ui";
import { WarmProgressCard } from "../components/WarmProgressCard";
import { WarmSpeedSelect, resolveWarmJobs, type WarmSpeedId } from "../components/WarmSpeedSelect";

const LAUNCH_MODES: { id: LaunchMode; label: string }[] = [
  { id: "normal", label: "Normal" },
  { id: "cardTimes", label: "Profile (LARP_CARD_TIMES=1)" },
  { id: "debugDred30s", label: "30s D3D12 Debug + DRED" },
];

interface PathField {
  key: keyof ConfiguredPaths;
  label: string;
  kind: PathValidationKind;
  pickDir: boolean;
  hint: string;
}

const PATH_FIELDS: PathField[] = [
  {
    key: "gameDir",
    label: "Game Folder",
    kind: "gameDir",
    pickDir: true,
    hint: "Pick the ...\\Game\\ subfolder containing MicrosoftGame.config (not the outer parent folder)",
  },
  { key: "larpExe", label: "larp.exe", kind: "larpExe", pickDir: false, hint: "The runtime executable (larp.exe)" },
  { key: "dataDir", label: "Data Folder", kind: "dataDir", pickDir: true, hint: "Title data (settings & saves)" },
  { key: "cacheDir", label: "Cache Folder", kind: "cacheDir", pickDir: true, hint: "Shader & pipeline cache" },
  { key: "presentmonExe", label: "PresentMon exe", kind: "presentmonExe", pickDir: false, hint: "Auto-detected or pick PresentMon*.exe" },
];

export default function PlayPage() {
  const ctx = useLauncher();
  const [mode, setMode] = useState<LaunchMode>("normal");
  const [warmSpeed, setWarmSpeed] = useState<WarmSpeedId>("auto");
  const [bannerDismissed, setBannerDismissed] = useState(false);
  const [logOpen, setLogOpen] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const logRef = useRef<HTMLDivElement>(null);

  // Local editable copy populated from configured overrides OR active auto-resolved paths.
  const [paths, setPaths] = useState<ConfiguredPaths>({
    gameDir: "",
    larpExe: "",
    dataDir: "",
    cacheDir: "",
    presentmonExe: "",
  });
  const [validations, setValidations] = useState<Partial<Record<PathValidationKind, string>>>({});

  useEffect(() => {
    const p = ctx.state?.paths;
    const r = ctx.resolved;
    setPaths({
      gameDir: p?.gameDir ?? r?.gameDir ?? "",
      larpExe: p?.larpExe ?? r?.larpExe ?? "",
      dataDir: p?.dataDir ?? r?.dataDir ?? "",
      cacheDir: p?.cacheDir ?? r?.cacheDir ?? "",
      presentmonExe: r?.presentmonExe ?? p?.presentmonExe ?? "",
    });
  }, [ctx.state, ctx.resolved]);

  useEffect(() => {
    if (autoScroll && logRef.current) {
      logRef.current.scrollTop = logRef.current.scrollHeight;
    }
  }, [ctx.logs, autoScroll, logOpen]);

  const running = ctx.running;
  const warming = ctx.warming;
  const canWarm = !running && !warming && Boolean(ctx.resolved?.larpExe);
  const telemetry = ctx.state?.telemetry;
  const manifest = ctx.resolved?.manifest;
  const title = manifest?.displayName ?? "Battlemage Unified";
  const consoleLabel =
    ctx.state?.launch.consoleOverride ??
    ctx.snap?.menu["console"] ??
    "series-x";
  const consoleIsSeriesS = consoleLabel.toLowerCase().includes("series-s");

  const recommendedDiffers = ctx.recommendedRows.some((r) => r.current !== r.target);
  const lowFps = telemetry?.lastSessionFps != null && telemetry.lastSessionFps < 25;
  const showOptimize = !bannerDismissed && (lowFps || recommendedDiffers);

  const isFieldAuto = (key: keyof ConfiguredPaths): boolean => {
    const configured = ctx.state?.paths[key];
    const resolvedVal = ctx.resolved?.[key];
    const cur = (paths[key] ?? "").trim();
    return (!configured || configured !== resolvedVal) && !!resolvedVal && cur === resolvedVal;
  };

  const validate = async (field: PathField, value: string) => {
    if (!value.trim()) {
      setValidations((v) => ({ ...v, [field.kind]: "" }));
      return;
    }
    try {
      const r = await ipc.validatePathInput(field.kind, value);
      setValidations((v) => ({
        ...v,
        [field.kind]: r.ok ? "✓ OK" : `✗ ${r.error ?? "Invalid path"}`,
      }));
    } catch (e) {
      setValidations((v) => ({ ...v, [field.kind]: `✗ ${errText(e)}` }));
    }
  };

  const pick = async (field: PathField) => {
    try {
      const picked = field.pickDir
        ? await open({ directory: true, multiple: false })
        : await open({
            multiple: false,
            filters: [{ name: "Executable", extensions: ["exe"] }],
          });
      if (!picked || Array.isArray(picked)) return;
      setPaths((p) => ({ ...p, [field.key]: picked }));
      void validate(field, picked);
    } catch (e) {
      ctx.notify(`Folder picker failed: ${errText(e)}`);
    }
  };

  const savePaths = async () => {
    const normalizeForSave = (key: keyof ConfiguredPaths): string | null => {
      const trimmed = (paths[key] ?? "").trim();
      if (!trimmed) return null;
      // Keep auto-detection active if the field was never manually overridden (or stale override was replaced) and matches resolved.
      if (
        (!ctx.state?.paths[key] || ctx.state.paths[key] !== ctx.resolved?.[key]) &&
        ctx.resolved?.[key] &&
        trimmed === ctx.resolved[key]
      ) {
        return null;
      }
      return trimmed;
    };
    const clean: ConfiguredPaths = {
      gameDir: normalizeForSave("gameDir"),
      larpExe: normalizeForSave("larpExe"),
      dataDir: normalizeForSave("dataDir"),
      cacheDir: normalizeForSave("cacheDir"),
      presentmonExe: normalizeForSave("presentmonExe"),
    };
    try {
      await ctx.savePathsNow(clean);
      ctx.notify("Paths saved. Resolved folders refreshed.");
    } catch (e) {
      ctx.notify(`Save paths failed: ${errText(e)}`);
    }
  };

  const setLaunch = async (patch: Partial<NonNullable<typeof ctx.state>["launch"]>) => {
    if (!ctx.state) return;
    try {
      const next = { ...ctx.state.launch, ...patch };
      await ipc.saveLaunchPrefs(next);
      await ctx.refreshBootstrap();
    } catch (e) {
      ctx.notify(`Launch option failed: ${errText(e)}`);
    }
  };

  const measure = async () => {
    try {
      const r = await ipc.startPresentmonCapture();
      ctx.notify(`PresentMon capture started (PID ${r.pid}) → ${r.outputCsv}`);
    } catch (e) {
      ctx.notify(`PresentMon failed: ${errText(e)}`);
    }
  };

  const latestSlot = ctx.slots[0] ?? null;
  const latestSnapshot = ctx.snapshots[0] ?? null;
  const totalSnapshotBytes = ctx.snapshots.reduce((acc, s) => acc + (s.totalBytes || 0), 0);

  return (
    <div className="flex flex-col gap-4">
      {/* Hero banner */}
      <section
        className="l-card relative overflow-hidden"
        style={{
          background:
            "linear-gradient(125deg, var(--hero-1) 0%, var(--hero-2) 52%, var(--hero-3) 100%)",
          borderColor: "var(--border-strong)",
        }}
      >
        {ctx.splash && (
          <img
            src={ctx.splash}
            alt=""
            className="absolute inset-0 w-full h-full object-cover"
          />
        )}
        {/* Dark readability scrim */}
        <div
          className="absolute inset-0"
          style={{
            background:
              "linear-gradient(95deg, rgba(5,8,14,0.92) 0%, rgba(5,8,14,0.70) 52%, rgba(5,8,14,0.28) 100%)",
          }}
        />
        {/* GPU-accent ambient vignette */}
        <div
          className="absolute inset-0 pointer-events-none"
          style={{
            background:
              "radial-gradient(ellipse 70% 95% at 88% 18%, var(--hero-glow) 0%, transparent 66%), radial-gradient(ellipse 45% 65% at 12% 100%, var(--hero-glow) 0%, transparent 72%)",
          }}
        />
        <div className="relative p-5 flex flex-col gap-3.5">
          <div className="flex items-center gap-3 flex-wrap">
            <span
              className="l-badge"
              style={{ color: "var(--accent-2)", borderColor: "var(--accent)", background: "rgba(5,8,14,0.58)" }}
            >
              <span className="l-dot l-dot-ok" /> Shaders ready
              {ctx.cacheInfo && ctx.cacheInfo.totalBytes > 0 ? (
                <span className="tnum"> · Cache {fmtBytes(ctx.cacheInfo.totalBytes)}</span>
              ) : null}
            </span>
            {running && (
              <span className="l-badge tnum" style={{ color: "#fff", background: "var(--danger)", borderColor: "var(--danger)" }}>
                RUNNING{ctx.gameStatus.pid ? ` · PID ${ctx.gameStatus.pid}` : ""}
              </span>
            )}
          </div>

          <div className="flex items-center gap-4">
            {ctx.logo && (
              <div
                className="w-16 h-16 rounded-xl flex items-center justify-center flex-none overflow-hidden shadow-lg"
                style={{
                  background: "rgba(6, 10, 18, 0.55)",
                  border: "1px solid rgba(255, 255, 255, 0.16)",
                  backdropFilter: "blur(6px)",
                }}
              >
                <img src={ctx.logo} alt={`${title} logo`} className="w-full h-full object-contain p-1" />
              </div>
            )}
            <div className="min-w-0">
              <h1 className="text-3xl font-black tracking-tight text-white drop-shadow leading-tight">
                {title}
              </h1>
              <p className="text-sm text-slate-200 tnum break-all mt-0.5">
                {ctx.resolved?.gameExe ?? ctx.resolved?.gameDir ?? "Game folder not configured yet"}
              </p>
              {manifest?.publisher && (
                <p className="text-xs text-slate-300 mt-0.5">{manifest.publisher}</p>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2 flex-wrap">
            <button
              type="button"
              className="l-btn !text-base !px-8 !py-2.5 font-black shadow-md"
              disabled={!running && warming}
              style={
                running
                  ? { background: "var(--danger)", borderColor: "var(--danger)", color: "#fff" }
                  : {
                      background:
                        "linear-gradient(100deg, var(--play-grad-a), var(--play-grad-b) 55%, var(--play-grad-c))",
                      borderColor: "transparent",
                      color: "var(--play-btn-text)",
                    }
              }
              onClick={() => void (running ? ctx.stopGame() : ctx.startGame(mode))}
            >
              {running ? <Square size={18} /> : <Play size={18} />}
              {running ? "STOP" : `PLAY (${consoleIsSeriesS ? "Series S" : "Series X"})`}
            </button>
            <select
              className="l-select"
              value={mode}
              disabled={running || warming}
              aria-label="Launch mode"
              onChange={(e) => setMode(e.target.value as LaunchMode)}
            >
              {LAUNCH_MODES.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
            <button type="button" className="l-btn" onClick={() => void measure()}>
              <Activity size={15} /> Measure (PresentMon)
            </button>
            <button
              type="button"
              className="l-btn"
              disabled={!canWarm}
              title={
                !ctx.resolved?.larpExe
                  ? "Configure larp.exe path first"
                  : warming
                    ? "Shader pre-compilation in progress"
                    : "Pre-translate cached shaders and compile GPU pipelines offline"
              }
              onClick={() => void ctx.startWarm(undefined, resolveWarmJobs(warmSpeed, ctx.hardware))}
            >
              <Flame size={15} /> Pre-compile Shaders
            </button>
            <WarmSpeedSelect
              value={warmSpeed}
              onChange={setWarmSpeed}
              disabled={!canWarm}
              hardware={ctx.hardware}
            />
          </div>
          <p className="text-xs text-slate-300">
            {running
              ? "Game is running — settings & saves are read-only until it exits."
              : warming
                ? "Shader pre-compilation is running — settings & saves are locked until it finishes."
                : "Settings apply on launch; changes marked Start or Re-init take effect on next restart or renderer re-init."}
          </p>
        </div>
      </section>

      {/* Live Shader Pre-compilation Progress Card */}
      <WarmProgressCard />

      {/* Smart optimization banner */}
      {showOptimize && (
        <div
          className="l-card px-4 py-3 flex items-center gap-3 flex-wrap"
          style={{ background: "var(--bg-card)", borderColor: "var(--warn)" }}
          role="alert"
        >
          <Zap size={18} style={{ color: "var(--warn)" }} className="flex-none" />
          <p className="flex-1 min-w-[220px] text-sm">
            <strong style={{ color: "var(--warn)" }}>Performance check:</strong>{" "}
            {lowFps
              ? `last session averaged ${telemetry?.lastSessionFps?.toFixed(0)} FPS (< 25).`
              : "your current settings differ from the recommended profile for this PC."}{" "}
            Review the recommended preset before applying.
          </p>
          <button
            type="button"
            className="l-btn l-btn-primary"
            disabled={ctx.disabled}
            onClick={() => void ctx.openPreset("recommended")}
          >
            Optimize…
          </button>
          <button
            type="button"
            className="l-btn l-btn-ghost !px-2"
            aria-label="Dismiss optimization banner"
            onClick={() => setBannerDismissed(true)}
          >
            <X size={16} />
          </button>
        </div>
      )}

      {/* Summary strip */}
      <div className="grid grid-cols-2 xl:grid-cols-4 gap-3">
        <div className="l-card p-3">
          <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Play time</div>
          <div className="text-xl font-bold tnum mt-1">{fmtPlaytime(telemetry?.totalPlaySecs ?? 0)}</div>
          <div className="text-xs tnum" style={{ color: "var(--text-muted)" }}>{telemetry?.launches ?? 0} launches</div>
        </div>
        <div className="l-card p-3">
          <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Last played</div>
          <div className="text-[15px] font-bold tnum mt-1">{fmtEpoch(telemetry?.lastPlayedEpoch)}</div>
          <div className="text-xs tnum" style={{ color: "var(--text-muted)" }}>
            {telemetry?.lastSessionFps != null ? `Last session ${telemetry.lastSessionFps.toFixed(0)} FPS` : "No FPS recorded yet"}
          </div>
        </div>
        <div className="l-card p-3">
          <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Console Profile</div>
          <div className="text-xl font-bold mt-1">{consoleIsSeriesS ? "Series S" : "Series X"}</div>
          <div className="text-xs tnum" style={{ color: "var(--text-muted)" }}>{consoleLabel}</div>
        </div>
        <div className="l-card p-3">
          <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Cache / Shaders</div>
          <div className="text-xl font-bold tnum mt-1">
            {ctx.cacheInfo ? fmtBytes(ctx.cacheInfo.totalBytes) : "—"}
          </div>
          <div className="text-xs tnum" style={{ color: "var(--text-muted)" }}>
            {ctx.cacheInfo?.pipelineCache?.exists
              ? `Pipeline ${fmtBytes(ctx.cacheInfo.pipelineCache.totalBytes)} · ${ctx.cacheInfo.pipelineCache.fileCount} files`
              : "No pipeline cache yet"}
          </div>
        </div>
      </div>

      {/* Main 2-column Bento grid */}
      <div className="grid grid-cols-1 xl:grid-cols-2 gap-4 items-start">
        <div className="flex flex-col gap-4">
          <Card title="Launch Options" subtitle="Per-launch overrides applied when starting larp.exe.">
            <div className="flex flex-col gap-3">
              <div className="flex items-center justify-between gap-3 text-sm">
                <span className="font-medium">Console</span>
                <SegmentedControl
                  options={[
                    { value: "series-x", label: "Series X" },
                    { value: "series-s", label: "Series S" },
                  ]}
                  value={consoleIsSeriesS ? "series-s" : "series-x"}
                  disabled={ctx.disabled}
                  ariaLabel="Console profile"
                  onChange={(c) => void setLaunch({ consoleOverride: c })}
                />
              </div>
              <div className="flex items-start justify-between gap-3 text-sm">
                <div className="min-w-0">
                  <span className="font-medium block">Stream Budget (MiB)</span>
                  <span className="text-xs block" style={{ color: "var(--text-faint)" }}>
                    {ctx.state?.launch.streamBudgetOverride != null
                      ? `Per-launch override: ${ctx.state.launch.streamBudgetOverride} MiB`
                      : ctx.snap?.menu["stream_budget"]
                        ? `Auto (using menu_style.ini: ${ctx.snap.menu["stream_budget"]} MiB)`
                        : "Auto (no per-launch override)"}
                  </span>
                </div>
                <StreamBudgetControl
                  value={
                    ctx.state?.launch.streamBudgetOverride == null
                      ? ""
                      : String(ctx.state.launch.streamBudgetOverride)
                  }
                  disabled={ctx.disabled}
                  ariaLabel="Launch Stream Budget override (MiB)"
                  onCommit={(next) =>
                    void setLaunch({
                      streamBudgetOverride: next === "" ? null : Number(next),
                    })
                  }
                  onError={(msg) => ctx.notify(msg)}
                />
              </div>
              <div className="flex items-center justify-between gap-3 text-sm">
                <div className="min-w-0">
                  <span className="font-medium block">Skip Intro Videos (-skipToIIS)</span>
                  <span className="text-xs block" style={{ color: "var(--text-faint)" }}>
                    Skips startup logos and 4K intro videos straight to the title screen.
                  </span>
                </div>
                <SegmentedControl
                  options={[
                    { value: "0", label: "Off" },
                    { value: "1", label: "On" },
                  ]}
                  value={ctx.state?.launch.skipToIis ? "1" : "0"}
                  disabled={ctx.disabled}
                  ariaLabel="Skip Intro Videos (-skipToIIS)"
                  onChange={(v) => void setLaunch({ skipToIis: v === "1" })}
                />
              </div>
            </div>
          </Card>

          {/* Compact 1-card Saves & Backups summary */}
          <Card
            title={
              <span className="flex items-center gap-2">
                <History size={16} /> Saves &amp; Backups
              </span>
            }
            subtitle="Active profile, live save slots, and snapshot protection."
            right={
              <button
                type="button"
                className="l-btn l-btn-primary !min-h-[30px]"
                onClick={() => ctx.setPage("saves")}
              >
                Open Saves &amp; History <ArrowRight size={14} />
              </button>
            }
          >
            <div className="grid grid-cols-3 gap-3">
              <div className="l-card-2 p-3">
                <div className="text-[11px] uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>
                  Active Profile
                </div>
                <div className="font-bold text-sm mt-1 truncate">
                  {ctx.state?.activeProfile ?? "default"}
                </div>
                <div className="text-xs tnum mt-0.5" style={{ color: "var(--text-muted)" }}>
                  {ctx.profiles.length || 1} profile{(ctx.profiles.length || 1) === 1 ? "" : "s"}
                </div>
              </div>
              <div className="l-card-2 p-3">
                <div className="text-[11px] uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>
                  Save Slots
                </div>
                <div className="font-bold text-sm tnum mt-1">{ctx.slots.length}</div>
                <div className="text-xs truncate mt-0.5" style={{ color: "var(--text-muted)" }} title={latestSlot?.displayName ?? ""}>
                  {latestSlot ? fmtEpoch(latestSlot.modifiedEpoch) : "No saves found"}
                </div>
              </div>
              <div className="l-card-2 p-3">
                <div className="text-[11px] uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>
                  Snapshots
                </div>
                <div className="font-bold text-sm tnum mt-1">
                  {ctx.snapshots.length}
                  {totalSnapshotBytes > 0 ? ` · ${fmtBytes(totalSnapshotBytes)}` : ""}
                </div>
                <div className="text-xs tnum truncate mt-0.5" style={{ color: "var(--text-muted)" }}>
                  {latestSnapshot ? fmtEpoch(latestSnapshot.createdEpoch) : "No backups yet"}
                </div>
              </div>
            </div>
          </Card>
        </div>

        <Card
          title="Paths Setup"
          subtitle="Active paths auto-detected from your workspace and validated live."
          right={
            <button type="button" className="l-btn l-btn-primary" onClick={() => void savePaths()}>
              Save paths
            </button>
          }
        >
          <div className="flex flex-col gap-2.5">
            {PATH_FIELDS.map((f) => {
              const isAuto = isFieldAuto(f.key);
              return (
                <div key={f.key}>
                  <label className="text-xs font-semibold flex items-center gap-1.5 flex-wrap mb-1" htmlFor={`path-${f.key}`}>
                    <span>{f.label}</span>
                    {isAuto && (
                      <span
                        className="l-badge !py-0 !px-1.5 text-[10px]"
                        style={{ color: "var(--accent-2)", borderColor: "var(--border-strong)", background: "var(--accent-soft)" }}
                        title="Auto-detected active path (leave unchanged to keep auto-detection)"
                      >
                        Auto
                      </span>
                    )}
                    <span className="font-normal" style={{ color: "var(--text-faint)" }}>
                      {f.hint}
                    </span>
                  </label>
                  <div className="flex gap-2">
                    <input
                      id={`path-${f.key}`}
                      className="l-input flex-1 min-w-0 tnum"
                      value={paths[f.key] ?? ""}
                      placeholder={ctx.resolved?.[f.key] ?? (f.key === "presentmonExe" ? "Auto-detected or pick PresentMon*.exe…" : "Not detected")}
                      onChange={(e) =>
                        setPaths((p) => ({ ...p, [f.key]: e.target.value }))
                      }
                      onBlur={(e) => void validate(f, e.target.value)}
                    />
                    <button
                      type="button"
                      className="l-btn flex-none"
                      onClick={() => void pick(f)}
                      aria-label={`Browse ${f.label}`}
                    >
                      <FolderOpen size={15} />
                    </button>
                  </div>
                  {validations[f.kind] && (
                    <p
                      className="text-xs mt-1"
                      style={{ color: validations[f.kind]?.startsWith("✓") ? "var(--ok)" : "var(--danger)" }}
                    >
                      {validations[f.kind]}
                    </p>
                  )}
                  {f.key === "gameDir" && ctx.resolved?.gameExe && (
                    <p className="text-xs mt-1 tnum break-all" style={{ color: "var(--text-muted)" }}>
                      Executable: {ctx.resolved.gameExe}
                    </p>
                  )}
                </div>
              );
            })}
          </div>
        </Card>
      </div>

      {/* Live log drawer */}
      <section className="l-card">
        <button
          type="button"
          className="w-full flex items-center justify-between px-4 py-3 font-bold text-sm"
          onClick={() => setLogOpen((o) => !o)}
          aria-expanded={logOpen}
        >
          <span className="flex items-center gap-2">
            {logOpen ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
            Live Log
            <span className="tnum font-normal text-xs" style={{ color: "var(--text-muted)" }}>
              {ctx.logs.length} lines
            </span>
          </span>
          {logOpen && (
            <span className="flex items-center gap-3" onClick={(e) => e.stopPropagation()}>
              <label className="flex items-center gap-1.5 text-xs font-normal cursor-pointer">
                <input
                  type="checkbox"
                  checked={autoScroll}
                  onChange={(e) => setAutoScroll(e.target.checked)}
                />
                Auto-scroll
              </label>
              <span
                role="button"
                tabIndex={0}
                className="l-btn !min-h-[26px] !py-1"
                onClick={() => ctx.clearLogs()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") ctx.clearLogs();
                }}
              >
                <Trash2 size={13} /> Clear
              </span>
            </span>
          )}
        </button>
        {logOpen && (
          <div
            ref={logRef}
            className="px-4 pb-3 h-56 overflow-y-auto tnum text-xs leading-relaxed whitespace-pre-wrap break-all"
            style={{ color: "var(--text-muted)" }}
          >
            {ctx.logs.length ? ctx.logs.join("\n") : "No log lines yet — launch the game or run diagnostics."}
          </div>
        )}
      </section>
    </div>
  );
}
