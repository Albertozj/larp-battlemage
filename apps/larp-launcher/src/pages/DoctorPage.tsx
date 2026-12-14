import { useCallback, useEffect, useState } from "react";
import {
  Activity,
  AlertTriangle,
  Bug,
  CheckCircle2,
  Copy,
  Cpu,
  HelpCircle,
  MonitorDown,
  Package,
  RefreshCw,
  ShieldAlert,
  Wrench,
  XCircle,
  Zap,
} from "lucide-react";
import { useLauncher } from "../context";
import { ipc, type DoctorReport } from "../ipc-contract";
import { errText, fmtBytes, fmtMib } from "../lib/format";
import { Card } from "../components/ui";

function severityBadge(sev: string) {
  if (sev === "ok")
    return (
      <span className="l-badge" style={{ color: "var(--ok)", borderColor: "var(--ok)" }}>
        <CheckCircle2 size={12} /> OK
      </span>
    );
  if (sev === "warn")
    return (
      <span className="l-badge" style={{ color: "var(--warn)", borderColor: "var(--warn)" }}>
        <AlertTriangle size={12} /> Warning
      </span>
    );
  if (sev === "problem")
    return (
      <span className="l-badge" style={{ color: "var(--danger)", borderColor: "var(--danger)" }}>
        <XCircle size={12} /> Problem
      </span>
    );
  return (
    <span className="l-badge">
      <HelpCircle size={12} /> Unknown
    </span>
  );
}

