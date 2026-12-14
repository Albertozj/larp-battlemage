/**
 * Frozen TypeScript IPC Contract for `larp-launcher` (Tauri v2).
 *
 * Matches every `#[tauri::command]`, DTO, and event in
 * `apps/larp-launcher/src-tauri/src/` 1:1.
 * Frontend work in Commit 3 builds strictly against this contract.
 */

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

export const IPC_EVENTS = {
  STATUS: "larp://status",
  LOG: "larp://log",
  SESSION_ENDED: "larp://session-ended",
  CLOSE_REQUESTED: "larp://close-requested",
  SAVE_SNAPSHOT: "larp://save-snapshot",
  WARM_PROGRESS: "larp://warm-progress",
} as const;

export interface GameStatusPayload {
  running: boolean;
  pid: number | null;
  mode: LaunchMode | null;
  startedEpoch: number | null;
  message: string;
}

export interface LogLinePayload {
  stream: string;
  text: string;
}

export interface SessionEndedPayload {
  exitCode: number | null;
  durationSecs: number;
  lastSessionFps: number | null;
  telemetry: SessionTelemetry;
  settings: AllSettingsSnapshot | null;
  afterExitSnapshot: SnapshotInfo | null;
  error: string | null;
}

export interface CloseRequestedPayload {
  running: boolean;
  pid: number | null;
  message: string;
}

export type WarmStageKind =
  | "idle"
  | "shaders"
  | "pipelines"
  | "done"
  | "cancelled"
  | "error";

export interface WarmProgressPayload {
  running: boolean;
  stage: WarmStageKind;
  done: number;
  total: number;
  cached: number;
  built: number;
  failed: number;
  elapsedMs: number | null;
  message: string;
}

export interface EventPayloads {
  [IPC_EVENTS.STATUS]: GameStatusPayload;
  [IPC_EVENTS.LOG]: LogLinePayload;
  [IPC_EVENTS.SESSION_ENDED]: SessionEndedPayload;
  [IPC_EVENTS.CLOSE_REQUESTED]: CloseRequestedPayload;
  [IPC_EVENTS.SAVE_SNAPSHOT]: SnapshotInfo;
  [IPC_EVENTS.WARM_PROGRESS]: WarmProgressPayload;
}

