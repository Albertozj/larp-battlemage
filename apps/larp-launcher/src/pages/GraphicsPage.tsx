import { useMemo, useState } from "react";
import { save as saveDialog, open } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, Download, RotateCcw, Upload } from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type PresetId, type SettingDto, type StartDto } from "../ipc-contract";
import { computeResReadout, errText, humanizeKey } from "../lib/format";
import { Card, SettingControl, StartControl } from "../components/ui";

const PRESETS: { id: PresetId; title: string; desc: string }[] = [
  { id: "recommended", title: "Recommended (This PC)", desc: "Tuned for your GPU & VRAM. The honest starter profile." },
  { id: "quality30", title: "Quality (30 FPS Native)", desc: "Native-quality render, locked 30 FPS, generation off." },
  { id: "smoothFg", title: "Smooth 45–60 FPS (Balanced + FG 2×)", desc: "Balanced upscaling with 2× frame generation." },
  { id: "maxFps", title: "Max FPS (Performance + FG)", desc: "Performance upscaling, 60 FPS cap, generation on." },
];

interface Category {
  title: string;
  subtitle: string;
  settings?: string[];
  starts?: string[];
  layer?: boolean;
}

const CATEGORIES: Category[] = [
  {
    title: "Output",
    subtitle: "Display mode, output resolution and frame pacing.",
    settings: ["resolution", "frame_rate", "sync_interval"],
    starts: ["display_mode", "stretch"],
  },
  {
    title: "Upscaling & Frame Generation",
    subtitle: "DLSS / FSR / XeSS upscaling and generated frames.",
    settings: [
      "upscaler",
      "scaling_mode",
      "upscaler_mode",
      "upscaler_sharpening",
      "frame_generation",
      "frame_generator",
      "texture_detail",
      "taa",
      "reflex",
      "antilag2",
    ],
    starts: ["fg_backend", "mfg_unlocker", "graphics_preset"],
  },
  {
    title: "HDR",
    subtitle: "HDR output and tone mapping.",
    settings: ["hdr", "hdr_paper_white", "hdr_peak_nits", "gamma", "exposure"],
  },
  {
    title: "Memory & Textures",
    subtitle: "Streaming budgets and texture detail.",
    settings: ["texture_quality", "nvapi_cvv"],
    starts: ["stream_budget", "card_budget"],
  },
  {
    title: "Camera & Effects",
    subtitle: "Field of view, film effects and motion blur.",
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
      "weather_fix",
    ],
  },
  {
    title: "Overlay (F9 / F12) Appearance",
    subtitle: "In-game overlay panel shown with F9 and captured with F12.",
    starts: [
      "panel_shown",
      "perf_overlay",
      "panel_corner",
      "panel_scale",
      "panel_opacity",
      "panel_color",
      "panel_small_detail",
      "advisor",
    ],
  },
  {
    title: "Layer & Cache",
    subtitle: "Layer-owned keys stored under [layer] in settings.ini.",
    layer: true,
  },
];