export default function DoctorPage() {
  const ctx = useLauncher();
  const [report, setReport] = useState<DoctorReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [diagOut, setDiagOut] = useState<string | null>(null);

  const run = useCallback(async () => {
    setBusy(true);
    try {
      const r = await ipc.doctorRun();
      setReport(r);
    } catch (e) {
      ctx.notify(`Doctor failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    void run();
  }, [run]);

  const enableDevMode = async () => {
    setBusy(true);
    try {
      const r = await ipc.enableDevMode();
      ctx.notify(r.message);
      setDiagOut(r.message);
      await run();
    } catch (e) {
      ctx.notify(`Enable Dev Mode failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const fixHeap = async () => {
    setBusy(true);
    try {
      const r = await ipc.fixNvProfile(2048);
      ctx.notify(r.message);
      setDiagOut(r.message);
      await run();
    } catch (e) {
      ctx.notify(`NVIDIA shader heap fix failed: ${errText(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const diag = async (label: string, fn: () => Promise<string>) => {
    setDiagOut(`${label} running…`);
    try {
      const out = await fn();
      setDiagOut(`${label}: ${out}`);
      ctx.notify(`${label} finished.`);
    } catch (e) {
      setDiagOut(`${label} failed: ${errText(e)}`);
    }
  };

  const copyTesterReport = async () => {
    setDiagOut("Generating tester report…");
    try {
      const md = await ipc.buildTesterReport();
      let copied = false;
      try {
        await navigator.clipboard.writeText(md);
        copied = true;
      } catch {
        copied = false;
      }
      setDiagOut(md);
      ctx.notify(
        copied
          ? "Tester report copied to clipboard (Markdown)."
          : "Tester report generated below (clipboard unavailable — copy manually)."
      );
    } catch (e) {
      setDiagOut(`Tester Report failed: ${errText(e)}`);
      ctx.notify(`Tester Report failed: ${errText(e)}`);
    }
  };

  const exportTesterBundle = async () => {
    setDiagOut("Building tester bundle (.zip)…");
    try {
      const r = await ipc.exportTesterBundle();
      const summary = [
        `Archive: ${r.archivePath}`,
        `Size: ${fmtBytes(r.sizeBytes)} (${r.sizeBytes.toLocaleString()} bytes)`,
        `Included files (${r.includedFiles.length}): ${r.includedFiles.join(", ")}`,
      ].join("\n");
      setDiagOut(summary);
      ctx.notify(`Tester bundle exported (${fmtBytes(r.sizeBytes)}) and revealed in Explorer.`);
    } catch (e) {
      setDiagOut(`Export Tester Bundle failed: ${errText(e)}`);
      ctx.notify(`Export Tester Bundle failed: ${errText(e)}`);
    }
  };

  const hw = report?.hardware;

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-start justify-between gap-3 flex-wrap">
        <div>
          <h2 className="text-2xl font-black">System Doctor</h2>
          <p className="text-sm mt-1" style={{ color: "var(--text-muted)" }}>
            Hardware detection and one-click fixes for the checks that bite first.
          </p>
        </div>
        <button type="button" className="l-btn" disabled={busy} onClick={() => void run()}>
          <RefreshCw size={14} /> Re-run Doctor
        </button>
      </div>

      <Card title={<span className="flex items-center gap-2"><Cpu size={17} /> Hardware</span>}>
        {hw ? (
          <dl className="grid grid-cols-2 md:grid-cols-3 gap-x-6 gap-y-3 text-sm">
            <Field label="GPU" value={hw.gpuName ?? "Unknown"} />
            <Field
              label="Vendor / Device"
              value={`${hw.vendor} · 0x${hw.vendorId.toString(16).toUpperCase().padStart(4, "0")} / 0x${hw.deviceId.toString(16).toUpperCase().padStart(4, "0")}`}
            />
            <Field label="VRAM" value={fmtMib(hw.vramMb)} />
            <Field label="Driver" value={hw.driverVersion || "—"} />
            <Field label="Resizable BAR" value={hw.rebarStatus || "—"} />
            <Field label="Power plan" value={report?.powerPlanName ?? "—"} />
            <Field label="RAM / Commit limit" value={`${fmtMib(hw.totalRamMb)} / ${fmtMib(hw.commitLimitMb)}`} />
            <Field label="CPU cores" value={String(hw.logicalCores)} />
            <Field label="OS" value={hw.osVersion || "—"} />
          </dl>
        ) : (
          <p className="text-sm" style={{ color: "var(--text-muted)" }}>
            {busy ? "Scanning hardware…" : "No hardware report yet — Re-run Doctor."}
          </p>
        )}
      </Card>

      <Card title="Doctor Checks" subtitle="Automated Windows environment, memory, and driver checks.">
        {report ? (
          <div className="flex flex-col">
            {report.checks.map((c) => (
              <div
                key={c.id}
                className="flex items-start justify-between gap-4 py-2.5 border-b last:border-b-0 flex-wrap"
                style={{ borderColor: "var(--border)" }}
              >
                <div className="min-w-[240px] flex-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className="font-semibold text-[13px]">{c.title}</span>
                    {severityBadge(c.severity)}
                  </div>
                  <p className="text-xs mt-1 leading-snug" style={{ color: "var(--text-muted)" }}>
                    {c.detail}
                    {c.action ? <span className="block mt-0.5">Suggested: {c.action}</span> : null}
                  </p>
                </div>
                <div className="flex gap-2 flex-none">
                  {c.id === "dev_mode" && !report.devModeEnabled && (
                    <button type="button" className="l-btn l-btn-primary" disabled={busy} onClick={() => void enableDevMode()}>
                      <Wrench size={14} /> Enable Dev Mode
                    </button>
                  )}
                  {c.id === "nv_shader_heap" && hw?.vendor === "nvidia" && (
                    <button type="button" className="l-btn l-btn-primary" disabled={busy} onClick={() => void fixHeap()}>
                      <Wrench size={14} /> Set 2048 MB
                    </button>
                  )}
                </div>
              </div>
            ))}
            {report.proxyDllsFound.length > 0 && (
              <p className="text-xs mt-2 tnum" style={{ color: "var(--text-muted)" }}>
                Proxy DLLs found: {report.proxyDllsFound.join(", ")}
              </p>
            )}
          </div>
        ) : (
          <p className="text-sm" style={{ color: "var(--text-muted)" }}>
            {busy ? "Running checks…" : "No report yet."}
          </p>
        )}
      </Card>

      <Card title="One-Click Diagnostics" subtitle="Timed captures and log bundles for bug reports.">
        <div className="flex gap-2 flex-wrap">
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void copyTesterReport()}
          >
            <Copy size={14} /> Copy Tester Report (Markdown)
          </button>
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void exportTesterBundle()}
          >
            <Package size={14} /> Export Tester Bundle (.zip)
          </button>
          <button
            type="button"
            className="l-btn"
            disabled={ctx.disabled}
            onClick={() =>
              void diag("Profile Run", async () => {
                await ctx.startGame("cardTimes");
                return "launched with LARP_CARD_TIMES=1";
              })
            }
          >
            <Activity size={14} /> Profile Run (LARP_CARD_TIMES=1)
          </button>
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void copyTesterReport()}
          >
            <Copy size={14} /> Copy Tester Report (Markdown)
          </button>
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void exportTesterBundle()}
          >
            <Package size={14} /> Export Tester Bundle (.zip)
          </button>
          <button
            type="button"
            className="l-btn"
            disabled={ctx.disabled}
            onClick={() =>
              void diag("30s Debug + DRED", async () => {
                await ctx.startGame("debugDred30s");
                return "launched 30s D3D12 debug + DRED (LARP_D3D12_DRED=1 for hangs)";
              })
            }
          >
            <Bug size={14} /> 30s D3D12 Debug + DRED
          </button>
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void copyTesterReport()}
          >
            <Copy size={14} /> Copy Tester Report (Markdown)
          </button>
          <button
            type="button"
            className="l-btn l-btn-primary"
            onClick={() => void exportTesterBundle()}
          >
            <Package size={14} /> Export Tester Bundle (.zip)
          </button>
          <button
            type="button"
            className="l-btn"
            disabled={ctx.disabled}
            onClick={() =>
              void diag("PresentMon", async () => {
                const r = await ipc.startPresentmonCapture();
                return `capture PID ${r.pid} → ${r.outputCsv}`;
              })
            }
          >
            <Zap size={14} /> Start PresentMon 30s Capture
          </button>
          <button
            type="button"
            className="l-btn"
            onClick={() =>
              void diag("Bundle Logs", async () => {
                const r = await ipc.runZipLogs();
                return r.archivePath ? `zip-logs → ${r.archivePath} (exit ${r.exitCode})` : `zip-logs exit ${r.exitCode}: ${r.output}`;
              })
            }
          >
            <MonitorDown size={14} /> Bundle Logs (zip-logs)
          </button>
          <button
            type="button"
            className="l-btn"
            onClick={() =>
              void diag("larp recommend", async () => {
                const r = await ipc.runLarpRecommend();
                return `exit ${r.exitCode}${r.output ? `: ${r.output.slice(0, 300)}` : ""}`;
              })
            }
          >
            <Wrench size={14} /> Run larp recommend
          </button>
        </div>
        {diagOut && (
          <pre
            className="tnum text-xs mt-3 p-3 rounded whitespace-pre-wrap break-all overflow-x-auto"
            style={{ background: "var(--bg-card-2)", border: "1px solid var(--border)", color: "var(--text-muted)" }}
          >
            {diagOut}
          </pre>
        )}
      </Card>

      <Card
        title={<span className="flex items-center gap-2"><ShieldAlert size={17} style={{ color: "var(--danger)" }} /> Read-Only: Intel Arc B580 Guardrails</span>}
        subtitle="Proven traps on B580 — reference only; the launcher never applies these."
      >
        <ul className="text-sm flex flex-col gap-1.5 list-disc pl-5">
          <li>
            <span className="tnum font-semibold">LIST_CUT &gt; 192</span> — crashes / device loss on B580 above this pipeline-list cut.
          </li>
          <li>
            <span className="tnum font-semibold">UAV_ORDER=1</span> — breaks unordered-access ordering the title relies on.
          </li>
          <li>
            <span className="tnum font-semibold">NO_LIVE_QUADS=all</span> — disables live quad traversal entirely; do not blanket-disable.
          </li>
          <li>
            <span className="tnum font-semibold">FAST_FP</span> — fast-math shortcuts that silently corrupt B580 shader output.
          </li>
        </ul>
        <p className="text-xs mt-3" style={{ color: "var(--text-muted)" }}>
          If a B580 hang mentions <span className="tnum">0x887A0005</span> / <span className="tnum">0x887A0006</span>, capture
          logs with <span className="tnum">LARP_D3D12_DRED=1</span> using the 30s debug launch above.
        </p>
      </Card>
    </div>
  );
}

function Field({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <dt className="text-xs uppercase tracking-wide" style={{ color: "var(--text-faint)" }}>{label}</dt>
      <dd className="font-semibold mt-0.5 tnum break-all">{value}</dd>
    </div>
  );
}
