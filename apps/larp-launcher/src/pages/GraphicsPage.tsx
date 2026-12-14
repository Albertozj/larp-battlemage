import { useMemo, useState } from "react";
import { save as saveDialog, open } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, CheckCircle2, Download, FolderOpen, RotateCcw, Upload, X } from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type PresetId, type SettingDto, type StartDto } from "../ipc-contract";
import { computeResReadout, errText, humanizeKey } from "../lib/format";
import { Card, RowShell, SegmentedControl, SettingControl, StartControl, StreamBudgetControl } from "../components/ui";

const DEAD_START_KEYS = new Set(["panel_shown", "graphics_preset"]);

const PRESET_FALLBACKS: { id: PresetId; title: string; desc: string }[] = [
  {
    id: "recommended",
    title: "Recommended (This PC)",
    desc: "Hardware-tuned profile: shared quality tier, safe VRAM/RAM texture cap, B580 3400 MiB stream budget, and installed upscaler/FG.",
  },
  { id: "low", title: "Low", desc: "Maximum headroom and lowest VRAM pressure. Matches F10 Low preset." },
  { id: "medium", title: "Medium", desc: "Balanced visual fidelity and frame pacing. Matches F10 Medium preset." },
  { id: "high", title: "High", desc: "Rich lighting, shadows, and reflections for 12–16 GB+ GPUs. Matches F10 High preset." },
  { id: "ultra", title: "Ultra", desc: "Top quality with safety caps intact (GI High, RT Local Shadows Low). Matches F10 Ultra preset." },
];

interface Category {
  id: string;
  shortLabel: string;
  title: string;
  subtitle: string;
  settings?: string[];
  starts?: string[];
  layer?: boolean;
}

const CATEGORIES: Category[] = [
  {
    id: "cat-output",
    shortLabel: "Output",
    title: "Output",
    subtitle: "Display mode, output resolution, and frame pacing.",
    settings: ["resolution", "frame_rate", "sync_interval"],
    starts: ["display_mode", "stretch"],
  },
  {
    id: "cat-upscaling",
    shortLabel: "Upscaling & FG",
    title: "Upscaling & Frame Generation",
    subtitle: "DLSS / FSR / XeSS upscaling, frame generation, and low-latency modes.",
    settings: [
      "upscaler",
      "scaling_mode",
      "upscaler_mode",
      "upscaler_sharpening",
      "frame_generation",
      "frame_generator",
      "taa",
      "reflex",
      "antilag2",
    ],
    starts: ["fg_backend", "mfg_unlocker"],
  },
  {
    id: "cat-hdr",
    shortLabel: "HDR",
    title: "HDR",
    subtitle: "HDR10 output, paper white, peak brightness, and tone mapping.",
    settings: ["hdr", "hdr_paper_white", "hdr_peak_nits", "gamma", "exposure"],
  },
  {
    id: "cat-memory",
    shortLabel: "Memory",
    title: "Memory & Textures",
    subtitle: "Streaming budgets, texture detail, and host VRAM options.",
    settings: ["texture_detail", "nvapi_cvv"],
    starts: ["stream_budget", "card_budget"],
  },
  {
    id: "cat-camera",
    shortLabel: "Camera",
    title: "Camera & Effects",
    subtitle: "Field of view, first-person toggle, film effects, and motion blur.",
    settings: [
      "fov_third_on_foot",
      "fov_third_vehicle",
      "fov_first_on_foot",
      "fov_first_vehicle",
      "first_person",
      "vignette",
      "film_grain",
      "lens_flares",
      "motion_blur",
      "motion_blur_limit",
      "motion_blur_scale",
    ],
  },
  {
    id: "cat-overlay",
    shortLabel: "Overlay",
    title: "Overlay (F9 / F12) Appearance",
    subtitle: "In-game performance overlay panel shown with F9 and captured with F12.",
    starts: [
      "perf_overlay",
      "panel_corner",
      "panel_scale",
      "panel_opacity",
      "panel_color",
      "panel_graph",
      "panel_vram",
      "panel_fg",
      "panel_small_detail",
      "advisor",
    ],
  },
  {
    id: "cat-layer",
    shortLabel: "Layer",
    title: "Layer & Cache",
    subtitle: "Runtime workarounds and pipeline residency options stored in settings.ini.",
    settings: ["weather_fix"],
    layer: true,
  },
];