export function onLauncherEvent<K extends keyof EventPayloads>(
  event: K,
  handler: (payload: EventPayloads[K]) => void,
): Promise<UnlistenFn> {
  return listen<EventPayloads[K]>(event, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// Schema & Embedded Locales DTOs (`schema.rs`)
// ---------------------------------------------------------------------------

export type SettingPageDto = "picture" | "untested";

export type SettingWhenDto =
  | { kind: "now" }
  | { kind: "reset" }
  | { kind: "start"; reason: string };

export interface SettingChoiceDto {
  text: string;
  value: number;
}

export interface SettingDto {
  key: string;
  page: SettingPageDto;
  label: string;
  about: string;
  choices: SettingChoiceDto[];
  when: SettingWhenDto;
  env: string | null;
  defaultValue: string | null;
  inBlock: boolean;
  noReader: boolean;
  untestedTab: number | null;
}

export type StartStoreDto = "menu" | "controls";

export interface StartChoiceDto {
  value: string;
  labelKey: string;
}

export interface StartDto {
  key: string;
  store: StartStoreDto;
  values: StartChoiceDto[];
  defaultIndex: number;
  defaultValue: string;
  first: string | null;
}

export interface RenamedKeyDto {
  old: string;
  new: string;
}

export interface LayoutSectionDto {
  titleKey: string;
  keys: string[];
}

export interface LayoutTabDto {
  titleKey: string;
  sections: LayoutSectionDto[];
}

export interface LocaleCatalogDto {
  tag: string;
  name: string;
  aliases: string[];
  messages: Record<string, string>;
}

export interface QualityPresetEntryDto {
  key: string;
  value: string;
}

export interface QualityPresetDto {
  id: string;
  labelKey: string;
  aboutKey: string;
  entries: QualityPresetEntryDto[];
}

export interface SchemaBundle {
  settings: SettingDto[];
  starts: StartDto[];
  renamedKeys: RenamedKeyDto[];
  layout: LayoutTabDto[];
  untestedTabs: string[];
  layerKeys: string[];
  qualityPresets: QualityPresetDto[];
  locales: LocaleCatalogDto[];
}

// ---------------------------------------------------------------------------
// State & Paths DTOs (`state.rs`, `paths.rs`)
// ---------------------------------------------------------------------------

export interface ConfiguredPaths {
  gameDir: string | null;
  larpExe: string | null;
  dataDir: string | null;
  cacheDir: string | null;
  presentmonExe: string | null;
}

export interface UiPrefs {
  theme: string;
  font: string;
  uiScale: number;
  locale: string;
}

export interface LaunchPrefs {
  skipToIis: boolean;
  consoleOverride: string | null;
  streamBudgetOverride: number | null;
  cardBudgetOverride: number | null;
}

export interface SessionTelemetry {
  launches: number;
  totalPlaySecs: number;
  lastPlayedEpoch: number | null;
  lastExitCode: number | null;
  lastError: string | null;
  lastSessionFps: number | null;
}

export interface LauncherState {
  paths: ConfiguredPaths;
  ui: UiPrefs;
  launch: LaunchPrefs;
  activeProfile: string;
  telemetry: SessionTelemetry;
}

export type SplashKind = "splash" | "logo";

export interface TitleManifest {
  titleId: string | null;
  displayName: string | null;
  publisher: string | null;
  executable: string | null;
  hasSplash: boolean;
  hasLogo: boolean;
}

export interface ResolvedPaths {
  gameDir: string | null;
  gameExe: string | null;
  larpExe: string | null;
  larpRoot: string | null;
  dataDir: string | null;
  cacheDir: string | null;
  presentmonExe: string | null;
  titleId: string | null;
  titleDataDir: string | null;
  settingsIni: string | null;
  menuStyleIni: string | null;
  controlsIni: string | null;
  savesDir: string | null;
  logsDir: string | null;
  manifest: TitleManifest;
}

export interface BootstrapPayload {
  appVersion: string;
  state: LauncherState;
  resolvedPaths: ResolvedPaths;
  schema: SchemaBundle;
  gameStatus: GameStatusPayload;
  activeEnv: Record<string, string>;
  notice: string | null;
}

export interface SavePathsResult {
  state: LauncherState;
  resolvedPaths: ResolvedPaths;
}

export type PathValidationKind =
  | "larpExe"
  | "dataDir"
  | "gameDir"
  | "cacheDir"
  | "presentmonExe";

export interface PathValidationResult {
  ok: boolean;
  error: string | null;
}

// ---------------------------------------------------------------------------
// Settings I/O & Presets DTOs (`settings_io.rs`)
// ---------------------------------------------------------------------------

export interface AllSettingsSnapshot {
  settings: Record<string, string>;
  layer: Record<string, string>;
  menu: Record<string, string>;
  controls: Record<string, string>;
  settingsExists: boolean;
  menuExists: boolean;
  controlsExists: boolean;
}

export interface SettingsPatch {
  settings?: Record<string, string>;
  layer?: Record<string, string>;
  menu?: Record<string, string>;
  controls?: Record<string, string>;
}

export type PresetId = "recommended" | "low" | "medium" | "high" | "ultra";

export interface PresetDiffRow {
  file: string;
  key: string;
  current: string;
  target: string;
  when: string;
}

export interface ImportSettingsIniResult {
  warnings: string[];
  settings: AllSettingsSnapshot;
}

// ---------------------------------------------------------------------------
// Saves, Profiles & Save History DTOs (`saves.rs`)
// ---------------------------------------------------------------------------

export interface SaveSlotInfo {
  xuid: string;
  scid: string;
  containerDir: string;
  containerName: string;
  displayName: string;
  label: string;
  version: number;
  sizeKib: number;
  modifiedEpoch: number;
  isSarc: boolean;
}

export interface PlayerProfileInfo {
  name: string;
  active: boolean;
  slotCount: number;
  lastModifiedEpoch: number;
}

export interface SnapshotInfo {
  id: string;
  titleId: string;
  trigger: string;
  createdEpoch: number;
  fileCount: number;
  totalBytes: number;
}

export interface SnapshotVerifyResult {
  id: string;
  ok: boolean;
  checkedFiles: number;
  missingFiles: string[];
  mismatchedFiles: string[];
  unexpectedFiles: string[];
}

export interface RestoreResult {
  snapshotId: string;
  backupSnapshotId: string | null;
  restoredContainers: number;
  restoredFiles: number;
}

export interface ImportSavesResult {
  backupSnapshotId: string | null;
  importedFiles: number;
  totalBytes: number;
  slotsFound: number;
}

export interface SwitchProfileResult {
  activeProfile: string;
  backupSnapshotId: string | null;
  profiles: PlayerProfileInfo[];
  slots: SaveSlotInfo[];
}

export interface ExportSavesResult {
  fileCount: number;
  totalBytes: number;
}

// ---------------------------------------------------------------------------
// Doctor, Hardware, Cache & SDK DTOs (`doctor.rs`, `sdk.rs`)
// ---------------------------------------------------------------------------

export type GpuVendor = "intel" | "nvidia" | "amd" | "unknown";

export interface HardwareInfo {
  gpuName: string | null;
  vendor: GpuVendor;
  vendorId: number;
  deviceId: number;
  vramMb: number;
  driverVersion: string;
  rebarStatus: string;
  logicalCores: number;
  totalRamMb: number;
  commitLimitMb: number;
  osVersion: string;
}

export type DoctorSeverity = "ok" | "warn" | "problem";

export interface DoctorCheck {
  id: string;
  title: string;
  severity: DoctorSeverity;
  detail: string;
  action: string | null;
}

export interface DoctorReport {
  hardware: HardwareInfo;
  devModeEnabled: boolean | null;
  powerPlanName: string;
  powerPlanGuid: string | null;
  proxyDllsFound: string[];
  checks: DoctorCheck[];
}

export interface DevModeResult {
  enabled: boolean;
  cancelled: boolean;
  message: string;
}

export interface NvProfileResult {
  applied: boolean;
  cancelled: boolean;
  exitCode: number | null;
  message: string;
}

export interface CacheDirStats {
  path: string;
  exists: boolean;
  totalBytes: number;
  fileCount: number;
}

export interface CacheInfo {
  cache: CacheDirStats | null;
  pipelineCache: CacheDirStats | null;
  totalBytes: number;
}

export interface TesterBundleResult {
  archivePath: string;
  includedFiles: string[];
  sizeBytes: number;
}

export type OpenFolderKind =
  | "cache"
  | "data"
  | "logs"
  | "snapshots"
  | "game"
  | "saves"
  | "xess"
  | "fsr"
  | "dlss";

export type SdkVendor = "intelXess" | "amdFsr" | "nvidiaDlss";

export interface SdkDllInfo {
  name: string;
  vendor: SdkVendor;
  found: boolean;
  path: string | null;
  sizeBytes: number | null;
  sha256: string | null;
  fileVersion: string | null;
  productName: string | null;
}

export interface SdkScanResult {
  dlls: SdkDllInfo[];
  xessSrReady: boolean;
  xessFgReady: boolean;
  fsrReady: boolean;
  dlssSrReady: boolean;
  dlssFgReady: boolean;
}

export interface SdkImportedFile {
  name: string;
  destPath: string;
  sizeBytes: number;
  sha256: string;
}

export interface SdkImportResult {
  vendor: SdkVendor;
  destDir: string;
  imported: SdkImportedFile[];
  skipped: string[];
}

// ---------------------------------------------------------------------------
// Runner & Diagnostics DTOs (`runner.rs`)
// ---------------------------------------------------------------------------

export type LaunchMode = "normal" | "cardTimes" | "debugDred30s";

export interface PresentMonResult {
  outputCsv: string;
  pid: number;
}

export interface ZipLogsResult {
  archivePath: string | null;
  exitCode: number | null;
  output: string;
}

export interface RecommendResult {
  exitCode: number | null;
  output: string;
}

// ---------------------------------------------------------------------------
// Typed Command Invokers (1:1 with `#[tauri::command]` in `src/main.rs`)
// ---------------------------------------------------------------------------

export const ipc = {
  // Bootstrap & State
  bootstrap: () => invoke<BootstrapPayload>("bootstrap"),
  getState: () => invoke<LauncherState>("get_state"),
  savePaths: (paths: ConfiguredPaths) =>
    invoke<SavePathsResult>("save_paths", { paths }),
  saveUiPrefs: (ui: UiPrefs) => invoke<LauncherState>("save_ui_prefs", { ui }),
  setWindowChrome: (dark: boolean, captionRgb: [number, number, number] | null) =>
    invoke<void>("set_window_chrome", { dark, captionRgb }),
  saveLaunchPrefs: (launch: LaunchPrefs) =>
    invoke<LauncherState>("save_launch_prefs", { launch }),
  validatePathInput: (kind: PathValidationKind, path: string) =>
    invoke<PathValidationResult>("validate_path_input", { kind, path }),
  readSplash: (kind: SplashKind) =>
    invoke<string | null>("read_splash", { kind }),

  // Settings I/O & Presets
  loadAllSettings: () => invoke<AllSettingsSnapshot>("load_all_settings"),
  reloadAllSettings: () => invoke<AllSettingsSnapshot>("reload_all_settings"),
  saveSettingsPatch: (patch: SettingsPatch) =>
    invoke<AllSettingsSnapshot>("save_settings_patch", { patch }),
  applyControlsProfile: (profile: "classic" | "modern" | "custom") =>
    invoke<AllSettingsSnapshot>("apply_controls_profile", { profile }),
  presetPreview: (presetId: PresetId) =>
    invoke<PresetDiffRow[]>("preset_preview", { presetId }),
  applyPreset: (presetId: PresetId) =>
    invoke<AllSettingsSnapshot>("apply_preset", { presetId }),
  exportSettingsIni: (destPath: string) =>
    invoke<void>("export_settings_ini", { destPath }),
  importSettingsIni: (sourcePath: string) =>
    invoke<ImportSettingsIniResult>("import_settings_ini", { sourcePath }),

  // Saves, Profiles & Save History
  listSaveSlots: () => invoke<SaveSlotInfo[]>("list_save_slots"),
  listProfiles: () => invoke<PlayerProfileInfo[]>("list_profiles"),
  createProfile: (name: string) =>
    invoke<PlayerProfileInfo[]>("create_profile", { name }),
  switchProfile: (targetProfile: string) =>
    invoke<SwitchProfileResult>("switch_profile", { targetProfile }),
  listSnapshots: () => invoke<SnapshotInfo[]>("list_snapshots"),
  createManualSnapshot: (label?: string | null) =>
    invoke<SnapshotInfo | null>("create_manual_snapshot", {
      label: label ?? null,
    }),
  verifySnapshot: (snapshotId: string) =>
    invoke<SnapshotVerifyResult>("verify_snapshot", { snapshotId }),
  restoreSnapshot: (snapshotId: string) =>
    invoke<RestoreResult>("restore_snapshot", { snapshotId }),
  importSavesZip: (zipPath: string) =>
    invoke<ImportSavesResult>("import_saves_zip", { zipPath }),
  importSavesFolder: (sourceDir: string) =>
    invoke<ImportSavesResult>("import_saves_folder", { sourceDir }),
  exportSavesZip: (destZip: string) =>
    invoke<ExportSavesResult>("export_saves_zip", { destZip }),

  // Doctor, Hardware, Cache & SDK
  hardwareInfo: () => invoke<HardwareInfo>("hardware_info"),
  doctorRun: () => invoke<DoctorReport>("doctor_run"),
  enableDevMode: () => invoke<DevModeResult>("enable_dev_mode"),
  fixNvProfile: (mb: 1024 | 2048) =>
    invoke<NvProfileResult>("fix_nv_profile", { mb }),
  cacheInfo: () => invoke<CacheInfo>("cache_info"),
  openFolder: (kind: OpenFolderKind) => invoke<string>("open_folder", { kind }),
  sdkScan: () => invoke<SdkScanResult>("sdk_scan"),
  sdkImportFolder: (vendor: SdkVendor, sourceDir: string) =>
    invoke<SdkImportResult>("sdk_import_folder", { vendor, sourceDir }),
  sdkOpenOfficialPage: (vendor: SdkVendor) =>
    invoke<string>("sdk_open_official_page", { vendor }),

  // Runner & Diagnostics
  gameStatus: () => invoke<GameStatusPayload>("game_status"),
  startGame: (mode: LaunchMode) =>
    invoke<GameStatusPayload>("start_game", { mode }),
  stopGame: () => invoke<boolean>("stop_game"),
  startWarm: (shadersOnly?: boolean | null, jobs?: number | null) =>
    invoke<WarmProgressPayload>("start_warm", {
      shadersOnly: shadersOnly ?? null,
      jobs: jobs ?? null,
    }),
  stopWarm: () => invoke<boolean>("stop_warm"),
  forceQuitApp: (stopRunningGame: boolean) =>
    invoke<void>("force_quit_app", { stopRunningGame }),
  startPresentmonCapture: () =>
    invoke<PresentMonResult>("start_presentmon_capture"),
  runZipLogs: () => invoke<ZipLogsResult>("run_zip_logs"),
  runLarpRecommend: () => invoke<RecommendResult>("run_larp_recommend"),
  buildTesterReport: () => invoke<string>("build_tester_report"),
  exportTesterBundle: () => invoke<TesterBundleResult>("export_tester_bundle"),
} as const;
