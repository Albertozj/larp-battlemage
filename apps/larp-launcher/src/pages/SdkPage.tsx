import { useEffect } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { CheckCircle2, Copy, ExternalLink, FolderOpen, RefreshCw, Upload, XCircle } from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type OpenFolderKind, type SdkScanResult, type SdkVendor } from "../ipc-contract";
import { errText, fmtBytes } from "../lib/format";
import { Card } from "../components/ui";

const VENDORS: { id: SdkVendor; title: string; subtitle: string; ready: (s: SdkScanResult) => string }[] = [
  {
    id: "intelXess",
    title: "Intel XeSS SR + XeSS-FG + XeLL",
    subtitle: "Intel Arc upscaling, frame generation and low-latency DLLs.",
    ready: (s) => `SR ${s.xessSrReady ? "ready" : "missing"} · FG ${s.xessFgReady ? "ready" : "missing"}`,
  },
  {
    id: "nvidiaDlss",
    title: "NVIDIA DLSS / Streamline",
    subtitle: "DLSS super resolution and frame generation (Streamline).",
    ready: (s) => `SR ${s.dlssSrReady ? "ready" : "missing"} · FG ${s.dlssFgReady ? "ready" : "missing"}`,
  },
  {
    id: "amdFsr",
    title: "AMD FSR",
    subtitle: "FidelityFX Super Resolution proxy DLLs.",
    ready: (s) => `FSR ${s.fsrReady ? "ready" : "missing"}`,
  },
];

const FOLDERS: { kind: OpenFolderKind; label: string }[] = [
  { kind: "cache", label: "Cache" },
  { kind: "data", label: "Data" },
  { kind: "logs", label: "Logs" },
  { kind: "snapshots", label: "Snapshots" },
  { kind: "saves", label: "Saves" },
  { kind: "game", label: "Game" },
];