const QUICK_JUMPS: { id: string; label: string }[] = [
  { id: "cat-presets", label: "Presets" },
  { id: "cat-output", label: "Output" },
  { id: "cat-upscaling", label: "Upscaling & FG" },
  { id: "cat-hdr", label: "HDR" },
  { id: "cat-memory", label: "Memory" },
  { id: "cat-camera", label: "Camera" },
  { id: "cat-overlay", label: "Overlay" },
  { id: "cat-layer", label: "Layer" },
  { id: "cat-advanced", label: "Advanced" },
];

export default function GraphicsPage() {
  const ctx = useLauncher();
  const [untestedOpen, setUntestedOpen] = useState(false);
  const [untestedTab, setUntestedTab] = useState(0);
  const [showUnused, setShowUnused] = useState(false);
  const [extrasOpen, setExtrasOpen] = useState(false);

  const presets = useMemo(() => {
    const qpMap = new Map(
      (ctx.schema?.qualityPresets ?? []).map((qp) => [qp.id.toLowerCase(), qp])
    );
    return PRESET_FALLBACKS.map((fb) => {
      const qp = qpMap.get(fb.id);
      if (!qp) return fb;
      const tLabel = ctx.t(qp.labelKey);
      const tAbout = ctx.t(qp.aboutKey);
      return {
        id: fb.id,
        title: tLabel !== qp.labelKey ? tLabel : fb.title,
        desc: tAbout !== qp.aboutKey ? tAbout : fb.desc,
      };
    });
  }, [ctx.schema, ctx.t]);

  const settingByKey = useMemo(() => {
    const m = new Map<string, SettingDto>();
    ctx.schema?.settings.forEach((s) => m.set(s.key, s));
    return m;
  }, [ctx.schema]);

  const startByKey = useMemo(() => {
    const m = new Map<string, StartDto>();
    ctx.schema?.starts.forEach((s) => m.set(s.key, s));
    return m;
  }, [ctx.schema]);

  const covered = useMemo(() => {
    const set = new Set<string>();
    CATEGORIES.forEach((c) => {
      (c.settings ?? []).forEach((k) => set.add(k));
      (c.starts ?? []).forEach((k) => set.add(k));
    });
    (ctx.schema?.layerKeys ?? []).forEach((k) => set.add(k));
    return set;
  }, [ctx.schema]);

  const unusedSettings = (ctx.schema?.settings ?? []).filter((s) => s.noReader);

  const pictureExtras = (ctx.schema?.settings ?? []).filter(
    (s) => s.page === "picture" && !s.noReader && !covered.has(s.key)
  );
  const startExtras = (ctx.schema?.starts ?? []).filter(
    (s) => !DEAD_START_KEYS.has(s.key) && !covered.has(s.key)
  );

  const untested = (ctx.schema?.settings ?? []).filter(
    (s) => s.page === "untested" && !s.noReader
  );
  const untestedForTab = untested.filter((s) => (s.untestedTab ?? 0) === untestedTab);

  const modifiedKeys = useMemo(() => {
    if (!ctx.schema || !ctx.snap) return new Set<string>();
    const out = new Set<string>();
    ctx.schema.settings.forEach((s) => {
      if (s.noReader) return;
      if (ctx.isModified(s.key, "default")) out.add(s.key);
    });
    ctx.schema.starts.forEach((s) => {
      if (DEAD_START_KEYS.has(s.key)) return;
      if (ctx.isModified(s.key, s.defaultValue)) out.add(s.key);
    });
    ctx.schema.layerKeys.forEach((k) => {
      const raw = (ctx.snap?.layer[k] ?? "").trim();
      if (k === "keep_graphics_pipelines") {
        if (raw === "on") out.add(k);
      } else if (raw && raw.toLowerCase() !== "default" && raw.toLowerCase() !== "off" && raw !== "0") {
        out.add(k);
      }
    });
    return out;
  }, [ctx.schema, ctx.snap, ctx]);

  const categoryModified = (c: Category): number => {
    let n = 0;
    (c.settings ?? []).forEach((k) => {
      if (modifiedKeys.has(k)) n++;
    });
    (c.starts ?? []).forEach((k) => {
      if (modifiedKeys.has(k)) n++;
    });
    if (c.layer) {
      (ctx.schema?.layerKeys ?? []).forEach((k) => {
        if (modifiedKeys.has(k)) n++;
      });
    }
    return n;
  };

  const revertCategory = async (c: Category) => {
    const settingsPatch: Record<string, string> = {};
    const menuPatch: Record<string, string> = {};
    const controlsPatch: Record<string, string> = {};
    const layerPatch: Record<string, string> = {};
    (c.settings ?? []).forEach((k) => {
      const s = settingByKey.get(k);
      if (s && !s.noReader) settingsPatch[k] = "default";
    });
    (c.starts ?? []).forEach((k) => {
      const s = startByKey.get(k);
      if (!s) return;
      if (s.store === "menu") menuPatch[k] = s.defaultValue;
      else controlsPatch[k] = s.defaultValue;
    });
    if (c.layer) {
      (ctx.schema?.layerKeys ?? []).forEach((k) => {
        layerPatch[k] = "";
      });
    }
    try {
      await ctx.patch({ settings: settingsPatch, menu: menuPatch, controls: controlsPatch, layer: layerPatch });
      ctx.notify(`"${c.title}" reverted to defaults.`);
    } catch (e) {
      ctx.notify(`Revert failed: ${errText(e)}`);
    }
  };

  const readout = computeResReadout({
    resolution: ctx.currentValue("resolution"),
    consoleProfile: ctx.state?.launch.consoleOverride ?? ctx.snap?.menu["console"],
    upscaler: ctx.currentValue("upscaler"),
    upscalerMode: ctx.currentValue("upscaler_mode"),
    scalingMode: ctx.currentValue("scaling_mode"),
  });

  const fgValue = (ctx.currentValue("frame_generator") ?? "").toLowerCase();
  const upValue = (ctx.currentValue("upscaler") ?? "").toLowerCase();
  const needsSdkNotice =
    fgValue === "xess" || upValue === "xess" || upValue === "dlss" || upValue === "fsr" || fgValue === "dlss" || fgValue === "fsr";
  const sdkMissing = useMemo(() => {
    if (!ctx.sdkScan) return needsSdkNotice;
    if (upValue === "xess" || fgValue === "xess") return !(ctx.sdkScan.xessSrReady || ctx.sdkScan.xessFgReady);
    if (upValue === "dlss" || fgValue === "dlss") return !(ctx.sdkScan.dlssSrReady || ctx.sdkScan.dlssFgReady);
    if (upValue === "fsr" || fgValue === "fsr") return !ctx.sdkScan.fsrReady;
    return false;
  }, [ctx.sdkScan, fgValue, upValue, needsSdkNotice]);

  const exportIni = async () => {
    try {
      const dest = await saveDialog({ filters: [{ name: "settings.ini", extensions: ["ini"] }] });
      if (!dest) return;
      await ipc.exportSettingsIni(dest);
      ctx.notify(`Exported settings.ini → ${dest}`);
    } catch (e) {
      ctx.notify(`Export failed: ${errText(e)}`);
    }
  };

  const importIni = async () => {
    try {
      const picked = await open({ multiple: false, filters: [{ name: "settings.ini", extensions: ["ini"] }] });
      if (!picked || Array.isArray(picked)) return;
      const r = await ipc.importSettingsIni(picked);
      ctx.notify(
        `Imported settings.ini${r.warnings.length ? ` (${r.warnings.length} warning(s): ${r.warnings[0]})` : ""}.`
      );
      try {
        await ipc.reloadAllSettings();
        await ctx.refreshBootstrap();
      } catch {
        /* snap reload is best-effort */
      }
    } catch (e) {
      ctx.notify(`Import failed: ${errText(e)}`);
    }
  };

  const resetAll = async () => {
    if (!ctx.schema) return;
    const settingsPatch: Record<string, string> = {};
    ctx.schema.settings.forEach((s) => {
      if (!s.noReader) settingsPatch[s.key] = "default";
    });
    try {
      await ctx.patch({ settings: settingsPatch });
      ctx.notify("All picture settings reset to defaults.");
    } catch (e) {
      ctx.notify(`Reset failed: ${errText(e)}`);
    }
  };

  const jumpToCategory = (id: string) => {
    if (id === "cat-advanced") setUntestedOpen(true);
    window.setTimeout(() => {
      document.getElementById(id)?.scrollIntoView({ behavior: "smooth", block: "start" });
    }, 10);
  };

  if (!ctx.schema) return null;

  const extraLayerKeys = (ctx.schema.layerKeys ?? []).filter(
    (k) => k !== "keep_graphics_pipelines" && k !== "pipeline_cache_dir"
  );

  return (
    <div className="flex flex-col gap-4">
      {/* Page Header with INI actions */}
      <div className="flex items-start justify-between gap-3 flex-wrap">
        <div>
          <h2 className="text-2xl font-black">Graphics</h2>
          <p className="text-sm mt-1" style={{ color: "var(--text-muted)" }}>
            Presets, upscaling, HDR, memory budgets, camera, and overlay settings.
          </p>
        </div>
        <div className="flex items-center gap-2 flex-wrap">
          <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void exportIni()}>
            <Download size={14} /> Export settings.ini
          </button>
          <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void importIni()}>
            <Upload size={14} /> Import settings.ini
          </button>
          <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void resetAll()}>
            <RotateCcw size={14} /> Reset to Defaults
          </button>
        </div>
      </div>

      {/* Sticky quick-jump category pill bar */}
      <nav className="l-jump-bar flex items-center gap-1.5 overflow-x-auto" aria-label="Graphics categories">
        {QUICK_JUMPS.map((j) => (
          <button
            key={j.id}
            type="button"
            className="l-jump-pill"
            onClick={() => jumpToCategory(j.id)}
          >
            {j.label}
          </button>
        ))}
      </nav>

      {/* Preset cards */}
      <div id="cat-presets" className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-5 gap-3 scroll-mt-14">
        {presets.map((p) => (
          <button
            key={p.id}
            type="button"
            className="l-card p-4 text-left hover:border-[var(--accent)] transition-colors"
            disabled={ctx.disabled}
            onClick={() => void ctx.openPreset(p.id)}
          >
            <div className="font-bold text-[15px] leading-tight">{p.title}</div>
            <p className="text-xs mt-1.5 leading-snug" style={{ color: "var(--text-muted)" }}>
              {p.desc}
            </p>
            <span className="text-xs font-bold mt-3 inline-block" style={{ color: "var(--accent-2)" }}>
              Preview diff →
            </span>
          </button>
        ))}
      </div>

      {/* Live Output -> Render readout */}
      <Card
        title="Output → Render"
        subtitle="Computed live from your resolution, console profile, upscaler, and scaling mode."
      >
        <div className="tnum text-xl font-bold">{readout.label}</div>
        <p className="text-xs mt-1" style={{ color: "var(--text-muted)" }}>
          {upValue === "off"
            ? `Active scaler: title's own upscaler (scaling_mode ${ctx.currentValue("scaling_mode") ?? "default"})`
            : upValue === "" || upValue === "default"
              ? `Active scaler: Default (layer automatic) · ${ctx.currentValue("upscaler_mode") ?? "Default (title automatic)"}`
              : `Active scaler: ${ctx.currentValue("upscaler")} · ${ctx.currentValue("upscaler_mode") ?? "Default (title automatic)"}`}
        </p>
        {needsSdkNotice && (
          <p className="text-sm mt-2 flex items-center gap-2 flex-wrap" style={{ color: sdkMissing ? "var(--warn)" : "var(--ok)" }}>
            {sdkMissing ? <AlertTriangle size={15} /> : <CheckCircle2 size={15} />}
            {ctx.sdkScan
              ? sdkMissing
                ? "SDK DLLs unavailable — install DLLs in SDK & Cache."
                : `SDK detected: XeSS SR ${ctx.sdkScan.xessSrReady ? "✓" : "✗"} · XeSS-FG ${ctx.sdkScan.xessFgReady ? "✓" : "✗"} · FSR ${ctx.sdkScan.fsrReady ? "✓" : "✗"} · DLSS SR ${ctx.sdkScan.dlssSrReady ? "✓" : "✗"} · DLSS-FG ${ctx.sdkScan.dlssFgReady ? "✓" : "✗"}`
              : "Scanning SDK DLLs…"}
          </p>
        )}
      </Card>

      {/* Category cards */}
      {CATEGORIES.map((c) => {
        const mod = categoryModified(c);
        return (
          <Card
            key={c.id}
            id={c.id}
            title={
              <span className="flex items-center gap-2 flex-wrap">
                {c.title}
                {mod > 0 && (
                  <span className="l-badge tnum" style={{ color: "var(--warn)", borderColor: "var(--warn)" }}>
                    {mod} modified
                  </span>
                )}
              </span>
            }
            subtitle={c.subtitle}
            right={
              <button
                type="button"
                className="l-btn !min-h-[28px]"
                disabled={ctx.disabled || mod === 0}
                onClick={() => void revertCategory(c)}
              >
                <RotateCcw size={13} /> Revert
              </button>
            }
          >
            {(c.settings ?? []).map((k) => {
              const s = settingByKey.get(k);
              if (!s || s.noReader) return null;
              return <SettingControl key={k} setting={s} />;
            })}
            {(c.starts ?? []).map((k) => {
              const st = startByKey.get(k);
              if (!st) return null;
              if (k === "stream_budget") return <StreamBudgetRow key={k} start={st} />;
              if (k === "panel_color") return <PanelColorRow key={k} startKey={k} />;
              return <StartControl key={k} start={st} />;
            })}
            {c.layer && (
              <>
                <KeepGraphicsPipelinesRow />
                <PipelineCacheDirRow />
                {extraLayerKeys.map((k) => (
                  <LayerTextRow key={k} settingKey={k} />
                ))}
              </>
            )}
          </Card>
        );
      })}

      {/* Any remaining picture settings / starts not bucketed above */}
      {(pictureExtras.length > 0 || startExtras.length > 0) && (
        <Card
          title="All Other Settings"
          subtitle="Every remaining tested option from the schema."
          right={
            <button type="button" className="l-btn" onClick={() => setExtrasOpen((o) => !o)}>
              {extrasOpen ? "Collapse" : "Expand"}
            </button>
          }
        >
          {extrasOpen ? (
            <>
              {pictureExtras.map((s) => (
                <SettingControl key={s.key} setting={s} />
              ))}
              {startExtras.map((s) => (
                <StartControl key={s.key} start={s} />
              ))}
            </>
          ) : (
            <p className="text-sm" style={{ color: "var(--text-muted)" }}>
              {pictureExtras.length} settings · {startExtras.length} start options hidden.{" "}
              <button type="button" className="underline" onClick={() => setExtrasOpen(true)}>
                Show all
              </button>
            </p>
          )}
        </Card>
      )}

      {/* Collapsed Advanced drawer: untested settings */}
      <section id="cat-advanced" className="l-card p-4 scroll-mt-14">
        <button
          type="button"
          className="w-full flex items-center justify-between gap-3 text-left"
          onClick={() => setUntestedOpen((o) => !o)}
          aria-expanded={untestedOpen}
        >
          <span>
            <span className="font-bold text-[15px]">Advanced [untested] — {untested.length} settings</span>
            <span className="block text-xs mt-0.5" style={{ color: "var(--text-muted)" }}>
              Options without a verified reader on current main. Tread carefully.
            </span>
          </span>
          <span className="l-btn !min-h-[28px]">{untestedOpen ? "Collapse" : "Expand"}</span>
        </button>
        {untestedOpen && (
          <div className="mt-3">
            <p
              className="text-sm px-3 py-2 rounded mb-3 flex gap-2 items-start"
              style={{ background: "var(--bg-card-2)", border: "1px solid var(--warn)", color: "var(--warn)" }}
              role="alert"
            >
              <AlertTriangle size={16} className="flex-none mt-0.5" />
              Caution: these {untested.length} settings are untested — changed values are written to
              settings.ini but the game may ignore them, misread them, or behave unexpectedly. Prefer
              the tested categories above.
            </p>
            <div className="flex gap-2 flex-wrap mb-2">
              {(ctx.schema.untestedTabs.length ? ctx.schema.untestedTabs : ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"]).map(
                (tab, i) => (
                  <button
                    key={tab}
                    type="button"
                    className={`l-btn !min-h-[28px] ${untestedTab === i ? "l-btn-primary" : ""}`}
                    onClick={() => setUntestedTab(i)}
                  >
                    {ctx.t(tab) !== tab ? ctx.t(tab) : humanizeKey(tab)}
                  </button>
                )
              )}
            </div>
            {untestedForTab.length ? (
              untestedForTab.map((s) => <SettingControl key={s.key} setting={s} />)
            ) : (
              <p className="text-sm py-2" style={{ color: "var(--text-muted)" }}>
                No untested settings in this tab.
              </p>
            )}

            {/* Developer opt-in: reveal the 5 dead UNUSED_BY_TITLE_KEYS */}
            {unusedSettings.length > 0 && (
              <div className="mt-4 pt-3 border-t" style={{ borderColor: "var(--border-strong)" }}>
                <label className="flex items-center gap-2 text-xs cursor-pointer select-none" style={{ color: "var(--text-muted)" }}>
                  <input
                    type="checkbox"
                    checked={showUnused}
                    onChange={(e) => setShowUnused(e.target.checked)}
                  />
                  <span>Show unused engine fields ({unusedSettings.length} hidden — no active effect in title)</span>
                </label>
                {showUnused && (
                  <div className="mt-2">
                    {unusedSettings.map((s) => (
                      <SettingControl key={s.key} setting={s} />
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </section>
    </div>
  );
}

function StreamBudgetRow({ start }: { start: StartDto }) {
  const ctx = useLauncher();
  const current = (ctx.snap?.menu["stream_budget"] ?? "").trim();
  const rec = ctx.recommendedMap["stream_budget"];
  const recDiffers = rec !== undefined && rec !== current;

  return (
    <RowShell
      id="start-stream_budget"
      label="Stream Budget"
      labelTitle="menu_style.ini: stream_budget · CLI flag: --stream-budget (MiB)"
      about="Texture/asset streaming pool cap in MiB. Auto leaves stream_budget unset (engine default); 3400 MiB is recommended on Intel Arc B580 12 GB to prevent shared PCIe RAM spill."
      modified={current.length > 0}
      highlight={ctx.highlightKey === "stream_budget"}
    >
      <span className="l-badge l-pill-start" title="Applied at launch">
        Start
      </span>
      {recDiffers && (
        <button
          type="button"
          className="l-badge"
          style={{
            color: "var(--accent-2)",
            borderColor: "var(--accent)",
            background: "transparent",
            cursor: ctx.disabled ? "not-allowed" : "pointer",
          }}
          disabled={ctx.disabled}
          onClick={() => void ctx.applyRecommendedKey("stream_budget")}
          title={`Recommended: ${rec ? `${rec} MiB` : "Auto"} — click Apply`}
        >
          Recommended: {rec ? `${rec} MiB` : "Auto"} [Apply]
        </button>
      )}
      <StreamBudgetControl
        value={current}
        disabled={ctx.disabled}
        ariaLabel="Stream Budget (MiB)"
        onCommit={(next) => void ctx.setStartValue(start, next)}
        onError={(msg) => ctx.notify(msg)}
      />
    </RowShell>
  );
}

function KeepGraphicsPipelinesRow() {
  const ctx = useLauncher();
  // M6: Engine reads [layer] keep_graphics_pipelines ONLY when exact "on".
  const raw = (ctx.snap?.layer["keep_graphics_pipelines"] ?? "").trim();
  const isOn = raw === "on";
  const envVal = ctx.activeEnv["LARP_KEEP_GRAPHICS_PIPELINES"];

  return (
    <RowShell
      id="setting-keep_graphics_pipelines"
      label="Keep Graphics Pipelines"
      labelTitle={`[layer] keep_graphics_pipelines · Env: LARP_KEEP_GRAPHICS_PIPELINES${envVal !== undefined ? ` (active: ${envVal})` : " (not set)"}`}
      about="Keep compiled graphics pipelines resident in memory across scene transitions (reduces hitching, increases commit usage)."
      modified={isOn}
      highlight={ctx.highlightKey === "keep_graphics_pipelines"}
    >
      <span className="l-badge l-pill-start" title="Read once at device startup">
        Start
      </span>
      {envVal !== undefined && (
        <span
          className="l-badge tnum"
          style={{ color: "var(--warn)", borderColor: "var(--warn)" }}
          title={`Active environment override: LARP_KEEP_GRAPHICS_PIPELINES=${envVal}`}
        >
          Env: LARP_KEEP_GRAPHICS_PIPELINES
        </span>
      )}
      <SegmentedControl
        options={[
          { value: "off", label: "Off" },
          { value: "on", label: "On" },
        ]}
        value={isOn ? "on" : "off"}
        disabled={ctx.disabled}
        ariaLabel="Keep Graphics Pipelines"
        onChange={(v) => void ctx.patch({ layer: { keep_graphics_pipelines: v === "on" ? "on" : "" } })}
      />
    </RowShell>
  );
}

function PipelineCacheDirRow() {
  const ctx = useLauncher();
  const [draft, setDraft] = useState<string | null>(null);
  const stored = ctx.snap?.layer["pipeline_cache_dir"] ?? "";
  const value = draft ?? stored;
  const envVal = ctx.activeEnv["LARP_PIPELINE_CACHE_DIR"];

  const browse = async () => {
    try {
      const picked = await open({ directory: true, multiple: false });
      if (!picked || Array.isArray(picked)) return;
      setDraft(null);
      await ctx.patch({ layer: { pipeline_cache_dir: picked } });
      ctx.notify("Pipeline cache directory updated.");
    } catch (e) {
      ctx.notify(`Folder picker failed: ${errText(e)}`);
    }
  };

  return (
    <RowShell
      id="setting-pipeline_cache_dir"
      label="Pipeline Cache Dir"
      labelTitle={`[layer] pipeline_cache_dir · Env: LARP_PIPELINE_CACHE_DIR${envVal !== undefined ? ` (active: ${envVal})` : " (not set)"}`}
      about="Custom directory for compiled PSO cache blobs. Leave empty to use the default cache folder."
      modified={stored.trim().length > 0}
      highlight={ctx.highlightKey === "pipeline_cache_dir"}
    >
      <span className="l-badge l-pill-start" title="Read once at device startup">
        Start
      </span>
      {envVal !== undefined && (
        <span
          className="l-badge tnum"
          style={{ color: "var(--warn)", borderColor: "var(--warn)" }}
          title={`Active environment override: LARP_PIPELINE_CACHE_DIR=${envVal}`}
        >
          Env: LARP_PIPELINE_CACHE_DIR
        </span>
      )}
      <div className="flex items-center gap-1.5">
        <input
          className="l-input min-w-[230px] tnum"
          value={value}
          placeholder={ctx.resolved?.cacheDir ? `${ctx.resolved.cacheDir} (default)` : "Default cache folder"}
          disabled={ctx.disabled}
          aria-label="Pipeline Cache Dir"
          onChange={(e) => setDraft(e.target.value)}
          onBlur={() => {
            if (draft !== null && draft.trim() !== stored.trim()) {
              void ctx.patch({ layer: { pipeline_cache_dir: draft.trim() } }).then(() => setDraft(null));
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") (e.target as HTMLInputElement).blur();
          }}
        />
        <button
          type="button"
          className="l-btn !px-2.5"
          disabled={ctx.disabled}
          aria-label="Browse Pipeline Cache Dir"
          title="Choose folder"
          onClick={() => void browse()}
        >
          <FolderOpen size={15} />
        </button>
        {stored.trim().length > 0 && (
          <button
            type="button"
            className="l-btn !px-2"
            disabled={ctx.disabled}
            aria-label="Clear custom Pipeline Cache Dir"
            title="Reset to default cache folder"
            onClick={() => {
              setDraft(null);
              void ctx.patch({ layer: { pipeline_cache_dir: "" } });
            }}
          >
            <X size={14} />
          </button>
        )}
      </div>
    </RowShell>
  );
}

function LayerTextRow({ settingKey }: { settingKey: string }) {
  const ctx = useLauncher();
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? ctx.currentValue(settingKey) ?? "";
  return (
    <RowShell
      id={`setting-${settingKey}`}
      label={humanizeKey(settingKey)}
      about="Stored under [layer] in settings.ini."
      modified={value.trim().length > 0}
      highlight={ctx.highlightKey === settingKey}
    >
      <input
        className="l-input min-w-[240px] tnum"
        value={value}
        disabled={ctx.disabled}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => {
          if (draft !== null && draft !== (ctx.currentValue(settingKey) ?? "")) {
            void ctx.patch({ layer: { [settingKey]: draft } }).then(() => setDraft(null));
          }
        }}
        aria-label={humanizeKey(settingKey)}
      />
    </RowShell>
  );
}

function PanelColorRow({ startKey }: { startKey: string }) {
  const ctx = useLauncher();
  const start = ctx.schema?.starts.find((s) => s.key === startKey);
  if (!start) return null;
  const rawCurrent = ctx.currentValue(startKey) ?? start.defaultValue;
  const current = start.values.some((v) => v.value === rawCurrent) ? rawCurrent : start.defaultValue;
  const activeEnvVal = start.first ? ctx.activeEnv[start.first] : undefined;
  const swatches: Record<string, string> = {
    auto: "linear-gradient(135deg, #38bdf8 0%, #34d399 50%, #f43f5e 100%)",
    cobalt: "#38bdf8",
    emerald: "#34d399",
    crimson: "#f43f5e",
    graphite: "#94a3b8",
  };
  return (
    <RowShell
      id={`start-${startKey}`}
      label="Panel Color"
      labelTitle={
        start.first
          ? `Environment variable: ${start.first}${activeEnvVal !== undefined ? ` — active: ${activeEnvVal}` : " (not set)"}`
          : undefined
      }
      about="Background tint for the F9/F12 performance overlay panel."
      modified={ctx.isModified(startKey, start.defaultValue)}
      highlight={ctx.highlightKey === startKey}
    >
      {start.first && activeEnvVal !== undefined && (
        <span
          className="l-badge tnum"
          style={{ color: "var(--warn)", borderColor: "var(--warn)" }}
          title={`Active environment override: ${start.first}=${activeEnvVal}`}
        >
          Env: {start.first}
        </span>
      )}
      <div className="flex items-center gap-1.5 flex-wrap justify-end max-w-[520px]">
        {start.values.map((v) => {
          const active = current === v.value;
          const label = ctx.t(v.labelKey) !== v.labelKey ? ctx.t(v.labelKey) : humanizeKey(v.value);
          return (
            <button
              key={v.value}
              type="button"
              className="l-btn !px-2 !py-1 !min-h-[28px]"
              style={
                active
                  ? {
                      borderColor: "var(--accent)",
                      background: "var(--accent-soft)",
                      boxShadow: "0 0 0 1px var(--accent)",
                    }
                  : undefined
              }
              disabled={ctx.disabled}
              title={label}
              aria-label={`Panel color ${label}`}
              aria-pressed={active}
              onClick={() => void ctx.setStartValue(start, v.value)}
            >
              <span
                className="inline-block w-3.5 h-3.5 rounded-sm border"
                style={{
                  background: swatches[v.value] ?? "#888",
                  borderColor: "var(--border-strong)",
                }}
              />
              <span className="text-[11px]">{label}</span>
            </button>
          );
        })}
      </div>
    </RowShell>
  );
}