export default function GraphicsPage() {
  const ctx = useLauncher();
  const [untestedOpen, setUntestedOpen] = useState(false);
  const [untestedTab, setUntestedTab] = useState(0);
  const [extrasOpen, setExtrasOpen] = useState(false);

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

  const pictureExtras = (ctx.schema?.settings ?? []).filter(
    (s) => s.page === "picture" && !covered.has(s.key)
  );
  const startExtras = (ctx.schema?.starts ?? []).filter((s) => !covered.has(s.key));

  const untested = (ctx.schema?.settings ?? []).filter((s) => s.page === "untested");
  const untestedForTab = untested.filter((s) => (s.untestedTab ?? 0) === untestedTab);

  const modifiedKeys = useMemo(() => {
    if (!ctx.schema || !ctx.snap) return new Set<string>();
    const out = new Set<string>();
    ctx.schema.settings.forEach((s) => {
      if (ctx.isModified(s.key, ctx.settingDefault(s))) out.add(s.key);
    });
    ctx.schema.starts.forEach((s) => {
      if (ctx.isModified(s.key, s.defaultValue)) out.add(s.key);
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
      if (s) settingsPatch[k] = ctx.settingDefault(s);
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
      // Backend returns the fresh snapshot; refresh through the typed loader.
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
      settingsPatch[s.key] = ctx.settingDefault(s);
    });
    try {
      await ctx.patch({ settings: settingsPatch });
      ctx.notify("All picture settings reset to defaults.");
    } catch (e) {
      ctx.notify(`Reset failed: ${errText(e)}`);
    }
  };

  if (!ctx.schema) return null;

  const layerSettings = ctx.schema.settings.filter((s) => ctx.schema!.layerKeys.includes(s.key));

  return (
    <div className="flex flex-col gap-4">
      {/* Preset cards */}
      <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-4 gap-3">
        {PRESETS.map((p) => (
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
        subtitle="Computed live from your resolution, console profile, upscaler and mode."
        right={
          <>
            <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void exportIni()}>
              <Download size={14} /> Export settings.ini
            </button>
            <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void importIni()}>
              <Upload size={14} /> Import settings.ini
            </button>
            <button type="button" className="l-btn" disabled={ctx.disabled} onClick={() => void resetAll()}>
              <RotateCcw size={14} /> Reset to Defaults
            </button>
          </>
        }
      >
        <div className="tnum text-xl font-bold">{readout.label}</div>
        <p className="text-xs mt-1" style={{ color: "var(--text-muted)" }}>
          Output {readout.outW}×{readout.outH} · Render {readout.renderW}×{readout.renderH} ·{" "}
          {(ctx.currentValue("upscaler") ?? "off").toLowerCase() === "off"
            ? `title's own upscaler (scaling_mode ${ctx.currentValue("scaling_mode") ?? "default"})`
            : `${ctx.currentValue("upscaler")} / ${ctx.currentValue("upscaler_mode") ?? "default"}`}
        </p>
        {needsSdkNotice && (
          <p className="text-sm mt-2 flex items-center gap-2 flex-wrap" style={{ color: sdkMissing ? "var(--warn)" : "var(--ok)" }}>
            <AlertTriangle size={15} />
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
            key={c.title}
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
            {c.layer ? (
              layerSettings.length ? (
                layerSettings.map((s) => <SettingControl key={s.key} setting={s} />)
              ) : (
                (ctx.schema?.layerKeys ?? []).map((k) => (
                  <LayerTextRow key={k} settingKey={k} />
                ))
              )
            ) : (
              <>
                {(c.settings ?? []).map((k) => {
                  const s = settingByKey.get(k);
                  if (!s) return null;
                  return <SettingControl key={k} setting={s} />;
                })}
                {(c.starts ?? []).map((k) => {
                  const st = startByKey.get(k);
                  if (!st) return null;
                  if (k === "panel_color") return <PanelColorRow key={k} startKey={k} />;
                  return <StartControl key={k} start={st} />;
                })}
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
      <section className="l-card p-4">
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
          </div>
        )}
      </section>
    </div>
  );
}

function LayerTextRow({ settingKey }: { settingKey: string }) {
  const ctx = useLauncher();
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? ctx.currentValue(settingKey) ?? "";
  return (
    <div className="flex items-center justify-between gap-4 py-2.5 border-b last:border-b-0" style={{ borderColor: "var(--border)" }}>
      <div>
        <div className="font-semibold text-[13px]">{humanizeKey(settingKey)}</div>
        <div className="text-xs tnum" style={{ color: "var(--text-faint)" }}>[layer]</div>
      </div>
      <div className="flex gap-2">
        <input
          id={`setting-${settingKey}`}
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
      </div>
    </div>
  );
}

function PanelColorRow({ startKey }: { startKey: string }) {
  const ctx = useLauncher();
  const start = ctx.schema?.starts.find((s) => s.key === startKey);
  if (!start) return null;
  const current = ctx.currentValue(startKey) ?? start.defaultValue;
  const swatches: Record<string, string> = {
    black: "#111827",
    plum: "#581c87",
    graphite: "#374151",
    navy: "#1e3a8a",
    petrol: "#0f766e",
    forest: "#166534",
    wine: "#7f1d1d",
    violet: "#6d28d9",
    brown: "#92400e",
    midnight: "#0b1220",
    emerald: "#059669",
  };
  return (
    <div
      id={`start-${startKey}`}
      className={`flex items-start justify-between gap-4 py-2.5 border-b last:border-b-0 ${ctx.highlightKey === startKey ? "l-flash rounded px-1" : ""}`}
      style={{ borderColor: "var(--border)" }}
    >
      <div>
        <div className="font-semibold text-[13px]">Panel color</div>
        <p className="text-xs mt-0.5" style={{ color: "var(--text-muted)" }}>
          F9/F12 overlay panel color — including emerald.
        </p>
      </div>
      <div className="flex items-center gap-1.5 flex-wrap justify-end">
        {start.values.map((v) => (
          <button
            key={v.value}
            type="button"
            className="l-btn !px-2 !min-h-[30px] !min-w-[34px]"
            style={
              current === v.value
                ? { borderColor: "var(--accent)", boxShadow: "0 0 0 1px var(--accent)" }
                : undefined
            }
            disabled={ctx.disabled}
            title={ctx.t(v.labelKey) !== v.labelKey ? ctx.t(v.labelKey) : v.value}
            aria-label={`Panel color ${v.value}`}
            onClick={() => void ctx.setStartValue(start, v.value)}
          >
            <span
              className="inline-block w-4 h-4 rounded-sm border"
              style={{
                background: swatches[v.value] ?? "#888",
                borderColor: "var(--border-strong)",
              }}
            />
            <span className="text-[11px]">{v.value}</span>
          </button>
        ))}
        <select
          className="l-select ml-1 min-w-[130px]"
          value={current}
          disabled={ctx.disabled}
          aria-label="Panel color"
          onChange={(e) => void ctx.setStartValue(start, e.target.value)}
        >
          {start.values.map((v) => (
            <option key={v.value} value={v.value}>
              {ctx.t(v.labelKey) !== v.labelKey ? ctx.t(v.labelKey) : v.value}
            </option>
          ))}
        </select>
      </div>
    </div>
  );
}
