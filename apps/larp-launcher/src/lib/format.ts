export function fmtBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return "0 B";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

/** Total play seconds -> "Xh Ym" */
export function fmtPlaytime(totalSecs: number): string {
  const s = Math.max(0, Math.floor(totalSecs || 0));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

export function fmtEpoch(epochSecs: number | null | undefined): string {
  if (!epochSecs) return "—";
  const d = new Date(epochSecs * 1000);
  return d.toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function fmtKb(kib: number): string {
  if (kib >= 1024) return `${(kib / 1024).toFixed(1)} MiB`;
  return `${Math.round(kib)} KiB`;
}

/** Formats a MiB count (e.g. DXGI DedicatedVideoMemory or GlobalMemoryStatusEx) into MiB/GiB. */
export function fmtMib(mib: number): string {
  if (!mib || mib <= 0) return "—";
  return fmtBytes(mib * 1024 * 1024);
}

const KEY_LABELS: Record<string, string> = {
  fg_backend: "FG Backend",
  mfg_unlocker: "MFG Unlocker",
  invert_y: "Invert Y",
  wheel_invert: "Invert Scroll Wheel",
  ds_triggers: "DS Triggers",
  ds_trigger_strength: "DS Trigger Strength",
  ds_lightbar: "DS Lightbar",
  ds_haptics: "DS Haptics",
  haptics_gain: "Haptics Gain (dB)",
  advisor: "In-Game Advisor",
  perf_overlay: "Performance Overlay",
  panel_corner: "Panel Corner",
  panel_scale: "Panel Scale",
  panel_opacity: "Panel Opacity",
  panel_color: "Panel Color",
  panel_graph: "Frame-Time Graph",
  panel_vram: "GPU & VRAM Row",
  panel_fg: "Frame Gen Row",
  panel_small_detail: "Compact 1% Low",
  display_mode: "Display Mode",
  stretch: "Stretch to Window",
  stream_budget: "Stream Budget",
  card_budget: "Card Budget",
  vehicle_auto_center: "Vehicle Auto-Center",
  controls: "Input Mode",
  prompts: "Button Prompts",
  sensitivity: "Mouse Sensitivity",
  keep_graphics_pipelines: "Keep Graphics Pipelines",
  pipeline_cache_dir: "Pipeline Cache Dir",
};

export function humanizeKey(key: string): string {
  if (KEY_LABELS[key]) return KEY_LABELS[key];
  return key
    .replace(/[_-]+/g, " ")
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .trim()
    .replace(/^\w/, (c) => c.toUpperCase());
}

export function errText(e: unknown): string {
  if (e instanceof Error) return e.message;
  return String(e);
}

export function round16(v: number): number {
  const r = Math.round(v / 16) * 16;
  return r < 16 ? 16 : r;
}

export interface ResReadout {
  outW: number;
  outH: number;
  renderW: number | null;
  renderH: number | null;
  percent: number | null; // linear scale percent, e.g. 59, or null when automatic
  label: string;
}

/**
 * Exact Output -> Render readout.
 * Output: `resolution` setting (e.g. 1920x1080), else Series S 1920x1080 /
 * Series X 3840x2160. Render: upscaler mode factor (Native 1, Ultra Quality
 * 0.77, Quality 2/3, Balanced 0.58, Performance 0.5, Ultra Performance 1/3,
 * each side rounded to a multiple of 16); with the title's own upscaler
 * (`off`) the `scaling_mode` fraction is used. When render scale / mode is
 * unset or `default`, displays `Default (title automatic)` (M8).
 */
export function computeResReadout(opts: {
  resolution: string | undefined;
  consoleProfile: string | undefined;
  upscaler: string | undefined;
  upscalerMode: string | undefined;
  scalingMode: string | undefined;
}): ResReadout {
  let outW = 0;
  let outH = 0;
  const res = (opts.resolution ?? "").match(/(\d+)\s*[x×]\s*(\d+)/i);
  if (res) {
    outW = parseInt(res[1], 10);
    outH = parseInt(res[2], 10);
  }
  if (!outW || !outH) {
    if ((opts.consoleProfile ?? "").toLowerCase().includes("series-s")) {
      outW = 1920;
      outH = 1080;
    } else {
      outW = 3840;
      outH = 2160;
    }
  }

  const modeFactors: Record<string, number> = {
    native: 1,
    "ultra quality": 0.77,
    quality: 2 / 3,
    balanced: 0.58,
    performance: 0.5,
    "ultra performance": 1 / 3,
  };
  let factor: number | null = null;
  const upscaler = (opts.upscaler ?? "").trim().toLowerCase();
  const upscalerMode = (opts.upscalerMode ?? "").trim().toLowerCase();
  const scalingMode = (opts.scalingMode ?? "").trim().toLowerCase();

  if (upscaler === "off") {
    const sm = scalingMode.match(/(\d+)\s*\/\s*(\d+)/);
    if (sm) {
      factor = parseInt(sm[1], 10) / Math.max(1, parseInt(sm[2], 10));
    }
  } else if (upscalerMode && upscalerMode !== "default" && modeFactors[upscalerMode] !== undefined) {
    factor = modeFactors[upscalerMode];
  }

  if (factor === null) {
    return {
      outW,
      outH,
      renderW: null,
      renderH: null,
      percent: null,
      label: `Output ${outW} × ${outH} → Default (title automatic)`,
    };
  }

  const renderW = round16(outW * factor);
  const renderH = round16(outH * factor);
  const percent = Math.round((100 * renderW) / outW);
  return {
    outW,
    outH,
    renderW,
    renderH,
    percent,
    label: `Output ${outW} × ${outH} → Render ${renderW} × ${renderH} (${percent}%)`,
  };
}
