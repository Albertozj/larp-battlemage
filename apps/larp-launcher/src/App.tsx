import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  Gamepad2,
  HeartPulse,
  History,
  Lock,
  PanelLeft,
  Play,
  Puzzle,
  Search,
  Settings2,
} from "lucide-react";
import {
  IPC_EVENTS,
  ipc,
  onLauncherEvent,
  type AllSettingsSnapshot,
  type BootstrapPayload,
  type CacheInfo,
  type GameStatusPayload,
  type GpuVendor,
  type HardwareInfo,
  type LaunchMode,
  type PlayerProfileInfo,
  type PresetDiffRow,
  type PresetId,
  type SaveSlotInfo,
  type SdkScanResult,
  type SettingDto,
  type SettingsPatch,
  type SnapshotInfo,
  type StartDto,
  type UiPrefs,
  type WarmProgressPayload,
} from "./ipc-contract";
import brandIcon from "./assets/brand-icon.png";
import {
  LauncherContext,
  PAGE_ORDER,
  type LauncherContextValue,
  type PageId,
  type PresetModalState,
} from "./context";
import { useGamepadNav } from "./hooks/useGamepadNav";
import { errText, humanizeKey } from "./lib/format";
import { Card, Modal } from "./components/ui";
import PlayPage from "./pages/PlayPage";
import GraphicsPage from "./pages/GraphicsPage";
import ControlsPage from "./pages/ControlsPage";
import SavesPage from "./pages/SavesPage";
import DoctorPage from "./pages/DoctorPage";
import SdkPage from "./pages/SdkPage";

const THEMES = [
  { id: "auto", label: "Auto (Match GPU)" },
  { id: "graphite", label: "Graphite" },
  { id: "daylight", label: "Daylight" },
  { id: "high-contrast", label: "High-Contrast" },
] as const;

const FONTS = [
  { id: "jakarta", label: "Jakarta" },
  { id: "geist", label: "Geist" },
] as const;

const SCALE_OPTIONS = [75, 85, 90, 100, 110, 125, 150, 175] as const;

function nearestScalePct(pct: number): number {
  return SCALE_OPTIONS.reduce(
    (best, opt) => (Math.abs(opt - pct) < Math.abs(best - pct) ? opt : best),
    100
  );
}

const NAV: { id: PageId; label: string; icon: typeof Play }[] = [
  { id: "play", label: "Play", icon: Play },
  { id: "graphics", label: "Graphics", icon: Settings2 },
  { id: "controls", label: "Controls", icon: Gamepad2 },
  { id: "saves", label: "Saves & History", icon: History },
  { id: "doctor", label: "System Doctor", icon: HeartPulse },
  { id: "sdk", label: "SDK & Cache", icon: Puzzle },
];

const DEAD_START_KEYS = new Set(["panel_shown", "graphics_preset"]);

const PRESET_TITLES: Record<PresetId, string> = {
  recommended: "Recommended (This PC)",
  low: "Low",
  medium: "Medium",
  high: "High",
  ultra: "Ultra",
};

const CONTROLS_START_KEYS = new Set([
  "sensitivity",
  "invert_y",
  "wheel_invert",
  "vehicle_auto_center",
  "controls",
  "prompts",
  "ds_triggers",
  "ds_trigger_strength",
  "ds_lightbar",
  "ds_haptics",
  "haptics_gain",
]);

function normalizeTheme(theme: string | undefined): string {
  const raw = (theme ?? "").trim().toLowerCase();
  if (raw === "graphite" || raw === "daylight" || raw === "high-contrast" || raw === "auto") {
    return raw;
  }
  if (raw === "colorblind") return "high-contrast";
  return "auto";
}

function normalizeFont(font: string | undefined): string {
  return (font ?? "").trim().toLowerCase() === "geist" ? "geist" : "jakarta";
}

interface ResolvedThemeMeta {
  dataTheme: string;
  gpuName: string | null;
  dark: boolean;
  captionRgb: [number, number, number];
}

function resolveEffectiveTheme(themePref: string, vendor: GpuVendor | undefined): ResolvedThemeMeta {
  if (themePref === "daylight") {
    return { dataTheme: "daylight", gpuName: null, dark: false, captionRgb: [0xf8, 0xfa, 0xfc] };
  }
  if (themePref === "high-contrast") {
    return { dataTheme: "high-contrast", gpuName: null, dark: true, captionRgb: [0x00, 0x00, 0x00] };
  }
  if (themePref === "graphite") {
    return { dataTheme: "graphite", gpuName: null, dark: true, captionRgb: [0x0b, 0x0d, 0x10] };
  }
  if (vendor === "intel") {
    return { dataTheme: "gpu-intel", gpuName: "Arc Cobalt", dark: true, captionRgb: [0x08, 0x0c, 0x14] };
  }
  if (vendor === "nvidia") {
    return { dataTheme: "gpu-nvidia", gpuName: "GeForce Emerald", dark: true, captionRgb: [0x0a, 0x0e, 0x14] };
  }
  if (vendor === "amd") {
    return { dataTheme: "gpu-amd", gpuName: "Radeon Crimson", dark: true, captionRgb: [0x0e, 0x0a, 0x0c] };
  }
  return {
    dataTheme: "graphite",
    gpuName: vendor ? "Graphite" : null,
    dark: true,
    captionRgb: [0x0b, 0x0d, 0x10],
  };
}

function scaleFractionToPct(v: number | undefined): number {
  if (!v || !Number.isFinite(v)) return 100;
  const pct = v > 10 ? v : v * 100;
  return nearestScalePct(Math.min(175, Math.max(75, Math.round(pct))));
}