export default function SdkPage() {
  const ctx = useLauncher();

  useEffect(() => {
    void ctx.refreshSdk();
    void ctx.refreshCache();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const importFolder = async (vendor: SdkVendor) => {
    try {
      const picked = await openDialog({ directory: true, multiple: false });
      if (!picked || Array.isArray(picked)) return;
      const r = await ipc.sdkImportFolder(vendor, picked);
      ctx.notify(
        `Imported ${r.imported.length} DLL(s) → ${r.destDir}${r.skipped.length ? ` (skipped ${r.skipped.length})` : ""}.`
      );
      await ctx.refreshSdk();
    } catch (e) {
      ctx.notify(`SDK import failed: ${errText(e)}`);
    }
  };

  const openOfficial = async (vendor: SdkVendor) => {
    try {
      const url = await ipc.sdkOpenOfficialPage(vendor);
      ctx.notify(`Official download page: ${url}`);
      try {
        window.open(url, "_blank", "noopener");
      } catch {
        /* clipboard/display above is the fallback */
      }
    } catch (e) {
      ctx.notify(`Could not open official page: ${errText(e)}`);
    }
  };

  const copySha = async (sha: string) => {
    try {
      await navigator.clipboard.writeText(sha);
      ctx.notify("SHA-256 copied to clipboard.");
    } catch {
      ctx.notify(sha);
    }
  };

  const openFolder = async (kind: OpenFolderKind) => {
    try {
      const p = await ipc.openFolder(kind);
      ctx.notify(`Opened ${p}`);
    } catch (e) {
      ctx.notify(`Open folder failed: ${errText(e)}`);
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-start justify-between gap-3 flex-wrap">
        <div>
          <h2 className="text-2xl font-black">SDK &amp; Cache</h2>
          <p className="text-sm mt-1" style={{ color: "var(--text-muted)" }}>
            Upscaler SDK DLLs are user-supplied — import them from an official download, never bundled here.
          </p>
        </div>
        <button type="button" className="l-btn" onClick={() => void ctx.refreshSdk()}>
          <RefreshCw size={14} /> Rescan
        </button>
      </div>

      {VENDORS.map((v) => {
        const dlls = (ctx.sdkScan?.dlls ?? []).filter((d) => d.vendor === v.id);
        return (
          <Card
            key={v.id}
            title={v.title}
            subtitle={v.subtitle}
            right={
              <>
                {ctx.sdkScan && (
                  <span className="l-badge" style={{ color: "var(--accent-2)" }}>{v.ready(ctx.sdkScan)}</span>
                )}
                <button type="button" className="l-btn" onClick={() => void importFolder(v.id)}>
                  <Upload size={14} /> Import from folder…
                </button>
                <button type="button" className="l-btn" onClick={() => void openOfficial(v.id)}>
                  <ExternalLink size={14} /> Open official download page
                </button>
              </>
            }
          >
            {!ctx.sdkScan ? (
              <p className="text-sm" style={{ color: "var(--text-muted)" }}>Scanning SDK folders…</p>
            ) : dlls.length === 0 ? (
              <p className="text-sm" style={{ color: "var(--text-muted)" }}>
                No DLLs registered for this vendor yet.
              </p>
            ) : (
              <ul className="flex flex-col divide-y">
                {dlls.map((d) => (
                  <li key={d.name} className="py-2.5 flex items-start justify-between gap-3 flex-wrap">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2 flex-wrap">
                        {d.found ? (
                          <CheckCircle2 size={15} style={{ color: "var(--ok)" }} />
                        ) : (
                          <XCircle size={15} style={{ color: "var(--danger)" }} />
                        )}
                        <span className="font-semibold text-[13px] tnum">{d.name}</span>
                        <span className="l-badge" style={{ color: d.found ? "var(--ok)" : "var(--danger)" }}>
                          {d.found ? "Found" : "Missing"}
                        </span>
                        {d.fileVersion && <span className="l-badge tnum">v{d.fileVersion}</span>}
                        {d.productName && (
                          <span className="text-xs" style={{ color: "var(--text-muted)" }}>{d.productName}</span>
                        )}
                      </div>
                      <div className="text-xs mt-1 break-all" style={{ color: "var(--text-muted)" }}>
                        {d.path ?? "Not installed"}
                        {d.sizeBytes != null ? ` · ${fmtBytes(d.sizeBytes)}` : ""}
                      </div>
                      {d.sha256 && (
                        <button
                          type="button"
                          className="text-xs tnum mt-1 flex items-center gap-1 hover:underline"
                          style={{ color: "var(--text-muted)" }}
                          title="Copy full SHA-256"
                          onClick={() => void copySha(d.sha256!)}
                        >
                          SHA-256 {d.sha256.slice(0, 16)}… <Copy size={11} />
                        </button>
                      )}
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </Card>
        );
      })}

      <Card
        title="Cache & Folders"
        subtitle="Pipeline cache reuse is scoped per-adapter/driver (never share blobs across GPUs)."
        right={
          <button type="button" className="l-btn" onClick={() => void ctx.refreshCache()}>
            <RefreshCw size={14} /> Refresh sizes
          </button>
        }
      >
        <div className="grid grid-cols-2 md:grid-cols-3 gap-x-6 gap-y-3 text-sm mb-4">
          <div>
            <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Total cache</div>
            <div className="font-bold tnum text-lg mt-0.5">{ctx.cacheInfo ? fmtBytes(ctx.cacheInfo.totalBytes) : "—"}</div>
          </div>
          <div>
            <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Pipeline cache</div>
            <div className="font-bold tnum text-lg mt-0.5">
              {ctx.cacheInfo?.pipelineCache ? fmtBytes(ctx.cacheInfo.pipelineCache.totalBytes) : "—"}
            </div>
            <div className="text-xs" style={{ color: "var(--text-muted)" }}>
              {ctx.cacheInfo?.pipelineCache ? `${ctx.cacheInfo.pipelineCache.fileCount} files` : ""}
            </div>
          </div>
          <div>
            <div className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>Shader cache dir</div>
            <div className="text-xs tnum mt-1 break-all" style={{ color: "var(--text-muted)" }}>
              {ctx.cacheInfo?.cache?.path ?? "—"}
            </div>
          </div>
        </div>
        <div className="flex gap-2 flex-wrap">
          {FOLDERS.map((f) => (
            <button key={f.kind} type="button" className="l-btn" onClick={() => void openFolder(f.kind)}>
              <FolderOpen size={14} /> {f.label}
            </button>
          ))}
        </div>
      </Card>
    </div>
  );
}
