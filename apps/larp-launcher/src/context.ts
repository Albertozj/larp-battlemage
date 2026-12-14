import { createContext, useContext } from "react";
import type {
  AllSettingsSnapshot,
  BootstrapPayload,
  CacheInfo,
  ConfiguredPaths,
  GameStatusPayload,
  HardwareInfo,
  LauncherState,
  LaunchMode,
  PlayerProfileInfo,
  PresetDiffRow,
  PresetId,
  ResolvedPaths,
  SaveSlotInfo,
  SchemaBundle,
  SdkScanResult,
  SettingDto,
  SettingsPatch,
  SnapshotInfo,
  StartDto,
  WarmProgressPayload,
} from "./ipc-contract";

export type PageId = "play" | "graphics" | "controls" | "saves" | "doctor" | "sdk";

export const PAGE_ORDER: PageId[] = ["play", "graphics", "controls", "saves", "doctor", "sdk"];

export interface PresetModalState {
  id: PresetId;
  rows: PresetDiffRow[];
}

export interface LauncherContextValue {
  page: PageId;
  setPage: (p: PageId) => void;
  bootstrap: BootstrapPayload | null;
  state: LauncherState | null;
  resolved: ResolvedPaths | null;
  schema: SchemaBundle | null;
  snap: AllSettingsSnapshot | null;
  gameStatus: GameStatusPayload;
  running: boolean;
  warmProgress: WarmProgressPayload | null;
  warming: boolean;
  loading: boolean;
  fatalError: string | null;
  toast: string | null;
  notify: (msg: string) => void;
  logs: string[];
  clearLogs: () => void;
  splash: string | null;
  logo: string | null;
  theme: string;
  effectiveTheme: string;
  setTheme: (theme: string) => void;
  font: string;
  setFont: (font: string) => void;
  uiScale: number;
  setUiScale: (pct: number) => void;
  locale: string;
  setLocale: (locale: string) => void;
  t: (key: string) => string;
  hardware: HardwareInfo | null;
  activeEnv: Record<string, string>;
  /** D4 read-only lock: true while the game or shader pre-compilation is running. */
  disabled: boolean;

  patch: (p: SettingsPatch) => Promise<void>;
  setSettingValue: (setting: SettingDto, value: string) => Promise<void>;
  setStartValue: (start: StartDto, value: string) => Promise<void>;
  setControlValue: (key: string, value: string) => Promise<void>;
  applyControlsProfile: (profile: "classic" | "modern" | "custom") => Promise<void>;
  currentValue: (key: string) => string | undefined;
  settingDefault: (s: SettingDto) => string;
  isModified: (key: string, def: string | undefined) => boolean;

  recommendedRows: PresetDiffRow[];
  recommendedMap: Record<string, string>;
  applyRecommendedKey: (key: string) => Promise<void>;

  presetModal: PresetModalState | null;
  openPreset: (id: PresetId) => Promise<void>;
  closePreset: () => void;
  confirmPreset: () => Promise<void>;

  slots: SaveSlotInfo[];
  profiles: PlayerProfileInfo[];
  snapshots: SnapshotInfo[];
  refreshSaves: () => Promise<void>;
  setSlots: (s: SaveSlotInfo[]) => void;
  setProfiles: (p: PlayerProfileInfo[]) => void;
  setSnapshots: (s: SnapshotInfo[]) => void;

  cacheInfo: CacheInfo | null;
  refreshCache: () => Promise<void>;
  sdkScan: SdkScanResult | null;
  refreshSdk: () => Promise<void>;

  highlightKey: string | null;
  jumpTo: (key: string, page: PageId, kind: "setting" | "start" | "control") => void;

  startGame: (mode: LaunchMode) => Promise<void>;
  stopGame: () => Promise<void>;
  startWarm: (shadersOnly?: boolean, jobs?: number) => Promise<void>;
  stopWarm: () => Promise<void>;
  dismissWarm: () => void;
  applyBootstrap: (b: BootstrapPayload) => void;
  applySavePaths: (r: { state: LauncherState; resolvedPaths: ResolvedPaths }) => void;
  refreshBootstrap: () => Promise<void>;
  savePathsNow: (paths: ConfiguredPaths) => Promise<void>;
}

export const LauncherContext = createContext<LauncherContextValue | null>(null);

export function useLauncher(): LauncherContextValue {
  const ctx = useContext(LauncherContext);
  if (!ctx) throw new Error("useLauncher must be used inside LauncherProvider");
  return ctx;
}