async function applyZoom(pct: number) {
  try {
    await getCurrentWebview().setZoom(pct / 100);
  } catch {
    document.documentElement.style.fontSize = `${(16 * pct) / 100}px`;
  }
}

export default function App() {
  const [page, setPage] = useState<PageId>("play");
  const [bootstrap, setBootstrap] = useState<BootstrapPayload | null>(null);
  const [snap, setSnap] = useState<AllSettingsSnapshot | null>(null);
  const [gameStatus, setGameStatus] = useState<GameStatusPayload>({
    running: false,
    pid: null,
    mode: null,
    startedEpoch: null,
    message: "",
  });
  const [warmProgress, setWarmProgress] = useState<WarmProgressPayload | null>(null);
  const warmDismissTimer = useRef<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [fatalError, setFatalError] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const toastTimer = useRef<number | null>(null);
  const [logs, setLogs] = useState<string[]>([]);
  const [splash, setSplash] = useState<string | null>(null);
  const [logo, setLogo] = useState<string | null>(null);
  const [theme, setThemeState] = useState("auto");
  const [font, setFontState] = useState("jakarta");
  const [uiScale, setUiScaleState] = useState(100);
  const [locale, setLocaleState] = useState("auto");
  const [presetModal, setPresetModal] = useState<PresetModalState | null>(null);
  const [closeModalOpen, setCloseModalOpen] = useState(false);
  const [slots, setSlots] = useState<SaveSlotInfo[]>([]);
  const [profiles, setProfiles] = useState<PlayerProfileInfo[]>([]);
  const [snapshots, setSnapshots] = useState<SnapshotInfo[]>([]);
  const [cacheInfo, setCacheInfo] = useState<CacheInfo | null>(null);
  const [sdkScan, setSdkScan] = useState<SdkScanResult | null>(null);
  const [hardware, setHardware] = useState<HardwareInfo | null>(null);
  const [recommendedRows, setRecommendedRows] = useState<PresetDiffRow[]>([]);
  const [highlightKey, setHighlightKey] = useState<string | null>(null);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);

  const running = gameStatus.running;
  const warming = Boolean(warmProgress?.running);
  const disabled = running || warming;

  const notify = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), 6000);
  }, []);

  const state = bootstrap?.state ?? null;
  const resolved = bootstrap?.resolvedPaths ?? null;
  const schema = bootstrap?.schema ?? null;

  const t = useCallback(
    (key: string): string => {
      if (!schema) return key;
      const want = locale === "auto" ? "en" : locale;
      const catalog =
        schema.locales.find((l) => l.tag === want) ??
        schema.locales.find((l) => l.aliases.includes(want)) ??
        schema.locales.find((l) => l.tag === "en");
      const hit = catalog?.messages[key];
      if (hit) return hit;
      const en = schema.locales.find((l) => l.tag === "en");
      return en?.messages[key] ?? key;
    },
    [schema, locale]
  );

  const refreshRecommended = useCallback(async () => {
    try {
      const rows = await ipc.presetPreview("recommended");
      setRecommendedRows(rows);
    } catch {
      /* recommended chips are best-effort */
    }
  }, []);

  const refreshSaves = useCallback(async () => {
    const [s, p, sn] = await Promise.allSettled([
      ipc.listSaveSlots(),
      ipc.listProfiles(),
      ipc.listSnapshots(),
    ]);
    if (s.status === "fulfilled") setSlots(s.value);
    if (p.status === "fulfilled") setProfiles(p.value);
    if (sn.status === "fulfilled") setSnapshots(sn.value);
  }, []);

  const refreshCache = useCallback(async () => {
    try {
      setCacheInfo(await ipc.cacheInfo());
    } catch {
      /* cache sizes best-effort */
    }
  }, []);

  const refreshSdk = useCallback(async () => {
    try {
      setSdkScan(await ipc.sdkScan());
    } catch {
      /* SDK scan best-effort */
    }
  }, []);

  const refreshExtras = useCallback(async () => {
    await Promise.allSettled([
      refreshSaves(),
      refreshCache(),
      refreshSdk(),
      (async () => {
        try {
          setHardware(await ipc.hardwareInfo());
        } catch {
          /* hardware best-effort */
        }
      })(),
      (async () => {
        try {
          setSplash(await ipc.readSplash("splash"));
        } catch {
          setSplash(null);
        }
      })(),
      (async () => {
        try {
          setLogo(await ipc.readSplash("logo"));
        } catch {
          setLogo(null);
        }
      })(),
    ]);
  }, [refreshCache, refreshSaves, refreshSdk]);

  const applyBootstrap = useCallback((b: BootstrapPayload) => {
    setBootstrap(b);
    setGameStatus(b.gameStatus);
    const th = normalizeTheme(b.state.ui.theme);
    setThemeState(th);
    const fn = normalizeFont(b.state.ui.font);
    setFontState(fn);
    document.documentElement.setAttribute("data-font", fn);
    const pct = scaleFractionToPct(b.state.ui.uiScale);
    setUiScaleState(pct);
    void applyZoom(pct);
    setLocaleState(b.state.ui.locale || "auto");
  }, []);

  const resolvedTheme = useMemo(
    () => resolveEffectiveTheme(theme, hardware?.vendor),
    [theme, hardware?.vendor]
  );

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", resolvedTheme.dataTheme);
    void ipc.setWindowChrome(resolvedTheme.dark, resolvedTheme.captionRgb).catch(() => {});
  }, [resolvedTheme]);

  useEffect(() => {
    document.documentElement.setAttribute("data-font", font);
  }, [font]);

  useEffect(() => {
    const lang = snap?.settings?.language;
    if (!lang || lang === "default") return;
    const matched =
      schema?.locales.find((l) => l.tag === lang || l.aliases.includes(lang))?.tag ?? lang;
    setLocaleState(matched);
  }, [snap?.settings?.language, schema]);

  const refreshBootstrap = useCallback(async () => {
    const b = await ipc.bootstrap();
    applyBootstrap(b);
    try {
      setSnap(await ipc.loadAllSettings());
    } catch {
      /* settings load retried on next refresh */
    }
    await refreshRecommended();
    await refreshExtras();
  }, [applyBootstrap, refreshExtras, refreshRecommended]);

  // Initial load
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        await refreshBootstrap();
        if (!cancelled) setLoading(false);
      } catch (e) {
        if (!cancelled) {
          setFatalError(errText(e));
          setLoading(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Events
  useEffect(() => {
    const unlistens: Array<() => void> = [];
    let disposed = false;
    const track = (p: Promise<() => void>) =>
      p.then((u) => {
        if (disposed) u();
        else unlistens.push(u);
      });

    track(
      onLauncherEvent(IPC_EVENTS.STATUS, (payload) => {
        setGameStatus(payload);
      })
    );
    track(
      onLauncherEvent(IPC_EVENTS.LOG, (payload) => {
        setLogs((prev) => [...prev, `${payload.stream}: ${payload.text}`].slice(-500));
      })
    );
    track(
      onLauncherEvent(IPC_EVENTS.SESSION_ENDED, (payload) => {
        setGameStatus((g) => ({ ...g, running: false, pid: null, mode: null }));
        setBootstrap((b) =>
          b ? { ...b, state: { ...b.state, telemetry: payload.telemetry } } : b
        );
        if (payload.settings) setSnap(payload.settings);
        if (payload.error) {
          notify(`Session ended with an error: ${payload.error}`);
        } else {
          notify(
            `Session ended (exit ${payload.exitCode ?? "?"}, ${payload.durationSecs}s${
              payload.lastSessionFps != null ? `, ${payload.lastSessionFps.toFixed(0)} FPS` : ""
            }). Settings reloaded from disk.`
          );
        }
        void refreshRecommended();
        void refreshSaves();
      })
    );
    track(
      onLauncherEvent(IPC_EVENTS.CLOSE_REQUESTED, (payload) => {
        if (payload.running || payload.pid != null) {
          setCloseModalOpen(true);
        }
      })
    );
    track(
      onLauncherEvent(IPC_EVENTS.SAVE_SNAPSHOT, () => {
        void refreshSaves();
      })
    );
    track(
      onLauncherEvent(IPC_EVENTS.WARM_PROGRESS, (payload) => {
        if (warmDismissTimer.current) {
          window.clearTimeout(warmDismissTimer.current);
          warmDismissTimer.current = null;
        }
        setWarmProgress(payload);
        if (!payload.running && payload.stage !== "idle") {
          void refreshCache();
          if (payload.stage === "done") {
            if (payload.message.toLowerCase().includes("no shader catalog")) {
              notify(payload.message);
            } else if (payload.elapsedMs != null) {
              notify(`Shaders pre-compiled in ${(payload.elapsedMs / 1000).toFixed(1)}s`);
            } else {
              notify(payload.message || "Shaders pre-compiled.");
            }
            warmDismissTimer.current = window.setTimeout(() => {
              setWarmProgress((cur) => (cur && !cur.running ? null : cur));
            }, 12000);
          } else if (payload.stage === "cancelled") {
            notify("Shader pre-compilation cancelled.");
          } else if (payload.stage === "error") {
            notify(`Shader pre-compilation failed: ${payload.message}`);
          }
        }
      })
    );

    return () => {
      disposed = true;
      if (warmDismissTimer.current) {
        window.clearTimeout(warmDismissTimer.current);
        warmDismissTimer.current = null;
      }
      unlistens.forEach((u) => u());
    };
  }, [notify, refreshCache, refreshRecommended, refreshSaves]);

  const persistUi = useCallback(
    async (overrides: Partial<UiPrefs>) => {
      const current: UiPrefs = state?.ui ?? {
        theme: "auto",
        font: "jakarta",
        uiScale: 1,
        locale: "auto",
      };
      const next: UiPrefs = { ...current, ...overrides };
      try {
        const s = await ipc.saveUiPrefs(next);
        setBootstrap((b) => (b ? { ...b, state: s } : b));
        return s;
      } catch (e) {
        notify(`Saving preferences failed: ${errText(e)}`);
        return current;
      }
    },
    [state, notify]
  );

  const setTheme = useCallback(
    (th: string) => {
      const n = normalizeTheme(th);
      setThemeState(n);
      void persistUi({ theme: n });
    },
    [persistUi]
  );

  const setFont = useCallback(
    (f: string) => {
      const n = normalizeFont(f);
      setFontState(n);
      document.documentElement.setAttribute("data-font", n);
      void persistUi({ font: n });
    },
    [persistUi]
  );

  const setUiScale = useCallback(
    (pct: number) => {
      const snapped = nearestScalePct(Math.min(175, Math.max(75, Math.round(pct))));
      setUiScaleState(snapped);
      void applyZoom(snapped);
      void persistUi({ uiScale: snapped / 100 });
    },
    [persistUi]
  );

  const currentValue = useCallback(
    (key: string): string | undefined => {
      if (!snap) return undefined;
      return snap.settings[key] ?? snap.layer[key] ?? snap.menu[key] ?? snap.controls[key];
    },
    [snap]
  );

  // M1: Always write wire value "default" when resetting/reverting a SETTINGS key.
  // `s.defaultValue` is a human-readable display description only, never an INI wire value.
  const settingDefault = useCallback((_s: SettingDto): string => {
    return "default";
  }, []);

  const isModified = useCallback(
    (key: string, def: string | undefined): boolean => {
      if (!snap) return false;
      const cur =
        snap.settings[key] ?? snap.layer[key] ?? snap.menu[key] ?? snap.controls[key];
      if (cur === undefined) return false;
      if (cur === "default") return false;
      if (def !== undefined && def !== "default") return cur !== def;
      return true;
    },
    [snap]
  );

  const patch = useCallback(
    async (p: SettingsPatch) => {
      if (disabled) {
        notify("Settings are locked while the game or shader pre-compilation is running.");
        throw new Error("locked");
      }
      const next = await ipc.saveSettingsPatch(p);
      setSnap(next);
      void refreshRecommended();
    },
    [disabled, notify, refreshRecommended]
  );

  const setLocale = useCallback(
    (loc: string) => {
      setLocaleState(loc);
      void persistUi({ locale: loc });
      if (!disabled && resolved?.settingsIni) {
        const wire = loc === "auto" ? "default" : loc;
        void patch({ settings: { language: wire } }).catch((e) => {
          if (errText(e) !== "locked") notify(`Save language failed: ${errText(e)}`);
        });
      }
    },
    [disabled, notify, patch, persistUi, resolved?.settingsIni]
  );

  const setSettingValue = useCallback(
    async (setting: SettingDto, value: string) => {
      try {
        if (schema && schema.layerKeys.includes(setting.key)) {
          await patch({ layer: { [setting.key]: value } });
        } else {
          await patch({ settings: { [setting.key]: value } });
        }
      } catch (e) {
        if (errText(e) !== "locked") notify(`Save ${setting.key} failed: ${errText(e)}`);
      }
    },
    [patch, schema, notify]
  );

  const setStartValue = useCallback(
    async (start: StartDto, value: string) => {
      try {
        if (start.store === "menu") await patch({ menu: { [start.key]: value } });
        else await patch({ controls: { [start.key]: value } });
      } catch (e) {
        if (errText(e) !== "locked") notify(`Save ${start.key} failed: ${errText(e)}`);
      }
    },
    [patch, notify]
  );

  const setControlValue = useCallback(
    async (key: string, value: string) => {
      await patch({ controls: { [key]: value } });
    },
    [patch]
  );

  const applyControlsProfile = useCallback(
    async (profile: "classic" | "modern" | "custom") => {
      if (disabled) {
        notify("Settings are locked while the game or shader pre-compilation is running.");
        throw new Error("locked");
      }
      try {
        const next = await ipc.applyControlsProfile(profile);
        setSnap(next);
        const label =
          profile === "classic"
            ? "Classic PC"
            : profile === "modern"
              ? "Modern PC"
              : "Custom";
        notify(`Input profile switched to ${label}.`);
      } catch (e) {
        notify(`Switch input profile failed: ${errText(e)}`);
      }
    },
    [disabled, notify]
  );

  const recommendedMap = useMemo(() => {
    const m: Record<string, string> = {};
    recommendedRows.forEach((r) => {
      m[r.key] = r.target;
    });
    return m;
  }, [recommendedRows]);

  const applyRecommendedKey = useCallback(
    async (key: string) => {
      const row =
        recommendedRows.find((r) => r.key === key && r.file !== "menu_style.ini") ??
        recommendedRows.find((r) => r.key === key);
      if (!row) return;
      try {
        if (row.file === "menu_style.ini") {
          await patch({ menu: { [key]: row.target } });
        } else if (schema && schema.layerKeys.includes(key)) {
          await patch({ layer: { [key]: row.target } });
        } else {
          await patch({ settings: { [key]: row.target } });
        }
        notify(`Applied recommended value for ${key}.`);
      } catch (e) {
        if (errText(e) !== "locked") notify(`Apply recommended ${key} failed: ${errText(e)}`);
      }
    },
    [recommendedRows, patch, schema, notify]
  );

  const openPreset = useCallback(
    async (id: PresetId) => {
      try {
        const rows = await ipc.presetPreview(id);
        setPresetModal({ id, rows });
      } catch (e) {
        notify(`Preset preview failed: ${errText(e)}`);
      }
    },
    [notify]
  );

  const closePreset = useCallback(() => setPresetModal(null), []);

  const confirmPreset = useCallback(async () => {
    if (!presetModal) return;
    const id = presetModal.id;
    try {
      const next = await ipc.applyPreset(id);
      setSnap(next);
      setPresetModal(null);
      notify(`Preset "${PRESET_TITLES[id]}" applied.`);
      void refreshRecommended();
      void refreshBootstrap();
    } catch (e) {
      notify(`Apply preset failed: ${errText(e)}`);
    }
  }, [presetModal, notify, refreshRecommended, refreshBootstrap]);

  const startGame = useCallback(
    async (mode: LaunchMode) => {
      try {
        const s = await ipc.startGame(mode);
        setGameStatus(s);
        notify(s.message || "Game starting…");
      } catch (e) {
        notify(`Launch failed: ${errText(e)}`);
      }
    },
    [notify]
  );

  const stopGame = useCallback(async () => {
    try {
      await ipc.stopGame();
      try {
        setGameStatus(await ipc.gameStatus());
      } catch {
        setGameStatus((g) => ({ ...g, running: false, pid: null }));
      }
      notify("Stop requested — waiting for clean exit.");
    } catch (e) {
      notify(`Stop failed: ${errText(e)}`);
    }
  }, [notify]);

  const startWarm = useCallback(
    async (shadersOnly?: boolean, jobs?: number) => {
      if (warmDismissTimer.current) {
        window.clearTimeout(warmDismissTimer.current);
        warmDismissTimer.current = null;
      }
      try {
        const initial = await ipc.startWarm(shadersOnly ?? null, jobs ?? null);
        setWarmProgress(initial);
      } catch (e) {
        notify(`Pre-compile Shaders failed: ${errText(e)}`);
      }
    },
    [notify]
  );

  const stopWarm = useCallback(async () => {
    try {
      await ipc.stopWarm();
      notify("Cancelling shader pre-compilation…");
    } catch (e) {
      notify(`Cancel pre-compilation failed: ${errText(e)}`);
    }
  }, [notify]);

  const dismissWarm = useCallback(() => {
    if (warmDismissTimer.current) {
      window.clearTimeout(warmDismissTimer.current);
      warmDismissTimer.current = null;
    }
    setWarmProgress((cur) => (cur?.running ? cur : null));
  }, []);

  const applySavePaths = useCallback(
    (r: { state: BootstrapPayload["state"]; resolvedPaths: BootstrapPayload["resolvedPaths"] }) => {
      setBootstrap((b) => (b ? { ...b, state: r.state, resolvedPaths: r.resolvedPaths } : b));
      void (async () => {
        try {
          setSnap(await ipc.loadAllSettings());
        } catch {
          /* ignore */
        }
        await refreshExtras();
        await refreshRecommended();
      })();
    },
    [refreshExtras, refreshRecommended]
  );

  const savePathsNow = useCallback(
    async (paths: Parameters<typeof ipc.savePaths>[0]) => {
      const r = await ipc.savePaths(paths);
      applySavePaths(r);
    },
    [applySavePaths]
  );

  const jumpTo = useCallback(
    (key: string, targetPage: PageId, kind: "setting" | "start" | "control") => {
      setHighlightKey(key);
      setPage(targetPage);
      setSearchOpen(false);
      setSearchQuery("");
      window.setTimeout(() => {
        const prefix = kind === "setting" ? "setting-" : kind === "start" ? "start-" : "control-";
        const el =
          document.getElementById(`${prefix}${key}`) ??
          document.getElementById(`setting-${key}`) ??
          document.getElementById(`start-${key}`) ??
          document.getElementById(`control-${key}`);
        el?.scrollIntoView({ block: "center", behavior: "auto" });
        el?.classList.add("l-flash");
        window.setTimeout(() => el?.classList.remove("l-flash"), 1800);
      }, 80);
    },
    []
  );

  // Search index: 115 settings + 26 starts
  const searchResults = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (q.length < 2 || !schema) return [];
    const out: { key: string; label: string; page: PageId; kind: "setting" | "start" }[] = [];
    schema.settings.forEach((s) => {
      if (s.noReader) return;
      if (
        s.key.toLowerCase().includes(q) ||
        s.label.toLowerCase().includes(q) ||
        s.about.toLowerCase().includes(q)
      ) {
        out.push({ key: s.key, label: s.label || humanizeKey(s.key), page: "graphics", kind: "setting" });
      }
    });
    schema.starts.forEach((s) => {
      if (DEAD_START_KEYS.has(s.key)) return;
      if (s.key.toLowerCase().includes(q) || humanizeKey(s.key).toLowerCase().includes(q)) {
        out.push({
          key: s.key,
          label: humanizeKey(s.key),
          page: CONTROLS_START_KEYS.has(s.key) ? "controls" : "graphics",
          kind: "start",
        });
      }
    });
    return out.slice(0, 10);
  }, [searchQuery, schema]);

  const closeTopModal = useCallback(() => {
    if (presetModal) setPresetModal(null);
    else if (closeModalOpen) setCloseModalOpen(false);
    else (document.activeElement as HTMLElement | null)?.blur?.();
  }, [presetModal, closeModalOpen]);

  const pageIndex = PAGE_ORDER.indexOf(page);
  const prevPage = useCallback(() => {
    const i = PAGE_ORDER.indexOf(page);
    setPage(PAGE_ORDER[(i - 1 + PAGE_ORDER.length) % PAGE_ORDER.length]);
  }, [page]);
  const nextPage = useCallback(() => {
    const i = PAGE_ORDER.indexOf(page);
    setPage(PAGE_ORDER[(i + 1) % PAGE_ORDER.length]);
  }, [page]);
  void pageIndex;

  useGamepadNav({
    gameRunning: running,
    onPrevPage: prevPage,
    onNextPage: nextPage,
    onBack: closeTopModal,
  });

  // Keyboard shortcuts
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (presetModal || closeModalOpen) closeTopModal();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key >= "1" && e.key <= "6") {
        e.preventDefault();
        setPage(PAGE_ORDER[Number(e.key) - 1]);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
        return;
      }
      const target = e.target as HTMLElement | null;
      const typing =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "SELECT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);
      if (e.key === "/" && !typing) {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [presetModal, closeModalOpen, closeTopModal]);

  const ctxValue: LauncherContextValue = {
    page,
    setPage,
    bootstrap,
    state,
    resolved,
    schema,
    snap,
    gameStatus,
    running,
    warmProgress,
    warming,
    loading,
    fatalError,
    toast,
    notify,
    logs,
    clearLogs: () => setLogs([]),
    splash,
    logo,
    theme,
    effectiveTheme: resolvedTheme.dataTheme,
    setTheme,
    font,
    setFont,
    uiScale,
    setUiScale,
    locale,
    setLocale,
    t,
    hardware,
    activeEnv: bootstrap?.activeEnv ?? {},
    disabled,
    patch,
    setSettingValue,
    setStartValue,
    setControlValue,
    applyControlsProfile,
    currentValue,
    settingDefault,
    isModified,
    recommendedRows,
    recommendedMap,
    applyRecommendedKey,
    presetModal,
    openPreset,
    closePreset,
    confirmPreset,
    slots,
    profiles,
    snapshots,
    refreshSaves,
    setSlots,
    setProfiles,
    setSnapshots,
    cacheInfo,
    refreshCache,
    sdkScan,
    refreshSdk,
    highlightKey,
    jumpTo,
    startGame,
    stopGame,
    startWarm,
    stopWarm,
    dismissWarm,
    applyBootstrap,
    applySavePaths,
    refreshBootstrap,
    savePathsNow,
  };

  if (loading) {
    return (
      <div className="h-full flex items-center justify-center" style={{ background: "var(--bg-canvas)" }}>
        <p style={{ color: "var(--text-muted)" }}>Loading Battlemage Unified…</p>
      </div>
    );
  }

  if (fatalError) {
    return (
      <div className="h-full flex items-center justify-center p-6" style={{ background: "var(--bg-canvas)" }}>
        <Card title="Launcher failed to start" className="max-w-xl w-full">
          <p className="text-sm break-all" style={{ color: "var(--danger)" }}>{fatalError}</p>
          <p className="text-sm mt-2" style={{ color: "var(--text-muted)" }}>
            The Tauri backend did not answer <span className="tnum">bootstrap</span>. Restart the launcher; if this
            persists, bundle the logs from the Play page Live Log after a successful start.
          </p>
          <button
            type="button"
            className="l-btn l-btn-primary mt-4"
            onClick={() => {
              setLoading(true);
              setFatalError(null);
              void refreshBootstrap()
                .then(() => setLoading(false))
                .catch((e) => {
                  setFatalError(errText(e));
                  setLoading(false);
                });
            }}
          >
            Retry
          </button>
        </Card>
      </div>
    );
  }

  const runtimeReady = Boolean(resolved?.larpExe);
  const appVersion = bootstrap?.appVersion ?? "0.3.0";

  return (
    <LauncherContext.Provider value={ctxValue}>
      <div className="flex h-full min-h-0" style={{ background: "var(--bg-canvas)", color: "var(--text)" }}>
        {/* Sidebar */}
        <aside
          className={`flex flex-col flex-none ${sidebarCollapsed ? "w-[64px]" : "w-[224px]"}`}
          style={{ background: "var(--bg-sidebar)", borderRight: "var(--border-width) solid var(--border)" }}
        >
          <div className="flex items-center gap-2 px-3 py-3" style={{ borderBottom: "var(--border-width) solid var(--border)" }}>
            <img
              src={brandIcon}
              alt="Battlemage Unified"
              className="w-8 h-8 object-contain flex-none"
            />
            {!sidebarCollapsed && (
              <div className="min-w-0 flex-1">
                <div className="font-black leading-tight truncate">Battlemage</div>
                <div className="text-[10px] uppercase tracking-widest" style={{ color: "var(--text-faint)" }}>
                  UNIFIED
                </div>
              </div>
            )}
            <button
              type="button"
              className="l-btn l-btn-ghost !px-1.5 !min-h-[28px]"
              onClick={() => setSidebarCollapsed((c) => !c)}
              aria-label={sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar"}
              title={sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar"}
            >
              <PanelLeft size={16} />
            </button>
          </div>

          <nav className="flex flex-col gap-1 p-2 flex-1" aria-label="Pages">
            {NAV.map((n, i) => {
              const Icon = n.icon;
              const active = page === n.id;
              return (
                <button
                  key={n.id}
                  type="button"
                  className={`flex items-center gap-2.5 px-2.5 py-2 rounded text-left text-[13px] font-semibold ${active ? "" : ""}`}
                  style={
                    active
                      ? { background: "var(--accent)", color: "var(--accent-text)" }
                      : { color: "var(--text-muted)", border: "var(--border-width) solid transparent" }
                  }
                  onClick={() => setPage(n.id)}
                  title={`${n.label} (Ctrl+${i + 1})`}
                >
                  <Icon size={17} className="flex-none" />
                  {!sidebarCollapsed && <span className="truncate flex-1">{n.label}</span>}
                  {!sidebarCollapsed && (
                    <span className="tnum text-[10px] opacity-70">Ctrl+{i + 1}</span>
                  )}
                </button>
              );
            })}
          </nav>

          {/* STATUS widget */}
          <div className="p-3" style={{ borderTop: "var(--border-width) solid var(--border)" }}>
            {!sidebarCollapsed && (
              <div className="text-[10px] font-bold uppercase tracking-widest mb-2" style={{ color: "var(--text-faint)" }}>
                Status
              </div>
            )}
            <ul className="flex flex-col gap-1.5 text-xs">
              <li className="flex items-center gap-2">
                <span className={`l-dot ${runtimeReady ? "l-dot-ok" : "l-dot-bad"}`} />
                {!sidebarCollapsed && (
                  <span className="truncate">
                    Runtime{" "}
                    <span style={{ color: runtimeReady ? "var(--ok)" : "var(--danger)" }}>
                      {runtimeReady ? "Ready" : "Missing"}
                    </span>
                  </span>
                )}
              </li>
              <li className="flex items-center gap-2">
                <span className="l-dot l-dot-ok" />
                {!sidebarCollapsed && <span className="truncate">Launcher v{appVersion}</span>}
              </li>
              <li className="flex items-start gap-2">
                <span className={`l-dot mt-1 ${hardware ? "l-dot-ok" : "l-dot-warn"}`} />
                {!sidebarCollapsed && (
                  <div className="min-w-0 leading-snug">
                    <div className="truncate font-medium" title={hardware?.gpuName ?? ""}>
                      {hardware?.gpuName ?? "GPU —"}
                    </div>
                    {hardware?.driverVersion && (
                      <div className="text-[11px] tnum truncate" style={{ color: "var(--text-faint)" }}>
                        Driver {hardware.driverVersion}
                      </div>
                    )}
                  </div>
                )}
              </li>
              <li className="flex items-center gap-2">
                <span className={`l-dot ${running ? "l-dot-ok" : warming ? "l-dot-warn" : "l-dot-off"}`} />
                {!sidebarCollapsed && (
                  <span>
                    {running
                      ? `Running${gameStatus.pid ? ` (PID ${gameStatus.pid})` : ""}`
                      : warming
                        ? "Pre-compiling…"
                        : "Idle"}
                  </span>
                )}
              </li>
            </ul>
          </div>
        </aside>

        {/* Main column */}
        <div className="flex-1 flex flex-col min-w-0 min-h-0">
          {/* Top bar: single non-wrapping row at 1160px */}
          <header
            className="flex items-center gap-2 px-3 py-2 flex-none flex-nowrap overflow-x-auto"
            style={{ background: "var(--bg-sidebar)", borderBottom: "var(--border-width) solid var(--border)" }}
          >
            <div className="relative flex-1 min-w-[155px] max-w-[300px]">
              <Search
                size={14}
                className="absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none"
                style={{ color: "var(--text-faint)" }}
              />
              <input
                ref={searchRef}
                className="l-input w-full !pl-8 !py-1 !min-h-[30px] text-xs"
                placeholder="Search… (Ctrl+K)"
                value={searchQuery}
                aria-label="Search all settings"
                onChange={(e) => {
                  setSearchQuery(e.target.value);
                  setSearchOpen(true);
                }}
                onFocus={() => setSearchOpen(true)}
                onBlur={() => window.setTimeout(() => setSearchOpen(false), 150)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && searchResults[0]) {
                    jumpTo(searchResults[0].key, searchResults[0].page, searchResults[0].kind);
                  }
                  if (e.key === "Escape") setSearchOpen(false);
                }}
              />
              {searchOpen && searchResults.length > 0 && (
                <ul
                  className="absolute left-0 right-0 top-full mt-1 z-40 l-card p-1 max-h-72 overflow-y-auto"
                  style={{ background: "var(--bg-card)", boxShadow: "var(--shadow)" }}
                >
                  {searchResults.map((r) => (
                    <li key={`${r.kind}:${r.key}`}>
                      <button
                        type="button"
                        className="w-full text-left px-2.5 py-1.5 rounded text-sm hover:bg-[var(--bg-hover)]"
                        onMouseDown={(e) => {
                          e.preventDefault();
                          jumpTo(r.key, r.page, r.kind);
                        }}
                      >
                        <span className="font-semibold">{r.label}</span>{" "}
                        <span className="tnum text-xs" style={{ color: "var(--text-faint)" }}>
                          {r.key}
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <label className="flex items-center gap-1.5 text-xs flex-none whitespace-nowrap" style={{ color: "var(--text-muted)" }}>
              <span className="hidden xl:inline">Theme</span>
              <select
                className="l-select !py-1 !min-h-[30px] text-xs w-[156px]"
                value={theme}
                aria-label="Theme"
                title={theme === "auto" && resolvedTheme.gpuName ? `Theme: Auto (${resolvedTheme.gpuName})` : "Theme"}
                onChange={(e) => setTheme(e.target.value)}
              >
                {THEMES.map((th) => (
                  <option key={th.id} value={th.id}>
                    {th.id === "auto"
                      ? resolvedTheme.gpuName
                        ? `Auto (${resolvedTheme.gpuName})`
                        : th.label
                      : th.label}
                  </option>
                ))}
              </select>
            </label>

            <div className="l-seg flex-none" role="group" aria-label="Font family" title="Interface typography">
              {FONTS.map((f) => (
                <button
                  key={f.id}
                  type="button"
                  className={`l-seg-btn !px-2 !py-0.5 !min-h-[24px] text-[11px] ${font === f.id ? "l-seg-btn-active" : ""}`}
                  aria-pressed={font === f.id}
                  onClick={() => setFont(f.id)}
                >
                  {f.label}
                </button>
              ))}
            </div>

            <label className="flex items-center gap-1.5 text-xs flex-none whitespace-nowrap" style={{ color: "var(--text-muted)" }}>
              <span>Scale</span>
              <select
                className="l-select !py-1 !min-h-[30px] text-xs w-[76px] tnum"
                value={uiScale}
                aria-label="UI scale percent"
                title="UI scale"
                onChange={(e) => setUiScale(Number(e.target.value))}
              >
                {SCALE_OPTIONS.map((pct) => (
                  <option key={pct} value={pct}>
                    {pct}%
                  </option>
                ))}
              </select>
            </label>

            <label className="flex items-center gap-1.5 text-xs flex-none whitespace-nowrap" style={{ color: "var(--text-muted)" }}>
              <span className="hidden xl:inline">Lang</span>
              <select
                className="l-select !py-1 !min-h-[30px] text-xs w-[116px]"
                value={locale}
                aria-label="In-game F10/F9 & settings language"
                title="In-game F10/F9 & settings language"
                onChange={(e) => setLocale(e.target.value)}
              >
                <option value="auto">Auto</option>
                {(schema?.locales ?? []).map((l) => (
                  <option key={l.tag} value={l.tag}>
                    {l.name} ({l.tag})
                  </option>
                ))}
              </select>
            </label>
          </header>

          {/* D4 read-only lock banner */}
          {(running || warming) && (
            <div
              className="flex items-center gap-2 px-4 py-2 text-sm font-semibold flex-none"
              style={{ background: "var(--warn)", color: "#1c1005" }}
              role="alert"
            >
              <Lock size={16} />
              Game or shader pre-compilation running — settings locked
              {running && gameStatus.pid != null && (
                <span className="tnum font-normal">PID {gameStatus.pid}</span>
              )}
            </div>
          )}

          {bootstrap?.notice && (
            <div
              className="px-4 py-2 text-sm flex-none"
              style={{ background: "var(--bg-card-2)", borderBottom: "var(--border-width) solid var(--border)", color: "var(--text-muted)" }}
              role="status"
            >
              {bootstrap.notice}
            </div>
          )}

          {/* Page */}
          <main className="flex-1 overflow-y-auto min-h-0 p-4">
            {page === "play" && <PlayPage />}
            {page === "graphics" && <GraphicsPage />}
            {page === "controls" && <ControlsPage />}
            {page === "saves" && <SavesPage />}
            {page === "doctor" && <DoctorPage />}
            {page === "sdk" && <SdkPage />}
          </main>
        </div>
      </div>

      {/* Toast */}
      {toast && (
        <div
          className="fixed bottom-4 right-4 z-50 l-card px-4 py-3 max-w-md text-sm"
          style={{ background: "var(--bg-card)", boxShadow: "var(--shadow)", borderColor: "var(--border-strong)" }}
          role="status"
        >
          {toast}
        </div>
      )}

      {/* CloseRequested confirmation */}
      {closeModalOpen && (
        <Modal
          title={warming && !running ? "Quit while pre-compiling shaders?" : "Quit while the game is running?"}
          onClose={() => setCloseModalOpen(false)}
        >
          <p className="text-sm leading-relaxed">
            {warming && !running
              ? "Shader pre-compilation is still running. Stop it cleanly before quitting so cached shaders flush safely, or keep it running."
              : `The game (larp.exe) is still running${gameStatus.pid ? ` (PID ${gameStatus.pid})` : ""}. Quitting the launcher now would orphan the game. Stop the game cleanly first, or keep playing.`}
          </p>
          <div className="flex gap-2 justify-end mt-5 flex-wrap">
            <button type="button" className="l-btn" onClick={() => setCloseModalOpen(false)}>
              {warming && !running ? "Keep Running" : "Keep Playing"}
            </button>
            <button
              type="button"
              className="l-btn l-btn-danger"
              onClick={() => {
                setCloseModalOpen(false);
                void ipc
                  .forceQuitApp(true)
                  .catch((e) => notify(`Force quit failed: ${errText(e)}`));
              }}
            >
              {warming && !running ? "Stop Pre-compilation & Quit" : "Stop Game Cleanly & Quit"}
            </button>
          </div>
        </Modal>
      )}

      {/* Preset diff modal */}
      {presetModal && (
        <Modal title={`Apply preset: ${PRESET_TITLES[presetModal.id]}`} onClose={closePreset} wide>
          <p className="text-sm mb-3" style={{ color: "var(--text-muted)" }}>
            Every change below will be written on confirm. <span className="tnum">When</span> = Now (live),
            Re-init (re-initializes renderer), Start (next launch). Nothing is applied until you confirm.
          </p>
          {presetModal.rows.length === 0 ? (
            <p className="text-sm">This preset makes no changes from your current settings.</p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full text-sm">
                <thead>
                  <tr className="text-left text-xs uppercase" style={{ color: "var(--text-faint)" }}>
                    <th className="py-1.5 pr-3">File</th>
                    <th className="py-1.5 pr-3">Key</th>
                    <th className="py-1.5 pr-3">Current</th>
                    <th className="py-1.5 pr-3">Target</th>
                    <th className="py-1.5">When</th>
                  </tr>
                </thead>
                <tbody>
                  {presetModal.rows.map((r, i) => (
                    <tr key={`${r.file}:${r.key}:${i}`} className="border-t" style={{ borderColor: "var(--border)" }}>
                      <td className="py-1.5 pr-3 tnum text-xs">{r.file}</td>
                      <td className="py-1.5 pr-3 tnum font-semibold">{r.key}</td>
                      <td className="py-1.5 pr-3 tnum">{r.current || "(default)"}</td>
                      <td className="py-1.5 pr-3 tnum" style={{ color: "var(--accent-2)" }}>
                        {r.target || "(default)"}
                      </td>
                      <td className="py-1.5">
                        <span
                          className={`l-badge ${
                            r.when === "now"
                              ? "l-pill-now"
                              : r.when === "reset"
                                ? "l-pill-reset"
                                : "l-pill-start"
                          }`}
                        >
                          {r.when === "now" ? "Now" : r.when === "reset" ? "Re-init" : "Start"}
                        </span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <div className="flex gap-2 justify-end mt-5">
            <button type="button" className="l-btn" onClick={closePreset}>
              Cancel
            </button>
            <button
              type="button"
              className="l-btn l-btn-primary"
              disabled={ctxValue.disabled || presetModal.rows.length === 0}
              onClick={() => void confirmPreset()}
            >
              Apply preset
            </button>
          </div>
        </Modal>
      )}

    </LauncherContext.Provider>
  );
}
